//! Refreshable JWKS cache shared by the control plane and data plane.
//!
//! An identity provider being unavailable must not prevent a process from
//! starting or from validating tokens with the last good key set. This crate
//! keeps those keys in memory, refreshes them in the background, and reports
//! enough status for `/readyz`.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use jsonwebtoken::jwk::JwkSet;
use serde::Serialize;
use sha2::{Digest, Sha256};

const BASE_RETRY: Duration = Duration::from_secs(5);

/// Key sets are normally a few KiB. Refuse absurd bodies instead of buffering
/// an attacker-controlled response into memory.
const MAX_JWKS_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct JwksOptions {
    pub refresh: Duration,
    pub retry_max: Duration,
    pub timeout: Duration,
    /// Additional CA certificate used for HTTPS JWKS locations.
    pub ca_file: Option<String>,
}

impl Default for JwksOptions {
    fn default() -> Self {
        Self {
            refresh: Duration::from_secs(300),
            retry_max: Duration::from_secs(60),
            timeout: Duration::from_secs(5),
            ca_file: None,
        }
    }
}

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

/// Persistence for the last good key set.
#[async_trait]
pub trait JwksStore: Send + Sync + std::fmt::Debug {
    async fn load(&self) -> anyhow::Result<Option<JwkSet>>;
    async fn save(&self, jwks: &JwkSet) -> anyhow::Result<()>;
}

/// No persistence: in-memory only.
#[derive(Debug, Default)]
pub struct NoStore;

#[async_trait]
impl JwksStore for NoStore {
    async fn load(&self) -> anyhow::Result<Option<JwkSet>> {
        Ok(None)
    }

