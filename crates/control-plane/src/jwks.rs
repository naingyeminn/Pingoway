//! Refreshable JWKS cache.
//!
//! Keycloak being unavailable must not prevent the control plane from starting
//! or serving the last snapshot. This module keeps the last good key set in
//! memory and (optionally) in a ConfigMap, refreshes it in the background, and
//! reports its health for `/readyz`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::Context;
use chrono::{DateTime, Utc};
use jsonwebtoken::jwk::JwkSet;
use k8s_openapi::api::core::v1::ConfigMap;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{Api, Patch, PatchParams, PostParams};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::config::JwksOptions;

const CACHE_KEY: &str = "jwks.json";
const BASE_RETRY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum JwksSource {
    Network,
    Cache,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JwksStatus {
    pub keys: usize,
    pub source: Option<JwksSource>,
    pub last_success: Option<String>,
    pub last_attempt: Option<String>,
    pub last_error: Option<String>,
}

impl JwksStatus {
    pub fn available(&self) -> bool {
        self.keys > 0
    }

    pub fn degraded(&self) -> bool {
        self.keys == 0 || self.last_error.is_some()
    }
}

#[derive(Debug, Default)]
struct JwksState {
    keys: Option<JwkSet>,
    fingerprint: Option<String>,
    last_success: Option<DateTime<Utc>>,
    last_attempt: Option<DateTime<Utc>>,
    last_error: Option<String>,
    failures: u32,
    source: Option<JwksSource>,
}

/// Where the last good key set is kept between restarts.
#[derive(Debug, Clone)]
pub enum CacheBackend {
    None,
    #[allow(dead_code)]
    Memory(Arc<Mutex<Option<JwkSet>>>),
    ConfigMap {
        api: Api<ConfigMap>,
        name: String,
    },
}

impl CacheBackend {
    pub fn config_map(kube: kube::Client, namespace: &str, location: &str) -> Self {
        Self::ConfigMap {
            api: Api::namespaced(kube, namespace),
            name: cache_name(location),
        }
    }

    #[cfg(test)]
    fn memory(jwks: Option<JwkSet>) -> Self {
        Self::Memory(Arc::new(Mutex::new(jwks)))
    }

    async fn load(&self) -> anyhow::Result<Option<JwkSet>> {
        match self {
            Self::None => Ok(None),
            Self::Memory(slot) => Ok(slot.lock().expect("jwks cache mutex poisoned").clone()),
            Self::ConfigMap { api, name } => {
                let Some(config) = api.get_opt(name).await? else {
                    return Ok(None);
                };
                let Some(raw) = config.data.and_then(|data| data.get(CACHE_KEY).cloned()) else {
                    return Ok(None);
                };
                serde_json::from_str(&raw)
                    .map(Some)
                    .with_context(|| format!("parsing cached JWKS from ConfigMap {name}"))
            }
        }
    }

    async fn save(&self, jwks: &JwkSet) -> anyhow::Result<()> {
        let raw = serde_json::to_string(jwks)?;
        match self {
            Self::None => Ok(()),
            Self::Memory(slot) => {
                *slot.lock().expect("jwks cache mutex poisoned") = Some(jwks.clone());
                Ok(())
            }
            Self::ConfigMap { api, name } => {
                let mut labels = BTreeMap::new();
                labels.insert("app".to_string(), "control-plane".to_string());
                labels.insert("pingoway.dev/jwks-cache".to_string(), "true".to_string());

                let config = ConfigMap {
                    metadata: ObjectMeta {
                        name: Some(name.clone()),
                        labels: Some(labels),
                        ..ObjectMeta::default()
                    },
                    data: Some(BTreeMap::from([(CACHE_KEY.to_string(), raw.clone())])),
                    ..ConfigMap::default()
                };

                match api.create(&PostParams::default(), &config).await {
                    Ok(_) => Ok(()),
                    Err(kube::Error::Api(response)) if response.code == 409 => {
                        let patch = serde_json::json!({
                            "metadata": { "labels": { "pingoway.dev/jwks-cache": "true" } },
                            "data": { CACHE_KEY: raw },
                        });
                        api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
                            .await?;
                        Ok(())
                    }
                    Err(err) => Err(err.into()),
                }
            }
        }
    }
}

/// A JWKS kept fresh in the background.
pub struct JwksCache {
    location: String,
    state: RwLock<JwksState>,
    backend: CacheBackend,
    refresh: Duration,
    retry_max: Duration,
    timeout: Duration,
}

impl std::fmt::Debug for JwksCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwksCache")
            .field("location", &self.location)
            .field("backend", &self.backend)
            .finish_non_exhaustive()
    }
}

impl JwksCache {
    /// Restore the last good key set, then start refreshing in the background.
    pub async fn start(location: String, options: JwksOptions, backend: CacheBackend) -> Arc<Self> {
        let cache = Self::restore(location, options, backend).await;
        Self::spawn(cache.clone());
        cache
    }

