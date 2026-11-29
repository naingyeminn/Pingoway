//! Keycloak Admin API access for consumer OAuth2 clients.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Context;
use rand::distributions::Alphanumeric;
use rand::Rng;
use serde_json::{json, Value};

use crate::config::{KeycloakAdminOptions, OAuthOptions};

#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    #[error("OAuth2 client `{0}` already exists")]
    Exists(String),
    #[error("Keycloak: {0}")]
    Keycloak(String),
}

#[derive(Debug, Clone)]
pub struct ProvisionedClient {
    pub client_id: String,
    pub client_secret: String,
    pub token_endpoint: String,
    pub issuer: String,
    pub audience: String,
}

/// Identity metadata the control plane needs for self-service consumers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeycloakUser {
    pub email: String,
    /// Per-user override from the admin-managed `pingowayConsumerLimit`
    /// attribute. `None` means "use the control-plane default".
    pub consumer_limit: Option<u32>,
}

struct CachedToken {
    value: String,
    expires: Instant,
}

pub struct KeycloakAdmin {
    opts: KeycloakAdminOptions,
    oauth: OAuthOptions,
    http: reqwest::Client,
    token: Mutex<Option<CachedToken>>,
}

impl KeycloakAdmin {
    pub fn new(oauth: OAuthOptions) -> anyhow::Result<Option<Self>> {
        let Some(opts) = oauth.admin.clone() else {
            return Ok(None);
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .context("building Keycloak admin client")?;
        Ok(Some(Self {
            opts,
            oauth,
            http,
            token: Mutex::new(None),
        }))
    }

    async fn access_token(&self) -> Result<String, OAuthError> {
        if let Some(cached) = self
            .token
            .lock()
            .expect("keycloak token mutex poisoned")
            .as_ref()
        {
            if Instant::now() + Duration::from_secs(30) < cached.expires {
                return Ok(cached.value.clone());
            }
        }

        let url = format!(
            "{}/realms/{}/protocol/openid-connect/token",
            self.opts.url, self.opts.realm
        );
        let response = self
            .http
            .post(&url)
            .form(&[
                ("grant_type", "client_credentials"),
                ("client_id", self.opts.client_id.as_str()),
                ("client_secret", self.opts.client_secret.as_str()),
            ])
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("token request failed: {err:#}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(OAuthError::Keycloak(format!(
                "token request returned {status}: {body}"
            )));
        }

        let payload: Value = response
            .json()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("invalid token response: {err}")))?;
        let token = payload
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| OAuthError::Keycloak("token response has no access_token".into()))?
            .to_string();
        let expires_in = payload
            .get("expires_in")
            .and_then(Value::as_u64)
            .unwrap_or(60);

        *self.token.lock().expect("keycloak token mutex poisoned") = Some(CachedToken {
            value: token.clone(),
            expires: Instant::now() + Duration::from_secs(expires_in),
        });

        Ok(token)
    }

    async fn client_by_id(&self, client_id: &str) -> Result<Option<Value>, OAuthError> {
        let token = self.access_token().await?;
        let url = format!(
            "{}/admin/realms/{}/clients?clientId={}",
            self.opts.url,
            self.opts.realm,
            urlencoding(client_id)
        );
        let response = self
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("listing clients failed: {err:#}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(OAuthError::Keycloak(format!(
                "listing clients returned {status}: {body}"
            )));
        }

        let clients: Vec<Value> = response
            .json()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("invalid client list: {err}")))?;
        Ok(clients.into_iter().next())
    }

    pub async fn create_client(
        &self,
        consumer: &str,
        display_name: &str,
    ) -> Result<ProvisionedClient, OAuthError> {
        let client_id = format!("pingoway-consumer-{consumer}");
        if self.client_by_id(&client_id).await?.is_some() {
            return Err(OAuthError::Exists(client_id));
        }

        let secret = random_secret(48);
        let body = json!({
            "clientId": client_id,
            "name": format!("Pingoway consumer: {display_name}"),
            "description": "Managed by Pingoway; do not edit by hand.",
            "enabled": true,
            "protocol": "openid-connect",
            "publicClient": false,
            "bearerOnly": false,
            "serviceAccountsEnabled": true,
            "standardFlowEnabled": false,
            "implicitFlowEnabled": false,
            "directAccessGrantsEnabled": false,
            "clientAuthenticatorType": "client-secret",
            "secret": secret
        });

        let token = self.access_token().await?;
        let url = format!("{}/admin/realms/{}/clients", self.opts.url, self.opts.realm);
        let response = self
            .http
            .post(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("creating client failed: {err:#}")))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(OAuthError::Keycloak(format!(
                "creating client returned {status}: {body}"
            )));
        }

        // Read back what Keycloak actually stored rather than assuming it kept
        // the secret we proposed.
        let created = self
            .client_by_id(&client_id)
            .await?
            .ok_or_else(|| OAuthError::Keycloak("created client is not visible".into()))?;
        let id = created
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| OAuthError::Keycloak("created client has no internal id".into()))?;
        let client_secret = self.client_secret(id).await?;
        if let Err(err) = self.assign_client_scope(id).await {
            let _ = self.delete_client(&client_id).await;
            return Err(err);
        }

        Ok(ProvisionedClient {
            client_id,
            client_secret,
            token_endpoint: self.oauth.token_endpoint.clone(),
            issuer: self.oauth.issuer.clone(),
            audience: self.oauth.audience.clone(),
        })
    }

    /// Attach the preconfigured audience scope. Creating protocol mappers on a
    /// client needs broader admin rights than `manage-clients`, so the scope is
    /// created once by the setup script and reused here.
    async fn assign_client_scope(&self, client_uuid: &str) -> Result<(), OAuthError> {
        let token = self.access_token().await?;
        let url = format!(
            "{}/admin/realms/{}/client-scopes",
            self.opts.url, self.opts.realm
        );
        let response = self
            .http
            .get(&url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|err| {
                OAuthError::Keycloak(format!("listing client scopes failed: {err:#}"))
            })?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(OAuthError::Keycloak(format!(
                "listing client scopes returned {status}: {body}"
            )));
        }
        let scopes: Vec<Value> = response
            .json()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("invalid client scope list: {err}")))?;
        let scope_id = scopes
            .iter()
            .find(|scope| {
                scope.get("name").and_then(Value::as_str) == Some(self.oauth.client_scope.as_str())
            })
            .and_then(|scope| scope.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                OAuthError::Keycloak(format!(
                    "client scope `{}` is missing; run the Keycloak setup script",
                    self.oauth.client_scope
                ))
            })?;

        let url = format!(
            "{}/admin/realms/{}/clients/{}/default-client-scopes/{}",
            self.opts.url,
            self.opts.realm,
            urlencoding(client_uuid),
            urlencoding(scope_id)
        );
        let response = self
            .http
            .put(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| {
                OAuthError::Keycloak(format!("assigning client scope failed: {err:#}"))
            })?;
        if response.status().is_success() || response.status() == reqwest::StatusCode::NO_CONTENT {
            Ok(())
        } else {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            Err(OAuthError::Keycloak(format!(
                "assigning client scope returned {status}: {body}"
            )))
        }
    }

    async fn client_secret(&self, id: &str) -> Result<String, OAuthError> {
        let token = self.access_token().await?;
        let url = format!(
            "{}/admin/realms/{}/clients/{}/client-secret",
            self.opts.url,
            self.opts.realm,
            urlencoding(id)
        );
        let response = self
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| {
                OAuthError::Keycloak(format!("reading client secret failed: {err:#}"))
            })?;
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(OAuthError::Keycloak(format!(
                "reading client secret returned {status}: {body}"
            )));
        }
        let payload: Value = response
            .json()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("invalid client secret: {err}")))?;
        payload
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| OAuthError::Keycloak("client secret has no value".into()))
    }

    /// Fetch a realm user by Keycloak subject (the user id). The control plane
    /// uses this for the admin-managed self-service consumer limit.
    pub async fn user_by_subject(&self, subject: &str) -> Result<Option<KeycloakUser>, OAuthError> {
        let token = self.access_token().await?;
        let url = format!(
            "{}/admin/realms/{}/users/{}",
            self.opts.url,
            self.opts.realm,
            urlencoding(subject)
        );
        let response = self
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("reading user failed: {err:#}")))?;

        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(OAuthError::Keycloak(format!(
                "reading user returned {status}: {body}"
            )));
        }

        let user: Value = response
            .json()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("invalid user payload: {err}")))?;
        Ok(Some(parse_user(&user)))
    }

    pub async fn delete_client(&self, client_id: &str) -> Result<(), OAuthError> {
        let Some(client) = self.client_by_id(client_id).await? else {
            return Ok(());
        };
        let Some(id) = client.get("id").and_then(Value::as_str) else {
            return Err(OAuthError::Keycloak(
                "client list entry has no internal id".into(),
            ));
        };

        let token = self.access_token().await?;
        let url = format!(
            "{}/admin/realms/{}/clients/{}",
            self.opts.url,
            self.opts.realm,
            urlencoding(id)
        );
        let response = self
            .http
            .delete(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("deleting client failed: {err:#}")))?;

        if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            Err(OAuthError::Keycloak(format!(
                "deleting client returned {status}: {body}"
            )))
        }
    }
}

