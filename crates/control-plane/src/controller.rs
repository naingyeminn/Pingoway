use std::collections::BTreeSet;
use std::fmt::Debug;
use std::time::{Duration, Instant};

use anyhow::Context;
use chrono::Utc;
use gateway_config::{compile_with_context, CompiledCredential, CompiledOAuth};
use k8s_openapi::api::core::v1::Secret;
use kube::api::{ListParams, Patch, PatchParams};
use kube::runtime::watcher;
use kube::{Api, Resource};
use serde::de::DeserializeOwned;
use tokio_stream::StreamExt;
use tracing::{info, warn};

use crate::catalog::max_resource_version;
use crate::crd::{Gateway, GatewayStatus, CREDENTIAL_LABEL};
use crate::state::AppState;

/// Spawn the reconcile loop.
///
/// Kubernetes watches drive reconciliation. A periodic full resync remains as
/// a safety net for missed events and for state that is expensive to watch.
pub fn spawn(state: AppState) {
    spawn_watchers(&state);

    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(state.settings.reconcile_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            let trigger = tokio::select! {
                _ = ticker.tick() => "resync",
                _ = state.notify.notified() => "event",
            };

            // Coalesce startup/churn bursts (watchers emit one event per object).
            if trigger == "event" {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }

            state.reconcile_started(trigger);
            let started = Instant::now();
            let result = reconcile(&state).await;
            let duration_ms = started.elapsed().as_millis() as u64;

            match result {
                Ok(()) => {
                    state.reconcile_finished(duration_ms, None);
                    if duration_ms >= 1000 {
                        warn!(duration_ms, "slow reconcile");
                    }
                }
                Err(err) => {
                    let message = format!("{err:#}");
                    state.reconcile_finished(duration_ms, Some(message.clone()));
                    tracing::error!(error = %message, duration_ms, "reconcile failed");
                }
            }
        }
    });
}

fn spawn_watchers(state: &AppState) {
    watch(state.clone(), state.gateway_api(), None);
    watch(state.clone(), state.revision_api(), None);
    watch(state.clone(), state.consumer_api(), None);
    watch(state.clone(), state.product_api(), None);
    watch(state.clone(), state.subscription_api(), None);

    let secrets: Api<Secret> = Api::namespaced(state.kube.clone(), &state.settings.namespace);
    watch(
        state.clone(),
        secrets,
        Some(format!("{CREDENTIAL_LABEL}=true")),
    );
}

