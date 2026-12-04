use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use gateway_config::CompiledSnapshot;

use crate::config::Config;
use crate::signature;
use crate::store::SnapshotStore;
use crate::watch;

/// Poll a signed snapshot artifact and hot-reload it.
///
/// The data plane keeps serving the current snapshot if the file is missing,
/// malformed, unsigned when a signature is required, or older than the current
/// sequence/generation.
pub async fn run(config: Config, store: Arc<SnapshotStore>) -> anyhow::Result<()> {
    let file = config
        .snapshot_file
        .clone()
        .ok_or_else(|| anyhow::anyhow!("snapshot file is not configured"))?;
    let signature = config.snapshot_signature.clone();
    let pubkey = config.snapshot_pubkey.clone();
    let require_signature = config.require_signature;
    let poll = config.snapshot_poll.max(Duration::from_secs(1));

    log::info!(
        "watching signed snapshot {} (poll {}s)",
        file.display(),
        poll.as_secs()
    );

    let mut interval = tokio::time::interval(poll);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        interval.tick().await;
        match load(
            &file,
            signature.as_deref(),
            pubkey.as_deref(),
            require_signature,
        ) {
            Ok(snapshot) => {
                let current = store.load();
                if current.hash == snapshot.hash {
                    continue;
                }
                if watch::is_stale(&snapshot, &current) {
                    log::warn!(
                        "ignoring stale snapshot {} (sequence {})",
                        snapshot.hash,
                        snapshot.sequence
                    );
                    continue;
                }
                if snapshot.gateway != store.gateway() {
                    log::warn!(
                        "ignoring snapshot for gateway `{}`, this instance serves `{}`",
                        snapshot.gateway,
                        store.gateway()
                    );
                    continue;
                }
                log::info!(
                    "applying snapshot {} (sequence {}, {} routes)",
                    snapshot.hash,
                    snapshot.sequence,
                    snapshot.routes.len()
                );
                store.apply(snapshot);
                if let Err(err) = store.persist(&config.state_dir) {
                    log::warn!(
                        "applied snapshot but could not cache it to {}: {err:#}",
                        config.state_dir.display()
                    );
                }
            }
            Err(err) => {
                log::warn!("could not load snapshot {}: {err:#}", file.display());
            }
        }
    }
}

fn load(
    file: &Path,
    signature: Option<&Path>,
    pubkey: Option<&Path>,
    require_signature: bool,
) -> anyhow::Result<CompiledSnapshot> {
    let bytes = if require_signature {
        let signature =
            signature.ok_or_else(|| anyhow::anyhow!("signature path is required for file mode"))?;
        let pubkey =
            pubkey.ok_or_else(|| anyhow::anyhow!("public key path is required for file mode"))?;
        signature::verify_file(file, signature, pubkey)?
    } else {
        crate::signature::read_bounded(file)?
    };

    let snapshot = CompiledSnapshot::from_bytes(&bytes)
        .with_context(|| format!("parsing {}", file.display()))?;
    if !snapshot.verify() {
        anyhow::bail!("snapshot {} failed hash verification", file.display());
    }
    Ok(snapshot)
}
