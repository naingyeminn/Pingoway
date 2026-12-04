use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::spec::LbAlgorithm;

/// Bumped whenever the compiled contract changes shape. A data plane refuses
/// snapshots it does not understand instead of guessing. Optional fields that
/// older data planes can safely ignore do not require a bump.
///
/// v5 adds catalog subscription grants.
/// v6 adds the OAuth token endpoint proxied by the data plane.
pub const SCHEMA_VERSION: u32 = 6;

/// The immutable artifact distributed to data planes.
///
/// Ordering is deterministic (routes sorted by specificity, maps are
/// `BTreeMap`s, credentials sorted by prefix), so the hash is a stable identity
/// for "this exact config". Gateway instance identity is carried separately
/// and excluded from the hash.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledSnapshot {
    pub schema_version: u32,
    pub gateway: String,
    /// Kubernetes UID of the Gateway object. A deleted gateway can be
    /// recreated with the same name; together with `gateway_created_at_ms`,
    /// this lets data planes accept the new instance while rejecting stale
    /// snapshots from the previous one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gateway_uid: String,
    /// Gateway creation time in Unix milliseconds.
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub gateway_created_at_ms: i64,
    pub sequence: u64,
    /// Monotonic catalog/credential generation. Lets a revocation reach data
    /// planes without creating a gateway revision, while still rejecting an
    /// older grant set from a lagging control-plane replica.
    #[serde(default)]
    pub auth_generation: u64,
    /// blake3 hex digest of the config document with `hash` emptied.
    ///
    /// Gateway instance identity is deliberately excluded so older data planes
    /// can still verify payloads that carry the new fields.
    pub hash: String,
    pub generated_at: String,
    /// Sorted most-specific-first; the data plane takes the first match.
    pub routes: Vec<CompiledRoute>,
    pub upstreams: BTreeMap<String, CompiledUpstream>,
    pub policies: BTreeMap<String, CompiledPolicy>,
    /// Hashed consumer API keys. Plaintext never enters a snapshot.
    #[serde(default)]
    pub credentials: Vec<CompiledCredential>,
    /// OAuth2 provider and client-to-consumer mapping, when configured.
    #[serde(default)]
    pub oauth: Option<CompiledOAuth>,
    /// Approved catalog subscriptions, compiled into route grants.
    #[serde(default)]
    pub grants: Vec<CompiledGrant>,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

