//! Browser login for publishers (OIDC authorization code + PKCE, BFF style).
//!
//! The browser never sees tokens: the control plane exchanges the code with
//! Keycloak, keeps the identity in an encrypted session cookie, and the portal
//! talks to the API with that cookie plus a CSRF header.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::Utc;
use cookie::{Cookie, CookieJar, Key, SameSite};
use jsonwebtoken::{decode, decode_header, DecodingKey, Validation};
use rand::distributions::Alphanumeric;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::auth::{claim_path, constant_time_eq, parse_role, Role, Via};
use crate::config::BffOptions;
use crate::error::ApiError;
use crate::state::AppState;
use gateway_jwks::{JwksCache, JwksStatus};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub sub: String,
    pub name: String,
    pub roles: Vec<Role>,
    pub csrf: String,
    pub exp: i64,
    /// Kept encrypted in the cookie so RP-initiated logout can pass it back to
    /// Keycloak as `id_token_hint`.
    #[serde(default)]
    pub id_token: String,
}

impl Session {
    pub fn expired(&self) -> bool {
        Utc::now().timestamp() >= self.exp
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingLogin {
    state: String,
    nonce: String,
    verifier: String,
    redirect_uri: String,
    /// Local path to return to after login (direct catalog links).
    #[serde(default)]
    return_to: Option<String>,
}

pub struct Bff {
    opts: BffOptions,
    key: Key,
    jwks: Arc<JwksCache>,
    http: reqwest::Client,
}

impl Bff {
    pub fn from_options(opts: BffOptions, jwks: Arc<JwksCache>) -> Self {
        let key = Key::from(&opts.session_key);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_default();

        Self {
            opts,
            key,
            jwks,
            http,
        }
    }

    pub fn jwks_status(&self) -> JwksStatus {
        self.jwks.status()
    }

    pub fn session_from_headers(&self, headers: &HeaderMap) -> Option<Session> {
        let jar = parse_cookies(headers);
        let cookie = jar.private(&self.key).get(&self.opts.cookie_name)?;
        serde_json::from_str(cookie.value()).ok()
    }

    pub fn csrf_valid(&self, headers: &HeaderMap, session: &Session) -> bool {
        headers
            .get("x-csrf-token")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|provided| constant_time_eq(provided, &session.csrf))
    }

    fn pending_from_headers(&self, headers: &HeaderMap) -> Option<PendingLogin> {
        let jar = parse_cookies(headers);
        let cookie = jar.private(&self.key).get(&self.opts.state_cookie)?;
        serde_json::from_str(cookie.value()).ok()
    }

    fn cookie(&self, name: &str, value: String, max_age: i64) -> Cookie<'static> {
        let mut cookie = Cookie::new(name.to_string(), value);
        cookie.set_http_only(true);
        cookie.set_same_site(SameSite::Lax);
        cookie.set_path("/");
        cookie.set_max_age(cookie::time::Duration::seconds(max_age));
        cookie.set_secure(self.opts.secure_cookie);
        cookie
    }

    fn encrypted(&self, cookie: Cookie<'static>) -> String {
        let mut jar = CookieJar::new();
        jar.private_mut(&self.key).add(cookie);
        jar.delta()
            .next()
            .expect("a cookie was just added")
            .to_string()
    }

    fn redirect_uri(&self, headers: &HeaderMap) -> String {
        let host = headers
            .get("x-forwarded-host")
            .or_else(|| headers.get("host"))
            .and_then(|value| value.to_str().ok());
        let scheme = headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("http");

        if let Some(host) = host {
            let origin = format!("{scheme}://{host}");
            if self
                .opts
                .allowed_origins
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(&origin))
            {
                return format!("{origin}{}", self.opts.callback_path);
            }
        }

