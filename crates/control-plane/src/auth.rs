use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{FromRequestParts, Request, State};
use axum::http::request::Parts;
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{OidcOptions, Settings};
use crate::error::ApiError;
use crate::state::AppState;
use gateway_jwks::{JwksCache, JwksStatus};

/// Ordered capabilities. A principal may hold several; the highest one wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Consumer,
    Viewer,
    Editor,
    Publisher,
    Admin,
}

impl Role {
    pub fn allows(self, required: Role) -> bool {
        self >= required
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Consumer => "consumer",
            Self::Viewer => "viewer",
            Self::Editor => "editor",
            Self::Publisher => "publisher",
            Self::Admin => "admin",
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub(crate) fn parse_role(value: &str) -> Option<Role> {
    match value.trim().to_ascii_lowercase().as_str() {
        "consumer" | "developer" => Some(Role::Consumer),
        "viewer" => Some(Role::Viewer),
        "editor" => Some(Role::Editor),
        "publisher" => Some(Role::Publisher),
        "admin" => Some(Role::Admin),
        _ => None,
    }
}

/// How the caller proved identity. Useful in `whoami` and audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    Open,
    Token,
    Oidc,
    Session,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Token => "token",
            Self::Oidc => "oidc",
            Self::Session => "session",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenEntry {
    pub token: String,
    pub name: String,
    #[serde(default)]
    pub roles: Vec<Role>,
}

/// Shape of `PINGOWAY_TOKENS_FILE` (typically mounted from a Secret):
///
/// ```json
/// { "tokens": [
///   { "token": "…", "name": "alice", "roles": ["publisher"] },
///   { "token": "…", "name": "bob",   "roles": ["editor"] },
///   { "token": "…", "name": "carol", "roles": ["viewer"] }
/// ] }
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TokensFile {
    #[serde(default)]
    pub tokens: Vec<TokenEntry>,
}

#[derive(Debug, Clone)]
pub struct Principal {
    pub name: String,
    /// Stable subject (`sub`) when the identity came from OIDC or a BFF
    /// session. Consumers are matched to `Consumer.spec.ownerSub` with this.
    pub subject: Option<String>,
    pub roles: Vec<Role>,
    pub via: Via,
}

impl Principal {
    pub fn has(&self, required: Role) -> bool {
        self.roles.iter().any(|role| role.allows(required))
    }

    pub fn roles_csv(&self) -> String {
        self.roles
            .iter()
            .map(|role| role.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Resolves bearer credentials to principals.
///
/// Precedence:
/// 1. Static tokens from `PINGOWAY_TOKENS_FILE`, else `PINGOWAY_PORTAL_TOKEN`
///    (treated as a publisher).
/// 2. OIDC ID tokens, when `PINGOWAY_OIDC_*` is configured.
/// 3. Neither configured: open access, every request is an anonymous publisher.
#[derive(Debug, Clone)]
pub struct Authenticator {
    tokens: Vec<TokenEntry>,
    oidc: Option<OidcVerifier>,
    open: bool,
}

impl Authenticator {
    pub fn from_settings(
        settings: &Settings,
        oidc_jwks: Option<Arc<JwksCache>>,
    ) -> anyhow::Result<Self> {
        let oidc = match settings.oidc.as_ref() {
            Some(options) => {
                let jwks = oidc_jwks.ok_or_else(|| {
                    anyhow::anyhow!("OIDC is configured but no JWKS cache was created")
                })?;
                Some(OidcVerifier::from_options(options, jwks))
            }
            None => None,
        };

        if let Some(path) = settings.tokens_file.as_deref() {
            let tokens = load_tokens(path)?;
            if tokens.is_empty() {
                anyhow::bail!(
                    "{} contains no tokens; refusing to start with open access",
                    path.display()
                );
            }
            return Ok(Self {
                tokens,
                oidc,
                open: false,
            });
        }

        if let Some(token) = settings.portal_token.as_deref() {
            return Ok(Self {
                tokens: vec![TokenEntry {
                    token: token.to_string(),
                    name: "portal".to_string(),
                    roles: vec![Role::Publisher],
                }],
                oidc,
                open: false,
            });
        }

        // OIDC alone is a complete configuration.
        Ok(Self {
            tokens: Vec::new(),
            open: oidc.is_none(),
            oidc,
        })
    }

    pub fn mode(&self) -> &'static str {
        match (self.open, self.oidc.is_some(), self.tokens.is_empty()) {
            (true, _, _) => "open",
            (false, true, true) => "oidc",
            (false, true, false) => "tokens+oidc",
            (false, false, _) => "token",
        }
    }

    pub fn has_static_tokens(&self) -> bool {
        !self.tokens.is_empty()
    }

    /// Health of the OIDC key cache, when OIDC is configured.
    pub fn jwks_status(&self) -> Option<JwksStatus> {
        self.oidc.as_ref().map(OidcVerifier::jwks_status)
    }

    pub fn authenticate(&self, provided: Option<&str>) -> Option<Principal> {
        if self.open {
            return Some(Principal {
                name: "anonymous".to_string(),
                subject: None,
                roles: vec![Role::Publisher],
                via: Via::Open,
            });
        }

        let provided = provided?;

        if let Some(entry) = self.match_static(provided) {
            return Some(Principal {
                name: entry.name.clone(),
                subject: None,
                roles: entry.roles.clone(),
                via: Via::Token,
            });
        }

        self.oidc.as_ref()?.verify(provided)
    }

    fn match_static(&self, provided: &str) -> Option<&TokenEntry> {
        let mut matched: Option<&TokenEntry> = None;
        // Compare against every entry so timing does not reveal which token
        // prefix was close.
        for entry in &self.tokens {
            if constant_time_eq(provided, &entry.token) {
                matched = Some(entry);
            }
        }
        matched
    }
}

/// Validates OIDC ID tokens against a refreshable JWKS cache.
#[derive(Debug, Clone)]
pub struct OidcVerifier {
    jwks: Arc<JwksCache>,
    issuer: String,
    audience: String,
    algorithms: Vec<Algorithm>,
    roles_claim: String,
    name_claim: String,
    role_prefix: String,
}

impl OidcVerifier {
    pub fn from_options(options: &OidcOptions, jwks: Arc<JwksCache>) -> Self {
        Self {
            jwks,
            issuer: options.issuer.clone(),
            audience: options.audience.clone(),
            algorithms: vec![
                Algorithm::RS256,
                Algorithm::RS384,
                Algorithm::RS512,
                Algorithm::ES256,
                Algorithm::ES384,
            ],
            roles_claim: options.roles_claim.clone(),
            name_claim: options.name_claim.clone(),
            role_prefix: options.role_prefix.clone(),
        }
    }

    pub fn jwks_status(&self) -> JwksStatus {
        self.jwks.status()
    }

    pub fn verify(&self, token: &str) -> Option<Principal> {
        let header = decode_header(token).ok()?;
        if !self.algorithms.contains(&header.alg) {
            return None;
        }

        let jwks = self.jwks.keys()?;
        let jwk = match header.kid.as_deref() {
            Some(kid) => jwks.find(kid)?,
            None => jwks.keys.first()?,
        };
        let key = DecodingKey::from_jwk(jwk).ok()?;

        // jsonwebtoken requires the whole allowlist to share the key's
        // algorithm family, so validate with exactly the token's algorithm
        // after checking it against the configured set above.
        let mut validation = Validation::new(header.alg);
        validation.algorithms = vec![header.alg];
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_audience(&[self.audience.as_str()]);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.leeway = 30;

        let data = decode::<Value>(token, &key, &validation).ok()?;
        self.principal_from_claims(&data.claims)
    }

    fn principal_from_claims(&self, claims: &Value) -> Option<Principal> {
        let name = claim_path(claims, &self.name_claim)
            .and_then(Value::as_str)
            .or_else(|| claim_path(claims, "sub").and_then(Value::as_str))?
            .to_string();

        let mut roles = BTreeSet::new();
        if let Some(groups) = claim_path(claims, &self.roles_claim).and_then(Value::as_array) {
            for group in groups.iter().filter_map(Value::as_str) {
                let candidate = group.strip_prefix(&self.role_prefix).unwrap_or(group);
                if let Some(role) = parse_role(candidate) {
                    roles.insert(role);
                }
            }
        }

        Some(Principal {
            name,
            subject: claim_path(claims, "sub")
                .and_then(Value::as_str)
                .map(str::to_string),
            roles: roles.into_iter().collect(),
            via: Via::Oidc,
        })
    }
}

pub(crate) fn claim_path<'a>(claims: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = claims;
    for segment in path.split('.') {
        current = current.get(segment)?;
    }
    Some(current)
}

fn load_tokens(path: &Path) -> anyhow::Result<Vec<TokenEntry>> {
    let raw = std::fs::read_to_string(path)
        .map_err(|err| anyhow::anyhow!("reading tokens file {}: {err}", path.display()))?;
    let file: TokensFile = serde_json::from_str(&raw)
        .map_err(|err| anyhow::anyhow!("parsing tokens file {}: {err}", path.display()))?;
    Ok(file.tokens)
}

/// Middleware: authenticate, then stash the principal for extractors.
///
/// Credentials, in order: `Authorization: Bearer` (service tokens and OIDC
/// access tokens), then the BFF session cookie. Cookie-authenticated mutations
/// require `X-CSRF-Token`.
pub async fn require_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    authenticate(state, request, next, false).await
}

/// Like `require_token`, but prefers the consumer BFF session. Used by
/// `/v1/me` so a browser signed into both consoles acts as the developer.
pub async fn require_consumer_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    authenticate(state, request, next, true).await
}

async fn authenticate(
    state: AppState,
    mut request: Request,
    next: Next,
    prefer_consumer: bool,
) -> Result<Response, ApiError> {
    let provided = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim);

