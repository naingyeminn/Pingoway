use serde::{Deserialize, Serialize};

/// Everything a publisher edits, as one JSON document.
///
/// This is what the portal's "draft" editor round-trips and what a
/// `ConfigRevision` freezes verbatim at publish time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpecBundle {
    #[serde(default)]
    pub routes: Vec<RouteSpec>,
    #[serde(default)]
    pub upstreams: Vec<UpstreamSpec>,
    #[serde(default)]
    pub policies: Vec<PolicySpec>,
}

/// A public route: match on host + path prefix + methods, forward to an upstream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteSpec {
    /// Stable identifier, unique within the bundle. Used in metrics and audit.
    pub id: String,
    /// Exact host to match (port is stripped). `None` matches every host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Path prefix. Must start with `/`. Matches whole segments only.
    ///
    /// When a segment is a whole `{name}` parameter, the path is an exact
    /// template instead of a prefix. Example: `/v1/users/{id}`.
    pub path_prefix: String,
    /// Match this path exactly instead of as a prefix. Ignored (and implied)
    /// when the path contains parameters.
    #[serde(default)]
    pub exact: bool,
    /// HTTP methods to accept. Empty means every method.
    #[serde(default)]
    pub methods: Vec<String>,
    /// Higher wins among routes with the same host and prefix length.
    #[serde(default)]
    pub priority: i32,
    /// `UpstreamSpec::id` to forward to.
    pub upstream: String,
    /// Remove `path_prefix` before forwarding upstream.
    #[serde(default)]
    pub strip_prefix: bool,
    /// `PolicySpec::id` values attached to this route.
    #[serde(default)]
    pub policies: Vec<String>,
    /// Per-route upstream timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// A pool of endpoints plus the balancing strategy to reach them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpstreamSpec {
    pub id: String,
    pub endpoints: Vec<EndpointSpec>,
    /// Speak TLS to the endpoints.
    #[serde(default)]
    pub tls: bool,
    #[serde(default)]
    pub lb: LbAlgorithm,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EndpointSpec {
    pub host: String,
    pub port: u16,
    #[serde(default = "default_weight")]
    pub weight: u32,
}

fn default_weight() -> u32 {
    1
}

impl Default for EndpointSpec {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: 8080,
            weight: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LbAlgorithm {
    #[default]
    RoundRobin,
    /// Reserved: the compiler accepts it, the data plane currently falls back
    /// to round-robin. Kept in the contract so the wire format does not churn.
    LeastConn,
}

/// A reusable behaviour attached to routes by id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PolicySpec {
    pub id: String,
    pub kind: PolicyKind,
    #[serde(default)]
    pub config: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyKind {
    /// Legacy inline keys. Deprecated; use `consumer_auth` for hashed keys.
    ApiKey,
    /// Authenticate against consumer credentials (hashed API keys).
    ConsumerAuth,
    /// Fixed-window per-route limit from `config.rps`.
    RateLimit,
    /// `config.allowOrigin` (default `*`).
    Cors,
    /// `config.responseSet` — headers added to every response.
    HeaderTransform,
}

impl PolicyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::ConsumerAuth => "consumer_auth",
            Self::RateLimit => "rate_limit",
            Self::Cors => "cors",
            Self::HeaderTransform => "header_transform",
        }
    }
}

impl std::fmt::Display for PolicyKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}