impl CompiledSnapshot {
    /// An empty snapshot, used before the first config arrives.
    pub fn empty(gateway: impl Into<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            gateway: gateway.into(),
            gateway_uid: String::new(),
            gateway_created_at_ms: 0,
            sequence: 0,
            auth_generation: 0,
            hash: String::new(),
            generated_at: String::new(),
            routes: Vec::new(),
            upstreams: BTreeMap::new(),
            policies: BTreeMap::new(),
            credentials: Vec::new(),
            oauth: None,
            grants: Vec::new(),
        }
    }

    pub fn compute_hash(&self) -> String {
        let mut clone = self.clone();
        clone.hash.clear();
        // Instance identity orders snapshots from a recreated gateway but is
        // not part of the config hash. Clearing it also keeps the serialized
        // shape identical to snapshots from before the fields existed.
        clone.gateway_uid.clear();
        clone.gateway_created_at_ms = 0;
        let bytes = serde_json::to_vec(&clone).expect("CompiledSnapshot is always serializable");
        blake3::hash(&bytes).to_hex().to_string()
    }

    /// Fill in `hash`. Call this once, after the snapshot is fully built.
    pub fn seal(mut self) -> Self {
        self.hash = self.compute_hash();
        self
    }

    /// Stamp the Gateway instance.
    ///
    /// Instance identity is not part of the config hash; it travels with the
    /// snapshot so data planes can order a recreated gateway.
    pub fn with_gateway_instance(mut self, uid: &str, created_at_ms: i64) -> Self {
        self.gateway_uid = uid.to_string();
        self.gateway_created_at_ms = created_at_ms;
        self
    }

    /// Stamp the catalog/credential generation and re-seal.
    ///
    /// The generation is not part of the publisher spec, so the controller
    /// applies it after compiling credentials and grants.
    pub fn with_auth_generation(mut self, generation: u64) -> Self {
        if self.auth_generation != generation {
            self.auth_generation = generation;
            self.seal()
        } else {
            self
        }
    }

    /// True when `hash` matches the contents.
    pub fn verify(&self) -> bool {
        !self.hash.is_empty() && self.hash == self.compute_hash()
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("CompiledSnapshot is always serializable")
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledRoute {
    pub id: String,
    pub host: Option<String>,
    /// Static prefix (everything before the first parameter).
    pub path_prefix: String,
    /// Full path template when the route is exact or parameterised.
    #[serde(default)]
    pub path_template: Option<String>,
    /// Segment pattern. Empty for prefix routes; static strings or `{name}`.
    #[serde(default)]
    pub path_segments: Vec<String>,
    /// True when the route matches the exact path instead of a prefix.
    #[serde(default)]
    pub exact: bool,
    pub methods: Vec<String>,
    pub priority: i32,
    pub upstream: String,
    pub strip_prefix: bool,
    pub policies: Vec<String>,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledUpstream {
    pub id: String,
    pub endpoints: Vec<Endpoint>,
    pub tls: bool,
    pub lb: LbAlgorithm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub weight: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledPolicy {
    pub id: String,
    pub kind: crate::spec::PolicyKind,
    pub config: serde_json::Value,
}

/// A hashed consumer credential. The plaintext key is shown once when created
/// and never stored in a CR or snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledCredential {
    pub consumer: String,
    /// Lookup prefix baked into the key (`pk_live_<prefix>_<secret>`).
    pub prefix: String,
    /// Hex SHA-256 of the full key.
    pub hash: String,
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl CompiledSnapshot {
    pub fn find_credential(&self, prefix: &str) -> Option<&CompiledCredential> {
        // Credentials are sorted by prefix in the compiler, so the hot path is
        // a binary search instead of a linear scan.
        self.credentials
            .binary_search_by(|credential| credential.prefix.as_str().cmp(prefix))
            .ok()
            .map(|index| &self.credentials[index])
    }
}

/// OAuth2 machine-to-machine settings for this gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledOAuth {
    /// Expected `iss` claim.
    pub issuer: String,
    /// JWKS URL reachable from data planes.
    pub jwks: String,
    /// Token endpoint exposed through the data plane's `/token` route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    /// Accepted `aud` values.
    pub audiences: Vec<String>,
    /// Keycloak clients mapped to consumers, sorted by client id.
    pub clients: Vec<CompiledOAuthClient>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledOAuthClient {
    pub client_id: String,
    pub consumer: String,
}

/// A consumer's approved access to a set of routes.
///
/// Grants are built from published catalog products and approved subscriptions.
/// They are authorization only: the consumer still needs a valid API key or
/// OAuth2 token to call the route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledGrant {
    pub consumer: String,
    /// Sorted route ids. Grants are filtered to the active revision's routes.
    pub routes: Vec<String>,
}

impl CompiledSnapshot {
    /// Consumers with an approved catalog grant for `route`.
    ///
    /// Grants are sorted by consumer, so this avoids a full scan per request.
    pub fn granted_consumers(&self, route: &str) -> Vec<&str> {
        self.grants
            .iter()
            .filter(|grant| {
                grant
                    .routes
                    .binary_search_by(|id| id.as_str().cmp(route))
                    .is_ok()
            })
            .map(|grant| grant.consumer.as_str())
            .collect()
    }

    pub fn has_grant(&self, consumer: &str, route: &str) -> bool {
        self.grants.iter().any(|grant| {
            grant.consumer == consumer
                && grant
                    .routes
                    .binary_search_by(|id| id.as_str().cmp(route))
                    .is_ok()
        })
    }
}