    if let Some(token) = provided {
        return match state.authenticator.authenticate(Some(token)) {
            Some(principal) => {
                request.extensions_mut().insert(principal);
                Ok(next.run(request).await)
            }
            None => reject(request.uri().path()),
        };
    }

    let sessions = if prefer_consumer {
        [state.consumer_bff.as_ref(), state.bff.as_ref()]
    } else {
        [state.bff.as_ref(), state.consumer_bff.as_ref()]
    };
    for bff in sessions.into_iter().flatten() {
        if let Some(session) = bff.session_from_headers(request.headers()) {
            if session.expired() {
                return reject(request.uri().path());
            }
            if requires_csrf(request.method()) && !bff.csrf_valid(request.headers(), &session) {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "csrf",
                    "missing or invalid X-CSRF-Token",
                ));
            }
            let principal = Principal {
                name: session.name,
                subject: Some(session.sub),
                roles: session.roles,
                via: Via::Session,
            };
            request.extensions_mut().insert(principal);
            return Ok(next.run(request).await);
        }
    }

    // Open mode (no tokens, no BFF): anonymous publisher.
    if let Some(principal) = state.authenticator.authenticate(None) {
        request.extensions_mut().insert(principal);
        return Ok(next.run(request).await);
    }

    reject(request.uri().path())
}

