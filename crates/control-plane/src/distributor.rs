use std::pin::Pin;

use gateway_proto::{
    AckReply, AckRequest, Distribution, DistributionServer, SnapshotMessage, WatchRequest,
};
use tokio_stream::Stream;
use tonic::{Request, Response, Status};

use crate::state::AppState;

pub struct DistributionService {
    state: AppState,
}

#[tonic::async_trait]
impl Distribution for DistributionService {
    type WatchStream = Pin<Box<dyn Stream<Item = Result<SnapshotMessage, Status>> + Send + 'static>>;

    async fn watch(
        &self,
        request: Request<WatchRequest>,
    ) -> Result<Response<Self::WatchStream>, Status> {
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
        let ack = request.into_inner();
        tracing::info!(
            node = %ack.node_id,
            gateway = %ack.gateway,
            hash = %ack.hash,
            applied = ack.applied,
            message = %ack.message,
            "snapshot ack"
        );
        Ok(Response::new(AckReply { accepted: true }))
    }
}

pub async fn serve(state: AppState) -> anyhow::Result<()> {
    let addr = state.settings.grpc_addr;
    tracing::info!(%addr, "distribution gRPC listening");

    tonic::transport::Server::builder()
        .add_service(DistributionServer::new(DistributionService { state }))
        .serve(addr)
        .await?;

    Ok(())
}