    async fn restore(location: String, options: JwksOptions, backend: CacheBackend) -> Arc<Self> {
        let cached = match backend.load().await {
            Ok(cached) => cached.filter(|jwks| !jwks.keys.is_empty()),
            Err(err) => {
                tracing::warn!(error = %err, "could not restore cached JWKS");
                None
            }
        };

        let (keys, fingerprint, source) = match cached {
            Some(jwks) => {
                let fingerprint = fingerprint(&jwks);
                (Some(jwks), Some(fingerprint), Some(JwksSource::Cache))
            }
            None => (None, None, None),
        };

        Arc::new(Self {
            location,
            state: RwLock::new(JwksState {
                keys,
                fingerprint,
                source,
                ..JwksState::default()
            }),
            backend,
            refresh: options.refresh,
            retry_max: options.retry_max,
            timeout: options.timeout,
        })
    }

    fn spawn(cache: Arc<Self>) {
        tokio::spawn(async move {
            loop {
                let ok = cache.refresh_once().await;
                let delay = if ok {
                    cache.refresh
                } else {
                    cache.next_retry()
                };
                tokio::time::sleep(delay).await;
            }
        });
    }

    /// Test constructor: seeded keys, no background task.
    #[cfg(test)]
    fn seeded(location: impl Into<String>, jwks: JwkSet) -> Self {
        let fingerprint = fingerprint(&jwks);
        Self {
            location: location.into(),
            state: RwLock::new(JwksState {
                keys: Some(jwks),
                fingerprint: Some(fingerprint),
                source: Some(JwksSource::Network),
                last_success: Some(Utc::now()),
                ..JwksState::default()
            }),
            backend: CacheBackend::None,
            refresh: Duration::from_secs(300),
            retry_max: Duration::from_secs(60),
            timeout: Duration::from_secs(5),
        }
    }

    /// Build a verifier cache from keys already in hand, without fetching.
    #[cfg(test)]
    pub fn from_jwks(location: impl Into<String>, jwks: JwkSet) -> Self {
        Self::seeded(location, jwks)
    }

    pub fn keys(&self) -> Option<JwkSet> {
        self.state.read().expect("jwks state poisoned").keys.clone()
    }

    pub fn status(&self) -> JwksStatus {
        let state = self.state.read().expect("jwks state poisoned");
        JwksStatus {
            keys: state.keys.as_ref().map_or(0, |jwks| jwks.keys.len()),
            source: state.source,
            last_success: state.last_success.map(|time| time.to_rfc3339()),
            last_attempt: state.last_attempt.map(|time| time.to_rfc3339()),
            last_error: state.last_error.clone(),
        }
    }

    /// Fetch once. Returns `true` when the key set was refreshed.
    pub(crate) async fn refresh_once(&self) -> bool {
        let attempted = Utc::now();
        let result = tokio::time::timeout(self.timeout, load_jwks(&self.location)).await;

        let jwks = match result {
            Ok(Ok(jwks)) if !jwks.keys.is_empty() => jwks,
            Ok(Ok(_)) => {
                self.record_failure(attempted, "JWKS contains no keys".to_string());
                return false;
            }
            Ok(Err(err)) => {
                self.record_failure(attempted, format!("{err:#}"));
                return false;
            }
            Err(_) => {
                self.record_failure(
                    attempted,
                    format!("JWKS fetch timed out after {:?}", self.timeout),
                );
                return false;
            }
        };

        let fingerprint = fingerprint(&jwks);
        let (changed, previous_source) = {
            let mut state = self.state.write().expect("jwks state poisoned");
            let changed = state.fingerprint.as_deref() != Some(fingerprint.as_str());
            let previous_source = state.source;
            state.keys = Some(jwks.clone());
            state.fingerprint = Some(fingerprint);
            state.last_success = Some(attempted);
            state.last_attempt = Some(attempted);
            state.last_error = None;
            state.failures = 0;
            state.source = Some(JwksSource::Network);
            (changed, previous_source)
        };

        if changed || previous_source != Some(JwksSource::Network) {
            if let Err(err) = self.backend.save(&jwks).await {
                tracing::warn!(error = %err, "could not persist JWKS cache");
            }
        }

        true
    }

    fn record_failure(&self, attempted: DateTime<Utc>, error: String) {
        let mut state = self.state.write().expect("jwks state poisoned");
        state.last_attempt = Some(attempted);
        state.last_error = Some(error.clone());
        state.failures = state.failures.saturating_add(1);
        tracing::warn!(error = %error, failures = state.failures, "JWKS refresh failed");
    }

    fn next_retry(&self) -> Duration {
        let failures = self.state.read().expect("jwks state poisoned").failures;

        let base = base_retry_delay(failures, self.retry_max);
        // Spread retries from concurrent control planes a little.
        base.mul_f64(0.8 + rand::random::<f64>() * 0.4)
    }
}

fn base_retry_delay(failures: u32, max: Duration) -> Duration {
    let exponent = failures.saturating_sub(1).min(10);
    let backoff = BASE_RETRY.saturating_mul(1u32 << exponent);
    backoff.min(max)
}

