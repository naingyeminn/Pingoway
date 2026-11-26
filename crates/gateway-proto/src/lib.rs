//! Generated protobuf/gRPC bindings, shared by both planes.

pub mod v1 {
    tonic::include_proto!("pingoway.distribution.v1");
}

pub use v1::{
    distribution_client::DistributionClient, distribution_server::Distribution,
    distribution_server::DistributionServer, AckReply, AckRequest, SnapshotMessage, WatchRequest,
};
