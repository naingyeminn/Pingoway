//! Keycloak Admin API access for consumer OAuth2 clients.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Context;
use rand::distr::Alphanumeric;
use rand::RngExt;
use serde::Serialize;
use serde_json::{json, Value};

use crate::config::{KeycloakAdminOptions, OAuthOptions};

#[derive(Debug, thiserror::Error)]
pub enum OAuthError {
    #[error("OAuth2 client `{0}` already exists")]
    Exists(String),
    #[error("not found: {0}")]
    NotFound(String),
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

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AdminGroup {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AdminUser {
    pub id: String,
    pub username: String,
    pub email: String,
    pub first_name: String,
    pub last_name: String,
    pub enabled: bool,
    pub groups: Vec<AdminGroup>,
    pub consumer_limit: Option<u32>,
}

/// One page of Keycloak users plus the raw row count Keycloak returned.
///
/// `fetched` is measured before service-account users are filtered out. Cursor
/// arithmetic must use it, not `users.len()`: the filter would otherwise make
/// the next page repeat rows, or stall forever when a page is all service
/// accounts.
#[derive(Debug)]
pub struct AdminUserPage {
    pub users: Vec<AdminUser>,
    pub fetched: usize,
}

/// Keycloak Admin API access scoped to user administration.
///
/// This is deliberately a separate service account from the OAuth-client
/// provisioner: managing users and managing clients should not share a token.
pub struct KeycloakUserAdmin {
    opts: KeycloakAdminOptions,
    http: reqwest::Client,
    token: Mutex<Option<CachedToken>>,
}

impl KeycloakUserAdmin {
    pub fn new(opts: KeycloakAdminOptions) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .context("building Keycloak user admin client")?;
        Ok(Self {
            opts,
            http,
            token: Mutex::new(None),
        })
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

    fn admin_url(&self, path: &str) -> String {
        format!("{}/admin/realms/{}{}", self.opts.url, self.opts.realm, path)
    }

    async fn get_json(&self, path: &str) -> Result<Value, OAuthError> {
        let token = self.access_token().await?;
        let response = self
            .http
            .get(self.admin_url(path))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("GET {path} failed: {err:#}")))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(OAuthError::NotFound(path.to_string()));
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(OAuthError::Keycloak(format!(
                "GET {path} returned {status}: {body}"
            )));
        }
        response
            .json()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("invalid JSON from {path}: {err}")))
    }

    async fn put(&self, path: &str, body: Value) -> Result<(), OAuthError> {
        let token = self.access_token().await?;
        let response = self
            .http
            .put(self.admin_url(path))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("PUT {path} failed: {err:#}")))?;
        check_response(response, path, "PUT").await
    }

    async fn put_empty(&self, path: &str) -> Result<(), OAuthError> {
        let token = self.access_token().await?;
        let response = self
            .http
            .put(self.admin_url(path))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("PUT {path} failed: {err:#}")))?;
        check_response(response, path, "PUT").await
    }

    async fn delete(&self, path: &str) -> Result<(), OAuthError> {
        let token = self.access_token().await?;
        let response = self
            .http
            .delete(self.admin_url(path))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| OAuthError::Keycloak(format!("DELETE {path} failed: {err:#}")))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(OAuthError::Keycloak(format!(
                "DELETE {path} returned {status}: {body}"
            )));
        }
        Ok(())
    }

    pub async fn list_groups(&self) -> Result<Vec<AdminGroup>, OAuthError> {
        let payload = self.get_json("/groups?max=100").await?;
        let mut groups = Vec::new();
        flatten_groups(
            payload.as_array().map(Vec::as_slice).unwrap_or(&[]),
            &mut groups,
        );
        groups.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(groups)
    }

    pub async fn list_users(
        &self,
        search: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<AdminUserPage, OAuthError> {
        let groups = self.list_groups().await?;
        let mut memberships: HashMap<String, Vec<AdminGroup>> = HashMap::new();
        for group in &groups {
            let url = format!("/groups/{}/members?max=1000", urlencoding(&group.id));
            let payload = self.get_json(&url).await?;
            for member in payload.as_array().into_iter().flatten() {
                if let Some(id) = member.get("id").and_then(Value::as_str) {
                    memberships
                        .entry(id.to_string())
                        .or_default()
                        .push(group.clone());
                }
            }
        }

        let mut path = format!("/users?first={}&max={}", offset, limit.clamp(1, 200));
        if let Some(query) = search.filter(|query| !query.trim().is_empty()) {
            path.push_str("&search=");
            path.push_str(&urlencoding(query.trim()));
        }
        let payload = self.get_json(&path).await?;
        let fetched = payload.as_array().map(Vec::len).unwrap_or_default();

        let mut users = payload
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|user| {
                let id = user.get("id").and_then(Value::as_str)?.to_string();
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

                Some(AdminUser {
                    groups: memberships.get(&id).cloned().unwrap_or_default(),
                    id,
                    username: user
                        .get("username")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    email: user
                        .get("email")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    first_name: user
                        .get("firstName")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    last_name: user
                        .get("lastName")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    enabled: user
                        .get("enabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    consumer_limit,
                })
            })
            .collect::<Vec<_>>();
        users.sort_by(|a, b| a.username.cmp(&b.username));
        users.retain(|user| !user.username.starts_with("service-account-"));
        Ok(AdminUserPage { users, fetched })
    }

    pub async fn count_users(&self, search: Option<&str>) -> Result<u64, OAuthError> {
        let mut path = "/users/count".to_string();
        if let Some(query) = search.filter(|query| !query.trim().is_empty()) {
            path.push_str("?search=");
            path.push_str(&urlencoding(query.trim()));
        }
        let payload = self.get_json(&path).await?;
        payload
            .as_u64()
            .ok_or_else(|| OAuthError::Keycloak("user count response was not a number".into()))
    }

    /// Put the user in `target` and remove them from the other managed groups.
    /// Unrelated groups are left alone.
    pub async fn set_user_group(
        &self,
        user_id: &str,
        target: &AdminGroup,
        managed: &[AdminGroup],
    ) -> Result<(), OAuthError> {
        let current = self.current_group_ids(user_id).await?;

        for group in managed {
            if group.id != target.id && current.iter().any(|id| id == &group.id) {
                self.delete(&format!(
                    "/users/{}/groups/{}",
                    urlencoding(user_id),
                    urlencoding(&group.id)
                ))
                .await?;
            }
        }
        if !current.iter().any(|id| id == &target.id) {
            self.put_empty(&format!(
                "/users/{}/groups/{}",
                urlencoding(user_id),
                urlencoding(&target.id)
            ))
            .await?;
        }
        Ok(())
    }

    /// Remove the user from every managed group, leaving unrelated groups alone.
    pub async fn clear_user_group(
        &self,
        user_id: &str,
        managed: &[AdminGroup],
    ) -> Result<(), OAuthError> {
        let current = self.current_group_ids(user_id).await?;
        for group in managed {
            if current.iter().any(|id| id == &group.id) {
                self.delete(&format!(
                    "/users/{}/groups/{}",
                    urlencoding(user_id),
                    urlencoding(&group.id)
                ))
                .await?;
            }
        }
        Ok(())
    }

    async fn current_group_ids(&self, user_id: &str) -> Result<Vec<String>, OAuthError> {
        let payload = self
            .get_json(&format!("/users/{}/groups", urlencoding(user_id)))
            .await?;
        Ok(payload
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|group| group.get("id").and_then(Value::as_str).map(str::to_string))
            .collect())
    }

    pub async fn set_consumer_limit(
        &self,
        user_id: &str,
        limit: Option<u32>,
    ) -> Result<(), OAuthError> {
        let path = format!("/users/{}", urlencoding(user_id));
        let mut user = self.get_json(&path).await?;
        let object = user
            .as_object_mut()
            .ok_or_else(|| OAuthError::Keycloak("invalid user payload".into()))?;
        let attributes = object.entry("attributes").or_insert_with(|| json!({}));
        if !attributes.is_object() {
            *attributes = json!({});
        }
        let attributes = attributes
            .as_object_mut()
            .expect("attributes was just normalized to an object");
        match limit {
            Some(limit) => {
                attributes.insert(
                    "pingowayConsumerLimit".to_string(),
                    json!([limit.to_string()]),
                );
            }
            None => {
                attributes.remove("pingowayConsumerLimit");
            }
        }
        self.put(&path, user).await
    }

    pub async fn set_enabled(&self, user_id: &str, enabled: bool) -> Result<(), OAuthError> {
        let path = format!("/users/{}", urlencoding(user_id));
        let mut user = self.get_json(&path).await?;
        let object = user
            .as_object_mut()
            .ok_or_else(|| OAuthError::Keycloak("invalid user payload".into()))?;
        object.insert("enabled".to_string(), json!(enabled));
        self.put(&path, user).await
    }
}