        self.opts.redirect_url.clone()
    }

    async fn exchange_code(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
    ) -> Result<String, ApiError> {
        let response = self
            .http
            .post(&self.opts.token_endpoint)
            .form(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect_uri),
                ("client_id", self.opts.client_id.as_str()),
                ("client_secret", self.opts.client_secret.as_str()),
                ("code_verifier", verifier),
            ])
            .send()
            .await
            .map_err(|err| login_error(format!("token exchange failed: {err}")))?;

        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            tracing::warn!(%status, "Keycloak token exchange rejected");
            return Err(login_error(format!(
                "Keycloak token endpoint returned {status}"
            )));
        }

        let payload: Value = serde_json::from_str(&body)
            .map_err(|err| login_error(format!("invalid token response: {err}")))?;

        payload
            .get("id_token")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| login_error("token response did not include an id_token"))
    }

    fn verify_id_token(&self, token: &str, nonce: &str) -> Result<Value, ApiError> {
        let header = decode_header(token).map_err(|_| login_error("invalid id_token"))?;
        if !matches!(header.alg, jsonwebtoken::Algorithm::RS256) {
            return Err(login_error("unexpected id_token algorithm"));
        }

        let jwks = self
            .jwks
            .keys()
            .ok_or_else(|| login_error("JWKS has no keys yet"))?;
        let jwk = match header.kid.as_deref() {
            Some(kid) => jwks
                .find(kid)
                .ok_or_else(|| login_error("id_token signing key is unknown"))?,
            None => jwks
                .keys
                .first()
                .ok_or_else(|| login_error("JWKS is empty"))?,
        };

        let key = DecodingKey::from_jwk(jwk).map_err(|_| login_error("invalid signing key"))?;

        let mut validation = Validation::new(header.alg);
        validation.algorithms = vec![header.alg];
        validation.set_issuer(&[self.opts.issuer.as_str()]);
        validation.set_audience(&[self.opts.client_id.as_str()]);
        validation.set_required_spec_claims(&["exp", "iss", "aud"]);
        validation.leeway = 30;

        let data = decode::<Value>(token, &key, &validation)
            .map_err(|err| login_error(format!("id_token rejected: {err}")))?;

        let claim_nonce = data.claims.get("nonce").and_then(Value::as_str);
        if claim_nonce != Some(nonce) {
            return Err(login_error("id_token nonce mismatch"));
        }

        Ok(data.claims)
    }

    fn roles_from_claims(&self, claims: &Value) -> Vec<Role> {
        let mut roles = BTreeSet::new();
        if let Some(values) = claim_path(claims, &self.opts.roles_claim).and_then(Value::as_array) {
            for value in values.iter().filter_map(Value::as_str) {
                let candidate = value.strip_prefix(&self.opts.role_prefix).unwrap_or(value);
                if let Some(role) = parse_role(candidate) {
                    roles.insert(role);
                }
            }
        }
        roles.into_iter().collect()
    }
}

/// `GET /auth/publisher/login` — redirect to Keycloak with state + PKCE.
pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<LoginParams>,
) -> Result<Response, ApiError> {
    login_with(bff(&state)?, headers, params).await
}

pub async fn consumer_login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<LoginParams>,
) -> Result<Response, ApiError> {
    login_with(consumer_bff(&state)?, headers, params).await
}

#[derive(Debug, Default, Deserialize)]
pub struct LoginParams {
    #[serde(default, rename = "returnTo")]
    return_to: Option<String>,
}

/// Only same-origin absolute paths are accepted; this prevents the login
/// endpoint from becoming an open redirect.
fn safe_return_to(value: Option<String>) -> Option<String> {
    let path = value?;
    let path = path.trim();
    if path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains("://")
        && !path.contains('\\')
        && !path.contains('\n')
        && !path.contains('\r')
    {
        Some(path.to_string())
    } else {
        None
    }
}