    async fn save(&self, _jwks: &JwkSet) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Store keys in a JSON file. Writes are atomic (temp file + rename).
#[derive(Debug)]
pub struct FileStore {
    path: PathBuf,
}

impl FileStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

#[async_trait]
impl JwksStore for FileStore {
    async fn load(&self) -> anyhow::Result<Option<JwkSet>> {
        match tokio::fs::read(&self.path).await {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .with_context(|| format!("parsing {}", self.path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err).with_context(|| format!("reading {}", self.path.display())),
        }
    }

    async fn save(&self, jwks: &JwkSet) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let raw = serde_json::to_vec(jwks)?;
        let temp = self.path.with_extension("json.tmp");
        tokio::fs::write(&temp, &raw).await?;
        let file = tokio::fs::OpenOptions::new().read(true).open(&temp).await?;
        file.sync_all().await?;
        tokio::fs::rename(&temp, &self.path).await?;
        // fsync the directory entry so the rename survives a crash.
        if let Some(parent) = self.path.parent() {
            if let Ok(dir) = tokio::fs::File::open(parent).await {
                let _ = dir.sync_all().await;
            }
        }
        Ok(())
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

/// A JWKS kept fresh in the background.
pub struct JwksCache {
    location: String,
    state: RwLock<JwksState>,
    store: Arc<dyn JwksStore>,
    refresh: Duration,
    retry_max: Duration,
    timeout: Duration,
    ca_file: Option<String>,
}

impl std::fmt::Debug for JwksCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwksCache")
            .field("location", &self.location)
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl JwksCache {
    /// Restore the last good key set, then start refreshing in the background.
    pub async fn start(
        location: String,
        options: JwksOptions,
        store: Arc<dyn JwksStore>,
    ) -> Arc<Self> {
        let cache = Self::restore(location, options, store).await;
        Self::spawn(cache.clone());
        cache
    }

    /// Like [`start`](Self::start), but waits for one fetch when no keys are
    /// cached yet. Useful for a data plane that must validate the first token.
    pub async fn start_primed(
        location: String,
        options: JwksOptions,
        store: Arc<dyn JwksStore>,
    ) -> Arc<Self> {
        let cache = Self::restore(location, options, store).await;
        if cache.keys().is_none() {
            let _ = cache.refresh_once().await;
        }
        Self::spawn(cache.clone());
        cache
    }

    async fn restore(
        location: String,
        options: JwksOptions,
        store: Arc<dyn JwksStore>,
    ) -> Arc<Self> {
        let cached = match store.load().await {
            Ok(cached) => cached.filter(|jwks| !jwks.keys.is_empty()),
            Err(err) => {
                tracing::warn!(error = %format!("{err:#}"), "could not restore cached JWKS");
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
            store,
            refresh: options.refresh,
            retry_max: options.retry_max,
            timeout: options.timeout,
            ca_file: options.ca_file,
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

    /// Build a cache from keys already in hand, without fetching. Intended for
    /// tests and for callers that received keys through another channel.
    pub fn from_jwks(location: impl Into<String>, jwks: JwkSet) -> Self {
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
            store: Arc::new(NoStore),
            refresh: Duration::from_secs(300),
            ca_file: None,
            retry_max: Duration::from_secs(60),
            timeout: Duration::from_secs(5),
        }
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
    pub async fn refresh_once(&self) -> bool {
        let attempted = Utc::now();
        let result = tokio::time::timeout(
            self.timeout,
            load_jwks_with_ca(&self.location, self.ca_file.as_deref()),
        )
        .await;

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
            if let Err(err) = self.store.save(&jwks).await {
                tracing::warn!(error = %format!("{err:#}"), "could not persist JWKS cache");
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
        // Spread retries from concurrent instances a little.
        base.mul_f64(0.8 + rand::random::<f64>() * 0.4)
    }
}

pub fn base_retry_delay(failures: u32, max: Duration) -> Duration {
    let exponent = failures.saturating_sub(1).min(10);
    let backoff = BASE_RETRY.saturating_mul(1u32 << exponent);
    backoff.min(max)
}

fn fingerprint(jwks: &JwkSet) -> String {
    let raw = serde_json::to_vec(jwks).unwrap_or_default();
    hex::encode(Sha256::digest(&raw))
}

/// Fetch a JWKS from a file path or an http(s) URL.
pub async fn load_jwks(location: &str) -> anyhow::Result<JwkSet> {
    load_jwks_with_ca(location, None).await
}

/// Fetch a JWKS, optionally trusting an additional CA certificate.
pub async fn load_jwks_with_ca(location: &str, ca_file: Option<&str>) -> anyhow::Result<JwkSet> {
    let raw = if location.starts_with("http://") || location.starts_with("https://") {
        let mut builder = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            // Do not follow redirects: the location is configuration, and a
            // redirect must not move the fetch to a different host.
            .redirect(reqwest::redirect::Policy::none());
        if let Some(ca_file) = ca_file {
            let pem = tokio::fs::read(ca_file)
                .await
                .with_context(|| format!("reading OIDC CA {ca_file}"))?;
            for cert in reqwest::Certificate::from_pem_bundle(&pem).context("parsing OIDC CA")? {
                builder = builder.add_root_certificate(cert);
            }
        }
        let client = builder.build().context("building JWKS client")?;
        let mut response = client
            .get(location)
            .send()
            .await
            .with_context(|| format!("fetching JWKS {location}"))?
            .error_for_status()
            .with_context(|| format!("fetching JWKS {location}"))?;

        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("reading JWKS {location}"))?
        {
            if body.len() + chunk.len() > MAX_JWKS_BYTES {
                anyhow::bail!("JWKS {location} exceeds the {MAX_JWKS_BYTES} byte limit");
            }
            body.extend_from_slice(&chunk);
        }
        String::from_utf8(body).with_context(|| format!("JWKS {location} is not UTF-8"))?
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
    use std::sync::Mutex;

    use super::*;

    const JWKS: &str = r#"{"keys":[{"kty":"RSA","kid":"test-key","n":"AQAB","e":"AQAB"}]}"#;

    #[derive(Debug, Default)]
    struct MemoryStore(Mutex<Option<JwkSet>>);

    #[async_trait]
    impl JwksStore for MemoryStore {
        async fn load(&self) -> anyhow::Result<Option<JwkSet>> {
            Ok(self.0.lock().unwrap().clone())
        }

        async fn save(&self, jwks: &JwkSet) -> anyhow::Result<()> {
            *self.0.lock().unwrap() = Some(jwks.clone());
            Ok(())
        }
    }

    fn options() -> JwksOptions {
        JwksOptions {
            refresh: Duration::from_secs(300),
            retry_max: Duration::from_secs(60),
            timeout: Duration::from_secs(2),
            ca_file: None,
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

    fn cache(location: PathBuf, store: Arc<dyn JwksStore>) -> JwksCache {
        JwksCache {
            location: location.display().to_string(),
            state: RwLock::new(JwksState::default()),
            store,
            refresh: Duration::from_secs(300),
            retry_max: Duration::from_secs(60),
            timeout: Duration::from_secs(2),
            ca_file: None,
        }
    }

    #[tokio::test]
    async fn caches_keys_and_retains_them_on_failure() {
        let path = temp_file("jwks.json", JWKS);
        let cache = cache(path.clone(), Arc::new(NoStore));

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
        let cache = cache(path, Arc::new(NoStore));

        assert!(!cache.refresh_once().await);
        assert_eq!(cache.status().keys, 0);
        assert!(cache.status().degraded());
    }

    #[tokio::test]
    async fn restores_from_cache_when_fetch_fails() {
        let store = Arc::new(MemoryStore::default());
        store.save(&parse(JWKS)).await.unwrap();
        let missing = std::env::temp_dir().join("pingoway-jwks-does-not-exist.json");

        let cache = JwksCache::restore(missing.display().to_string(), options(), store).await;

        let status = cache.status();
        assert_eq!(status.keys, 1);
        assert_eq!(status.source, Some(JwksSource::Cache));

        assert!(!cache.refresh_once().await);
        assert_eq!(cache.status().keys, 1);
    }

    #[tokio::test]
    async fn persists_and_reloads_through_the_store() {
        let store = Arc::new(MemoryStore::default());
        let path = temp_file("jwks.json", JWKS);
        let cache = cache(path, store.clone());

        assert!(cache.refresh_once().await);
        let restored = store.load().await.unwrap().expect("cached JWKS");
        assert_eq!(restored.keys.len(), 1);
    }

    #[tokio::test]
    async fn file_store_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "pingoway-jwks-file-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let store = FileStore::new(dir.join("nested/jwks.json"));
        assert!(store.load().await.unwrap().is_none());

        store.save(&parse(JWKS)).await.unwrap();
        let restored = store.load().await.unwrap().expect("cached JWKS");
        assert_eq!(restored.keys.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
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
}
