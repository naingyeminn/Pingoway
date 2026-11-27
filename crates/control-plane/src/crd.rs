use gateway_config::SpecBundle;
use kube::CustomResource;
use serde::{Deserialize, Serialize};

/// The authoring surface for one gateway (one data-plane fleet).
///
/// `spec.bundle` is the draft publishers edit. `spec.activeRevision` points at
/// the immutable `ConfigRevision` that is currently served. Publishing is a new
/// revision + a pointer move, which makes rollback trivial.
///
/// Note: these types use `schema = "disabled"` because the CRDs in
/// `deploy/crds/` are hand-maintained (they carry CEL rules and printer
/// columns). Keep the two in sync when changing the shape.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug)]
#[kube(
    group = "gateway.pingoway.dev",
    version = "v1alpha1",
    kind = "Gateway",
    plural = "gateways",
    shortname = "gw",
    namespaced,
    status = "GatewayStatus",
    schema = "disabled"
)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySpec {
    /// Draft desired state, edited in place by publishers.
    pub bundle: SpecBundle,
    /// Name of the `ConfigRevision` currently served by the data plane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_revision: Option<String>,
}

impl Default for GatewaySpec {
    fn default() -> Self {
        Self {
            bundle: SpecBundle::default(),
            active_revision: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatus {
    /// `Pending`, `Ready`, or `Invalid`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// An immutable, published desired state. One object per publish.
///
/// Immutability is enforced twice: the CRD carries a CEL rule
/// (`self == oldSelf`), and the control plane only ever creates these.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug)]
#[kube(
    group = "gateway.pingoway.dev",
    version = "v1alpha1",
    kind = "ConfigRevision",
    plural = "configrevisions",
    shortname = "rev",
    namespaced,
    schema = "disabled"
)]
#[serde(rename_all = "camelCase")]
pub struct ConfigRevisionSpec {
    /// Owning gateway name. Also present as the `pingoway.dev/gateway` label.
    pub gateway: String,
    /// Monotonic publish counter, per gateway.
    pub sequence: u64,
    /// blake3 hash of the compiled snapshot, computed at publish time.
    pub hash: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub author: String,
    pub created_at: String,
    /// The frozen spec. Compilation is deterministic, so this is enough to
    /// reproduce the exact snapshot that was served.
    pub bundle: SpecBundle,
}

/// An API consumer (an application or team) that owns credentials.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug)]
#[kube(
    group = "gateway.pingoway.dev",
    version = "v1alpha1",
    kind = "Consumer",
    plural = "consumers",
    shortname = "consumer",
    namespaced,
    schema = "disabled"
)]
#[serde(rename_all = "camelCase")]
pub struct ConsumerSpec {
    pub display_name: String,
    #[serde(default)]
    pub owner_sub: String,
    #[serde(default)]
    pub owner_email: String,
    #[serde(default)]
    pub description: String,
    /// Keycloak client id provisioned for OAuth2 client credentials.
    #[serde(default)]
    pub oauth_client_id: String,
}

/// Label keys for credentials stored in Secrets.
pub const CREDENTIAL_LABEL: &str = "pingoway.dev/credential";
pub const CREDENTIAL_CONSUMER_LABEL: &str = "pingoway.dev/consumer";
pub const CREDENTIAL_ID_LABEL: &str = "pingoway.dev/credential-id";

/// Label key used to list revisions for a gateway.
pub const GATEWAY_LABEL: &str = "pingoway.dev/gateway";

pub fn gateway_label(gateway: &str) -> String {
    format!("{GATEWAY_LABEL}={gateway}")
}