async fn login_with(
    bff: &Bff,
    headers: HeaderMap,
    params: LoginParams,
) -> Result<Response, ApiError> {
    let redirect_uri = bff.redirect_uri(&headers);

    let state_param = random_token(32);
    let nonce = random_token(32);
    let verifier = random_token(64);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

    let pending = PendingLogin {
        state: state_param.clone(),
        nonce: nonce.clone(),
        verifier,
        redirect_uri: redirect_uri.clone(),
        return_to: safe_return_to(params.return_to),
    };
    let pending_value = serde_json::to_string(&pending)
        .map_err(|err| login_error(format!("could not store login state: {err}")))?;

    let mut url = reqwest::Url::parse(&format!(
        "{}/protocol/openid-connect/auth",
        bff.opts.issuer.trim_end_matches('/')
    ))
    .map_err(|err| login_error(format!("invalid issuer URL: {err}")))?;

    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &bff.opts.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", "openid profile email")
        .append_pair("state", &state_param)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");

    let mut response = Redirect::to(url.as_str()).into_response();
    add_cookie(
        &mut response,
        bff.encrypted(bff.cookie(&bff.opts.state_cookie, pending_value, 600)),
    )?;
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// `GET /auth/callback` — verify state/nonce, exchange the code, start a session.
/// Failures are logged and redirected back to the portal with `login_error`
/// instead of leaving the browser on a JSON error at the callback URL.
pub async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CallbackParams>,
) -> Result<Response, ApiError> {
    callback_with(bff(&state)?, headers, params, "publisher").await
}

pub async fn consumer_callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CallbackParams>,
) -> Result<Response, ApiError> {
    callback_with(consumer_bff(&state)?, headers, params, "consumer").await
}

async fn callback_with(
    bff: &Bff,
    headers: HeaderMap,
    params: CallbackParams,
    flow: &str,
) -> Result<Response, ApiError> {
    match callback_inner(bff, headers, params).await {
        Ok(response) => Ok(response),
        Err(err) => {
            tracing::warn!(
                target: "audit",
                reason = %err.message,
                flow = %flow,
                "publisher login failed"
            );
            let target = login_error_target(&bff.opts.post_login, &err.message);
            Ok(Redirect::to(&target).into_response())
        }
    }
}

async fn callback_inner(
    bff: &Bff,
    headers: HeaderMap,
    params: CallbackParams,
) -> Result<Response, ApiError> {
    if let Some(error) = params.error {
        return Err(login_error(format!(
            "Keycloak returned `{error}`{}",
            params
                .error_description
                .map(|detail| format!(": {detail}"))
                .unwrap_or_default()
        )));
    }

    let pending = bff
        .pending_from_headers(&headers)
        .ok_or_else(|| login_error("login state is missing or expired; start again"))?;

    if params.state.as_deref() != Some(pending.state.as_str()) {
        return Err(login_error("login state mismatch"));
    }
    let code = params
        .code
        .ok_or_else(|| login_error("Keycloak did not return a code"))?;

    let id_token = bff
        .exchange_code(&code, &pending.verifier, &pending.redirect_uri)
        .await?;
    let claims = bff.verify_id_token(&id_token, &pending.nonce)?;

    let name = claim_path(&claims, &bff.opts.name_claim)
        .and_then(Value::as_str)
        .or_else(|| claim_path(&claims, "sub").and_then(Value::as_str))
        .unwrap_or("unknown")
        .to_string();
    let sub = claim_path(&claims, "sub")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let session = Session {
        sub,
        name,
        roles: bff.roles_from_claims(&claims),
        csrf: random_token(32),
        exp: Utc::now().timestamp() + bff.opts.ttl_secs,
        id_token,
    };
    let value = serde_json::to_string(&session)
        .map_err(|err| login_error(format!("could not store session: {err}")))?;

    tracing::info!(
        target: "audit",
        action = "session.login",
        actor = %session.name,
        roles = %session
            .roles
            .iter()
            .map(|role| role.as_str())
            .collect::<Vec<_>>()
            .join(","),
        "publisher signed in"
    );

    let mut response =
        Redirect::to(pending.return_to.as_deref().unwrap_or(&bff.opts.post_login)).into_response();
    add_cookie(
        &mut response,
        bff.encrypted(bff.cookie(&bff.opts.cookie_name, value, bff.opts.ttl_secs)),
    )?;
    add_cookie(
        &mut response,
        bff.encrypted(bff.cookie(&bff.opts.state_cookie, String::new(), 0)),
    )?;
    Ok(response)
}

/// `GET /auth/session` — identity for the portal, or 401 / 404 (BFF disabled).
pub async fn session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    session_with(bff(&state)?, headers)
}

pub async fn consumer_session(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    session_with(consumer_bff(&state)?, headers)
}

