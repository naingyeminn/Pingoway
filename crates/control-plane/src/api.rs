use std::collections::BTreeMap;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use gateway_config::{compile_with_auth, CompiledSnapshot, SpecBundle};
use k8s_openapi::api::core::v1::Secret;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use k8s_openapi::ByteString;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use rand::distributions::Alphanumeric;
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::auth::{Auth, Role};
use crate::crd::{
    gateway_label, ConfigRevision, ConfigRevisionSpec, Consumer, ConsumerSpec, Gateway,
    GatewaySpec, GatewayStatus, CREDENTIAL_CONSUMER_LABEL, CREDENTIAL_ID_LABEL, CREDENTIAL_LABEL,
    GATEWAY_LABEL,
};
use crate::error::ApiError;
use crate::state::AppState;

pub async fn serve(state: AppState) -> anyhow::Result<()> {
    let api = Router::new()
        .route("/v1/whoami", get(whoami))
        .route("/v1/status", get(status))
        .route(
            "/v1/namespaces/{ns}/gateways",
            get(list_gateways).post(create_gateway),
        )
        .route("/v1/namespaces/{ns}/gateways/{gw}", get(get_gateway))
        .route("/v1/namespaces/{ns}/gateways/{gw}/draft", put(put_draft))
        .route(
            "/v1/namespaces/{ns}/gateways/{gw}/validate",
            post(validate_bundle),
        )
        .route("/v1/namespaces/{ns}/gateways/{gw}/publish", post(publish))
        .route(
            "/v1/namespaces/{ns}/gateways/{gw}/revisions",
            get(list_revisions),
        )
        .route(
            "/v1/namespaces/{ns}/gateways/{gw}/rollback/{revision}",
            post(rollback),
        )
        .route("/v1/namespaces/{ns}/gateways/{gw}/snapshot", get(snapshot))
        .route(
            "/v1/namespaces/{ns}/gateways/{gw}/validate-upstream",
            post(validate_upstream),
        )
        .route(
            "/v1/namespaces/{ns}/consumers",
            get(list_consumers).post(create_consumer),
        )
        .route(
            "/v1/namespaces/{ns}/consumers/{consumer}",
            get(get_consumer)
                .patch(update_consumer)
                .delete(delete_consumer),
        )
        .route(
            "/v1/namespaces/{ns}/consumers/{consumer}/keys",
            post(create_consumer_key),
        )
        .route(
            "/v1/namespaces/{ns}/consumers/{consumer}/oauth-client",
            post(create_oauth_client).delete(delete_oauth_client),
        )
        .route(
            "/v1/namespaces/{ns}/consumers/{consumer}/keys/{key_id}",
            delete(revoke_consumer_key),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_token,
        ));

    let me = Router::new()
        .route("/v1/me/consumers", get(me_list_consumers))
        .route("/v1/me/consumers/{consumer}", get(me_get_consumer))
        .route(
            "/v1/me/consumers/{consumer}/keys",
            post(me_create_consumer_key),
        )
        .route(
            "/v1/me/consumers/{consumer}/keys/{key_id}",
            delete(me_revoke_consumer_key),
        )
        .route(
            "/v1/me/consumers/{consumer}/oauth-client",
            post(me_create_oauth_client).delete(me_delete_oauth_client),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_consumer_token,
        ));

    let public = Router::new()
        .route("/auth/publisher/login", get(crate::bff::login))
        .route("/auth/publisher/callback", get(crate::bff::callback))
        .route(
            "/auth/publisher/logout",
            get(crate::bff::logout).post(crate::bff::logout),
        )
        .route("/auth/publisher/session", get(crate::bff::session))
        .route("/auth/consumer/login", get(crate::bff::consumer_login))
        .route(
            "/auth/consumer/callback",
            get(crate::bff::consumer_callback),
        )
        .route(
            "/auth/consumer/logout",
            get(crate::bff::consumer_logout).post(crate::bff::consumer_logout),
        )
        .route("/auth/consumer/session", get(crate::bff::consumer_session))
        .route("/auth/callback", get(crate::bff::callback))
        .route(
            "/auth/logout",
            get(crate::bff::logout).post(crate::bff::logout),
        )
        .route("/auth/session", get(crate::bff::session));

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .merge(public)
        .merge(api)
        .merge(me)
        // MVP: the portal dev server runs on another origin. Restrict this in
        // production to the portal's real origin.
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .layer(TraceLayer::new_for_http())
        .with_state(state.clone());

    let addr = state.settings.http_addr;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "publisher API listening");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn healthz() -> &'static str {
    "ok"
}

