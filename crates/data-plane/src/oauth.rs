//! OAuth2 bearer-token validation for consumer traffic.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gateway_config::CompiledSnapshot;
use gateway_jwks::{FileStore, JwksCache, JwksOptions, JwksStore};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    Missing,
    Invalid,
    UnknownClient,
    ConsumerNotAllowed,
    InsufficientScope,
    Unavailable,
}

impl VerifyError {
    pub fn status(self) -> u16 {
        match self {
            Self::InsufficientScope => 403,
            _ => 401,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing_token",
            Self::Invalid => "invalid_token",
            Self::UnknownClient => "unknown_client",
            Self::ConsumerNotAllowed => "consumer_not_allowed",
            Self::InsufficientScope => "insufficient_scope",
            Self::Unavailable => "oauth_unavailable",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Identity {
    pub consumer: String,
}

/// Per-JWKS caches, kept across snapshots so a config publish does not throw
/// away keys that were already fetched.
pub struct OAuthCaches {
    caches: Mutex<HashMap<String, Arc<JwksCache>>>,
    state_dir: PathBuf,
    options: JwksOptions,
}

impl OAuthCaches {
    pub fn new(state_dir: impl Into<PathBuf>, ca_file: Option<String>) -> Self {
        let options = JwksOptions {
            ca_file,
            ..JwksOptions::default()
        };
        Self {
            caches: Mutex::new(HashMap::new()),
            state_dir: state_dir.into(),
            options,
        }
    }

    async fn cache(&self, jwks: &str) -> Arc<JwksCache> {
        if let Some(cache) = self
            .caches
            .lock()
            .expect("oauth cache mutex poisoned")
            .get(jwks)
            .cloned()
        {
            return cache;
        }

        let digest = hex::encode(Sha256::digest(jwks.as_bytes()));
        let store: Arc<dyn JwksStore> = Arc::new(FileStore::new(
            self.state_dir.join("jwks").join(format!("{digest}.json")),
        ));
        let cache = JwksCache::start_primed(jwks.to_string(), self.options.clone(), store).await;

        let mut caches = self.caches.lock().expect("oauth cache mutex poisoned");
        caches
            .entry(jwks.to_string())
            .or_insert_with(|| cache.clone())
            .clone()
    }
}

/// Validate a Keycloak access token and map it to a consumer.
///
/// `allowed_consumers`: `None` allows any known client; `Some([])` allows none.
pub async fn verify(
    snapshot: &CompiledSnapshot,
    caches: &OAuthCaches,
    token: &str,
    allowed_consumers: Option<&[String]>,
    required_scopes: &[String],
) -> Result<Identity, VerifyError> {
    if token.is_empty() {
        return Err(VerifyError::Missing);
    }
    let provider = snapshot.oauth.as_ref().ok_or(VerifyError::Unavailable)?;
    let header = decode_header(token).map_err(|_| VerifyError::Invalid)?;
    if !matches!(
        header.alg,
        Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::ES256
            | Algorithm::ES384
    ) {
        return Err(VerifyError::Invalid);
    }

    let cache = caches.cache(&provider.jwks).await;
    let jwks = cache.keys().ok_or(VerifyError::Unavailable)?;
    let jwk = match header.kid.as_deref() {
        Some(kid) => jwks.find(kid),
        None => jwks.keys.first(),
    }
    .ok_or(VerifyError::Invalid)?;
    let key = DecodingKey::from_jwk(jwk).map_err(|_| VerifyError::Invalid)?;

    let mut validation = Validation::new(header.alg);
    validation.algorithms = vec![header.alg];
    validation.set_issuer(&[provider.issuer.as_str()]);
    validation.set_audience(&provider.audiences);
    validation.set_required_spec_claims(&["exp", "iss", "aud"]);
    validation.leeway = 30;

    let claims = decode::<Value>(token, &key, &validation)
        .map_err(|_| VerifyError::Invalid)?
        .claims;

    let client_id = claims
        .get("azp")
        .and_then(Value::as_str)
        .or_else(|| claims.get("client_id").and_then(Value::as_str))
        .ok_or(VerifyError::Invalid)?;

    let client = provider
        .clients
        .iter()
        .find(|client| client.client_id == client_id)
        .ok_or(VerifyError::UnknownClient)?;

    if let Some(allowed) = allowed_consumers {
        if !allowed.iter().any(|consumer| consumer == &client.consumer) {
            return Err(VerifyError::ConsumerNotAllowed);
        }
    }

    if !required_scopes.is_empty() {
        let granted: Vec<&str> = claims
            .get("scope")
            .and_then(Value::as_str)
            .map(|scope| scope.split_whitespace().collect())
            .unwrap_or_default();
        if !required_scopes
            .iter()
            .all(|scope| granted.iter().any(|granted| granted == scope))
        {
            return Err(VerifyError::InsufficientScope);
        }
    }

    Ok(Identity {
        consumer: client.consumer.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gateway_config::{CompiledOAuth, CompiledOAuthClient, SpecBundle};
    use jsonwebtoken::{encode, EncodingKey, Header};

    const KEY: &str = include_str!("testdata/key.pem");

    fn provider() -> CompiledOAuth {
        CompiledOAuth {
            issuer: "https://issuer.test".into(),
            jwks: "unused".into(),
            token_endpoint: None,
            audiences: vec!["pingoway-api".into()],
            clients: vec![CompiledOAuthClient {
                client_id: "pingoway-consumer-acme".into(),
                consumer: "acme".into(),
            }],
        }
    }

    fn snapshot() -> CompiledSnapshot {
        let mut snapshot = gateway_config::compile(&SpecBundle::default(), "edge", 1, "now")
            .expect("empty bundle");
        snapshot.oauth = Some(provider());
        snapshot
    }

    fn caches() -> OAuthCaches {
        let caches = OAuthCaches::new(std::env::temp_dir(), None);
        // Seed the cache directly so tests never hit the network.
        let jwks: jsonwebtoken::jwk::JwkSet =
            serde_json::from_str(include_str!("testdata/jwks.json")).expect("test JWKS");
        let _ = caches.caches.lock().unwrap().insert(
            "unused".into(),
            Arc::new(JwksCache::from_jwks("unused", jwks)),
        );
        caches
    }

    fn token(claims: Value) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test-key".into());
        let key = EncodingKey::from_rsa_pem(KEY.as_bytes()).unwrap();
        encode(&header, &claims, &key).unwrap()
    }

    fn claims() -> Value {
        let now = jsonwebtoken::get_current_timestamp();
        serde_json::json!({
            "iss": "https://issuer.test",
            "aud": "pingoway-api",
            "azp": "pingoway-consumer-acme",
            "sub": "service-account",
            "scope": "read write",
            "iat": now,
            "exp": now + 300,
        })
    }

    #[tokio::test]
    async fn accepts_a_valid_consumer_token() {
        let result = verify(
            &snapshot(),
            &caches(),
            &token(claims()),
            Some(&["acme".into()]),
            &["read".into()],
        )
        .await
        .unwrap();
        assert_eq!(result.consumer, "acme");
    }

    #[tokio::test]
    async fn rejects_wrong_audience_and_expiry() {
        let mut wrong = claims();
        wrong["aud"] = serde_json::json!("other-api");
        assert_eq!(
            verify(&snapshot(), &caches(), &token(wrong), None, &[])
                .await
                .unwrap_err(),
            VerifyError::Invalid
        );

        let mut expired = claims();
        expired["exp"] = serde_json::json!(jsonwebtoken::get_current_timestamp() - 60);
        assert_eq!(
            verify(&snapshot(), &caches(), &token(expired), None, &[])
                .await
                .unwrap_err(),
            VerifyError::Invalid
        );
    }

    #[tokio::test]
    async fn rejects_unknown_clients_and_disallowed_consumers() {
        let mut unknown = claims();
        unknown["azp"] = serde_json::json!("someone-else");
        assert_eq!(
            verify(&snapshot(), &caches(), &token(unknown), None, &[])
                .await
                .unwrap_err(),
            VerifyError::UnknownClient
        );

        assert_eq!(
            verify(
                &snapshot(),
                &caches(),
                &token(claims()),
                Some(&["other".into()]),
                &[]
            )
            .await
            .unwrap_err(),
            VerifyError::ConsumerNotAllowed
        );
    }

    #[tokio::test]
    async fn enforces_scopes() {
        assert_eq!(
            verify(
                &snapshot(),
                &caches(),
                &token(claims()),
                None,
                &["admin".into()]
            )
            .await
            .unwrap_err(),
            VerifyError::InsufficientScope
        );
    }
}