fn session_with(bff: &Bff, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let session = bff
        .session_from_headers(&headers)
        .filter(|session| !session.expired())
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "no_session", "not signed in"))?;

    Ok(Json(json!({
        "name": session.name,
        "subject": session.sub,
        "roles": session.roles.iter().map(|role| role.as_str()).collect::<Vec<_>>(),
        "csrf": session.csrf,
        "via": Via::Session.as_str(),
    })))
}

/// `POST /auth/logout` — clear the local cookie and return Keycloak's
/// RP-initiated logout URL so the browser can terminate the SSO session too.
pub async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    logout_with(bff(&state)?, headers).await
}

pub async fn consumer_logout(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    logout_with(consumer_bff(&state)?, headers).await
}

async fn logout_with(bff: &Bff, headers: HeaderMap) -> Result<Response, ApiError> {
    // POST-only plus CSRF: a cross-site form must not be able to clear the
    // session cookie or terminate the Keycloak SSO session.
    let session = bff
        .session_from_headers(&headers)
        .filter(|session| !session.expired())
        .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "no_session", "not signed in"))?;
    if !bff.csrf_valid(&headers, &session) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "csrf",
            "missing or invalid X-CSRF-Token",
        ));
    }

    let mut url = url::Url::parse(&bff.opts.end_session_endpoint)
        .map_err(|err| login_error(format!("invalid logout endpoint: {err}")))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("client_id", &bff.opts.client_id);
        if !session.id_token.is_empty() {
            query.append_pair("id_token_hint", &session.id_token);
        }
        query.append_pair("post_logout_redirect_uri", &bff.opts.logout_redirect_url);
    }

    let mut response = Json(json!({ "logoutUrl": url.to_string() })).into_response();
    add_cookie(
        &mut response,
        bff.encrypted(bff.cookie(&bff.opts.cookie_name, String::new(), 0)),
    )?;
    Ok(response)
}

fn bff(state: &AppState) -> Result<&Arc<Bff>, ApiError> {
    state
        .bff
        .as_ref()
        .ok_or_else(|| ApiError::not_found("browser login is not configured"))
}

fn consumer_bff(state: &AppState) -> Result<&Arc<Bff>, ApiError> {
    state
        .consumer_bff
        .as_ref()
        .ok_or_else(|| ApiError::not_found("consumer login is not configured"))
}

fn login_error(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "login_failed", message)
}

fn login_error_target(post_login: &str, message: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("login_error", message)
        .finish();
    let separator = if post_login.contains('?') { '&' } else { '?' };
    format!("{post_login}{separator}{query}")
}

fn add_cookie(response: &mut Response, value: String) -> Result<(), ApiError> {
    let header = HeaderValue::from_str(&value)
        .map_err(|err| login_error(format!("could not set cookie: {err}")))?;
    response.headers_mut().append(SET_COOKIE, header);
    Ok(())
}

fn parse_cookies(headers: &HeaderMap) -> CookieJar {
    let mut jar = CookieJar::new();
    for value in headers.get_all(COOKIE) {
        if let Ok(raw) = value.to_str() {
            for cookie in Cookie::split_parse(raw).flatten() {
                jar.add_original(cookie.into_owned());
            }
        }
    }
    jar
}