/// Readiness tells operators whether auth dependencies are healthy without
/// taking the API out of service: static tokens and the last snapshot still
/// work while Keycloak is down.
async fn readyz(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    let reconcile = state.reconcile_status();
    let oidc = state.authenticator.jwks_status();
    let bff = state.bff.as_ref().map(|bff| bff.jwks_status());

    let oidc_missing =
        state.settings.oidc.is_some() && oidc.as_ref().is_none_or(|status| !status.available());
    let bff_missing =
        state.settings.bff.is_some() && bff.as_ref().is_none_or(|status| !status.available());
    let stale = oidc.as_ref().is_some_and(|status| status.degraded())
        || bff.as_ref().is_some_and(|status| status.degraded());
    let degraded = oidc_missing || bff_missing || stale;

    let starting = reconcile.successes == 0;
    let code = if starting {
        StatusCode::SERVICE_UNAVAILABLE
    } else if state.settings.require_jwks && (oidc_missing || bff_missing) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };

    (
        code,
        Json(json!({
            "status": if starting { "starting" } else if degraded { "degraded" } else { "ok" },
            "reconcile": reconcile,
            "auth": {
                "mode": state.authenticator.mode(),
                "staticTokens": state.authenticator.has_static_tokens(),
                "oidc": oidc,
                "bff": bff,
            }
        })),
    )
}

async fn status(State(state): State<AppState>, auth: Auth) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Viewer)?;

    Ok(Json(json!({
        "namespace": state.settings.namespace,
        "authMode": state.authenticator.mode(),
        "staticTokens": state.authenticator.has_static_tokens(),
        "requireJwks": state.settings.require_jwks,
        "snapshotSchema": gateway_config::SCHEMA_VERSION,
        "reconcileSecs": state.settings.reconcile_interval.as_secs(),
        "reconcile": state.reconcile_status(),
        "jwks": {
            "refreshSecs": state.settings.jwks.refresh.as_secs(),
            "retryMaxSecs": state.settings.jwks.retry_max.as_secs(),
            "timeoutSecs": state.settings.jwks.timeout.as_secs(),
            "cache": match state.settings.jwks_cache {
                crate::config::JwksCacheMode::ConfigMap => "configmap",
                crate::config::JwksCacheMode::None => "none",
            },
        },
        "oidc": state.authenticator.jwks_status(),
        "bff": state.bff.as_ref().map(|bff| bff.jwks_status()),
        "oauth": state.settings.oauth.as_ref().map(|oauth| json!({
            "issuer": oauth.issuer,
            "audience": oauth.audience,
            "provisioning": state.keycloak.is_some(),
        })),
    })))
}

/// Lets the portal render identity and gate actions on role.
async fn whoami(State(state): State<AppState>, auth: Auth) -> Json<Value> {
    Json(json!({
        "name": auth.0.name,
        "subject": auth.0.subject,
        "roles": auth.0.roles.iter().map(|role| role.as_str()).collect::<Vec<_>>(),
        "via": auth.0.via.as_str(),
        "mode": state.authenticator.mode(),
    }))
}

// ---------------------------------------------------------------------------
// Gateways
// ---------------------------------------------------------------------------

async fn list_gateways(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;
    let list = state.gateway_api().list(&ListParams::default()).await?;
    let items: Vec<Value> = list.items.iter().map(gateway_summary).collect();
    Ok(Json(json!({ "items": items })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateGatewayRequest {
    name: String,
    #[serde(default)]
    bundle: SpecBundle,
}

async fn compile_for_validation(
    state: &AppState,
    bundle: &SpecBundle,
    gateway: &str,
    sequence: u64,
    generated_at: &str,
) -> Result<CompiledSnapshot, ApiError> {
    let oauth = state.oauth_provider().await;
    compile_with_auth(bundle, gateway, sequence, generated_at, &[], oauth)
        .map_err(ApiError::validation)
}

async fn create_gateway(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
    Json(body): Json<CreateGatewayRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    if body.name.trim().is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }

    // Fail early instead of creating a CR that can never be published.
    compile_for_validation(
        &state,
        &body.bundle,
        &body.name,
        0,
        &Utc::now().to_rfc3339(),
    )
    .await?;

    let gateway = Gateway {
        metadata: ObjectMeta {
            name: Some(body.name.clone()),
            ..ObjectMeta::default()
        },
        spec: GatewaySpec {
            bundle: body.bundle,
            active_revision: None,
        },
        status: None,
    };

    let created = state
        .gateway_api()
        .create(&PostParams::default(), &gateway)
        .await?;

    tracing::info!(
        target: "audit",
        action = "gateway.create",
        actor = %auth.0.name,
        roles = %auth.0.roles_csv(),
        gateway = %body.name,
        "gateway created"
    );
    Ok((StatusCode::CREATED, Json(gateway_summary(&created))))
}

async fn get_gateway(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;
    let gateway = state.gateway_api().get(&gw).await?;
    let revisions = list_revisions_for(&state, &gw).await?;

    Ok(Json(json!({
        "gateway": gateway_summary(&gateway),
        "bundle": gateway.spec.bundle,
        "revisions": revisions.iter().map(revision_summary).collect::<Vec<_>>(),
    })))
}

// ---------------------------------------------------------------------------
// Draft + validation
// ---------------------------------------------------------------------------

async fn put_draft(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
    Json(bundle): Json<SpecBundle>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Editor)?;
    // Compile first: a draft that cannot compile is not worth persisting, and
    // the publisher gets the full error list in one round trip.
    let preview = compile_for_validation(&state, &bundle, &gw, 0, &Utc::now().to_rfc3339()).await?;

    let patch = json!({ "spec": { "bundle": bundle } });
    let updated = state
        .gateway_api()
        .patch(&gw, &PatchParams::default(), &Patch::Merge(&patch))
        .await?;

    tracing::info!(
        target: "audit",
        action = "draft.save",
        actor = %auth.0.name,
        roles = %auth.0.roles_csv(),
        gateway = %gw,
        routes = preview.routes.len(),
        "draft saved"
    );

    Ok(Json(json!({
        "saved": true,
        "published": false,
        "gateway": gateway_summary(&updated),
        "summary": snapshot_summary(&preview),
    })))
}

async fn validate_bundle(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
    Json(bundle): Json<SpecBundle>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Editor)?;
    let compiled =
        compile_for_validation(&state, &bundle, &gw, 0, &Utc::now().to_rfc3339()).await?;

    Ok(Json(json!({
        "valid": true,
        "summary": snapshot_summary(&compiled),
    })))
}