fn requires_csrf(method: &axum::http::Method) -> bool {
    !matches!(
        *method,
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    )
}

fn reject(path: &str) -> Result<Response, ApiError> {
    tracing::warn!(
        target: "audit",
        path = %path,
        "publisher request rejected: missing or invalid credentials"
    );
    Err(ApiError::new(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "missing or invalid bearer token",
    ))
}

/// Handler extractor for the authenticated principal.
pub struct Auth(pub Principal);

impl<S> FromRequestParts<S> for Auth
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Principal>()
            .cloned()
            .map(Auth)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "auth_missing",
                    "authentication middleware did not run for this route",
                )
            })
    }
}

impl Auth {
    pub fn require(&self, role: Role) -> Result<(), ApiError> {
        if self.0.has(role) {
            return Ok(());
        }

        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            format!(
                "`{}` has role [{}]; this action requires `{role}`",
                self.0.name,
                self.0.roles_csv()
            ),
        ))
    }
}

pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::jwk::JwkSet;
    use jsonwebtoken::{encode, EncodingKey, Header};
    use serde_json::json;

    const TEST_ISSUER: &str = "https://issuer.test.local";
    const TEST_AUDIENCE: &str = "pingoway-portal";

    // Test-only key pair. Never use outside tests.
    const TEST_KEY: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDbXyreEwPoefpv
