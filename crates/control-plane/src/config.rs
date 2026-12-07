use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use gateway_jwks::JwksOptions;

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

/// Keycloak Admin API access used to provision consumer OAuth2 clients.
#[derive(Debug, Clone)]
pub struct KeycloakAdminOptions {
    /// In-cluster base URL, e.g. `http://keycloak.pingoway.svc.cluster.local:8080`.
    pub url: String,
    pub realm: String,
    pub client_id: String,
    pub client_secret: String,
}

/// OAuth2 machine-to-machine support for consumers.
#[derive(Debug, Clone)]
pub struct OAuthOptions {
    /// Public issuer that appears in access tokens.
    pub issuer: String,
    /// JWKS location reachable by data planes.
    pub jwks: String,
    /// Audience consumers request for this gateway.
    pub audience: String,
    /// Keycloak client scope that adds the audience to access tokens.
    pub client_scope: String,
    /// Public token endpoint shown to consumers.
    pub token_endpoint: String,
    pub admin: Option<KeycloakAdminOptions>,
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
    /// Path used to build the redirect URI for an allowlisted origin.
    pub callback_path: String,
    /// Cookie name for the short-lived login state.
    pub state_cookie: String,
    /// Keycloak RP-initiated logout endpoint.
    pub end_session_endpoint: String,
    /// Where Keycloak sends the browser after terminating SSO.
    pub logout_redirect_url: String,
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

/// A revision limit of 1 can never be satisfied: the active revision is always
/// retained, so at least two revisions must be allowed. `0` means unlimited.
pub fn validate_revision_limit(limit: u32) -> Result<(), &'static str> {
    if limit == 1 {
        Err("a revision limit of 1 is not possible; use 0 (unlimited) or at least 2")
    } else {
        Ok(())
    }
}

/// Runtime settings, all from the environment so the same binary runs in a
/// pod, in `kind`, or on a laptop with a kubeconfig.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Namespace whose `Gateway` CRs this instance reconciles.
    pub namespace: String,
    pub http_addr: SocketAddr,
    pub grpc_addr: SocketAddr,
    /// Server certificate and key for the distribution stream. Both must be
    /// set to enable TLS; unset keeps the in-cluster plaintext default.
    pub grpc_tls_cert: Option<PathBuf>,
    pub grpc_tls_key: Option<PathBuf>,
    /// CA used to require and verify data-plane client certificates.
    pub grpc_tls_client_ca: Option<PathBuf>,
    /// Optional SHA-256 fingerprints (hex) of allowed client certificates.
    pub grpc_allowed_client_fingerprints: Vec<String>,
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
    /// Enables browser login for consumers in the developer console.
    pub consumer_bff: Option<BffOptions>,
    /// Origins allowed to call the publisher API from a browser. Empty keeps
    /// the permissive development default (`*`); set this in every real
    /// deployment.
    pub cors_origins: Vec<String>,
    /// Background JWKS refresh and cache settings.
    pub jwks: JwksOptions,
    pub jwks_cache: JwksCacheMode,
    /// Consumer OAuth2 support, when configured.
    pub oauth: Option<OAuthOptions>,
    /// Dedicated Keycloak service account for user administration.
    pub keycloak_user_admin: Option<KeycloakAdminOptions>,
    /// Make `/readyz` return 503 while a configured JWKS has no keys.
    pub require_jwks: bool,
    /// Default number of consumers a developer may own when no Keycloak
    /// per-user override is set. `0` disables self-service creation.
    pub self_service_consumer_limit: u32,
    /// Maximum API keys one consumer may hold. `0` disables the cap.
    pub consumer_key_limit: u32,
    /// Maximum pending subscriptions one consumer may hold. `0` disables it.
    pub pending_subscription_limit: u32,
    /// Default ConfigRevision history limit per gateway. `0` means unlimited.
    pub revision_limit: u32,
    /// Allow `validate-upstream` to dial loopback addresses. Off by default so
    /// the publisher API cannot probe the control plane's own local services.
    pub upstream_test_allow_loopback: bool,
    /// Full reconcile period. Watch events trigger immediate reconciles too.
    pub reconcile_interval: Duration,
}

