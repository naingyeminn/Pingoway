use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// OIDC ID-token validation. Issuer, audience and a JWKS source are required
/// together. The JWKS source is either a file (mounted) or an http(s) URL
/// fetched at startup.
#[derive(Debug, Clone)]
pub struct OidcOptions {
    pub issuer: String,
    pub audience: String,
    pub jwks: String,
    /// Dot path into the claims, e.g. `groups` or `realm_access.roles`.
    pub roles_claim: String,
    pub name_claim: String,
    /// Group/role names are accepted either bare (`publisher`) or with this
    /// prefix (`pingoway-publisher`). Empty disables the prefixed form.
    pub role_prefix: String,
}

/// Runtime settings, all from the environment so the same binary runs in a
/// pod, in `kind`, or on a laptop with a kubeconfig.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Namespace whose `Gateway` CRs this instance reconciles.
    pub namespace: String,
    pub http_addr: SocketAddr,
    pub grpc_addr: SocketAddr,
    /// JSON file mapping bearer tokens to principals and roles. Takes
    /// precedence over `portal_token`.
    pub tokens_file: Option<PathBuf>,
    /// Single token, treated as a publisher. Local-dev fallback; when neither
    /// this nor `tokens_file` is set the API is open.
    pub portal_token: Option<String>,
    /// Enables OIDC token authentication in addition to static tokens.
    pub oidc: Option<OidcOptions>,
    /// Full reconcile period. Watch events trigger immediate reconciles too.
    pub reconcile_interval: Duration,
}

impl Settings {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            namespace: env_or("PINGOWAY_NAMESPACE", "default"),
            http_addr: env_parse("PINGOWAY_HTTP_ADDR", "0.0.0.0:8080")?,
            grpc_addr: env_parse("PINGOWAY_GRPC_ADDR", "0.0.0.0:50051")?,
            tokens_file: std::env::var("PINGOWAY_TOKENS_FILE")
                .ok()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            portal_token: std::env::var("PINGOWAY_PORTAL_TOKEN")
                .ok()
                .filter(|token| !token.is_empty()),
            oidc: oidc_from_env()?,
            reconcile_interval: Duration::from_secs(
                std::env::var("PINGOWAY_RECONCILE_SECS")
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(2),
            ),
        })
    }
}

fn oidc_from_env() -> anyhow::Result<Option<OidcOptions>> {
    let issuer = non_empty_var("PINGOWAY_OIDC_ISSUER");
    let audience = non_empty_var("PINGOWAY_OIDC_AUDIENCE");
    let jwks = non_empty_var("PINGOWAY_OIDC_JWKS").or_else(|| non_empty_var("PINGOWAY_OIDC_JWKS_FILE"));

    match (issuer, audience, jwks) {
        (None, None, None) => Ok(None),
        (Some(issuer), Some(audience), Some(jwks)) => Ok(Some(OidcOptions {
            issuer,
            audience,
            jwks,
            roles_claim: env_or("PINGOWAY_OIDC_ROLES_CLAIM", "groups"),
            name_claim: env_or("PINGOWAY_OIDC_NAME_CLAIM", "preferred_username"),
            role_prefix: env_or("PINGOWAY_OIDC_ROLE_PREFIX", "pingoway-"),
        })),
        _ => anyhow::bail!(
            "set PINGOWAY_OIDC_ISSUER, PINGOWAY_OIDC_AUDIENCE and PINGOWAY_OIDC_JWKS (or PINGOWAY_OIDC_JWKS_FILE) together"
        ),
    }
}

fn non_empty_var(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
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
    use super::*;

    #[test]
    fn parses_addresses() {
        let addr: SocketAddr = env_parse("PINGOWAY_TEST_ADDR", "127.0.0.1:9").unwrap();
        assert_eq!(addr.port(), 9);
    }
}
