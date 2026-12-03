use std::pin::Pin;

use gateway_proto::{
    AckReply, AckRequest, Distribution, DistributionServer, SnapshotMessage, WatchRequest,
};
use sha2::{Digest, Sha256};
use tokio_stream::Stream;
use tonic::transport::{Certificate, Identity, ServerTlsConfig};
use tonic::{Request, Response, Status};

use crate::config::Settings;
use crate::state::AppState;

pub struct DistributionService {
    state: AppState,
}

#[tonic::async_trait]
impl Distribution for DistributionService {
    type WatchStream =
        Pin<Box<dyn Stream<Item = Result<SnapshotMessage, Status>> + Send + 'static>>;

    async fn watch(
        &self,
        request: Request<WatchRequest>,
    ) -> Result<Response<Self::WatchStream>, Status> {
        let client = authorize_peer(&request, &self.state.settings, "watch")?;
        let request = request.into_inner();

        if request.gateway.is_empty() {
            return Err(Status::invalid_argument("gateway is required"));
        }

        let mut receiver = self.state.registry.subscribe(&request.gateway);
        let mut last_sent = request.last_hash;

        tracing::info!(
            node = %request.node_id,
            gateway = %request.gateway,
            last_hash = %last_sent,
            client = %client.as_deref().unwrap_or("-"),
            "data plane subscribed"
        );

        let stream: Self::WatchStream = Box::pin(async_stream::stream! {
            // Send the current value immediately; `last_hash` makes reconnect
            // after a dropped stream a no-op when nothing changed.
            let current = (*receiver.borrow_and_update()).clone();
            if let Some(snapshot) = current {
                if snapshot.hash != last_sent {
                    last_sent = snapshot.hash.clone();
                    yield Ok(snapshot);
                }
            }

            loop {
                if receiver.changed().await.is_err() {
                    break;
                }

                let next = (*receiver.borrow_and_update()).clone();
                if let Some(snapshot) = next {
                    if snapshot.hash != last_sent {
                        last_sent = snapshot.hash.clone();
                        yield Ok(snapshot);
                    }
                }
            }
        });

        Ok(Response::new(stream))
    }

    async fn ack(&self, request: Request<AckRequest>) -> Result<Response<AckReply>, Status> {
        let client = authorize_peer(&request, &self.state.settings, "ack")?;
        let ack = request.into_inner();
        tracing::info!(
            node = %ack.node_id,
            gateway = %ack.gateway,
            hash = %ack.hash,
            applied = ack.applied,
            message = %ack.message,
            client = %client.as_deref().unwrap_or("-"),
            "snapshot ack"
        );
        Ok(Response::new(AckReply { accepted: true }))
    }
}

/// Authenticate the data plane certificate. The TLS handshake verifies the CA
/// when `PINGOWAY_GRPC_TLS_CLIENT_CA` is set; the fingerprint allowlist adds an
/// explicit per-client pin.
fn authorize_peer<T>(
    request: &Request<T>,
    settings: &Settings,
    method: &str,
) -> Result<Option<String>, Status> {
    let fingerprint = request
        .peer_certs()
        .as_ref()
        .and_then(|certs| certs.first())
        .map(|der| hex::encode(Sha256::digest(der)));

    if settings.grpc_tls_client_ca.is_some() && fingerprint.is_none() {
        return Err(Status::unauthenticated(format!(
            "{method} requires a client certificate"
        )));
    }
    if !settings.grpc_allowed_client_fingerprints.is_empty() {
        let Some(fingerprint) = fingerprint.as_deref() else {
            return Err(Status::unauthenticated(format!(
                "{method} requires a client certificate"
            )));
        };
        if !settings
            .grpc_allowed_client_fingerprints
            .iter()
            .any(|allowed| allowed == fingerprint)
        {
            return Err(Status::permission_denied(
                "client certificate is not allowed",
            ));
        }
    }
    Ok(fingerprint)
}

fn server_tls(settings: &Settings) -> anyhow::Result<Option<ServerTlsConfig>> {
    let (Some(cert), Some(key)) = (&settings.grpc_tls_cert, &settings.grpc_tls_key) else {
        if settings.grpc_tls_cert.is_some() || settings.grpc_tls_key.is_some() {
            anyhow::bail!("set PINGOWAY_GRPC_TLS_CERT and PINGOWAY_GRPC_TLS_KEY together");
        }
        return Ok(None);
    };

    let cert = std::fs::read(cert)
        .map_err(|err| anyhow::anyhow!("could not read PINGOWAY_GRPC_TLS_CERT: {err}"))?;
    let key = std::fs::read(key)
        .map_err(|err| anyhow::anyhow!("could not read PINGOWAY_GRPC_TLS_KEY: {err}"))?;
    let mut tls = ServerTlsConfig::new().identity(Identity::from_pem(cert, key));
    if let Some(ca) = &settings.grpc_tls_client_ca {
        let ca = std::fs::read(ca)
            .map_err(|err| anyhow::anyhow!("could not read PINGOWAY_GRPC_TLS_CLIENT_CA: {err}"))?;
        tls = tls.client_ca_root(Certificate::from_pem(ca));
    }
    Ok(Some(tls))
}

pub async fn serve(state: AppState) -> anyhow::Result<()> {
    let addr = state.settings.grpc_addr;
    let tls = server_tls(&state.settings)?;
    if tls.is_some() {
        tracing::info!(%addr, "distribution gRPC listening with TLS");
    } else {
        tracing::warn!(
            %addr,
            "distribution gRPC listening without TLS; enable mTLS for production"
        );
    }

    let mut server = tonic::transport::Server::builder();
    if let Some(tls) = tls {
        server = server.tls_config(tls)?;
    }
    server
        .add_service(DistributionServer::new(DistributionService { state }))
        .serve(addr)
        .await?;

    Ok(())
}
