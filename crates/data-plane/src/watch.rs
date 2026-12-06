use std::sync::Arc;
use std::time::Duration;

use gateway_config::{CompiledSnapshot, SCHEMA_VERSION};
use gateway_proto::{AckRequest, DistributionClient, SnapshotMessage};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

use crate::config::Config;
use crate::store::SnapshotStore;

/// Reconnecting watch loop. A data plane must survive the control plane being
/// down, restarted, or upgraded: it retries forever with capped backoff and
/// keeps serving its last-known-good snapshot in the meantime.
pub async fn run(config: Config, store: Arc<SnapshotStore>) -> anyhow::Result<()> {
    let mut backoff = Duration::from_secs(1);

    loop {
        match watch_once(&config, &store).await {
            Ok(()) => {
                log::warn!("snapshot stream closed; reconnecting");
                backoff = Duration::from_secs(1);
            }
            Err(err) => {
                log::warn!("snapshot stream failed: {err:#}");
            }
        }

        tokio::time::sleep(backoff).await;
        // Keep recovery snappy: a control-plane restart should not leave the
        // fleet serving stale config for half a minute.
        backoff = (backoff * 2).min(Duration::from_secs(5));
    }
}

async fn watch_once(config: &Config, store: &SnapshotStore) -> anyhow::Result<()> {
    let channel = connect(config).await?;
    let mut client = DistributionClient::new(channel);

    let request = gateway_proto::WatchRequest {
        gateway: config.gateway.clone(),
        node_id: config.node_id.clone(),
        last_hash: store.load().hash.clone(),
    };

    log::info!(
        "watching gateway `{}` at {}",
        config.gateway,
        config.control_plane
    );

    let mut stream = client.watch(request).await?.into_inner();

    while let Some(message) = stream.message().await? {
        apply(config, store, &mut client, message).await?;
    }

    Ok(())
}

async fn connect(config: &Config) -> anyhow::Result<Channel> {
    let mut endpoint = Channel::from_shared(config.control_plane.clone())?;
    let https = config.control_plane.starts_with("https://");
    let tls_requested = https
        || config.control_plane_ca.is_some()
        || config.control_plane_cert.is_some()
        || config.control_plane_key.is_some()
        || config.control_plane_domain.is_some();

    if tls_requested {
        let mut tls = ClientTlsConfig::new();
        match (&config.control_plane_ca, https) {
            (Some(ca), _) => {
                let pem = std::fs::read(ca).map_err(|err| {
                    anyhow::anyhow!("could not read PINGOWAY_CONTROL_PLANE_CA: {err}")
                })?;
                tls = tls.ca_certificate(Certificate::from_pem(pem));
            }
            (None, true) => anyhow::bail!(
                "PINGOWAY_CONTROL_PLANE_CA is required when the control plane uses https://"
            ),
            (None, false) => {}
        }
        match (&config.control_plane_cert, &config.control_plane_key) {
            (Some(cert), Some(key)) => {
                let cert = std::fs::read(cert).map_err(|err| {
                    anyhow::anyhow!("could not read PINGOWAY_CONTROL_PLANE_CERT: {err}")
                })?;
                let key = std::fs::read(key).map_err(|err| {
                    anyhow::anyhow!("could not read PINGOWAY_CONTROL_PLANE_KEY: {err}")
                })?;
                tls = tls.identity(Identity::from_pem(cert, key));
            }
            (None, None) => {}
            _ => anyhow::bail!(
                "set PINGOWAY_CONTROL_PLANE_CERT and PINGOWAY_CONTROL_PLANE_KEY together"
            ),
        }
        if let Some(domain) = &config.control_plane_domain {
            tls = tls.domain_name(domain);
        }
        endpoint = endpoint.tls_config(tls)?;
    }

    Ok(endpoint.connect().await?)
}