impl Settings {
    pub fn from_env() -> anyhow::Result<Self> {
        let (jwks, jwks_cache) = jwks_from_env()?;
        Ok(Self {
            namespace: env_or("PINGOWAY_NAMESPACE", "default"),
            http_addr: env_parse("PINGOWAY_HTTP_ADDR", "0.0.0.0:8080")?,
            grpc_addr: env_parse("PINGOWAY_GRPC_ADDR", "0.0.0.0:50051")?,
            grpc_tls_cert: non_empty_var("PINGOWAY_GRPC_TLS_CERT").map(PathBuf::from),
            grpc_tls_key: non_empty_var("PINGOWAY_GRPC_TLS_KEY").map(PathBuf::from),
            grpc_tls_client_ca: non_empty_var("PINGOWAY_GRPC_TLS_CLIENT_CA").map(PathBuf::from),
            grpc_allowed_client_fingerprints: non_empty_var(
                "PINGOWAY_GRPC_ALLOWED_CLIENT_FINGERPRINTS",
            )
            .map(|value| {
                value
                    .split(',')
                    .map(|item| item.trim().to_ascii_lowercase())
                    .filter(|item| !item.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
            tokens_file: std::env::var("PINGOWAY_TOKENS_FILE")
                .ok()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            portal_token: std::env::var("PINGOWAY_PORTAL_TOKEN")
                .ok()
                .filter(|token| !token.is_empty()),
            oidc: oidc_from_env()?,
            bff: bff_from_env(
                "PINGOWAY_BFF",
                "pingoway_session",
                "/auth/callback",
                "pingoway_oauth",
                "/",
            )?,
            consumer_bff: bff_from_env(
                "PINGOWAY_CONSUMER_BFF",
                "pingoway_consumer_session",
                "/auth/consumer/callback",
                "pingoway_consumer_oauth",
                "/developer",
            )?,
            cors_origins: std::env::var("PINGOWAY_CORS_ORIGINS")
                .map(|value| {
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|origin| !origin.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            jwks,
            jwks_cache,
            oauth: oauth_from_env()?,
            keycloak_user_admin: keycloak_user_admin_from_env()?,
            require_jwks: env_or("PINGOWAY_REQUIRE_JWKS", "false") == "true",
            self_service_consumer_limit: env_parse("PINGOWAY_SELF_SERVICE_CONSUMER_LIMIT", "5")?,
            consumer_key_limit: env_parse("PINGOWAY_CONSUMER_KEY_LIMIT", "10")?,
            pending_subscription_limit: env_parse("PINGOWAY_PENDING_SUBSCRIPTION_LIMIT", "5")?,
            revision_limit: {
                let limit = env_parse("PINGOWAY_REVISION_LIMIT", "5")?;
                if let Err(message) = validate_revision_limit(limit) {
                    anyhow::bail!("PINGOWAY_REVISION_LIMIT: {message}");
                }
                limit
            },
            upstream_test_allow_loopback: env_or("PINGOWAY_UPSTREAM_TEST_ALLOW_LOOPBACK", "false")
                == "true",
            reconcile_interval: Duration::from_secs(
                std::env::var("PINGOWAY_RECONCILE_SECS")
                    .ok()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(300),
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

fn bff_from_env(
    prefix: &str,
    default_cookie: &str,
    callback_path: &str,
    state_cookie: &str,
    default_post_login: &str,
) -> anyhow::Result<Option<BffOptions>> {
    let var = |suffix: &str| non_empty_var(&format!("{prefix}_{suffix}"));
    let key = |suffix: &str| format!("{prefix}_{suffix}");

    let client_id = var("CLIENT_ID");
    let client_secret = var("CLIENT_SECRET");
    let redirect_url = var("REDIRECT_URL");
    let session_key_hex = var("SESSION_KEY");

    if client_id.is_none()
        && client_secret.is_none()
        && redirect_url.is_none()
        && session_key_hex.is_none()
    {
        return Ok(None);
    }

    let issuer = var("ISSUER")
        .or_else(|| non_empty_var("PINGOWAY_OIDC_ISSUER"))
        .ok_or_else(|| anyhow::anyhow!("BFF login requires {}", key("ISSUER")))?;
    let jwks = var("JWKS")
        .or_else(|| non_empty_var("PINGOWAY_OIDC_JWKS"))
        .or_else(|| non_empty_var("PINGOWAY_OIDC_JWKS_FILE"))
        .ok_or_else(|| anyhow::anyhow!("BFF login requires {}", key("JWKS")))?;
    let client_id =
        client_id.ok_or_else(|| anyhow::anyhow!("BFF login requires {}", key("CLIENT_ID")))?;
    let client_secret = client_secret
        .ok_or_else(|| anyhow::anyhow!("BFF login requires {}", key("CLIENT_SECRET")))?;
    let redirect_url = redirect_url
        .ok_or_else(|| anyhow::anyhow!("BFF login requires {}", key("REDIRECT_URL")))?;
    let session_key_hex = session_key_hex
        .ok_or_else(|| anyhow::anyhow!("BFF login requires {}", key("SESSION_KEY")))?;

    let session_key = hex::decode(session_key_hex.trim())
        .map_err(|err| anyhow::anyhow!("{} must be hex: {err}", key("SESSION_KEY")))?;
    if session_key.len() < 64 {
        anyhow::bail!(
            "{} must be at least 64 bytes (128 hex chars)",
            key("SESSION_KEY")
        );
    }

    let token_endpoint = var("TOKEN_ENDPOINT").unwrap_or_else(|| {
        format!(
            "{}/protocol/openid-connect/token",
            issuer.trim_end_matches('/')
        )
    });
    let end_session_endpoint = var("END_SESSION_ENDPOINT").unwrap_or_else(|| {
        format!(
            "{}/protocol/openid-connect/logout",
            issuer.trim_end_matches('/')
        )
    });
    let logout_redirect_url = var("LOGOUT_REDIRECT_URL").unwrap_or_else(|| {
        let portal = redirect_url
            .strip_suffix(callback_path)
            .unwrap_or(&redirect_url);
        format!("{}/", portal.trim_end_matches('/'))
    });

    let allowed_origins = var("ALLOWED_ORIGINS")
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
        callback_path: callback_path.to_string(),
        state_cookie: state_cookie.to_string(),
        end_session_endpoint,
        logout_redirect_url,
        allowed_origins,
        post_login: std::env::var(key("POST_LOGIN"))
            .unwrap_or_else(|_| default_post_login.to_string()),
        session_key,
        cookie_name: var("COOKIE_NAME").unwrap_or_else(|| default_cookie.to_string()),
        ttl_secs: std::env::var(key("TTL_SECS"))
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(8 * 60 * 60),
        secure_cookie: std::env::var(key("SECURE"))
            .map(|value| value == "true")
            .unwrap_or(false),
        roles_claim: env_or("PINGOWAY_OIDC_ROLES_CLAIM", "groups"),
        name_claim: env_or("PINGOWAY_OIDC_NAME_CLAIM", "preferred_username"),
        role_prefix: env_or("PINGOWAY_OIDC_ROLE_PREFIX", "pingoway-"),
    }))
}

fn jwks_from_env() -> anyhow::Result<(JwksOptions, JwksCacheMode)> {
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

    let options = JwksOptions {
        refresh: Duration::from_secs(refresh),
        retry_max: Duration::from_secs(retry),
        timeout: Duration::from_secs(timeout),
        ca_file: None,
    };
    Ok((options, cache))
}

fn oauth_from_env() -> anyhow::Result<Option<OAuthOptions>> {
    let oauth_issuer = non_empty_var("PINGOWAY_OAUTH_ISSUER");
    let oauth_jwks =
        non_empty_var("PINGOWAY_OAUTH_JWKS").or_else(|| non_empty_var("PINGOWAY_OAUTH_JWKS_FILE"));
    let audience = non_empty_var("PINGOWAY_OAUTH_AUDIENCE");
    let admin_url = non_empty_var("PINGOWAY_KEYCLOAK_URL");
    let admin_client = non_empty_var("PINGOWAY_KEYCLOAK_CLIENT_ID");
    let admin_secret = non_empty_var("PINGOWAY_KEYCLOAK_CLIENT_SECRET");

    let configured = oauth_issuer.is_some()
        || oauth_jwks.is_some()
        || audience.is_some()
        || admin_url.is_some()
        || admin_client.is_some()
        || admin_secret.is_some();
    if !configured {
        return Ok(None);
    }

    let issuer = oauth_issuer
        .or_else(|| non_empty_var("PINGOWAY_OIDC_ISSUER"))
        .ok_or_else(|| {
            anyhow::anyhow!("OAuth2 requires PINGOWAY_OAUTH_ISSUER or PINGOWAY_OIDC_ISSUER")
        })?;
    let jwks = oauth_jwks
        .or_else(|| non_empty_var("PINGOWAY_OIDC_JWKS"))
        .or_else(|| non_empty_var("PINGOWAY_OIDC_JWKS_FILE"))
        .ok_or_else(|| {
            anyhow::anyhow!("OAuth2 requires PINGOWAY_OAUTH_JWKS or PINGOWAY_OIDC_JWKS")
        })?;
    let audience = audience.unwrap_or_else(|| "pingoway-api".to_string());
    let client_scope = env_or("PINGOWAY_OAUTH_CLIENT_SCOPE", &audience);
    let token_endpoint = non_empty_var("PINGOWAY_OAUTH_TOKEN_ENDPOINT").unwrap_or_else(|| {
        format!(
            "{}/protocol/openid-connect/token",
            issuer.trim_end_matches('/')
        )
    });

    let admin = match (admin_url, admin_client, admin_secret) {
        (None, None, None) => None,
        (Some(url), Some(client_id), Some(client_secret)) => Some(KeycloakAdminOptions {
            url: url.trim_end_matches('/').to_string(),
            realm: env_or("PINGOWAY_KEYCLOAK_REALM", "pingoway"),
            client_id,
            client_secret,
        }),
        _ => anyhow::bail!(
            "Keycloak provisioning requires PINGOWAY_KEYCLOAK_URL, PINGOWAY_KEYCLOAK_CLIENT_ID and PINGOWAY_KEYCLOAK_CLIENT_SECRET together"
        ),
    };

    Ok(Some(OAuthOptions {
        issuer,
        jwks,
        audience,
        client_scope,
        token_endpoint,
        admin,
    }))
}

fn keycloak_user_admin_from_env() -> anyhow::Result<Option<KeycloakAdminOptions>> {
    let client_id = non_empty_var("PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_ID");
    let client_secret = non_empty_var("PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_SECRET");
    if client_id.is_none() && client_secret.is_none() {
        return Ok(None);
    }

    let url = non_empty_var("PINGOWAY_KEYCLOAK_USER_ADMIN_URL")
        .or_else(|| non_empty_var("PINGOWAY_KEYCLOAK_URL"))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "user administration requires PINGOWAY_KEYCLOAK_USER_ADMIN_URL or PINGOWAY_KEYCLOAK_URL"
            )
        })?;
    let client_id = client_id.ok_or_else(|| {
        anyhow::anyhow!("user administration requires PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_ID")
    })?;
    let client_secret = client_secret.ok_or_else(|| {
        anyhow::anyhow!("user administration requires PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_SECRET")
    })?;

    Ok(Some(KeycloakAdminOptions {
        url: url.trim_end_matches('/').to_string(),
        realm: non_empty_var("PINGOWAY_KEYCLOAK_USER_ADMIN_REALM")
            .or_else(|| non_empty_var("PINGOWAY_KEYCLOAK_REALM"))
            .unwrap_or_else(|| "pingoway".to_string()),
        client_id,
        client_secret,
    }))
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
