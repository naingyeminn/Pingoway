use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotSource {
    Grpc,
    File,
}

#[derive(Clone, Debug)]
pub struct ProxyTlsConfig {
    pub addr: String,
    pub cert: String,
    pub key: String,
}

/// Upstream connect failover and passive ejection tuning.
///
/// Retries stay connect-only: the request is never sent before a retry, so no
/// duplicate non-idempotent requests are possible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamConfig {
    /// Timeout for establishing an upstream connection. `None` leaves the
    /// timeout unset, so the OS connect timeout applies.
    pub connect_timeout: Option<Duration>,
    /// Consecutive connect failures before an endpoint is ejected. `0`
    /// disables passive ejection.
    pub failure_threshold: u32,
    /// How long an ejected endpoint stays out of rotation.
    pub ejection: Duration,
    /// Extra connect attempts after the initial one, across all endpoints.
    pub max_retries: u32,
}

impl Default for UpstreamConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Some(Duration::from_millis(5_000)),
            failure_threshold: 3,
            ejection: Duration::from_secs(30),
            max_retries: 2,
        }
    }
}

impl UpstreamConfig {
    fn from_env() -> anyhow::Result<Self> {
        Self::from_raw(
            env_parse("PINGOWAY_UPSTREAM_CONNECT_TIMEOUT_MS", "5000")?,
            env_parse("PINGOWAY_UPSTREAM_FAILURE_THRESHOLD", "3")?,
            env_parse("PINGOWAY_UPSTREAM_EJECTION_SECS", "30")?,
            env_parse("PINGOWAY_UPSTREAM_MAX_RETRIES", "2")?,
        )
    }

    fn from_raw(
        connect_timeout_ms: u64,
        failure_threshold: u32,
        ejection_secs: u64,
        max_retries: u32,
    ) -> anyhow::Result<Self> {
        const MIN_TIMEOUT_MS: u64 = 100;
        const MAX_TIMEOUT_MS: u64 = 60_000;
        const MAX_THRESHOLD: u32 = 100;
        const MAX_EJECTION_SECS: u64 = 3_600;
        const MAX_RETRIES: u32 = 10;

        if connect_timeout_ms != 0
            && !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&connect_timeout_ms)
        {
            anyhow::bail!(
                "PINGOWAY_UPSTREAM_CONNECT_TIMEOUT_MS must be 0 or \
                 {MIN_TIMEOUT_MS}..={MAX_TIMEOUT_MS}, got {connect_timeout_ms}"
            );
        }
        if failure_threshold > MAX_THRESHOLD {
            anyhow::bail!(
                "PINGOWAY_UPSTREAM_FAILURE_THRESHOLD must be 0..={MAX_THRESHOLD}, \
                 got {failure_threshold}"
            );
        }
        if ejection_secs > MAX_EJECTION_SECS {
            anyhow::bail!(
                "PINGOWAY_UPSTREAM_EJECTION_SECS must be 0..={MAX_EJECTION_SECS}, \
                 got {ejection_secs}"
            );
        }
        if max_retries > MAX_RETRIES {
            anyhow::bail!(
                "PINGOWAY_UPSTREAM_MAX_RETRIES must be 0..={MAX_RETRIES}, got {max_retries}"
            );
        }

