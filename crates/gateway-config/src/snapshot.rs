use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::spec::LbAlgorithm;

/// Bumped whenever the compiled contract changes shape. A data plane refuses
/// snapshots it does not understand instead of guessing.
pub const SCHEMA_VERSION: u32 = 3;

/// The immutable artifact distributed to data planes.
///
/// Ordering is deterministic (routes sorted by specificity, maps are
/// `BTreeMap`s, credentials sorted by prefix), so the hash is a stable identity
/// for "this exact config".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledSnapshot {
    pub schema_version: u32,
    pub gateway: String,
    pub sequence: u64,
    /// blake3 hex digest of this document with `hash` emptied.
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
}

impl CompiledSnapshot {
    /// An empty snapshot, used before the first config arrives.
    pub fn empty(gateway: impl Into<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            gateway: gateway.into(),
            sequence: 0,
            hash: String::new(),
            generated_at: String::new(),
            routes: Vec::new(),
            upstreams: BTreeMap::new(),
            policies: BTreeMap::new(),
            credentials: Vec::new(),
            oauth: None,
        }
    }

    pub fn compute_hash(&self) -> String {
        let mut clone = self.clone();
        clone.hash.clear();
        let bytes = serde_json::to_vec(&clone).expect("CompiledSnapshot is always serializable");
        blake3::hash(&bytes).to_hex().to_string()
    }

    /// Fill in `hash`. Call this once, after the snapshot is fully built.
    pub fn seal(mut self) -> Self {
        self.hash = self.compute_hash();
        self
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
    pub path_prefix: String,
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
