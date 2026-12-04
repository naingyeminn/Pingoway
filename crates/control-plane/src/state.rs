use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;
use serde::Serialize;

use gateway_proto::SnapshotMessage;
use tokio::sync::{watch, Notify};

use crate::auth::Authenticator;
use crate::bff::Bff;
use crate::catalog::{max_resource_version, CatalogStore};
use gateway_config::{CompiledOAuth, CompiledOAuthClient};
use gateway_jwks::{JwksCache, JwksOptions, JwksStore};

use crate::config::{JwksCacheMode, Settings};
use crate::jwks::ConfigMapStore;
use crate::oauth::{KeycloakAdmin, KeycloakUserAdmin};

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

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileStatus {
    pub last_started: Option<String>,
    pub last_finished: Option<String>,
    pub duration_ms: Option<u64>,
    pub last_error: Option<String>,
    pub last_trigger: Option<String>,
    pub reconciles: u64,
    pub successes: u64,
}

#[derive(Clone)]
pub struct AppState {
    pub kube: kube::Client,
    pub settings: Arc<Settings>,
    pub authenticator: Arc<Authenticator>,
    /// Browser login, when configured.
    pub bff: Option<Arc<Bff>>,
    /// Developer-console login, when configured.
    pub consumer_bff: Option<Arc<Bff>>,
    /// Keycloak Admin API access for consumer OAuth2 clients.
    pub keycloak: Option<Arc<KeycloakAdmin>>,
    /// Dedicated Keycloak Admin API access for user administration.
    pub user_admin: Option<Arc<KeycloakUserAdmin>>,
    pub registry: Arc<SnapshotRegistry>,
    /// In-memory read model for catalog products and subscriptions.
    pub catalog: Arc<CatalogStore>,
    /// Wakes the reconcile loop immediately after a publish or rollback.
    pub notify: Arc<Notify>,
    pub reconcile: Arc<RwLock<ReconcileStatus>>,
    pub leader: Arc<AtomicBool>,
}

async fn jwks_cache(
    kube: &kube::Client,
    namespace: &str,
    location: &str,
    options: &JwksOptions,
    mode: JwksCacheMode,
    caches: &mut HashMap<String, Arc<JwksCache>>,
) -> Arc<JwksCache> {
    if let Some(cache) = caches.get(location) {
        return cache.clone();
    }

    let store: Arc<dyn JwksStore> = match mode {
        JwksCacheMode::ConfigMap => {
            Arc::new(ConfigMapStore::new(kube.clone(), namespace, location))
        }
        JwksCacheMode::None => Arc::new(gateway_jwks::NoStore),
    };
    let cache = JwksCache::start(location.to_string(), options.clone(), store).await;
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
                    settings.jwks_cache,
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
                    settings.jwks_cache,
                    &mut caches,
                )
                .await,
            ),
            None => None,
        };
        let consumer_jwks = match settings.consumer_bff.as_ref() {
            Some(options) => Some(
                jwks_cache(
                    &kube,
                    &settings.namespace,
                    &options.jwks,
                    &settings.jwks,
                    settings.jwks_cache,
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
        let consumer_bff = match (settings.consumer_bff.as_ref(), consumer_jwks) {
            (Some(options), Some(jwks)) => Some(Arc::new(Bff::from_options(options.clone(), jwks))),
            _ => None,
        };
        let keycloak = match settings.oauth.as_ref() {
            Some(options) => KeycloakAdmin::new(options.clone())?.map(Arc::new),
            None => None,
        };
        let user_admin = match settings.keycloak_user_admin.as_ref() {
            Some(options) => Some(Arc::new(KeycloakUserAdmin::new(options.clone())?)),
            None => None,
        };

        Ok(Self {
            kube,
            settings: Arc::new(settings),
            authenticator,
            bff,
            consumer_bff,
            keycloak,
            user_admin,
            registry: Arc::new(SnapshotRegistry::default()),
            catalog: Arc::new(CatalogStore::default()),
            notify: Arc::new(Notify::new()),
            reconcile: Arc::new(RwLock::new(ReconcileStatus::default())),
            leader: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn gateway_api(&self) -> kube::Api<crate::crd::Gateway> {
        kube::Api::namespaced(self.kube.clone(), &self.settings.namespace)
    }

    pub fn revision_api(&self) -> kube::Api<crate::crd::ConfigRevision> {
        kube::Api::namespaced(self.kube.clone(), &self.settings.namespace)
    }

    pub fn consumer_api(&self) -> kube::Api<crate::crd::Consumer> {
        kube::Api::namespaced(self.kube.clone(), &self.settings.namespace)
    }

    pub fn product_api(&self) -> kube::Api<crate::crd::ApiProduct> {
        kube::Api::namespaced(self.kube.clone(), &self.settings.namespace)
    }

    pub fn subscription_api(&self) -> kube::Api<crate::crd::Subscription> {
        kube::Api::namespaced(self.kube.clone(), &self.settings.namespace)
    }

    /// OAuth2 provider settings plus the consumers that have a Keycloak client.
    /// The second value is the highest consumer resourceVersion, used as part
    /// of the snapshot auth generation.
    pub async fn oauth_provider(&self) -> Option<(CompiledOAuth, u64)> {
        let options = self.settings.oauth.as_ref()?;

        let (clients, generation) = match self
            .consumer_api()
            .list(&kube::api::ListParams::default())
            .await
        {
            Ok(consumers) => (
                consumers
                    .items
                    .iter()
                    .filter_map(|consumer| {
                        let client_id = consumer.spec.oauth_client_id.trim();
                        let name = consumer.metadata.name.clone()?;
                        if client_id.is_empty() {
                            None
                        } else {
                            Some(CompiledOAuthClient {
                                client_id: client_id.to_string(),
                                consumer: name,
                            })
                        }
                    })
                    .collect(),
                max_resource_version(&consumers.items),
            ),
            Err(err) => {
                tracing::warn!(error = %err, "could not list consumers for OAuth mapping");
                (Vec::new(), 0)
            }
        };

        Some((
            CompiledOAuth {
                issuer: options.issuer.clone(),
                jwks: options.jwks.clone(),
                token_endpoint: Some(options.token_endpoint.clone()),
                audiences: vec![options.audience.clone()],
                clients,
            },
            generation,
        ))
    }

    pub fn trigger_reconcile(&self) {
        self.notify.notify_one();
    }

    pub fn reconcile_started(&self, trigger: &str) {
        let mut status = self.reconcile.write().expect("reconcile status poisoned");
        status.last_started = Some(Utc::now().to_rfc3339());
        status.last_trigger = Some(trigger.to_string());
    }

    pub fn reconcile_finished(&self, duration_ms: u64, error: Option<String>) {
        let mut status = self.reconcile.write().expect("reconcile status poisoned");
        status.last_finished = Some(Utc::now().to_rfc3339());
        status.duration_ms = Some(duration_ms);
        if error.is_none() {
            status.successes = status.successes.saturating_add(1);
        }
        status.last_error = error;
        status.reconciles = status.reconciles.saturating_add(1);
    }

    pub fn is_leader(&self) -> bool {
        self.leader.load(Ordering::Relaxed)
    }

    pub fn reconcile_status(&self) -> ReconcileStatus {
        self.reconcile
            .read()
            .expect("reconcile status poisoned")
            .clone()
    }
}
