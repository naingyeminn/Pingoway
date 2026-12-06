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