fn cache_name(location: &str) -> String {
    let digest = Sha256::digest(location.as_bytes());
    let hash = hex::encode(digest);
    format!("control-plane-jwks-{}", &hash[..12])
}

fn fingerprint(jwks: &JwkSet) -> String {
    let raw = serde_json::to_vec(jwks).unwrap_or_default();
    hex::encode(Sha256::digest(&raw))
}

/// Fetch a JWKS from a file path or an http(s) URL.
pub(crate) async fn load_jwks(location: &str) -> anyhow::Result<JwkSet> {
    let raw = if location.starts_with("http://") || location.starts_with("https://") {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .context("building JWKS client")?;
        client
            .get(location)
            .send()
            .await
            .with_context(|| format!("fetching JWKS {location}"))?
            .error_for_status()
            .with_context(|| format!("fetching JWKS {location}"))?
            .text()
            .await
            .with_context(|| format!("reading JWKS {location}"))?
    } else {
        tokio::fs::read_to_string(location)
            .await
            .with_context(|| format!("reading JWKS file {location}"))?
    };

    serde_json::from_str(&raw).with_context(|| format!("parsing JWKS {location}"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::config::JwksCacheMode;

    const JWKS: &str = r#"{"keys":[{"kty":"RSA","kid":"test-key","n":"AQAB","e":"AQAB"}]}"#;

    fn options() -> JwksOptions {
        JwksOptions {
            refresh: Duration::from_secs(300),
            retry_max: Duration::from_secs(60),
            timeout: Duration::from_secs(2),
            cache: JwksCacheMode::None,
        }
    }

    fn parse(raw: &str) -> JwkSet {
        serde_json::from_str(raw).unwrap()
    }

    fn temp_file(name: &str, contents: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pingoway-jwks-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn cache(location: PathBuf, backend: CacheBackend) -> JwksCache {
        JwksCache {
            location: location.display().to_string(),
            state: RwLock::new(JwksState::default()),
            backend,
            refresh: Duration::from_secs(300),
            retry_max: Duration::from_secs(60),
            timeout: Duration::from_secs(2),
        }
    }

    #[tokio::test]
    async fn caches_keys_and_retains_them_on_failure() {
        let path = temp_file("jwks.json", JWKS);
        let cache = cache(path.clone(), CacheBackend::None);

        assert!(cache.refresh_once().await);
        assert_eq!(cache.status().keys, 1);
        assert!(!cache.status().degraded());

        std::fs::write(&path, "not json").unwrap();
        assert!(!cache.refresh_once().await);

        let status = cache.status();
        assert_eq!(status.keys, 1, "last good keys must survive");
        assert!(status.available());
        assert!(status.degraded(), "a failed refresh is reported");
        assert!(status.last_error.is_some());
    }

    #[tokio::test]
    async fn rejects_empty_key_sets() {
        let path = temp_file("empty.json", r#"{"keys":[]}"#);
        let cache = cache(path, CacheBackend::None);

        assert!(!cache.refresh_once().await);
        assert_eq!(cache.status().keys, 0);
        assert!(cache.status().degraded());
    }

    #[tokio::test]
    async fn restores_from_cache_when_fetch_fails() {
        let backend = CacheBackend::memory(Some(parse(JWKS)));
        let missing = std::env::temp_dir().join("pingoway-jwks-does-not-exist.json");

        let cache = JwksCache::restore(missing.display().to_string(), options(), backend).await;

        let status = cache.status();
        assert_eq!(status.keys, 1);
        assert_eq!(status.source, Some(JwksSource::Cache));

        assert!(!cache.refresh_once().await);
        assert_eq!(cache.status().keys, 1);
    }

    #[tokio::test]
    async fn persists_and_reloads_through_the_backend() {
        let backend = CacheBackend::memory(None);
        let path = temp_file("jwks.json", JWKS);
        let cache = cache(path, backend.clone());

        assert!(cache.refresh_once().await);
        let restored = backend.load().await.unwrap().expect("cached JWKS");
        assert_eq!(restored.keys.len(), 1);
    }

    #[test]
    fn retry_backoff_grows_and_caps() {
        let max = Duration::from_secs(60);
        assert_eq!(base_retry_delay(0, max), Duration::from_secs(5));
        assert_eq!(base_retry_delay(1, max), Duration::from_secs(5));
        assert_eq!(base_retry_delay(2, max), Duration::from_secs(10));
        assert_eq!(base_retry_delay(3, max), Duration::from_secs(20));
        assert_eq!(base_retry_delay(4, max), Duration::from_secs(40));
        assert_eq!(base_retry_delay(5, max), Duration::from_secs(60));
        assert_eq!(base_retry_delay(20, max), Duration::from_secs(60));
    }

    #[test]
    fn config_map_name_is_stable_and_location_specific() {
        let first = cache_name("https://issuer.test/certs");
        let again = cache_name("https://issuer.test/certs");
        let other = cache_name("https://issuer.test/other");

        assert_eq!(first, again);
        assert_ne!(first, other);
        assert!(first.starts_with("control-plane-jwks-"));
        assert!(first.len() <= 63);
    }
}
