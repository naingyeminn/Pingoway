//! The wire contract between the control plane and the data plane.
//!
//! Two shapes live here:
//!
//! * [`SpecBundle`] — what a publisher edits. Mutable, human-shaped, stored in
//!   a `Gateway` CR and frozen into `ConfigRevision` CRs at publish time.
//! * [`CompiledSnapshot`] — what a Pingora data plane consumes. Immutable,
//!   flattened, deterministically ordered, and addressed by a blake3 hash.
//!
//! The data plane never sees the spec types; it only ever loads a compiled
//! snapshot. That keeps routing logic out of the hot path and makes rollback a
//! pointer change rather than a re-derivation.

pub mod compile;
pub mod error;
pub mod snapshot;
pub mod spec;

pub use compile::{compile, compile_with_auth, compile_with_context, compile_with_credentials};
pub use error::ValidationError;
pub use snapshot::{
    CompiledCredential, CompiledGrant, CompiledOAuth, CompiledOAuthClient, CompiledPolicy,
    CompiledRoute, CompiledSnapshot, CompiledUpstream, Endpoint, SCHEMA_VERSION,
};
pub use spec::{
    EndpointSpec, LbAlgorithm, PolicyKind, PolicySpec, RouteSpec, SpecBundle, UpstreamSpec,
};

/// Domain-separation prefix signed by `pgwctl` and verified by the data plane.
pub const SNAPSHOT_SIGNING_CONTEXT: &[u8] = b"pgwctl-snapshot-v1\0";