async fn check_response(
    response: reqwest::Response,
    path: &str,
    method: &str,
) -> Result<(), OAuthError> {
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(OAuthError::NotFound(path.to_string()));
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(OAuthError::Keycloak(format!(
            "{method} {path} returned {status}: {body}"
        )));
    }
    Ok(())
}

fn flatten_groups(groups: &[Value], out: &mut Vec<AdminGroup>) {
    for group in groups {
        let Some(id) = group.get("id").and_then(Value::as_str) else {
            continue;
        };
        let name = group
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let path = group
            .get("path")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("/{name}"));
        out.push(AdminGroup {
            id: id.to_string(),
            name,
            path,
        });
        if let Some(children) = group.get("subGroups").and_then(Value::as_array) {
            flatten_groups(children, out);
        }
    }
}

fn random_secret(length: usize) -> String {
    rand::rng()
        .sample_iter(Alphanumeric)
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
    fn flattens_nested_groups() {
        let payload = json!([
            {
                "id": "1",
                "name": "developers",
                "path": "/developers",
                "subGroups": [
                    { "id": "2", "name": "backend", "path": "/developers/backend" }
                ]
            }
        ]);
        let mut groups = Vec::new();
        flatten_groups(payload.as_array().unwrap(), &mut groups);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[1].path, "/developers/backend");
    }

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