        Ok(Self {
            connect_timeout: (connect_timeout_ms != 0)
                .then(|| Duration::from_millis(connect_timeout_ms)),
            failure_threshold,
            ejection: Duration::from_secs(ejection_secs),
            max_retries,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    /// Downstream listener the proxy serves on.
    pub proxy_addr: String,
    /// Optional downstream TLS listener.
    pub proxy_tls: Option<ProxyTlsConfig>,
    /// Prometheus scrape endpoint.
    pub metrics_addr: SocketAddr,
    /// Control-plane gRPC endpoint. Use `https://` for a TLS/mTLS stream.
    pub control_plane: String,
    /// CA used to verify the control-plane certificate.
    pub control_plane_ca: Option<String>,
    /// Client certificate and key presented to the control plane.
    pub control_plane_cert: Option<String>,
    pub control_plane_key: Option<String>,
    /// Override SNI/verification when the endpoint is an IP or a different name.
    pub control_plane_domain: Option<String>,
    /// `Gateway` CR name this instance serves.
    pub gateway: String,
    /// Where the last-known-good snapshot is cached for cold starts.
    pub state_dir: PathBuf,
    /// Stable instance identity, used for acks and logs.
    pub node_id: String,
    /// Where snapshots come from.
    pub source: SnapshotSource,
    /// Signed snapshot artifact for disconnected mode.
    pub snapshot_file: Option<PathBuf>,
    pub snapshot_signature: Option<PathBuf>,
    pub snapshot_pubkey: Option<PathBuf>,
    pub require_signature: bool,
    pub snapshot_poll: Duration,
    /// Additional CA for Keycloak OIDC/JWKS and token requests.
    pub oidc_ca: Option<String>,
    pub token_ca: Option<String>,
    /// Allowed browser origins for the `/token` endpoint.
    pub token_cors_origins: Vec<String>,
    /// Per-client-IP token endpoint rate limit. `0` disables it.
    pub token_rps: u64,
    /// Upstream connect failover and passive ejection tuning.
    pub upstream: UpstreamConfig,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let snapshot_file = env_optional("PINGOWAY_SNAPSHOT_FILE").map(PathBuf::from);
        let source = match env_or("PINGOWAY_MODE", "").to_ascii_lowercase().as_str() {
            "file" => SnapshotSource::File,
            "grpc" => SnapshotSource::Grpc,
            "" if snapshot_file.is_some() => SnapshotSource::File,
            "" => SnapshotSource::Grpc,
            other => anyhow::bail!("PINGOWAY_MODE must be `grpc` or `file`, got {other:?}"),
        };

        if source == SnapshotSource::File && snapshot_file.is_none() {
            anyhow::bail!("PINGOWAY_SNAPSHOT_FILE is required when PINGOWAY_MODE=file");
        }

        let snapshot_signature = snapshot_file.as_ref().map(|file| {
            env_optional("PINGOWAY_SNAPSHOT_SIG")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(format!("{}.sig", file.display())))
        });
        let snapshot_pubkey = env_optional("PINGOWAY_SNAPSHOT_PUBKEY").map(PathBuf::from);
        let require_signature = env_bool("PINGOWAY_SNAPSHOT_REQUIRE_SIGNATURE", true);
        if source == SnapshotSource::File && require_signature && snapshot_pubkey.is_none() {
            anyhow::bail!(
                "PINGOWAY_SNAPSHOT_PUBKEY is required in file mode unless \
                 PINGOWAY_SNAPSHOT_REQUIRE_SIGNATURE=false"
            );
        }

        let proxy_tls_addr = env_optional("PINGOWAY_PROXY_TLS_ADDR");
        let proxy_tls_cert = env_optional("PINGOWAY_PROXY_TLS_CERT");
        let proxy_tls_key = env_optional("PINGOWAY_PROXY_TLS_KEY");
        let proxy_tls = match (proxy_tls_addr, proxy_tls_cert, proxy_tls_key) {
            (None, None, None) => None,
            (Some(addr), Some(cert), Some(key)) => Some(ProxyTlsConfig { addr, cert, key }),
            _ => anyhow::bail!(
                "set PINGOWAY_PROXY_TLS_ADDR, PINGOWAY_PROXY_TLS_CERT and \
                 PINGOWAY_PROXY_TLS_KEY together"
            ),
        };

        let oidc_ca = env_optional("PINGOWAY_OIDC_CA");
        // One shared CA is enough for both Keycloak JWKS and the token upstream;
        // a dedicated variable overrides it when the endpoints use different CAs.
        let token_ca = env_optional("PINGOWAY_TOKEN_CA");
        let token_ca = token_ca.clone().or_else(|| oidc_ca.clone());
        let oidc_ca = oidc_ca.or_else(|| token_ca.clone());

        let token_cors_origins = env_optional("PINGOWAY_TOKEN_CORS_ORIGINS")
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|origin| !origin.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        Ok(Self {
            proxy_addr: env_or("PINGOWAY_PROXY_ADDR", "0.0.0.0:8000"),
            proxy_tls,
            metrics_addr: env_parse("PINGOWAY_METRICS_ADDR", "0.0.0.0:9090")?,
            control_plane: env_or("PINGOWAY_CONTROL_PLANE", "http://127.0.0.1:50051"),
            control_plane_ca: env_optional("PINGOWAY_CONTROL_PLANE_CA"),
            control_plane_cert: env_optional("PINGOWAY_CONTROL_PLANE_CERT"),
            control_plane_key: env_optional("PINGOWAY_CONTROL_PLANE_KEY"),
            control_plane_domain: env_optional("PINGOWAY_CONTROL_PLANE_DOMAIN"),
            gateway: env_or("PINGOWAY_GATEWAY", "edge"),
            state_dir: PathBuf::from(env_or("PINGOWAY_STATE_DIR", "/var/lib/pingoway")),
            node_id: std::env::var("PINGOWAY_NODE_ID")
                .or_else(|_| std::env::var("HOSTNAME"))
                .unwrap_or_else(|_| "local".to_string()),
            source,
            snapshot_file,
            snapshot_signature,
            snapshot_pubkey,
            require_signature,
            snapshot_poll: Duration::from_secs(env_parse("PINGOWAY_SNAPSHOT_POLL_SECS", "5")?),
            oidc_ca,
            token_ca,
            token_cors_origins,
            token_rps: env_parse("PINGOWAY_TOKEN_RPS", "10")?,
            upstream: UpstreamConfig::from_env()?,
        })
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_optional(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        },
        Err(_) => default,
    }
}

