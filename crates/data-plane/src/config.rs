use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    /// Downstream listener the proxy serves on.
    pub proxy_addr: String,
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
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            proxy_addr: env_or("PINGOWAY_PROXY_ADDR", "0.0.0.0:8000"),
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
        })
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_optional(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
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
