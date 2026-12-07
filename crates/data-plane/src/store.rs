use std::path::Path;
use std::sync::Arc;

use arc_swap::ArcSwap;
use gateway_config::{CompiledSnapshot, SCHEMA_VERSION};

/// Holds the one snapshot the proxy is currently serving.
///
/// Reads are lock-free (`ArcSwap::load_full`), swaps are atomic, and in-flight
/// requests keep the snapshot they started with. That is the whole reason the
/// data plane can hot-reload config without dropping connections.
pub struct SnapshotStore {
    current: ArcSwap<CompiledSnapshot>,
    gateway: String,
}

impl SnapshotStore {
    pub fn new(gateway: &str) -> Self {
        Self {
            current: ArcSwap::from_pointee(CompiledSnapshot::empty(gateway)),
            gateway: gateway.to_string(),
        }
    }

    pub fn load(&self) -> Arc<CompiledSnapshot> {
        self.current.load_full()
    }

    pub fn gateway(&self) -> &str {
        &self.gateway
    }

    pub fn apply(&self, snapshot: CompiledSnapshot) {
        self.current.store(Arc::new(snapshot));
    }

    fn path(&self, dir: &Path) -> std::path::PathBuf {
        dir.join(format!("{}.json", self.gateway))
    }

    /// Load the last-known-good snapshot from disk so a data plane that starts
    /// while the control plane is down still serves traffic.
    pub fn restore(&self, dir: &Path) -> anyhow::Result<bool> {
        let path = self.path(dir);
        if !path.exists() {
            return Ok(false);
        }

        let bytes = crate::signature::read_bounded(&path)?;
        let snapshot = CompiledSnapshot::from_bytes(&bytes)?;

        if snapshot.schema_version != SCHEMA_VERSION {
            anyhow::bail!(
                "cached snapshot schema {} does not match supported schema {SCHEMA_VERSION}",
                snapshot.schema_version
            );
        }
        if snapshot.gateway != self.gateway {
            anyhow::bail!(
                "cached snapshot is for gateway `{}`, this instance serves `{}`",
                snapshot.gateway,
                self.gateway
            );
        }
        if !snapshot.verify() {
            anyhow::bail!("cached snapshot failed hash verification");
        }

        log::info!(
            "restored snapshot {} (sequence {}) from {}",
            snapshot.hash,
            snapshot.sequence,
            path.display()
        );
        self.apply(snapshot);
        Ok(true)
    }

    /// Persist atomically: write a temp file, fsync, rename.
    pub fn persist(&self, dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(dir)?;
        let path = self.path(dir);
        let temp = path.with_extension("json.tmp");
        let bytes = self.load().to_bytes();

        std::fs::write(&temp, &bytes)?;
        let file = std::fs::OpenOptions::new().read(true).open(&temp)?;
        file.sync_all()?;
        std::fs::rename(&temp, &path)?;
        // fsync the directory entry: without it the rename (and the new
        // snapshot) can be lost on a crash even though the file data is safe.
        if let Ok(dir) = std::fs::File::open(dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gateway_config::SpecBundle;

    #[test]
    fn round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("pingoway-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let snapshot = gateway_config::compile(&SpecBundle::default(), "edge", 7, "now").unwrap();
        let store = SnapshotStore::new("edge");
        store.apply(snapshot.clone());
        store.persist(&dir).unwrap();

        let restored = SnapshotStore::new("edge");
        assert!(restored.restore(&dir).unwrap());
        assert_eq!(restored.load().hash, snapshot.hash);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
