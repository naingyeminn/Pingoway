//! Control-plane persistence for the shared JWKS cache.

use std::collections::BTreeMap;

use anyhow::Context;
use async_trait::async_trait;
use gateway_jwks::JwksStore;
use jsonwebtoken::jwk::JwkSet;
use k8s_openapi::api::core::v1::ConfigMap;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{Api, Patch, PatchParams, PostParams};
use sha2::{Digest, Sha256};

const CACHE_KEY: &str = "jwks.json";

/// Keeps the last good key set in a ConfigMap so pod replacements survive a
/// Keycloak outage.
#[derive(Debug, Clone)]
pub struct ConfigMapStore {
    api: Api<ConfigMap>,
    name: String,
}

impl ConfigMapStore {
    pub fn new(kube: kube::Client, namespace: &str, location: &str) -> Self {
        Self {
            api: Api::namespaced(kube, namespace),
            name: cache_name(location),
        }
    }
}

#[async_trait]
impl JwksStore for ConfigMapStore {
    async fn load(&self) -> anyhow::Result<Option<JwkSet>> {
        let Some(config) = self.api.get_opt(&self.name).await? else {
            return Ok(None);
        };
        let Some(raw) = config.data.and_then(|data| data.get(CACHE_KEY).cloned()) else {
            return Ok(None);
        };
        serde_json::from_str(&raw)
            .map(Some)
            .with_context(|| format!("parsing cached JWKS from ConfigMap {}", self.name))
    }

    async fn save(&self, jwks: &JwkSet) -> anyhow::Result<()> {
        let raw = serde_json::to_string(jwks)?;
        let mut labels = BTreeMap::new();
        labels.insert("app".to_string(), "control-plane".to_string());
        labels.insert("pingoway.dev/jwks-cache".to_string(), "true".to_string());

        let config = ConfigMap {
            metadata: ObjectMeta {
                name: Some(self.name.clone()),
                labels: Some(labels),
                ..ObjectMeta::default()
            },
            data: Some(BTreeMap::from([(CACHE_KEY.to_string(), raw.clone())])),
            ..ConfigMap::default()
        };

        match self.api.create(&PostParams::default(), &config).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(response)) if response.code == 409 => {
                let patch = serde_json::json!({
                    "metadata": { "labels": { "pingoway.dev/jwks-cache": "true" } },
                    "data": { CACHE_KEY: raw },
                });
                self.api
                    .patch(&self.name, &PatchParams::default(), &Patch::Merge(&patch))
                    .await?;
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }
}

pub fn cache_name(location: &str) -> String {
    let digest = Sha256::digest(location.as_bytes());
    let hash = hex::encode(digest);
    format!("control-plane-jwks-{}", &hash[..12])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_map_name_is_stable_and_location_specific() {
        let first = cache_name("https://issuer.test/certs");
        let again = cache_name("https://issuer.test/certs");
        let other = cache_name("https://issuer.test/other");

        assert_eq!(first, again);
        assert_ne!(first, other);
        assert!(first.starts_with("control-plane-jwks-"));
        assert!(first.len() <= 63);
    }
}