// ---------------------------------------------------------------------------
// Publish, revisions, rollback
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublishRequest {
    #[serde(default)]
    message: String,
}

async fn patch_active_revision(
    state: &AppState,
    gateway: &str,
    revision: &str,
) -> Result<(), ApiError> {
    for _ in 0..8 {
        let current = state.gateway_api().get(gateway).await?;
        let patch = json!({
            "metadata": { "resourceVersion": current.metadata.resource_version },
            "spec": { "activeRevision": revision }
        });
        match state
            .gateway_api()
            .patch(gateway, &PatchParams::default(), &Patch::Merge(&patch))
            .await
        {
            Ok(_) => return Ok(()),
            Err(kube::Error::Api(response)) if response.code == 409 => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "publish_conflict",
        "could not update the active revision after repeated conflicts",
    ))
}

async fn publish(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
    body: Option<Json<PublishRequest>>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;
    let body = body.map(|Json(body)| body).unwrap_or_default();

    for _ in 0..8 {
        let gateway = state.gateway_api().get(&gw).await?;
        let revisions = list_revisions_for(&state, &gw).await?;
        let sequence = revisions
            .first()
            .map(|revision| revision.spec.sequence + 1)
            .unwrap_or(1);

        let now = Utc::now().to_rfc3339();
        let compiled =
            compile_for_validation(&state, &gateway.spec.bundle, &gw, sequence, &now).await?;

        let revision_name = format!("{gw}-{sequence:06}");
        let mut labels = BTreeMap::new();
        labels.insert(GATEWAY_LABEL.to_string(), gw.clone());
        labels.insert("pingoway.dev/publisher".to_string(), auth.0.name.clone());

        let revision = ConfigRevision {
            metadata: ObjectMeta {
                name: Some(revision_name.clone()),
                labels: Some(labels),
                ..ObjectMeta::default()
            },
            spec: ConfigRevisionSpec {
                gateway: gw.clone(),
                sequence,
                hash: compiled.hash.clone(),
                message: body.message.clone(),
                author: auth.0.name.clone(),
                created_at: now,
                bundle: gateway.spec.bundle.clone(),
            },
        };

        match state
            .revision_api()
            .create(&PostParams::default(), &revision)
            .await
        {
            Ok(_) => {}
            Err(kube::Error::Api(response)) if response.code == 409 => {
                // Another publisher took this sequence; relist and retry.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            Err(err) => return Err(err.into()),
        }

        patch_active_revision(&state, &gw, &revision_name).await?;
        state.trigger_reconcile();

        tracing::info!(
            target: "audit",
            action = "revision.publish",
            actor = %auth.0.name,
            roles = %auth.0.roles_csv(),
            gateway = %gw,
            revision = %revision_name,
            hash = %compiled.hash,
            "published revision"
        );

        return Ok(Json(json!({
            "revision": revision_name,
            "sequence": sequence,
            "hash": compiled.hash,
            "summary": snapshot_summary(&compiled),
        })));
    }

    Err(ApiError::new(
        StatusCode::CONFLICT,
        "publish_conflict",
        "could not allocate a revision after repeated conflicts",
    ))
}

async fn list_revisions(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;
    let revisions = list_revisions_for(&state, &gw).await?;
    Ok(Json(json!({
        "items": revisions.iter().map(revision_summary).collect::<Vec<_>>(),
    })))
}

async fn rollback(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw, revision_name)): Path<(String, String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let revision = state
        .revision_api()
        .get(&revision_name)
        .await
        .map_err(|_| ApiError::not_found(format!("revision `{revision_name}` not found")))?;

    if revision.spec.gateway != gw {
        return Err(ApiError::not_found(format!(
            "revision `{revision_name}` does not belong to gateway `{gw}`"
        )));
    }

    patch_active_revision(&state, &gw, &revision_name).await?;

    state.trigger_reconcile();
    tracing::info!(
        target: "audit",
        action = "revision.rollback",
        actor = %auth.0.name,
        roles = %auth.0.roles_csv(),
        gateway = %gw,
        revision = %revision_name,
        hash = %revision.spec.hash,
        "rolled back"
    );

    Ok(Json(json!({
        "activeRevision": revision_name,
        "sequence": revision.spec.sequence,
        "hash": revision.spec.hash,
    })))
}

