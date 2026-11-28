//! Lease-based leader election.
//!
//! Every replica compiles and serves snapshots. Only the leader writes gateway
//! status, keeping status patches serialized without making the whole control
//! plane active-passive.

use std::sync::atomic::Ordering;
use std::time::Duration;

use k8s_openapi::api::coordination::v1::{Lease, LeaseSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{MicroTime, ObjectMeta};
use k8s_openapi::jiff::Timestamp;
use kube::api::{Api, PostParams};
use tracing::{info, warn};

use crate::state::AppState;

const LEASE_DURATION_SECS: i32 = 15;
const RENEW_INTERVAL: Duration = Duration::from_secs(3);

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let identity = std::env::var("PINGOWAY_NODE_ID")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "control-plane".to_string());
        let lease_name = std::env::var("PINGOWAY_LEASE_NAME")
            .unwrap_or_else(|_| "pingoway-control-plane".into());
        let api: Api<Lease> = Api::namespaced(state.kube.clone(), &state.settings.namespace);

        loop {
            match tick(&api, &lease_name, &identity).await {
                Ok(leader) => {
                    let was = state.is_leader();
                    state.leader.store(leader, Ordering::Relaxed);
                    if leader && !was {
                        info!(lease = %lease_name, identity = %identity, "became leader");
                    } else if !leader && was {
                        warn!(lease = %lease_name, identity = %identity, "lost leadership");
                    }
                }
                Err(err) => {
                    state.leader.store(false, Ordering::Relaxed);
                    warn!(error = %format!("{err:#}"), "leader election tick failed");
                }
            }
            tokio::time::sleep(RENEW_INTERVAL).await;
        }
    });
}

async fn tick(api: &Api<Lease>, name: &str, identity: &str) -> anyhow::Result<bool> {
    match api.get_opt(name).await? {
        None => {
            let now = Timestamp::now();
            let spec = LeaseSpec {
                holder_identity: Some(identity.to_string()),
                lease_duration_seconds: Some(LEASE_DURATION_SECS),
                acquire_time: Some(MicroTime(now)),
                renew_time: Some(MicroTime(now)),
                lease_transitions: Some(0),
                ..LeaseSpec::default()
            };
            let created = Lease {
                metadata: ObjectMeta {
                    name: Some(name.to_string()),
                    ..ObjectMeta::default()
                },
                spec: Some(spec),
            };
            match api.create(&PostParams::default(), &created).await {
                Ok(_) => Ok(true),
                Err(kube::Error::Api(response)) if response.code == 409 => Ok(false),
                Err(err) => Err(err.into()),
            }
        }
        Some(mut lease) => {
            let now = Timestamp::now();
            let current = lease.spec.as_ref();
            let holder = current.and_then(|spec| spec.holder_identity.as_deref());
            let duration = current
                .and_then(|spec| spec.lease_duration_seconds)
                .unwrap_or(LEASE_DURATION_SECS);
            let expired = current
                .and_then(|spec| spec.renew_time.as_ref())
                .map(|time| time.0.as_second() + i64::from(duration) < now.as_second())
                .unwrap_or(true);

            if holder != Some(identity) && !expired {
                return Ok(false);
            }

            let acquiring = holder != Some(identity);
            let transitions =
                current.and_then(|spec| spec.lease_transitions).unwrap_or(0) + i32::from(acquiring);
            let base = lease.spec.take().unwrap_or_default();
            lease.spec = Some(LeaseSpec {
                holder_identity: Some(identity.to_string()),
                lease_duration_seconds: Some(LEASE_DURATION_SECS),
                acquire_time: if acquiring {
                    Some(MicroTime(now))
                } else {
                    base.acquire_time
                },
                renew_time: Some(MicroTime(now)),
                lease_transitions: Some(transitions),
                ..base
            });

            match api.replace(name, &PostParams::default(), &lease).await {
                Ok(_) => Ok(true),
                Err(kube::Error::Api(response)) if response.code == 409 => Ok(false),
                Err(err) => Err(err.into()),
            }
        }
    }
}