fn watch<K>(state: AppState, api: Api<K>, label: Option<String>)
where
    K: Resource<DynamicType = ()> + Clone + DeserializeOwned + Debug + Send + 'static,
{
    tokio::spawn(async move {
        loop {
            let mut config = watcher::Config::default();
            if let Some(label) = label.as_deref() {
                config = config.labels(label);
            }

            let stream = watcher(api.clone(), config);
            tokio::pin!(stream);
            while let Some(event) = stream.next().await {
                match event {
                    Ok(_) => state.trigger_reconcile(),
                    Err(err) => {
                        // Do not reconcile on every error: a bad watch would
                        // otherwise turn into a retry loop. The periodic resync
                        // remains the safety net.
                        warn!(error = %format!("{err:#}"), "resource watch failed");
                    }
                }
            }

            warn!("resource watch ended; reconnecting");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

async fn reconcile(state: &AppState) -> anyhow::Result<()> {
    let gateways = state.gateway_api();
    let revisions = state.revision_api();
    refresh_catalog(state).await;
    // Abort rather than compile with empty auth inputs: a transient API-server
    // failure must not revoke every credential on the fleet. The previous
    // snapshot stays in place until a later reconcile succeeds.
    let (credentials, credential_generation) = load_credentials(state)
        .await
        .context("could not load consumer credentials")?;
    let (oauth, oauth_generation) = match state
        .oauth_provider()
        .await
        .context("could not load OAuth provider mapping")?
    {
        Some((oauth, generation)) => (Some(oauth), generation),
        None => (None, 0),
    };

    let gateway_list = gateways.list(&ListParams::default()).await?;
    // The elected leader persists the high-water mark in Gateway status. Seed
    // it once, before compiling, so a restart cannot lower the generation after
    // the highest-resourceVersion object was deleted while the controller was
    // down. Later passes use this process's own high-water mark.
    let (status_generation, bootstrap_generation) = auth_generation_floor(&gateway_list.items);
    state
        .catalog
        .seed_auth_generation(status_generation.max(bootstrap_generation));

    let input_hash = auth_input_hash(
        &state.catalog.auth_signature(),
        &credentials,
        oauth.as_ref(),
    );
    let auth_generation = state.catalog.advance_auth_generation(
        state
            .catalog
            .auth_generation()
            .max(credential_generation)
            .max(oauth_generation),
        &input_hash,
    );

    tracing::debug!(
        credentials = credential_generation,
        oauth = oauth_generation,
        status = status_generation,
        bootstrap = bootstrap_generation,
        auth_generation,
        inputs = %input_hash,
        "snapshot auth generation"
    );

    for gateway in gateway_list.items {
        let Some(name) = gateway.metadata.name.clone() else {
            continue;
        };

        let Some(active) = gateway.spec.active_revision.clone() else {
            set_status(
                state,
                &gateway,
                GatewayStatus {
                    phase: "Pending".to_string(),
                    message: Some("no revision published yet".to_string()),
                    auth_generation: Some(auth_generation),
                    updated_at: Some(Utc::now().to_rfc3339()),
                    ..GatewayStatus::default()
                },
            )
            .await?;
            continue;
        };

        let revision = match revisions.get(&active).await {
            Ok(revision) => revision,
            Err(err) => {
                warn!(gateway = %name, revision = %active, error = %err, "active revision is missing");
                set_status(
                    state,
                    &gateway,
                    GatewayStatus {
                        phase: "Invalid".to_string(),
                        observed_revision: Some(active),
                        message: Some("active revision was not found".to_string()),
                        auth_generation: Some(auth_generation),
                        updated_at: Some(Utc::now().to_rfc3339()),
                        ..GatewayStatus::default()
                    },
                )
                .await?;
                continue;
            }
        };

        // Compilation is deterministic for the spec; the snapshot also carries
        // current credentials, so its hash can legitimately differ from the
        // revision hash when keys are added or revoked.
        let route_ids: BTreeSet<String> = revision
            .spec
            .bundle
            .routes
            .iter()
            .map(|route| route.id.clone())
            .collect();
        let grants = state.catalog.grants_for(&name, &route_ids);
        let gateway_uid = gateway.metadata.uid.clone().unwrap_or_default();
        let gateway_created_at_ms = gateway
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|time| time.0.as_millisecond())
            .unwrap_or(0);
        let compiled = match compile_with_context(
            &revision.spec.bundle,
            &name,
            revision.spec.sequence,
            &revision.spec.created_at,
            &credentials,
            oauth.clone(),
            &grants,
        ) {
            Ok(compiled) => compiled
                .with_gateway_instance(&gateway_uid, gateway_created_at_ms)
                .with_auth_generation(auth_generation),
            Err(errors) => {
                let message = errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ");
                set_status(
                    state,
                    &gateway,
                    GatewayStatus {
                        phase: "Invalid".to_string(),
                        observed_revision: Some(active),
                        message: Some(message),
                        auth_generation: Some(auth_generation),
                        updated_at: Some(Utc::now().to_rfc3339()),
                        ..GatewayStatus::default()
                    },
                )
                .await?;
                continue;
            }
        };

        if compiled.hash != revision.spec.hash {
            tracing::debug!(
                gateway = %name,
                revision_hash = %revision.spec.hash,
                snapshot_hash = %compiled.hash,
                "snapshot hash includes credentials"
            );
        }

        let current = state.registry.current(&name);
        let already_current = current
            .as_ref()
            .is_some_and(|snapshot| snapshot.hash == compiled.hash);

        if !already_current {
            state.registry.publish(
                &name,
                gateway_proto::SnapshotMessage {
                    gateway: name.clone(),
                    sequence: compiled.sequence,
                    hash: compiled.hash.clone(),
                    generated_at: compiled.generated_at.clone(),
                    payload: compiled.to_bytes(),
                },
            );
            info!(
                gateway = %name,
                sequence = compiled.sequence,
                hash = %compiled.hash,
                routes = compiled.routes.len(),
                upstreams = compiled.upstreams.len(),
                grants = compiled.grants.len(),
                "snapshot published to data plane fleet"
            );
        }

        set_status(
            state,
            &gateway,
            GatewayStatus {
                phase: "Ready".to_string(),
                observed_revision: Some(active),
                sequence: Some(compiled.sequence),
                snapshot_hash: Some(compiled.hash),
                message: None,
                auth_generation: Some(auth_generation),
                updated_at: Some(Utc::now().to_rfc3339()),
            },
        )
        .await?;
    }

    Ok(())
}

/// Rebuild the in-memory catalog index from the CRs.
///
/// This is the only place catalog reads touch the API server. Watch events and
/// the periodic resync call it; portal reads are served by [`AppState::catalog`].
async fn refresh_catalog(state: &AppState) {
    let (products, product_generation) = match state
        .product_api()
        .list(&ListParams::default())
        .await
    {
        Ok(list) => {
            let generation = max_resource_version(&list.items);
            (list.items, generation)
        }
        Err(err) => {
            warn!(error = %err, "could not list API products; keeping the current catalog index");
            return;
        }
    };
    let (subscriptions, subscription_generation) =
        match state.subscription_api().list(&ListParams::default()).await {
            Ok(list) => {
                let generation = max_resource_version(&list.items);
                (list.items, generation)
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "could not list subscriptions; keeping the current catalog index"
                );
                return;
            }
        };

    let generation = product_generation.max(subscription_generation);
    let previous = state.catalog.generation();
    state
        .catalog
        .replace_with_generation(products, subscriptions, generation);
    tracing::debug!(
        generation = state.catalog.generation(),
        auth_generation = state.catalog.auth_generation(),
        previous,
        "catalog index refreshed"
    );
}

/// Patch status only when the meaningful fields changed, so a 2s resync does
/// not turn into a 2s write loop against the API server.
async fn set_status(
    state: &AppState,
    gateway: &Gateway,
    desired: GatewayStatus,
) -> anyhow::Result<()> {
    // Status is the only shared write in the reconcile loop; serialize it
    // through the elected leader while every replica keeps compiling.
    if !state.is_leader() {
        return Ok(());
    }
    if same_status(gateway.status.as_ref(), &desired) {
        return Ok(());
    }

    let Some(name) = gateway.metadata.name.clone() else {
        return Ok(());
    };

    // Merge patches cannot remove fields by omission, so explicitly null the
    // ones this status no longer carries (otherwise "no revision published yet"
    // sticks after the gateway becomes Ready).
    let mut status = serde_json::to_value(&desired).context("serializing gateway status")?;
    if let Some(map) = status.as_object_mut() {
        for key in [
            "observedRevision",
            "sequence",
            "snapshotHash",
            "message",
            "authGeneration",
        ] {
            if !map.contains_key(key) {
                map.insert(key.to_string(), serde_json::Value::Null);
            }
        }
    }
    let patch = serde_json::json!({ "status": status });
    state
        .gateway_api()
        .patch_status(&name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .with_context(|| format!("patching status for gateway `{name}`"))?;

    Ok(())
}

fn same_status(current: Option<&GatewayStatus>, desired: &GatewayStatus) -> bool {
    current.is_some_and(|current| {
        current.phase == desired.phase
            && current.observed_revision == desired.observed_revision
            && current.sequence == desired.sequence
            && current.snapshot_hash == desired.snapshot_hash
            && current.message == desired.message
            && current.auth_generation == desired.auth_generation
    })
}

/// Highest auth generation persisted across all gateways.
fn status_auth_generation(gateways: &[Gateway]) -> u64 {
    gateways
        .iter()
        .filter_map(|gateway| gateway.status.as_ref()?.auth_generation)
        .max()
        .unwrap_or(0)
}

/// `(persisted status floor, one-time upgrade bootstrap)`.
///
/// Status is authoritative once present. Older statuses carry no floor, so on
/// the first reconcile after an upgrade fall back to the highest Gateway
/// resourceVersion. That is a global etcd version, at least as high as any
/// collection version the old controller used, so an in-flight data plane will
/// not reject the new snapshot as stale.
fn auth_generation_floor(gateways: &[Gateway]) -> (u64, u64) {
    let status = status_auth_generation(gateways);
    if status > 0 {
        (status, 0)
    } else {
        (0, max_resource_version(gateways))
    }
}

/// Stable hash of every input that affects authorization.
fn auth_input_hash(
    catalog: &str,
    credentials: &[CompiledCredential],
    oauth: Option<&CompiledOAuth>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(catalog.as_bytes());
    hasher.update(b"\n");
    // These plain structs always serialize.
    if let Ok(bytes) = serde_json::to_vec(credentials) {
        hasher.update(&bytes);
    }
    hasher.update(b"\n");
    if let Some(oauth) = oauth {
        if let Ok(bytes) = serde_json::to_vec(oauth) {
            hasher.update(&bytes);
        }
    }
    hasher.finalize().to_hex().to_string()
}

/// Read hashed credentials from labelled Secrets. Plaintext keys never reach
/// a CR or a snapshot.
async fn load_credentials(state: &AppState) -> anyhow::Result<(Vec<CompiledCredential>, u64)> {
    let secrets: Api<Secret> = Api::namespaced(state.kube.clone(), &state.settings.namespace);
    let list = secrets
        .list(&ListParams::default().labels(&format!("{CREDENTIAL_LABEL}=true")))
        .await?;
    let generation = max_resource_version(&list.items);

    let mut credentials = Vec::new();
    for secret in list.items {
        let Some(data) = secret.data else {
            continue;
        };
        let text = |key: &str| {
            data.get(key)
                .and_then(|value| String::from_utf8(value.0.clone()).ok())
        };

        let (Some(consumer), Some(prefix), Some(hash)) =
            (text("consumer"), text("prefix"), text("hash"))
        else {
            warn!(
                secret = ?secret.metadata.name,
                "skipping malformed credential secret"
            );
            continue;
        };

        let scopes = text("scopes")
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default();

        credentials.push(CompiledCredential {
            consumer,
            prefix,
            hash,
            scopes,
        });
    }

    // Consistent ordering keeps snapshots stable across reconciles.
    credentials.sort_by(|a, b| a.prefix.cmp(&b.prefix));
    credentials.dedup_by(|a, b| a.prefix == b.prefix);
    Ok((credentials, generation))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crd::GatewaySpec;
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

    fn gateway(name: &str, auth_generation: Option<u64>) -> Gateway {
        Gateway {
            metadata: ObjectMeta {
                name: Some(name.into()),
                ..ObjectMeta::default()
            },
            spec: GatewaySpec::default(),
            status: auth_generation.map(|auth_generation| GatewayStatus {
                phase: "Ready".into(),
                auth_generation: Some(auth_generation),
                ..GatewayStatus::default()
            }),
        }
    }

    #[test]
    fn status_auth_generation_takes_the_maximum() {
        assert_eq!(status_auth_generation(&[]), 0);
        assert_eq!(
            status_auth_generation(&[
                gateway("a", None),
                gateway("b", Some(10)),
                gateway("c", Some(7)),
            ]),
            10
        );
    }

    #[test]
    fn auth_generation_floor_bootstraps_from_gateway_versions_on_upgrade() {
        let mut old = gateway("edge", None);
        old.metadata.resource_version = Some("4200".into());
        assert_eq!(auth_generation_floor(&[old.clone()]), (0, 4200));

        // Once a status floor exists, ignore later Gateway resourceVersion
        // churn and keep reading the persisted value.
        let mut promoted = gateway("edge", Some(900));
        promoted.metadata.resource_version = Some("9999".into());
        assert_eq!(auth_generation_floor(&[promoted]), (900, 0));
    }

    #[test]
    fn auth_input_hash_changes_with_credentials_or_oauth() {
        let credential = CompiledCredential {
            consumer: "acme".into(),
            prefix: "pk_live".into(),
            hash: "abc".into(),
            scopes: Vec::new(),
        };
        let base = auth_input_hash("catalog", std::slice::from_ref(&credential), None);
        assert_eq!(
            base,
            auth_input_hash("catalog", std::slice::from_ref(&credential), None)
        );
        assert_ne!(base, auth_input_hash("catalog", &[], None));

        let oauth = CompiledOAuth {
            issuer: "https://issuer".into(),
            jwks: "https://issuer/jwks".into(),
            token_endpoint: None,
            audiences: vec!["api".into()],
            clients: Vec::new(),
        };
        assert_ne!(
            base,
            auth_input_hash("catalog", &[credential], Some(&oauth))
        );
    }

    #[test]
    fn same_status_compares_auth_generation_but_not_updated_at() {
        let base = GatewayStatus {
            phase: "Ready".into(),
            auth_generation: Some(5),
            updated_at: Some("first".into()),
            ..GatewayStatus::default()
        };
        assert!(same_status(Some(&base), &base.clone()));

        let newer_generation = GatewayStatus {
            auth_generation: Some(6),
            ..base.clone()
        };
        assert!(!same_status(Some(&base), &newer_generation));

        // A resync may recompute the timestamp; that alone must not write.
        let rechecked = GatewayStatus {
            updated_at: Some("second".into()),
            ..base.clone()
        };
        assert!(same_status(Some(&base), &rechecked));
    }
}