async fn snapshot(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;
    let gateway = state.gateway_api().get(&gw).await?;

    let Some(active) = gateway.spec.active_revision.clone() else {
        return Err(ApiError::not_found("no revision has been published yet"));
    };

    let revision = state.revision_api().get(&active).await?;
    let compiled = compile_for_validation(
        &state,
        &revision.spec.bundle,
        &gw,
        revision.spec.sequence,
        &revision.spec.created_at,
    )
    .await?;

    Ok(Json(
        serde_json::to_value(compiled).expect("compiled snapshot serializes"),
    ))
}

// ---------------------------------------------------------------------------
// Consumers and credentials
// ---------------------------------------------------------------------------

fn consumer_api(state: &AppState) -> kube::Api<Consumer> {
    kube::Api::namespaced(state.kube.clone(), &state.settings.namespace)
}

fn credential_api(state: &AppState) -> kube::Api<Secret> {
    kube::Api::namespaced(state.kube.clone(), &state.settings.namespace)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateConsumerRequest {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    owner_sub: Option<String>,
    #[serde(default)]
    owner_email: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

async fn list_consumers(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;

    let list = consumer_api(&state).list(&ListParams::default()).await?;
    let items: Vec<Value> = list.items.iter().map(consumer_summary).collect();
    Ok(Json(json!({ "items": items })))
}

async fn create_consumer(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
    Json(body): Json<CreateConsumerRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let name = body.name.trim().to_string();
    if !is_dns_label(&name) {
        return Err(ApiError::bad_request(
            "consumer name must be a lowercase DNS label (letters, digits, `-`, max 63)",
        ));
    }

    let display_name = body
        .display_name
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| name.clone());

    let consumer = Consumer {
        metadata: ObjectMeta {
            name: Some(name.clone()),
            ..ObjectMeta::default()
        },
        spec: ConsumerSpec {
            display_name,
            owner_sub: body.owner_sub.unwrap_or_default(),
            owner_email: body.owner_email.unwrap_or_default(),
            description: body.description.unwrap_or_default(),
            oauth_client_id: String::new(),
        },
    };

    let created = consumer_api(&state)
        .create(&PostParams::default(), &consumer)
        .await?;

    state.trigger_reconcile();
    tracing::info!(
        target: "audit",
        action = "consumer.create",
        actor = %auth.0.name,
        consumer = %name,
        "consumer created"
    );

    Ok((StatusCode::CREATED, Json(consumer_summary(&created))))
}

async fn get_consumer(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, consumer)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;
    Ok(Json(consumer_detail(&state, &consumer).await?))
}

async fn consumer_detail(state: &AppState, consumer: &str) -> Result<Value, ApiError> {
    let consumer = consumer_api(state).get(consumer).await?;
    let name = consumer.metadata.name.clone().unwrap_or_default();
    let credentials = credentials_for(state, &name).await?;
    let access = consumer_access(state, &name).await?;

    let oauth = state.settings.oauth.as_ref().map(|options| {
        json!({
            "issuer": options.issuer,
            "audience": options.audience,
            "tokenEndpoint": options.token_endpoint,
            "clientId": consumer.spec.oauth_client_id,
            "provisioning": state.keycloak.is_some(),
        })
    });

    Ok(json!({
        "consumer": consumer_summary(&consumer),
        "credentials": credentials,
        "access": access,
        "oauth": oauth,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateConsumerRequest {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    owner_sub: Option<String>,
    #[serde(default)]
    owner_email: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

async fn update_consumer(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, consumer)): Path<(String, String)>,
    Json(body): Json<UpdateConsumerRequest>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;
    consumer_api(&state).get(&consumer).await?;

    let mut spec = serde_json::Map::new();
    if let Some(display_name) = body.display_name {
        let display_name = display_name.trim().to_string();
        if display_name.is_empty() {
            return Err(ApiError::bad_request("displayName must not be empty"));
        }
        spec.insert("displayName".into(), json!(display_name));
    }
    if let Some(owner_sub) = body.owner_sub {
        spec.insert("ownerSub".into(), json!(owner_sub.trim()));
    }
    if let Some(owner_email) = body.owner_email {
        spec.insert("ownerEmail".into(), json!(owner_email.trim()));
    }
    if let Some(description) = body.description {
        spec.insert("description".into(), json!(description.trim()));
    }
    if spec.is_empty() {
        return Err(ApiError::bad_request("nothing to update"));
    }

    let updated = consumer_api(&state)
        .patch(
            &consumer,
            &PatchParams::default(),
            &Patch::Merge(&json!({ "spec": spec })),
        )
        .await?;

    tracing::info!(
        target: "audit",
        action = "consumer.update",
        actor = %auth.0.name,
        consumer = %consumer,
        "consumer updated"
    );
    Ok(Json(consumer_summary(&updated)))
}

async fn create_oauth_client(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, consumer)): Path<(String, String)>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;
    provision_oauth_client(&state, &auth.0.name, &consumer).await
}

async fn delete_oauth_client(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, consumer)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;
    delete_oauth_client_core(&state, &auth.0.name, &consumer).await
}