fn env_parse<T>(key: &str, default: &str) -> anyhow::Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let raw = env_or(key, default);
    raw.parse::<T>()
        .map_err(|err| anyhow::anyhow!("invalid {key}={raw:?}: {err}"))
}

#[cfg(test)]
mod tests {
    use super::UpstreamConfig;
    use std::time::Duration;

    #[test]
    fn upstream_defaults_match_the_shipped_behavior() {
        assert_eq!(
            UpstreamConfig::default(),
            UpstreamConfig {
                connect_timeout: Some(Duration::from_millis(5_000)),
                failure_threshold: 3,
                ejection: Duration::from_secs(30),
                max_retries: 2,
            }
        );
    }

    #[test]
    fn a_zero_connect_timeout_defers_to_pingora() {
        let config = UpstreamConfig::from_raw(0, 0, 0, 0).unwrap();
        assert_eq!(config.connect_timeout, None);
        assert_eq!(config.failure_threshold, 0);
        assert_eq!(config.ejection, Duration::ZERO);
        assert_eq!(config.max_retries, 0);
    }

    #[test]
    fn out_of_range_values_fail_startup() {
        assert!(UpstreamConfig::from_raw(99, 3, 30, 2).is_err());
        assert!(UpstreamConfig::from_raw(60_001, 3, 30, 2).is_err());
        assert!(UpstreamConfig::from_raw(5_000, 101, 30, 2).is_err());
        assert!(UpstreamConfig::from_raw(5_000, 3, 3_601, 2).is_err());
        assert!(UpstreamConfig::from_raw(5_000, 3, 30, 11).is_err());
    }

    #[test]
    fn boundary_values_are_accepted() {
        assert!(UpstreamConfig::from_raw(100, 0, 0, 0).is_ok());
        assert!(UpstreamConfig::from_raw(60_000, 100, 3_600, 10).is_ok());
    }
}