fn random_token(length: usize) -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(length)
        .map(char::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BffOptions;

    fn bff() -> Bff {
        Bff {
            opts: BffOptions {
                issuer: "https://issuer.test".into(),
                client_id: "client".into(),
                client_secret: "secret".into(),
                jwks: "unused".into(),
                token_endpoint: "https://issuer.test/token".into(),
                redirect_url: "http://portal/auth/callback".into(),
                callback_path: "/auth/callback".into(),
                state_cookie: "pingoway_oauth".into(),
                end_session_endpoint: "https://issuer.test/logout".into(),
                logout_redirect_url: "http://portal/".into(),
                allowed_origins: vec!["http://portal".into()],
                post_login: "/".into(),
                session_key: vec![7u8; 64],
                cookie_name: "pingoway_session".into(),
                ttl_secs: 3600,
                secure_cookie: false,
                roles_claim: "realm_access.roles".into(),
                name_claim: "preferred_username".into(),
                role_prefix: "pingoway-".into(),
            },
            key: Key::from(&[7u8; 64]),
            jwks: Arc::new(JwksCache::from_jwks(
                "test",
                serde_json::from_str(r#"{"keys":[]}"#).unwrap(),
            )),
            http: reqwest::Client::new(),
        }
    }

    #[test]
    fn session_cookie_round_trips() {
        let bff = bff();
        let session = Session {
            sub: "s".into(),
            name: "alice".into(),
            roles: vec![Role::Publisher],
            csrf: "token".into(),
            exp: Utc::now().timestamp() + 60,
            id_token: "id-token".into(),
        };
        let value = serde_json::to_string(&session).unwrap();
        let set_cookie = bff.encrypted(bff.cookie("pingoway_session", value, 60));

        let mut headers = HeaderMap::new();
        let pair = set_cookie.split(';').next().unwrap();
        headers.insert(COOKIE, HeaderValue::from_str(pair).unwrap());

        let restored = bff.session_from_headers(&headers).unwrap();
        assert_eq!(restored.name, "alice");
        assert_eq!(restored.roles, vec![Role::Publisher]);
        assert!(!restored.expired());
    }

    #[test]
    fn maps_prefixed_and_bare_roles() {
        let bff = bff();
        let claims = json!({
            "realm_access": { "roles": ["pingoway-editor", "viewer", "pingoway-admin", "other"] }
        });
        assert_eq!(
            bff.roles_from_claims(&claims),
            vec![Role::Viewer, Role::Editor, Role::Admin]
        );
    }

    #[test]
    fn validates_csrf() {
        let bff = bff();
        let session = Session {
            sub: "s".into(),
            name: "alice".into(),
            roles: vec![],
            csrf: "expected".into(),
            exp: 0,
            id_token: String::new(),
        };
        let mut headers = HeaderMap::new();
        headers.insert("x-csrf-token", HeaderValue::from_static("expected"));
        assert!(bff.csrf_valid(&headers, &session));
        headers.insert("x-csrf-token", HeaderValue::from_static("wrong"));
        assert!(!bff.csrf_valid(&headers, &session));
    }

    #[test]
    fn only_same_origin_return_paths_are_allowed() {
        assert_eq!(
            safe_return_to(Some("/developer/catalog/weather".into())).as_deref(),
            Some("/developer/catalog/weather")
        );
        assert!(safe_return_to(Some("https://evil.test/".into())).is_none());
        assert!(safe_return_to(Some("//evil.test/".into())).is_none());
        assert!(safe_return_to(Some("/\\evil".into())).is_none());
        assert!(safe_return_to(Some("relative".into())).is_none());
        assert!(safe_return_to(None).is_none());
    }

    fn session_cookie(bff: &Bff, csrf: &str) -> String {
        let session = Session {
            sub: "s".into(),
            name: "alice".into(),
            roles: vec![Role::Publisher],
            csrf: csrf.into(),
            exp: Utc::now().timestamp() + 60,
            id_token: "id-token".into(),
        };
        let value = serde_json::to_string(&session).unwrap();
        bff.encrypted(bff.cookie(&bff.opts.cookie_name, value, 60))
    }

    #[tokio::test]
    async fn logout_requires_a_session_and_csrf() {
        let bff = bff();

        let err = match logout_with(&bff, HeaderMap::new()).await {
            Ok(_) => panic!("logout without a session should fail"),
            Err(err) => err,
        };
        assert_eq!(err.status, StatusCode::UNAUTHORIZED);

        let cookie = session_cookie(&bff, "expected");
        let pair = cookie.split(';').next().unwrap().to_string();
        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, HeaderValue::from_str(&pair).unwrap());

        let err = match logout_with(&bff, headers.clone()).await {
            Ok(_) => panic!("logout without a CSRF token should fail"),
            Err(err) => err,
        };
        assert_eq!(err.status, StatusCode::FORBIDDEN);

        headers.insert("x-csrf-token", HeaderValue::from_static("expected"));
        assert!(logout_with(&bff, headers).await.is_ok());
    }
}