async fn provision_oauth_client(
    state: &AppState,
    actor: &str,
    consumer: &str,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let item = consumer_api(state).get(consumer).await?;
    if !item.spec.oauth_client_id.is_empty() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "oauth_client_exists",
            format!(
                "consumer `{consumer}` already has OAuth2 client `{}`",
                item.spec.oauth_client_id
            ),
        ));
    }

    let Some(admin) = state.keycloak.as_ref() else {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "oauth_not_configured",
            "OAuth2 provisioning is not configured on this control plane",
        ));
    };

    let provisioned = admin
        .create_client(consumer, &item.spec.display_name)
        .await
        .map_err(oauth_api_error)?;

    let patch = json!({ "spec": { "oauthClientId": provisioned.client_id } });
    if let Err(err) = consumer_api(state)
        .patch(&consumer, &PatchParams::default(), &Patch::Merge(&patch))
        .await
    {
        // Do not leave an orphaned Keycloak client if the mapping failed.
        let _ = admin.delete_client(&provisioned.client_id).await;
        return Err(err.into());
    }

    state.trigger_reconcile();
    tracing::info!(
        target: "audit",
        action = "oauth_client.create",
        actor = %actor,
        consumer = %consumer,
        client_id = %provisioned.client_id,
        "OAuth2 client created"
    );

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "clientId": provisioned.client_id,
            "clientSecret": provisioned.client_secret,
            "issuer": provisioned.issuer,
            "audience": provisioned.audience,
            "tokenEndpoint": provisioned.token_endpoint,
            "note": "this is the only time the client secret is shown",
        })),
    ))
}

async fn delete_oauth_client_core(
    state: &AppState,
    actor: &str,
    consumer: &str,
) -> Result<StatusCode, ApiError> {
    let item = consumer_api(state).get(consumer).await?;
    revoke_oauth_client(state, consumer, &item).await;

    tracing::info!(
        target: "audit",
        action = "oauth_client.delete",
        actor = %actor,
        consumer = %consumer,
        "OAuth2 client deleted"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Remove the Keycloak client and clear the mapping. Clearing the mapping is
/// what actually revokes access at the gateway, so it happens even when
/// Keycloak is unreachable.
async fn revoke_oauth_client(state: &AppState, consumer: &str, item: &Consumer) {
    let client_id = item.spec.oauth_client_id.trim();
    if client_id.is_empty() {
        return;
    }

    if let Some(admin) = state.keycloak.as_ref() {
        if let Err(err) = admin.delete_client(client_id).await {
            tracing::warn!(
                error = %format!("{err:#}"),
                consumer = %consumer,
                client_id = %client_id,
                "could not delete Keycloak client; clearing the mapping anyway"
            );
        }
    }

    let patch = json!({ "spec": { "oauthClientId": "" } });
    if let Err(err) = consumer_api(state)
        .patch(consumer, &PatchParams::default(), &Patch::Merge(&patch))
        .await
    {
        tracing::warn!(
            error = %format!("{err:#}"),
            consumer = %consumer,
            "could not clear oauthClientId"
        );
    }
    state.trigger_reconcile();
}

fn oauth_api_error(err: crate::oauth::OAuthError) -> ApiError {
    match err {
        crate::oauth::OAuthError::Exists(client_id) => ApiError::new(
            StatusCode::CONFLICT,
            "oauth_client_exists",
            format!("Keycloak client `{client_id}` already exists"),
        ),
        crate::oauth::OAuthError::Keycloak(message) => {
            ApiError::new(StatusCode::BAD_GATEWAY, "keycloak", message)
        }
    }
}

async fn create_consumer_key(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, consumer)): Path<(String, String)>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;
    issue_consumer_key(&state, &auth.0.name, &consumer).await
}

