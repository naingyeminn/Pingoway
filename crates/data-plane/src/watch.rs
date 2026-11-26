use std::sync::Arc;
use std::time::Duration;

use gateway_config::{CompiledSnapshot, SCHEMA_VERSION};
use gateway_proto::{AckRequest, DistributionClient, SnapshotMessage};
use tonic::transport::Channel;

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
    let mut client = DistributionClient::connect(config.control_plane.clone()).await?;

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
    if store.load().hash == snapshot.hash {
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
