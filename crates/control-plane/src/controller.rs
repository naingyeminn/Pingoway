use anyhow::Context;
use chrono::Utc;
use gateway_config::compile;
use kube::api::{ListParams, Patch, PatchParams};
use tracing::{info, warn};

use crate::crd::{Gateway, GatewayStatus};
use crate::state::AppState;

/// Spawn the reconcile loop: full resync every interval, plus an immediate
/// resync whenever the publisher API says something changed.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(state.settings.reconcile_interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = state.notify.notified() => {}
            }

            if let Err(err) = reconcile(&state).await {
                tracing::error!(error = %format!("{err:#}"), "reconcile failed");
            }
        }
    });
}

async fn reconcile(state: &AppState) -> anyhow::Result<()> {
    let gateways = state.gateway_api();
    let revisions = state.revision_api();

    for gateway in gateways.list(&ListParams::default()).await?.items {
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
                        updated_at: Some(Utc::now().to_rfc3339()),
                        ..GatewayStatus::default()
                    },
                )
                .await?;
                continue;
            }
        };

        // Compilation is deterministic: the same frozen bundle, sequence and
        // timestamp must reproduce the hash recorded at publish time.
        let compiled = match compile(
            &revision.spec.bundle,
            &name,
            revision.spec.sequence,
            &revision.spec.created_at,
        ) {
            Ok(compiled) => compiled,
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
                        updated_at: Some(Utc::now().to_rfc3339()),
                        ..GatewayStatus::default()
                    },
                )
                .await?;
                continue;
            }
        };

        if compiled.hash != revision.spec.hash {
            warn!(
                gateway = %name,
                expected = %revision.spec.hash,
                actual = %compiled.hash,
                "compiled hash differs from the published revision; check compiler determinism"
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
                updated_at: Some(Utc::now().to_rfc3339()),
            },
        )
        .await?;
    }

    Ok(())
}

/// Patch status only when the meaningful fields changed, so a 2s resync does
/// not turn into a 2s write loop against the API server.
async fn set_status(
    state: &AppState,
    gateway: &Gateway,
    desired: GatewayStatus,
) -> anyhow::Result<()> {
    if same_status(gateway.status.as_ref(), &desired) {
        return Ok(());
    }

    let Some(name) = gateway.metadata.name.clone() else {
        return Ok(());
    };

    let patch = serde_json::json!({ "status": desired });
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
    })
}