async fn issue_consumer_key(
    state: &AppState,
    actor: &str,
    consumer: &str,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    // The consumer must exist before it owns credentials.
    consumer_api(state).get(consumer).await?;

    let prefix = random_token(8);
    let key_id = random_token(6);
    let secret_part = random_token(32);
    let key = format!("pk_live_{prefix}_{secret_part}");
    let hash = hex::encode(Sha256::digest(key.as_bytes()));
    let created_at = Utc::now().to_rfc3339();
    let scopes = "[]".to_string();

    let mut data = BTreeMap::new();
    data.insert(
        "consumer".to_string(),
        ByteString(consumer.as_bytes().to_vec()),
    );
    data.insert("prefix".to_string(), ByteString(prefix.as_bytes().to_vec()));
    data.insert("hash".to_string(), ByteString(hash.as_bytes().to_vec()));
    data.insert("scopes".to_string(), ByteString(scopes.as_bytes().to_vec()));
    data.insert(
        "createdAt".to_string(),
        ByteString(created_at.as_bytes().to_vec()),
    );

    let mut labels = BTreeMap::new();
    labels.insert(CREDENTIAL_LABEL.to_string(), "true".to_string());
    labels.insert(CREDENTIAL_CONSUMER_LABEL.to_string(), consumer.to_string());
    labels.insert(CREDENTIAL_ID_LABEL.to_string(), key_id.clone());

    let credential = Secret {
        metadata: ObjectMeta {
            name: Some(format!("pingoway-cred-{consumer}-{key_id}")),
            labels: Some(labels),
            ..ObjectMeta::default()
        },
        data: Some(data),
        ..Secret::default()
    };

    credential_api(state)
        .create(&PostParams::default(), &credential)
        .await?;

    let access = consumer_access(state, consumer).await?;
    let warnings = if access.is_empty() {
        json!(["this consumer is not allowed on any route yet; add it to a consumer_auth policy and publish"])
    } else {
        json!([])
    };

    state.trigger_reconcile();
    tracing::info!(
        target: "audit",
        action = "credential.create",
        actor = %actor,
        consumer = %consumer,
        prefix = %prefix,
        "api key created"
    );

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "key": key,
            "id": key_id,
            "prefix": prefix,
            "consumer": consumer,
            "createdAt": created_at,
            "scopes": [],
            "warnings": warnings,
            "access": access,
            "note": "this is the only time the key is shown",
        })),
    ))
}

async fn revoke_consumer_key(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, consumer, key_id)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;
    revoke_consumer_key_core(&state, &auth.0.name, &consumer, &key_id).await
}

async fn revoke_consumer_key_core(
    state: &AppState,
    actor: &str,
    consumer: &str,
    key_id: &str,
) -> Result<StatusCode, ApiError> {
    let name = format!("pingoway-cred-{consumer}-{key_id}");
    let credential = credential_api(state)
        .get(&name)
        .await
        .map_err(|_| ApiError::not_found(format!("credential `{key_id}` not found")))?;

    let belongs = credential
        .metadata
        .labels
        .as_ref()
        .and_then(|labels| labels.get(CREDENTIAL_CONSUMER_LABEL))
        .is_some_and(|value| value == consumer);
    if !belongs {
        return Err(ApiError::not_found(format!(
            "credential `{key_id}` does not belong to `{consumer}`"
        )));
    }

    credential_api(state)
        .delete(&name, &DeleteParams::default())
        .await?;

    state.trigger_reconcile();
    tracing::info!(
        target: "audit",
        action = "credential.revoke",
        actor = %actor,
        consumer = %consumer,
        credential = %key_id,
        "api key revoked"
    );

    Ok(StatusCode::NO_CONTENT)
}

async fn delete_consumer(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, consumer)): Path<(String, String)>,
    Query(query): Query<ForceDeleteQuery>,
) -> Result<StatusCode, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    consumer_api(&state).get(&consumer).await?;

    if !query.force {
        let references = consumer_references(&state, &consumer).await?;
        if !references.is_empty() {
            let mut error = ApiError::new(
                StatusCode::CONFLICT,
                "consumer_in_use",
                format!(
                    "consumer `{consumer}` is referenced by {} consumer_auth policy(ies); \
                     remove it from those policies or retry with ?force=true",
                    references.len()
                ),
            );
            error.details = Some(json!({ "references": references }));
            return Err(error);
        }
    }

    let selector = format!("{CREDENTIAL_CONSUMER_LABEL}={consumer}");
    let credentials = credential_api(&state)
        .list(&ListParams::default().labels(&selector))
        .await?;
    let mut deleted_credentials = 0usize;
    for credential in credentials.items {
        if let Some(name) = credential.metadata.name {
            credential_api(&state)
                .delete(&name, &DeleteParams::default())
                .await?;
            deleted_credentials += 1;
        }
    }

    let item = consumer_api(&state).get(&consumer).await?;
    revoke_oauth_client(&state, &consumer, &item).await;

    consumer_api(&state)
        .delete(&consumer, &DeleteParams::default())
        .await?;

    state.trigger_reconcile();
    tracing::info!(
        target: "audit",
        action = "consumer.delete",
        actor = %auth.0.name,
        consumer = %consumer,
        credentials = deleted_credentials,
        forced = query.force,
        "consumer deleted"
    );

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct ForceDeleteQuery {
    #[serde(default)]
    force: bool,
}

