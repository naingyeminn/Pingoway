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

/// How the last good JWKS is persisted between restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JwksCacheMode {
    ConfigMap,
    None,
}

/// Background JWKS refresh behaviour.
#[derive(Debug, Clone)]
pub struct JwksOptions {
    pub refresh: Duration,
    pub retry_max: Duration,
    pub timeout: Duration,
    pub cache: JwksCacheMode,
}

impl Default for JwksOptions {
    fn default() -> Self {
        Self {
            refresh: Duration::from_secs(300),
            retry_max: Duration::from_secs(60),
            timeout: Duration::from_secs(5),
            cache: JwksCacheMode::ConfigMap,
        }
    }
}

/// Browser (BFF) login for publishers. Enabled only when all required values
/// are present; the portal then redirects to Keycloak instead of asking for a
/// pasted token.
#[derive(Debug, Clone)]
pub struct BffOptions {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    /// JWKS file path or URL used to verify the ID token (in-cluster URL).
    pub jwks: String,
    /// Token endpoint used by the control plane for the code exchange. Defaults
    /// to `{issuer}/protocol/openid-connect/token`; set it separately when the
    /// browser-facing issuer is not reachable from inside the cluster.
    pub token_endpoint: String,
    /// Absolute URL Keycloak redirects back to when the request origin is not
    /// in `allowed_origins`, e.g. `http://127.0.0.1:15173/auth/callback`.
    pub redirect_url: String,
    /// Origins that may be used to build the redirect URI from the request
    /// (so login works on `localhost` and `127.0.0.1`, or another port).
    pub allowed_origins: Vec<String>,
    /// Where to send the browser after login, relative to the portal origin.
    pub post_login: String,
    /// 64+ random bytes, hex encoded.
    pub session_key: Vec<u8>,
    pub cookie_name: String,
    pub ttl_secs: i64,
    pub secure_cookie: bool,
    pub roles_claim: String,
    pub name_claim: String,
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
    /// Enables browser login (authorization code + PKCE) for publishers.
    pub bff: Option<BffOptions>,
    /// Background JWKS refresh and cache settings.
    pub jwks: JwksOptions,
    /// Make `/readyz` return 503 while a configured JWKS has no keys.
    pub require_jwks: bool,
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
            bff: bff_from_env()?,
            jwks: jwks_from_env()?,
            require_jwks: env_or("PINGOWAY_REQUIRE_JWKS", "false") == "true",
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
    let jwks =
        non_empty_var("PINGOWAY_OIDC_JWKS").or_else(|| non_empty_var("PINGOWAY_OIDC_JWKS_FILE"));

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

fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split('/').next()?;
    if scheme.is_empty() || host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

fn bff_from_env() -> anyhow::Result<Option<BffOptions>> {
    let client_id = non_empty_var("PINGOWAY_BFF_CLIENT_ID");
    let client_secret = non_empty_var("PINGOWAY_BFF_CLIENT_SECRET");
    let redirect_url = non_empty_var("PINGOWAY_BFF_REDIRECT_URL");
    let session_key_hex = non_empty_var("PINGOWAY_BFF_SESSION_KEY");

    if client_id.is_none()
        && client_secret.is_none()
        && redirect_url.is_none()
        && session_key_hex.is_none()
    {
        return Ok(None);
    }

    let issuer = non_empty_var("PINGOWAY_BFF_ISSUER")
        .or_else(|| non_empty_var("PINGOWAY_OIDC_ISSUER"))
        .ok_or_else(|| anyhow::anyhow!("BFF login requires PINGOWAY_BFF_ISSUER"))?;
    let jwks = non_empty_var("PINGOWAY_BFF_JWKS")
        .or_else(|| non_empty_var("PINGOWAY_OIDC_JWKS"))
        .or_else(|| non_empty_var("PINGOWAY_OIDC_JWKS_FILE"))
        .ok_or_else(|| anyhow::anyhow!("BFF login requires PINGOWAY_BFF_JWKS"))?;
    let client_id =
        client_id.ok_or_else(|| anyhow::anyhow!("BFF login requires PINGOWAY_BFF_CLIENT_ID"))?;
    let client_secret = client_secret
        .ok_or_else(|| anyhow::anyhow!("BFF login requires PINGOWAY_BFF_CLIENT_SECRET"))?;
    let redirect_url = redirect_url
        .ok_or_else(|| anyhow::anyhow!("BFF login requires PINGOWAY_BFF_REDIRECT_URL"))?;
    let session_key_hex = session_key_hex
        .ok_or_else(|| anyhow::anyhow!("BFF login requires PINGOWAY_BFF_SESSION_KEY"))?;

    let session_key = hex::decode(session_key_hex.trim())
        .map_err(|err| anyhow::anyhow!("PINGOWAY_BFF_SESSION_KEY must be hex: {err}"))?;
    if session_key.len() < 64 {
        anyhow::bail!("PINGOWAY_BFF_SESSION_KEY must be at least 64 bytes (128 hex chars)");
    }

    let token_endpoint = non_empty_var("PINGOWAY_BFF_TOKEN_ENDPOINT").unwrap_or_else(|| {
        format!(
            "{}/protocol/openid-connect/token",
            issuer.trim_end_matches('/')
        )
    });

    let allowed_origins = non_empty_var("PINGOWAY_BFF_ALLOWED_ORIGINS")
        .map(|value| {
            value
                .split(',')
                .map(|origin| origin.trim().trim_end_matches('/').to_string())
                .filter(|origin| !origin.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| origin_of(&redirect_url).into_iter().collect());

    Ok(Some(BffOptions {
        issuer,
        client_id,
        client_secret,
        jwks,
        token_endpoint,
        redirect_url,
        allowed_origins,
        post_login: env_or("PINGOWAY_BFF_POST_LOGIN", "/"),
        session_key,
        cookie_name: env_or("PINGOWAY_BFF_COOKIE_NAME", "pingoway_session"),
        ttl_secs: std::env::var("PINGOWAY_BFF_TTL_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(8 * 60 * 60),
        secure_cookie: env_or("PINGOWAY_BFF_SECURE", "false") == "true",
        roles_claim: env_or("PINGOWAY_OIDC_ROLES_CLAIM", "groups"),
        name_claim: env_or("PINGOWAY_OIDC_NAME_CLAIM", "preferred_username"),
        role_prefix: env_or("PINGOWAY_OIDC_ROLE_PREFIX", "pingoway-"),
    }))
}

fn jwks_from_env() -> anyhow::Result<JwksOptions> {
    let refresh: u64 = env_parse("PINGOWAY_JWKS_REFRESH_SECS", "300")?;
    let retry: u64 = env_parse("PINGOWAY_JWKS_RETRY_MAX_SECS", "60")?;
    let timeout: u64 = env_parse("PINGOWAY_JWKS_TIMEOUT_SECS", "5")?;
    if refresh < 5 {
        anyhow::bail!("PINGOWAY_JWKS_REFRESH_SECS must be at least 5");
    }
    if retry == 0 || timeout == 0 {
        anyhow::bail!("JWKS retry and timeout values must be positive");
    }

    let cache = match env_or("PINGOWAY_JWKS_CACHE", "configmap")
        .to_ascii_lowercase()
        .as_str()
    {
        "configmap" => JwksCacheMode::ConfigMap,
        "none" => JwksCacheMode::None,
        other => anyhow::bail!("PINGOWAY_JWKS_CACHE must be `configmap` or `none`, got {other:?}"),
    };

    Ok(JwksOptions {
        refresh: Duration::from_secs(refresh),
        retry_max: Duration::from_secs(retry),
        timeout: Duration::from_secs(timeout),
        cache,
    })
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