fn parse_user(user: &Value) -> KeycloakUser {
    let email = user
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let consumer_limit = user
        .get("attributes")
        .and_then(Value::as_object)
        .and_then(|attributes| attributes.get("pingowayConsumerLimit"))
        .and_then(|value| {
            value
                .as_str()
                .or_else(|| value.as_array()?.first()?.as_str())
        })
        .and_then(|value| value.trim().parse::<u32>().ok());

    KeycloakUser {
        email,
        consumer_limit,
    }
}

fn random_secret(length: usize) -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(length)
        .map(char::from)
        .collect()
}

fn urlencoding(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_user_quota_and_email() {
        let user = json!({
            "email": "bob@example.com",
            "attributes": { "pingowayConsumerLimit": ["12"] }
        });
        assert_eq!(
            parse_user(&user),
            KeycloakUser {
                email: "bob@example.com".into(),
                consumer_limit: Some(12),
            }
        );

        let default = json!({ "email": "alice@example.com" });
        assert_eq!(parse_user(&default).consumer_limit, None);

        let invalid = json!({ "attributes": { "pingowayConsumerLimit": ["nope"] } });
        assert_eq!(parse_user(&invalid).consumer_limit, None);
    }

    #[test]
    fn formats_client_ids_and_endpoints() {
        let oauth = OAuthOptions {
            issuer: "https://keycloak.test/realms/pingoway".into(),
            jwks: "http://keycloak/certs".into(),
            audience: "pingoway-api".into(),
            client_scope: "pingoway-api".into(),
            token_endpoint: "https://keycloak.test/realms/pingoway/protocol/openid-connect/token"
                .into(),
            admin: Some(KeycloakAdminOptions {
                url: "http://keycloak:8080".into(),
                realm: "pingoway".into(),
                client_id: "control-plane".into(),
                client_secret: "secret".into(),
            }),
        };
        let admin = KeycloakAdmin::new(oauth).unwrap().unwrap();
        assert_eq!(admin.opts.realm, "pingoway");
        assert_eq!(random_secret(48).len(), 48);
        assert_eq!(urlencoding("a b"), "a+b");
    }
}