/// Gateways/policies that explicitly list this consumer.
async fn consumer_references(state: &AppState, consumer: &str) -> Result<Vec<Value>, ApiError> {
    let gateways = state.gateway_api().list(&ListParams::default()).await?;
    let mut references = Vec::new();

    for gateway in gateways.items {
        let gateway_name = gateway.metadata.name.clone().unwrap_or_default();
        for policy in &gateway.spec.bundle.policies {
            if policy.kind != gateway_config::PolicyKind::ConsumerAuth {
                continue;
            }
            let mentions = policy
                .config
                .get("consumers")
                .and_then(|value| value.as_array())
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(consumer)));
            if !mentions {
                continue;
            }

            let routes: Vec<&str> = gateway
                .spec
                .bundle
                .routes
                .iter()
                .filter(|route| route.policies.contains(&policy.id))
                .map(|route| route.id.as_str())
                .collect();

            references.push(json!({
                "gateway": gateway_name,
                "policyId": policy.id,
                "routes": routes,
            }));
        }
    }

    Ok(references)
}

async fn credentials_for(state: &AppState, consumer: &str) -> Result<Vec<Value>, ApiError> {
    let selector = format!("{CREDENTIAL_CONSUMER_LABEL}={consumer}");
    let list = credential_api(state)
        .list(&ListParams::default().labels(&selector))
        .await?;
    Ok(list.items.iter().map(credential_summary).collect())
}

/// Which routes (and therefore which hostnames) currently allow this consumer.
async fn consumer_access(state: &AppState, consumer: &str) -> Result<Vec<Value>, ApiError> {
    let gateways = state.gateway_api().list(&ListParams::default()).await?;
    let mut access = Vec::new();

    for gateway in gateways.items {
        let gateway_name = gateway.metadata.name.clone().unwrap_or_default();
        for policy in &gateway.spec.bundle.policies {
            if policy.kind != gateway_config::PolicyKind::ConsumerAuth {
                continue;
            }
            let allows = policy
                .config
                .get("consumers")
                .and_then(|value| value.as_array())
                .map(|items| {
                    items.is_empty() || items.iter().any(|item| item.as_str() == Some(consumer))
                })
                .unwrap_or(true);
            if !allows {
                continue;
            }

            for route in &gateway.spec.bundle.routes {
                if route.policies.contains(&policy.id) {
                    access.push(json!({
                        "gateway": gateway_name,
                        "routeId": route.id,
                        "host": route.host,
                        "pathPrefix": route.path_prefix,
                        "policyId": policy.id,
                    }));
                }
            }
        }
    }

    Ok(access)
}

/// Dial an upstream endpoint so the portal can catch port/DNS mistakes before
/// publishing.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpstreamTestRequest {
    host: String,
    port: u16,
}

async fn validate_upstream(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
    Json(body): Json<UpstreamTestRequest>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Editor)?;
    state.gateway_api().get(&gw).await?;

    let host = body.host.trim().to_string();
    if host.is_empty() || body.port == 0 {
        return Err(ApiError::bad_request("host and port are required"));
    }

    let address = format!("{host}:{}", body.port);
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect(&address),
    )
    .await;

    Ok(Json(match result {
        Ok(Ok(_)) => json!({
            "reachable": true,
            "address": address,
            "latencyMs": started.elapsed().as_millis() as u64,
        }),
        Ok(Err(err)) => json!({
            "reachable": false,
            "address": address,
            "error": err.to_string(),
        }),
        Err(_) => json!({
            "reachable": false,
            "address": address,
            "error": "connection timed out after 2s",
        }),
    }))
}

// ---------------------------------------------------------------------------
// Developer console (owner-scoped)
// ---------------------------------------------------------------------------

fn owns_consumer(auth: &Auth, consumer: &Consumer) -> bool {
    match auth.0.subject.as_deref() {
        Some(subject) => !subject.is_empty() && consumer.spec.owner_sub.trim() == subject,
        // Static automation tokens have no subject; publishers may use /v1/me
        // to inspect any consumer.
        None => auth.0.has(Role::Publisher),
    }
}

async fn require_owned_consumer(
    state: &AppState,
    auth: &Auth,
    name: &str,
) -> Result<Consumer, ApiError> {
    auth.require(Role::Consumer)?;
    let consumer = consumer_api(state).get(name).await?;
    if !owns_consumer(auth, &consumer) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_owner",
            format!("consumer `{name}` is not owned by this identity"),
        ));
    }
    Ok(consumer)
}

async fn me_list_consumers(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Consumer)?;
    let list = consumer_api(&state).list(&ListParams::default()).await?;
    let items: Vec<Value> = list
        .items
        .iter()
        .filter(|consumer| owns_consumer(&auth, consumer))
        .map(consumer_summary)
        .collect();
    Ok(Json(json!({ "items": items })))
}

async fn me_get_consumer(
    State(state): State<AppState>,
    auth: Auth,
    Path(consumer): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_owned_consumer(&state, &auth, &consumer).await?;
    Ok(Json(consumer_detail(&state, &consumer).await?))
}

async fn me_create_consumer_key(
    State(state): State<AppState>,
    auth: Auth,
    Path(consumer): Path<String>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_owned_consumer(&state, &auth, &consumer).await?;
    issue_consumer_key(&state, &auth.0.name, &consumer).await
}

