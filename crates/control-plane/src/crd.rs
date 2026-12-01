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
    /// Per-gateway history limit. `None` uses the control-plane default; `0`
    /// means unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_limit: Option<u32>,
}

impl Default for GatewaySpec {
    fn default() -> Self {
        Self {
            bundle: SpecBundle::default(),
            active_revision: None,
            revision_limit: None,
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
    /// Highest auth generation the controller has observed.
    ///
    /// Persisted as a restart floor so snapshot generation stays monotonic even
    /// after the highest-resourceVersion catalog object is deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_generation: Option<u64>,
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
pub const CONSUMER_OWNER_LABEL: &str = "pingoway.dev/owner-sub";
pub const CONSUMER_CREATED_BY_LABEL: &str = "pingoway.dev/created-by";

/// Label key used to list revisions for a gateway.
pub const GATEWAY_LABEL: &str = "pingoway.dev/gateway";

pub fn gateway_label(gateway: &str) -> String {
    format!("{GATEWAY_LABEL}={gateway}")
}

/// A publisher-curated API product. Products group gateway routes and are what
/// developers browse and subscribe to.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug)]
#[kube(
    group = "gateway.pingoway.dev",
    version = "v1alpha1",
    kind = "ApiProduct",
    plural = "apiproducts",
    shortname = "product",
    namespaced,
    schema = "disabled"
)]
#[serde(rename_all = "camelCase")]
pub struct ApiProductSpec {
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_version")]
    pub version: String,
    /// Groups versions of the same API, for example `orders`.
    #[serde(default)]
    pub family: String,
    /// Gateway whose routes this product exposes.
    pub gateway: String,
    /// Route ids from the gateway's draft/active bundle.
    #[serde(default)]
    pub routes: Vec<String>,
    #[serde(default)]
    pub docs_url: String,
    #[serde(default)]
    pub state: ProductState,
    /// Portal discoverability. Unlisted products stay published and remain
    /// reachable by direct link; this is not an authorization boundary.
    #[serde(default)]
    pub listed: bool,
    /// Operations imported from an OpenAPI document, for developer docs.
    #[serde(default)]
    pub operations: Vec<ApiOperation>,
    /// ConfigMap holding the raw OpenAPI spec, when one was imported.
    #[serde(default)]
    pub openapi_config_map: String,
    /// blake3 hash of the imported spec.
    #[serde(default)]
    pub openapi_hash: String,
    /// Keep serving existing subscriptions, but reject new ones.
    #[serde(default)]
    pub deprecated: bool,
    /// Announced retirement date, RFC 3339 date or timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sunset_at: Option<String>,
    /// Product new consumers should migrate to.
    #[serde(default)]
    pub replacement: String,
    /// Every route generated from the spec, including routes the publisher
    /// hid from the product. This is the authoritative managed set for
    /// reimports and cleanup.
    #[serde(default)]
    pub openapi_routes: Vec<String>,
    /// Host resolved at import time, reused by reimports.
    #[serde(default)]
    pub openapi_host: String,
    /// Upstream resolved at import time, reused by reimports.
    #[serde(default)]
    pub openapi_upstream: String,
    /// Policies resolved at import time, reused by reimports.
    #[serde(default)]
    pub openapi_policies: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiOperation {
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub operation_id: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

fn default_version() -> String {
    "v1".to_string()
}

impl Default for ApiProductSpec {
    fn default() -> Self {
        Self {
            title: String::new(),
            description: String::new(),
            version: default_version(),
            family: String::new(),
            gateway: String::new(),
            routes: Vec::new(),
            docs_url: String::new(),
            state: ProductState::Draft,
            listed: false,
            operations: Vec::new(),
            openapi_config_map: String::new(),
            openapi_hash: String::new(),
            deprecated: false,
            sunset_at: None,
            replacement: String::new(),
            openapi_routes: Vec::new(),
            openapi_host: String::new(),
            openapi_upstream: String::new(),
            openapi_policies: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProductState {
    #[default]
    Draft,
    Published,
}

impl ProductState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Published => "published",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "draft" => Some(Self::Draft),
            "published" => Some(Self::Published),
            _ => None,
        }
    }
}

/// A developer's request for access to an API product.
#[derive(CustomResource, Deserialize, Serialize, Clone, Debug)]
#[kube(
    group = "gateway.pingoway.dev",
    version = "v1alpha1",
    kind = "Subscription",
    plural = "subscriptions",
    shortname = "sub",
    namespaced,
    status = "SubscriptionStatus",
    schema = "disabled"
)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionSpec {
    pub consumer: String,
    pub product: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionStatus {
    #[serde(default)]
    pub phase: SubscriptionPhase,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub decided_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubscriptionPhase {
    #[default]
    Pending,
    Approved,
    Rejected,
    Revoked,
    Cancelled,
}

impl SubscriptionPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Revoked => "revoked",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pending" => Some(Self::Pending),
            "approved" => Some(Self::Approved),
            "rejected" => Some(Self::Rejected),
            "revoked" => Some(Self::Revoked),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}
