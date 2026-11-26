use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gateway_proto::SnapshotMessage;
use tokio::sync::{watch, Notify};

use crate::auth::Authenticator;
use crate::bff::Bff;
use crate::config::{JwksCacheMode, JwksOptions, Settings};
use crate::jwks::{CacheBackend, JwksCache};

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

async fn jwks_cache(
    kube: &kube::Client,
    namespace: &str,
    location: &str,
    options: &JwksOptions,
    caches: &mut HashMap<String, Arc<JwksCache>>,
) -> Arc<JwksCache> {
    if let Some(cache) = caches.get(location) {
        return cache.clone();
    }

    let backend = match options.cache {
        JwksCacheMode::ConfigMap => CacheBackend::config_map(kube.clone(), namespace, location),
        JwksCacheMode::None => CacheBackend::None,
    };
    let cache = JwksCache::start(location.to_string(), options.clone(), backend).await;
    caches.insert(location.to_string(), cache.clone());
    cache
}

impl AppState {
    pub async fn new(kube: kube::Client, settings: Settings) -> anyhow::Result<Self> {
        let mut caches = HashMap::new();

        let oidc_jwks = match settings.oidc.as_ref() {
            Some(options) => Some(
                jwks_cache(
                    &kube,
                    &settings.namespace,
                    &options.jwks,
                    &settings.jwks,
                    &mut caches,
                )
                .await,
            ),
            None => None,
        };
        let bff_jwks = match settings.bff.as_ref() {
            Some(options) => Some(
                jwks_cache(
                    &kube,
                    &settings.namespace,
                    &options.jwks,
                    &settings.jwks,
                    &mut caches,
                )
                .await,
            ),
            None => None,
        };

        let authenticator = Arc::new(Authenticator::from_settings(&settings, oidc_jwks)?);
        let bff = match (settings.bff.as_ref(), bff_jwks) {
            (Some(options), Some(jwks)) => Some(Arc::new(Bff::from_options(options.clone(), jwks))),
            _ => None,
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