async fn me_revoke_consumer_key(
    State(state): State<AppState>,
    auth: Auth,
    Path((consumer, key_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    require_owned_consumer(&state, &auth, &consumer).await?;
    revoke_consumer_key_core(&state, &auth.0.name, &consumer, &key_id).await
}

async fn me_create_oauth_client(
    State(state): State<AppState>,
    auth: Auth,
    Path(consumer): Path<String>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_owned_consumer(&state, &auth, &consumer).await?;
    provision_oauth_client(&state, &auth.0.name, &consumer).await
}

async fn me_delete_oauth_client(
    State(state): State<AppState>,
    auth: Auth,
    Path(consumer): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_owned_consumer(&state, &auth, &consumer).await?;
    delete_oauth_client_core(&state, &auth.0.name, &consumer).await
}

fn consumer_summary(consumer: &Consumer) -> Value {
    json!({
        "name": consumer.metadata.name,
        "displayName": consumer.spec.display_name,
        "ownerSub": consumer.spec.owner_sub,
        "ownerEmail": consumer.spec.owner_email,
        "description": consumer.spec.description,
        "oauthClientId": consumer.spec.oauth_client_id,
        "createdAt": consumer
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|time| time.0.to_string()),
    })
}

fn credential_summary(secret: &Secret) -> Value {
    let text = |key: &str| {
        secret
            .data
            .as_ref()
            .and_then(|data| data.get(key))
            .and_then(|value| String::from_utf8(value.0.clone()).ok())
    };

    json!({
        "id": secret
            .metadata
            .labels
            .as_ref()
            .and_then(|labels| labels.get(CREDENTIAL_ID_LABEL))
            .cloned(),
        "prefix": text("prefix"),
        "consumer": text("consumer"),
        "scopes": text("scopes")
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .unwrap_or_else(|| json!([])),
        "createdAt": text("createdAt"),
    })
}

fn random_token(length: usize) -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(length)
        .map(char::from)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn is_dns_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn ensure_namespace(state: &AppState, ns: &str) -> Result<(), ApiError> {
    if ns != state.settings.namespace {
        return Err(ApiError::not_found(format!(
            "this control plane serves namespace `{}`",
            state.settings.namespace
        )));
    }
    Ok(())
}

async fn list_revisions_for(
    state: &AppState,
    gateway: &str,
) -> Result<Vec<ConfigRevision>, ApiError> {
    let params = ListParams::default().labels(&gateway_label(gateway));
    let mut items = state.revision_api().list(&params).await?.items;
    items.sort_by_key(|revision| std::cmp::Reverse(revision.spec.sequence));
    Ok(items)
}

fn gateway_summary(gateway: &Gateway) -> Value {
    json!({
        "name": gateway.metadata.name,
        "namespace": gateway.metadata.namespace,
        "activeRevision": gateway.spec.active_revision,
        "status": gateway.status.clone().unwrap_or(GatewayStatus {
            phase: "Unknown".to_string(),
            ..GatewayStatus::default()
        }),
        "counts": {
            "routes": gateway.spec.bundle.routes.len(),
            "upstreams": gateway.spec.bundle.upstreams.len(),
            "policies": gateway.spec.bundle.policies.len(),
        },
        "createdAt": gateway
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|time| time.0.to_string()),
    })
}

fn revision_summary(revision: &ConfigRevision) -> Value {
    json!({
        "name": revision.metadata.name,
        "sequence": revision.spec.sequence,
        "hash": revision.spec.hash,
        "message": revision.spec.message,
        "author": revision.spec.author,
        "createdAt": revision.spec.created_at,
    })
}

fn snapshot_summary(snapshot: &gateway_config::CompiledSnapshot) -> Value {
    json!({
        "routes": snapshot.routes.len(),
        "upstreams": snapshot.upstreams.len(),
        "policies": snapshot.policies.len(),
        "routeIds": snapshot.routes.iter().map(|route| &route.id).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gateway_config::compile;
    use gateway_config::{EndpointSpec, LbAlgorithm, RouteSpec, UpstreamSpec};

    #[test]
    fn summary_counts_sections() {
        let bundle = SpecBundle {
            routes: vec![RouteSpec {
                id: "r".into(),
                host: None,
                path_prefix: "/".into(),
                methods: vec![],
                priority: 0,
                upstream: "u".into(),
                strip_prefix: false,
                policies: vec![],
                timeout_ms: None,
            }],
            upstreams: vec![UpstreamSpec {
                id: "u".into(),
                endpoints: vec![EndpointSpec {
                    host: "127.0.0.1".into(),
                    port: 9,
                    weight: 1,
                }],
                tls: false,
                lb: LbAlgorithm::RoundRobin,
            }],
            policies: vec![],
        };

        let compiled = compile(&bundle, "gw", 1, "now").unwrap();
        let summary = snapshot_summary(&compiled);
        assert_eq!(summary["routes"], 1);
        assert_eq!(summary["upstreams"], 1);
    }
}
