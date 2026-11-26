use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gateway_proto::SnapshotMessage;
use tokio::sync::{watch, Notify};

use crate::auth::Authenticator;
use crate::bff::Bff;
use crate::config::Settings;

/// In-memory view of the last snapshot published per gateway.
///
/// This is deliberately not storage: the durable record is the CRD. On restart
/// the controller recompiles from `ConfigRevision` and repopulates this map.
#[derive(Default)]
pub struct SnapshotRegistry {
    senders: Mutex<HashMap<String, watch::Sender<Option<SnapshotMessage>>>>,
}

impl SnapshotRegistry {
    fn sender_for(&self, gateway: &str) -> watch::Sender<Option<SnapshotMessage>> {
        let mut senders = self.senders.lock().expect("registry mutex poisoned");
        senders
            .entry(gateway.to_string())
            .or_insert_with(|| watch::channel(None).0)
            .clone()
    }

    /// Publish unconditionally. `send_replace` (not `send`) is required: the
    /// latter refuses to update when no data plane is currently subscribed.
    pub fn publish(&self, gateway: &str, message: SnapshotMessage) {
        self.sender_for(gateway).send_replace(Some(message));
    }

    pub fn subscribe(&self, gateway: &str) -> watch::Receiver<Option<SnapshotMessage>> {
        self.sender_for(gateway).subscribe()
    }

    pub fn current(&self, gateway: &str) -> Option<SnapshotMessage> {
        self.sender_for(gateway).borrow().clone()
    }
}

#[derive(Clone)]
pub struct AppState {
    pub kube: kube::Client,
    pub settings: Arc<Settings>,
    pub authenticator: Arc<Authenticator>,
    /// Browser login, when configured.
    pub bff: Option<Arc<Bff>>,
    pub registry: Arc<SnapshotRegistry>,
    /// Wakes the reconcile loop immediately after a publish or rollback.
    pub notify: Arc<Notify>,
}

impl AppState {
    pub async fn new(kube: kube::Client, settings: Settings) -> anyhow::Result<Self> {
        let authenticator = Arc::new(Authenticator::from_settings(&settings).await?);
        let bff = match settings.bff.as_ref() {
            Some(options) => Some(Arc::new(Bff::from_options(options.clone()).await?)),
            None => None,
        };
        Ok(Self {
            kube,
            settings: Arc::new(settings),
            authenticator,
            bff,
            registry: Arc::new(SnapshotRegistry::default()),
            notify: Arc::new(Notify::new()),
        })
    }

    pub fn gateway_api(&self) -> kube::Api<crate::crd::Gateway> {
        kube::Api::namespaced(self.kube.clone(), &self.settings.namespace)
    }

    pub fn revision_api(&self) -> kube::Api<crate::crd::ConfigRevision> {
        kube::Api::namespaced(self.kube.clone(), &self.settings.namespace)
    }

    pub fn trigger_reconcile(&self) {
        self.notify.notify_one();
    }
}