g4DDIYLQaQiSKpDF+cPDCfjoH1Jcwa8mijKCuslyBr9lpXgQQZmM5Pnd913rRbe9
2Bgp2WpwoBN/VhJPpa2YZqAlbPzC1nACAcQNPx5N6PgxhuLjNyii5/KuBxrllIhC
YQt+kHLRn/PAiCWLP+JXh9mxy+6Riugl6+FKi7VPKheQqAHjGu3eETsnCv3Lklgc
LxFE3CLXtnkGL8qvvgAaC2+NGT+54nzJjA0IOAd+vcj4avaads97s6bdx/LuE0qJ
0ZBS/5co/n9fK7bDJv3qe0sbx2toquvNCVniBw6R1q6VOeRqbr+x+7qCxVJtEyYa
dXicxcRnAgMBAAECggEAIMKOiUl3rPECWELgKMPJYEw/LmzS3+3TsT29ARUkXJvE
B1JeBq3URYYCcTCLxIm3X5YWRnKZgPgRX3V07lL8lUMihkKZS3GngfnZcp1bBdG2
OmZ/G6dQZDwlTGgjW+Ex3VocIKcI+j37N0Z8y/LQYsOrSBZM3QW2THIKLYYR44P/
FaxTkcchxhI2IvvGTwjaB3JijjP11jhJGYI6A1gJ2OIgnhCQKhzW6hAM9g1fqhCz
e+H5o6JALoEhtNMVLDmMloC4u6MRKR0bSK9bUdzQWgq11nr6RBe6rwle+h/JYtgy
M5tAw6ZA8qCFfa1r8G4yKj2tR8TlWfIQbt2cwkxceQKBgQD5cT2EwNuuJi+X8RPd
+D+b1xS/BYUEWg4t1fERDo10lMHqdmU5m/xevwFREcznDWw2bwhGRQTv6RjfxtFk
cYauzuj6uUyNk5KfN4I6mMHdGlxVXbvw2ddBbEIKFaSpdZi8XTVPJw/V8mZzz6oP
YAlWPCN0IIYcRKDgdCWALHO0ewKBgQDhI4ztIb81+d6wI8d6qNT2asqGUR2onPXI
joF/r+kbhaFqlzBj9u5bulS3+BXQ7sl3Ygk3bnq9yyCaQKwDBRwnrwh5wSR0cQRV
eq4GDA6jaKor25eQkzp59JVTqTtU/Qw/FX7qt28cJAr44G1yENp5zBAbV/ZpvnkQ
IkvLjjBaBQKBgFZL3/2afyXLnjGRvM7RQKhYi5vee/tacIdY+bJt93A6uq+z0CdT
GMdqizkR0HKrCSH33cP5wtCBMxLQBMccI308pgt/qcVdJZ+ho5NEH+WvZfw+lnOn
2bmPi3VTsYjS30ljcbr1h5v75YfxcyMolXJZEebuDZegAoxEgmjKeCkbAoGBAKaX
VbpKFGDuSddwQjUDJMJJ9x44e4e+zSfgOvauxgC1euGSih4OJAX/9JxEmHAHoVAT
XNqFh5FU8wTxAdciOtkqbU0am80Fq71Mj+Stm09TLUhSru4t40FGuBA1009qB1vO
niE0JqVeDjhmaNXUnrUtSGXTSuSoKpDDr+4pgqG5AoGAZse3wiTL6L8McEU3d893
DrB12dyGMzN8Pqnl3eDaXc2QpfolbSXSAesq/KiAmDkQ4yUGRtNh4qutUPZAoiM7
tASVwuBJW5l4PMuvFoITk/ANB2JM5sYAHPK4SuU79J2cZ3usuAOf5rErwH9EPM2T
P3qpOShn81KvZR/nlxc48ow=
-----END PRIVATE KEY-----"#;

    const TEST_JWKS: &str = r#"{"keys":[{"kty":"RSA","kid":"test-key","use":"sig","alg":"RS256","n":"218q3hMD6Hn6b4OAwyGC0GkIkiqQxfnDwwn46B9SXMGvJooygrrJcga_ZaV4EEGZjOT53fdd60W3vdgYKdlqcKATf1YST6WtmGagJWz8wtZwAgHEDT8eTej4MYbi4zcooufyrgca5ZSIQmELfpBy0Z_zwIgliz_iV4fZscvukYroJevhSou1TyoXkKgB4xrt3hE7Jwr9y5JYHC8RRNwi17Z5Bi_Kr74AGgtvjRk_ueJ8yYwNCDgHfr3I-Gr2mnbPe7Om3cfy7hNKidGQUv-XKP5_Xyu2wyb96ntLG8draKrrzQlZ4gcOkdaulTnkam6_sfu6gsVSbRMmGnV4nMXEZw","e":"AQAB"}]}"#;

    fn test_verifier() -> OidcVerifier {
        let jwks: JwkSet = serde_json::from_str(TEST_JWKS).unwrap();
        let cache = Arc::new(JwksCache::from_jwks("test", jwks));

        OidcVerifier {
            jwks: cache,
            issuer: TEST_ISSUER.to_string(),
            audience: TEST_AUDIENCE.to_string(),
            algorithms: vec![Algorithm::RS256, Algorithm::ES256],
            roles_claim: "groups".to_string(),
            name_claim: "preferred_username".to_string(),
            role_prefix: "pingoway-".to_string(),
        }
    }

    fn claims() -> Value {
        let now = jsonwebtoken::get_current_timestamp();
        json!({
            "iss": TEST_ISSUER,
            "aud": TEST_AUDIENCE,
            "sub": "alice",
            "preferred_username": "alice",
            "groups": ["pingoway-publisher", "unrelated"],
            "iat": now,
            "exp": now + 300,
        })
    }

    fn mint(claims: &Value, algorithm: Algorithm) -> String {
        let mut header = Header::new(algorithm);
        header.kid = Some("test-key".to_string());
        let key = match algorithm {
            Algorithm::HS256 => EncodingKey::from_secret(b"secret").unwrap(),
            _ => EncodingKey::from_rsa_pem(TEST_KEY.as_bytes()).unwrap(),
        };
        encode(&header, claims, &key).unwrap()
    }

    #[test]
    fn verifies_oidc_token_and_maps_prefixed_groups() {
        let verifier = test_verifier();
        let principal = verifier
            .verify(&mint(&claims(), Algorithm::RS256))
            .expect("valid token");

        assert_eq!(principal.name, "alice");
        assert_eq!(principal.via, Via::Oidc);
        assert!(principal.has(Role::Publisher));
        assert_eq!(principal.roles, vec![Role::Publisher]);
    }

    #[test]
    fn accepts_bare_role_names_too() {
        let mut claims = claims();
        claims["groups"] = json!(["editor"]);
        let principal = test_verifier()
            .verify(&mint(&claims, Algorithm::RS256))
            .unwrap();
        assert_eq!(principal.roles, vec![Role::Editor]);
    }

    #[test]
    fn rejects_expired_tokens() {
        let mut claims = claims();
        claims["exp"] = json!(jsonwebtoken::get_current_timestamp() - 60);
        assert!(test_verifier()
            .verify(&mint(&claims, Algorithm::RS256))
            .is_none());
    }

    #[test]
    fn rejects_wrong_audience_and_issuer() {
        let mut wrong_aud = claims();
        wrong_aud["aud"] = json!("someone-else");
        assert!(test_verifier()
            .verify(&mint(&wrong_aud, Algorithm::RS256))
            .is_none());

        let mut wrong_iss = claims();
        wrong_iss["iss"] = json!("https://evil.test");
        assert!(test_verifier()
            .verify(&mint(&wrong_iss, Algorithm::RS256))
            .is_none());
    }

    #[test]
    fn rejects_symmetric_algorithms() {
        // Algorithm confusion: an HS256 token must never validate against an
        // RSA JWKS, even if the signature bytes were "valid".
        let token = mint(&claims(), Algorithm::HS256);
        assert!(test_verifier().verify(&token).is_none());
    }

    #[test]
    fn reads_nested_role_claims() {
        let mut verifier = test_verifier();
        verifier.roles_claim = "realm_access.roles".to_string();
        let mut claims = claims();
        claims["realm_access"] = json!({ "roles": ["pingoway-editor"] });

        let principal = verifier.verify(&mint(&claims, Algorithm::RS256)).unwrap();
        assert_eq!(principal.roles, vec![Role::Editor]);
    }

    fn authenticator() -> Authenticator {
        Authenticator {
            tokens: vec![
                TokenEntry {
                    token: "pub".into(),
                    name: "alice".into(),
                    roles: vec![Role::Publisher],
                },
                TokenEntry {
                    token: "edit".into(),
                    name: "bob".into(),
                    roles: vec![Role::Editor],
                },
                TokenEntry {
                    token: "read".into(),
                    name: "carol".into(),
                    roles: vec![Role::Viewer],
                },
            ],
            oidc: None,
            open: false,
        }
    }

    #[test]
    fn roles_are_ordered() {
        assert!(Role::Viewer.allows(Role::Consumer));
        assert!(!Role::Consumer.allows(Role::Viewer));
        assert!(Role::Publisher.allows(Role::Editor));
        assert!(Role::Editor.allows(Role::Viewer));
        assert!(!Role::Viewer.allows(Role::Editor));
        assert!(!Role::Editor.allows(Role::Publisher));
        assert!(Role::Admin.allows(Role::Publisher));
        assert!(!Role::Publisher.allows(Role::Admin));
    }

    #[test]
    fn maps_developer_and_admin_aliases() {
        assert_eq!(parse_role("developer"), Some(Role::Consumer));
        assert_eq!(parse_role("consumer"), Some(Role::Consumer));
        assert_eq!(parse_role("admin"), Some(Role::Admin));
    }

    #[test]
    fn authenticates_known_tokens_only() {
        let auth = authenticator();
        let principal = auth.authenticate(Some("pub")).unwrap();
        assert_eq!(principal.name, "alice");
        assert_eq!(principal.via, Via::Token);
        assert!(auth.authenticate(Some("nope")).is_none());
        assert!(auth.authenticate(None).is_none());
    }

    #[test]
    fn open_mode_allows_everything() {
        let auth = Authenticator {
            tokens: Vec::new(),
            oidc: None,
            open: true,
        };
        let principal = auth.authenticate(None).unwrap();
        assert_eq!(principal.via, Via::Open);
        assert!(principal.has(Role::Publisher));
    }

    #[test]
    fn static_tokens_and_oidc_coexist() {
        let auth = Authenticator {
            tokens: vec![TokenEntry {
                token: "svc".into(),
                name: "service".into(),
                roles: vec![Role::Editor],
            }],
            oidc: Some(test_verifier()),
            open: false,
        };
        assert_eq!(auth.mode(), "tokens+oidc");

        assert_eq!(auth.authenticate(Some("svc")).unwrap().via, Via::Token);
        let token = mint(&claims(), Algorithm::RS256);
        let principal = auth.authenticate(Some(&token)).unwrap();
        assert_eq!(principal.name, "alice");
        assert_eq!(principal.via, Via::Oidc);
    }

    #[test]
    fn principal_checks_roles() {
        let principal = Principal {
            name: "bob".into(),
            subject: None,
            roles: vec![Role::Editor],
            via: Via::Token,
        };
        assert!(principal.has(Role::Viewer));
        assert!(principal.has(Role::Editor));
        assert!(!principal.has(Role::Publisher));
    }

    #[test]
    fn parses_tokens_file() {
        let file: TokensFile =
            serde_json::from_str(r#"{"tokens":[{"token":"t","name":"n","roles":["editor"]}]}"#)
                .unwrap();
        assert_eq!(file.tokens.len(), 1);
        assert_eq!(file.tokens[0].roles, vec![Role::Editor]);
    }

    #[test]
    fn compares_tokens() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
    }
}