async fn apply(
    config: &Config,
    store: &SnapshotStore,
    client: &mut DistributionClient<Channel>,
    message: SnapshotMessage,
) -> anyhow::Result<()> {
    let snapshot = CompiledSnapshot::from_bytes(&message.payload)?;

    if snapshot.schema_version != SCHEMA_VERSION {
        anyhow::bail!(
            "snapshot schema {} is not supported (this data plane speaks {SCHEMA_VERSION})",
            snapshot.schema_version
        );
    }
    if snapshot.hash != message.hash {
        anyhow::bail!(
            "envelope hash {} does not match payload hash {}",
            message.hash,
            snapshot.hash
        );
    }
    if !snapshot.verify() {
        anyhow::bail!("snapshot payload failed hash verification");
    }

    let current = store.load();
    if is_stale(&snapshot, &current) {
        log::warn!(
            "ignoring stale snapshot {} (sequence {}, auth generation {}) from a lagging control-plane replica; current is sequence {}, auth generation {}",
            snapshot.hash,
            snapshot.sequence,
            snapshot.auth_generation,
            current.sequence,
            current.auth_generation
        );
        let _ = client
            .ack(AckRequest {
                node_id: config.node_id.clone(),
                gateway: config.gateway.clone(),
                hash: snapshot.hash.clone(),
                applied: false,
                message: "stale sequence or auth generation".to_string(),
            })
            .await;
        return Ok(());
    }
    if current.hash == snapshot.hash {
        return Ok(());
    }

    // Apply in memory first: serving is what matters, the disk cache is only a
    // cold-start fallback.
    store.apply(snapshot.clone());

    if let Err(err) = store.persist(&config.state_dir) {
        log::warn!(
            "applied snapshot {} but could not cache it to {}: {err:#}",
            snapshot.hash,
            config.state_dir.display()
        );
    }

    let _ = client
        .ack(AckRequest {
            node_id: config.node_id.clone(),
            gateway: config.gateway.clone(),
            hash: snapshot.hash.clone(),
            applied: true,
            message: String::new(),
        })
        .await;

    log::info!(
        "applied snapshot {} (sequence {}, {} routes)",
        snapshot.hash,
        snapshot.sequence,
        snapshot.routes.len()
    );

    Ok(())
}

pub(crate) fn is_stale(next: &CompiledSnapshot, current: &CompiledSnapshot) -> bool {
    // A gateway can be deleted and recreated with the same name. Its revisions
    // restart at sequence 1, so sequences alone cannot order the two objects.
    // The UID identifies the instance and its creation time orders them.
    if !next.gateway_uid.is_empty()
        && !current.gateway_uid.is_empty()
        && next.gateway_uid != current.gateway_uid
    {
        return next.gateway_created_at_ms <= current.gateway_created_at_ms;
    }
    // Snapshots persisted by older versions have no instance marker. Accept
    // the first stamped snapshot so the upgrade is not blocked.
    if current.gateway_uid.is_empty() && !next.gateway_uid.is_empty() {
        return false;
    }

    next.sequence < current.sequence
        || (next.sequence == current.sequence && next.auth_generation < current.auth_generation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_older_sequences_but_accepts_equal_and_newer() {
        let mut current = CompiledSnapshot::empty("edge");
        current.sequence = 7;
        current.auth_generation = 10;
        let mut older = CompiledSnapshot::empty("edge");
        older.sequence = 6;
        let mut newer = CompiledSnapshot::empty("edge");
        newer.sequence = 8;
        let same = current.clone();

        assert!(is_stale(&older, &current));
        assert!(!is_stale(&same, &current));
        assert!(!is_stale(&newer, &current));
    }

    #[test]
    fn rejects_older_grants_at_the_same_sequence() {
        let mut current = CompiledSnapshot::empty("edge");
        current.sequence = 7;
        current.auth_generation = 10;

        let mut older_grant = current.clone();
        older_grant.auth_generation = 9;
        assert!(is_stale(&older_grant, &current));

        let mut newer_grant = current.clone();
        newer_grant.auth_generation = 11;
        assert!(!is_stale(&newer_grant, &current));
    }

    #[test]
    fn accepts_a_new_gateway_instance_even_at_a_lower_sequence() {
        let mut current = CompiledSnapshot::empty("edge");
        current.gateway_uid = "old-uid".into();
        current.gateway_created_at_ms = 1_000;
        current.sequence = 38;

        let mut recreated = CompiledSnapshot::empty("edge");
        recreated.gateway_uid = "new-uid".into();
        recreated.gateway_created_at_ms = 2_000;
        recreated.sequence = 1;

        assert!(!is_stale(&recreated, &current));

        // A stale snapshot from the old instance must not overwrite the new one.
        assert!(is_stale(&current, &recreated));
    }

    #[test]
    fn accepts_the_first_stamped_snapshot_after_upgrade() {
        let mut legacy = CompiledSnapshot::empty("edge");
        legacy.sequence = 38;

        let mut stamped = CompiledSnapshot::empty("edge");
        stamped.gateway_uid = "uid".into();
        stamped.gateway_created_at_ms = 2_000;
        stamped.sequence = 1;

        assert!(!is_stale(&stamped, &legacy));
    }
}
