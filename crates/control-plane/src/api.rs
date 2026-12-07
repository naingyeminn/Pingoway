use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use chrono::Utc;
use gateway_config::{compile_with_auth, CompiledSnapshot, PolicySpec, RouteSpec, SpecBundle};
use k8s_openapi::api::core::v1::{ConfigMap, Secret};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};
use k8s_openapi::ByteString;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams, PostParams};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::auth::{Auth, Role};
use crate::catalog::SubscriptionFilter;
use crate::crd::{
    gateway_label, ApiProduct, ApiProductSpec, ConfigRevision, ConfigRevisionSpec, Consumer,
    ConsumerSpec, Gateway, GatewaySpec, GatewayStatus, ProductState, Subscription,
    SubscriptionPhase, SubscriptionSpec, SubscriptionStatus, CONSUMER_CREATED_BY_LABEL,
    CONSUMER_OWNER_LABEL, CREDENTIAL_CONSUMER_LABEL, CREDENTIAL_ID_LABEL, CREDENTIAL_LABEL,
    GATEWAY_LABEL,
};
use crate::error::ApiError;
use crate::ids::random_token;
use crate::openapi_diff::{self, Existing, PlanInput, SpecDiff};
use crate::state::AppState;
use crate::version::ApiVersion;

pub async fn serve(state: AppState) -> anyhow::Result<()> {
    let api = Router::new()
        .route("/v1/whoami", get(whoami))
        .route("/v1/status", get(status))
        .route(
            "/v1/namespaces/{ns}/gateways",
            get(list_gateways).post(create_gateway),
        )
        .route(
            "/v1/namespaces/{ns}/gateways/{gw}",
            get(get_gateway)
                .patch(update_gateway_settings)
                .delete(delete_gateway),
        )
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
        .route(
            "/v1/namespaces/{ns}/gateways/{gw}/revisions/{revision}",
            get(get_revision).delete(delete_revision),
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
        .route(
            "/v1/namespaces/{ns}/catalog",
            get(list_catalog).post(create_product),
        )
        .route(
            "/v1/namespaces/{ns}/catalog/import-openapi",
            post(import_openapi),
        )
        .route(
            "/v1/namespaces/{ns}/catalog/{product}",
            get(get_product)
                .patch(update_product)
                .delete(delete_product),
        )
        .route(
            "/v1/namespaces/{ns}/catalog/{product}/openapi",
            get(get_product_openapi).put(reimport_openapi),
        )
        .route(
            "/v1/namespaces/{ns}/catalog/{product}/openapi/diff",
            post(diff_openapi),
        )
        .route("/v1/namespaces/{ns}/subscriptions", get(list_subscriptions))
        .route(
            "/v1/namespaces/{ns}/subscriptions/summary",
            get(subscription_summary_counts),
        )
        .route(
            "/v1/namespaces/{ns}/subscriptions/{subscription}/approve",
            post(approve_subscription),
        )
        .route(
            "/v1/namespaces/{ns}/subscriptions/{subscription}/reject",
            post(reject_subscription),
        )
        .route(
            "/v1/namespaces/{ns}/subscriptions/{subscription}/revoke",
            post(revoke_subscription),
        )
        .route("/v1/admin/users", get(admin_list_users))
        .route("/v1/admin/users/{user}", patch(admin_update_user))
        .route("/v1/admin/groups", get(admin_list_groups))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_token,
        ));

    let me = Router::new()
        .route(
            "/v1/me/consumers",
            get(me_list_consumers).post(me_create_consumer),
        )
        .route(
            "/v1/me/consumers/{consumer}",
            get(me_get_consumer)
                .patch(me_update_consumer)
                .delete(me_delete_consumer),
        )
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
        .route("/v1/me/catalog", get(me_catalog))
        .route("/v1/me/catalog/{product}", get(me_catalog_product))
        .route(
            "/v1/me/catalog/{product}/openapi",
            get(me_get_product_openapi),
        )
        .route(
            "/v1/me/subscriptions",
            get(me_subscriptions).post(me_create_subscription),
        )
        .route(
            "/v1/me/subscriptions/{subscription}",
            delete(me_cancel_subscription),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_consumer_token,
        ));

    let public = Router::new()
        .route("/auth/publisher/login", get(crate::bff::login))
        .route("/auth/publisher/callback", get(crate::bff::callback))
        .route("/auth/publisher/logout", post(crate::bff::logout))
        .route("/auth/publisher/session", get(crate::bff::session))
        .route("/auth/consumer/login", get(crate::bff::consumer_login))
        .route(
            "/auth/consumer/callback",
            get(crate::bff::consumer_callback),
        )
        .route("/auth/consumer/logout", post(crate::bff::consumer_logout))
        .route("/auth/consumer/session", get(crate::bff::consumer_session))
        .route("/auth/callback", get(crate::bff::callback))
        .route("/auth/logout", post(crate::bff::logout))
        .route("/auth/session", get(crate::bff::session));

    // Empty means the permissive development default (the Vite server runs on
    // another origin). Real deployments set `PINGOWAY_CORS_ORIGINS`.
    let cors = if state.settings.cors_origins.is_empty() {
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any)
    } else {
        let origins: Vec<axum::http::HeaderValue> = state
            .settings
            .cors_origins
            .iter()
            .filter_map(|origin| origin.parse().ok())
            .collect();
        CorsLayer::new()
            .allow_origin(origins)
            .allow_methods(Any)
            .allow_headers(Any)
    };

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .merge(public)
        .merge(api)
        .merge(me)
        .layer(cors)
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
    let code = if starting || (state.settings.require_jwks && (oidc_missing || bff_missing)) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };

    // `/readyz` is unauthenticated. Expose availability only; raw refresh
    // errors (which can contain internal URLs) stay on `/v1/status`.
    let public_jwks = |status: Option<gateway_jwks::JwksStatus>| {
        status.map(|status| {
            json!({
                "keys": status.keys,
                "source": status.source,
                "lastSuccess": status.last_success,
                "available": status.available(),
                "degraded": status.degraded(),
            })
        })
    };

    (
        code,
        Json(json!({
            "status": if starting { "starting" } else if degraded { "degraded" } else { "ok" },
            "reconcile": {
                "starting": starting,
                "degraded": degraded,
                "successes": reconcile.successes,
            },
            "auth": {
                "mode": state.authenticator.mode(),
                "staticTokens": state.authenticator.has_static_tokens(),
                "oidc": public_jwks(oidc),
                "bff": public_jwks(bff),
            }
        })),
    )
}

async fn status(State(state): State<AppState>, auth: Auth) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Viewer)?;

    let consumers = state
        .consumer_api()
        .list(&ListParams::default())
        .await
        .map(|list| list.items)
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "could not count consumers for status");
            Vec::new()
        });
    let self_service_consumers = consumers
        .iter()
        .filter(|consumer| {
            consumer
                .metadata
                .labels
                .as_ref()
                .and_then(|labels| labels.get(CONSUMER_CREATED_BY_LABEL))
                .is_some_and(|value| value == "self-service")
        })
        .count();
    let gateways = state
        .gateway_api()
        .list(&ListParams::default())
        .await
        .map(|list| list.items.len())
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "could not count gateways for status");
            0
        });
    let revisions = state
        .revision_api()
        .list(&ListParams::default())
        .await
        .map(|list| list.items.len())
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "could not count revisions for status");
            0
        });

    Ok(Json(json!({
        "namespace": state.settings.namespace,
        "authMode": state.authenticator.mode(),
        "staticTokens": state.authenticator.has_static_tokens(),
        "requireJwks": state.settings.require_jwks,
        "snapshotSchema": gateway_config::SCHEMA_VERSION,
        "reconcileSecs": state.settings.reconcile_interval.as_secs(),
        "reconcile": state.reconcile_status(),
        "catalog": {
            "products": state.catalog.product_count(),
            "subscriptions": state.catalog.subscription_counts(None),
            "generation": state.catalog.generation(),
            "authGeneration": state.catalog.auth_generation(),
        },
        "consumers": {
            "total": consumers.len(),
            "selfService": self_service_consumers,
        },
        "gateways": {
            "total": gateways,
            "revisions": revisions,
        },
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
    let items: Vec<Value> = list
        .items
        .iter()
        .map(|gateway| gateway_summary(gateway, state.settings.revision_limit))
        .collect();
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
    let oauth = state
        .oauth_provider()
        .await
        .map_err(|err| {
            tracing::error!(error = %err, "could not load OAuth provider mapping");
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "could not load the OAuth provider mapping",
            )
        })?
        .map(|(oauth, _)| oauth);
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
    // The name is used verbatim as a label value and in list selectors, so it
    // must be a DNS label: a dotted or over-long name is accepted by the API
    // server but breaks every later lookup.
    if !is_dns_label(&body.name) {
        return Err(ApiError::bad_request(
            "name must be a lowercase DNS label (letters, digits and `-`, at most 63 characters)",
        ));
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
            revision_limit: None,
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
    Ok((
        StatusCode::CREATED,
        Json(gateway_summary(&created, state.settings.revision_limit)),
    ))
}

async fn delete_gateway(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
    Query(query): Query<ForceDeleteQuery>,
) -> Result<StatusCode, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let gateway = state.gateway_api().get(&gw).await?;
    let revisions = list_revisions_for(&state, &gw).await?;

    // Write paths read the API server directly so a stale catalog index cannot
    // hide a product or subscription and silently cascade the wrong way.
    let products = state
        .product_api()
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|product| product.spec.gateway == gw)
        .collect::<Vec<_>>();
    let subscriptions = state
        .subscription_api()
        .list(&ListParams::default())
        .await?
        .items;

    let mut product_details = Vec::new();
    let mut subscription_count = 0usize;
    for product in &products {
        let Some(name) = product.metadata.name.as_deref() else {
            continue;
        };
        let count = subscriptions
            .iter()
            .filter(|subscription| subscription.spec.product == name)
            .count();
        subscription_count += count;
        product_details.push(json!({ "name": name, "subscriptions": count }));
    }

    if !products.is_empty() && !query.force {
        let mut error = ApiError::new(
            StatusCode::CONFLICT,
            "gateway_in_use",
            format!(
                "gateway `{gw}` has {} product(s) and {subscription_count} subscription(s); \
                 delete them or retry with ?force=true",
                products.len()
            ),
        );
        error.details = Some(json!({
            "products": product_details,
            "productCount": products.len(),
            "subscriptionCount": subscription_count,
            "revisionCount": revisions.len(),
        }));
        return Err(error);
    }

    let mut deleted_subscriptions = 0usize;
    if query.force {
        for product in &products {
            let Some(name) = product.metadata.name.as_deref() else {
                continue;
            };
            // The gateway is about to disappear; no need to patch its draft.
            deleted_subscriptions += delete_product_core(&state, name, true, false).await?;
        }
    }

    // A product created between the first check and the cascade would be
    // orphaned by the gateway delete. Ask the caller to retry instead.
    let remaining = state
        .product_api()
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|product| product.spec.gateway == gw)
        .count();
    if remaining > 0 {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "gateway_in_use",
            format!("gateway `{gw}` gained {remaining} product(s) while deleting; retry"),
        ));
    }

    // Delete history first but keep the active revision until the Gateway is
    // actually gone. If the Gateway delete fails, the gateway still points at
    // a revision that exists.
    let active = gateway.spec.active_revision.as_deref();
    for revision in &revisions {
        let Some(name) = revision.metadata.name.as_deref() else {
            continue;
        };
        if Some(name) == active {
            continue;
        }
        state
            .revision_api()
            .delete(name, &DeleteParams::default())
            .await?;
    }

    state
        .gateway_api()
        .delete(&gw, &DeleteParams::default())
        .await?;

    // New revisions are garbage-collected through their owner reference, so
    // the active one may already be gone. Old revisions are removed here.
    if let Some(name) = active {
        if let Err(err) = state
            .revision_api()
            .delete(name, &DeleteParams::default())
            .await
        {
            if !matches!(&err, kube::Error::Api(response) if response.code == 404) {
                tracing::warn!(gateway = %gw, revision = %name, error = %err, "could not remove active revision after gateway delete");
            }
        }
    }
    state.trigger_reconcile();

    tracing::info!(
        target: "audit",
        action = "gateway.delete",
        actor = %auth.0.name,
        roles = %auth.0.roles_csv(),
        gateway = %gw,
        products = products.len(),
        subscriptions = deleted_subscriptions,
        revisions = revisions.len(),
        active_revision = ?gateway.spec.active_revision,
        forced = query.force,
        "gateway deleted"
    );

    Ok(StatusCode::NO_CONTENT)
}

/// Policy specs may carry plaintext secrets (legacy `api_key` keys). Callers
/// below `editor` get the policy shape and a count, never the values.
fn redact_bundle(bundle: &SpecBundle) -> SpecBundle {
    let mut bundle = bundle.clone();
    for policy in &mut bundle.policies {
        if policy.kind != gateway_config::PolicyKind::ApiKey {
            continue;
        }
        let Some(config) = policy.config.as_object_mut() else {
            continue;
        };
        let count = config
            .get("keys")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        config.remove("keys");
        config.insert("keysRedacted".into(), json!(count));
    }
    bundle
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
    let bundle = if auth.0.has(Role::Editor) {
        gateway.spec.bundle.clone()
    } else {
        redact_bundle(&gateway.spec.bundle)
    };

    Ok(Json(json!({
        "gateway": gateway_summary(&gateway, state.settings.revision_limit),
        "bundle": bundle,
        "revisions": revisions
            .iter()
            .enumerate()
            .map(|(index, revision)| revision_summary(revision, revisions.get(index + 1)))
            .collect::<Vec<_>>(),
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
        "gateway": gateway_summary(&updated, state.settings.revision_limit),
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
    /// Explicitly allow deleting old revisions after the new revision becomes
    /// active. Without this, publishing at the limit returns 409 so the portal
    /// can ask first.
    #[serde(default)]
    prune_oldest: bool,
}

fn effective_revision_limit(state: &AppState, gateway: &Gateway) -> u32 {
    gateway
        .spec
        .revision_limit
        .unwrap_or(state.settings.revision_limit)
}

fn revisions_to_prune(count: usize, limit: u32) -> usize {
    if limit == 0 || count < limit as usize {
        0
    } else {
        count - limit as usize + 1
    }
}

/// Delete oldest non-active revisions until the gateway is at or below `limit`.
async fn prune_revisions(
    state: &AppState,
    gateway: &str,
    active: &str,
    limit: u32,
) -> (Vec<String>, Vec<String>) {
    if limit == 0 {
        return (Vec::new(), Vec::new());
    }

    let mut revisions = match list_revisions_for(state, gateway).await {
        Ok(revisions) => revisions,
        Err(err) => {
            return (
                Vec::new(),
                vec![format!("could not list revisions for pruning: {err}")],
            );
        }
    };
    let mut remaining = revisions.len();
    if remaining <= limit as usize {
        return (Vec::new(), Vec::new());
    }

    revisions.sort_by_key(|revision| revision.spec.sequence);
    let mut deleted = Vec::new();
    let mut warnings = Vec::new();

    for revision in revisions {
        if remaining <= limit as usize {
            break;
        }
        let Some(name) = revision.metadata.name else {
            continue;
        };
        if name == active {
            continue;
        }
        match state
            .revision_api()
            .delete(&name, &DeleteParams::default())
            .await
        {
            Ok(_) => {
                remaining = remaining.saturating_sub(1);
                deleted.push(name);
            }
            Err(err) => {
                warnings.push(format!("could not delete revision `{name}`: {err}"));
            }
        }
    }

    (deleted, warnings)
}

async fn patch_active_revision(
    state: &AppState,
    gateway: &str,
    revision: &str,
    bundle: Option<&SpecBundle>,
) -> Result<(), ApiError> {
    for _ in 0..8 {
        let current = state.gateway_api().get(gateway).await?;
        let mut spec = serde_json::Map::new();
        spec.insert("activeRevision".to_string(), json!(revision));
        if let Some(bundle) = bundle {
            spec.insert(
                "bundle".to_string(),
                serde_json::to_value(bundle).expect("bundle serializes"),
            );
        }
        let patch = json!({
            "metadata": { "resourceVersion": current.metadata.resource_version },
            "spec": Value::Object(spec)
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

fn revision_limit_error(
    gateway: &Gateway,
    revisions: &[ConfigRevision],
    limit: u32,
    prune: usize,
) -> ApiError {
    let oldest = revisions.last();
    let mut error = ApiError::new(
        StatusCode::CONFLICT,
        "revision_limit_reached",
        format!(
            "revision limit {limit} reached; retry with pruneOldest=true to remove {prune} old revision(s)"
        ),
    );
    error.details = Some(json!({
        "limit": limit,
        "count": revisions.len(),
        "activeRevision": gateway.spec.active_revision,
        "pruneCount": prune,
        "oldest": oldest.map(|revision| json!({
            "name": revision.metadata.name,
            "sequence": revision.spec.sequence,
            "message": revision.spec.message,
            "createdAt": revision.spec.created_at,
            "active": gateway.spec.active_revision.as_deref() == revision.metadata.name.as_deref(),
        })),
    }));
    error
}

/// Reject a publish that would exceed the revision limit before any writes.
async fn ensure_publish_capacity(
    state: &AppState,
    gw: &str,
    gateway: &Gateway,
    prune_oldest: bool,
) -> Result<(), ApiError> {
    let revisions = list_revisions_for(state, gw).await?;
    let limit = effective_revision_limit(state, gateway);
    let prune = revisions_to_prune(revisions.len(), limit);
    if prune > 0 && !prune_oldest {
        return Err(revision_limit_error(gateway, &revisions, limit, prune));
    }
    Ok(())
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
    Ok(Json(
        publish_gateway(&state, &auth, &gw, body, None, false).await?,
    ))
}

async fn publish_gateway(
    state: &AppState,
    auth: &Auth,
    gw: &str,
    body: PublishRequest,
    bundle_override: Option<SpecBundle>,
    restore_draft: bool,
) -> Result<Value, ApiError> {
    for _ in 0..8 {
        let gateway = state.gateway_api().get(gw).await?;
        let revisions = list_revisions_for(state, gw).await?;
        let limit = effective_revision_limit(state, &gateway);
        let prune = revisions_to_prune(revisions.len(), limit);
        if prune > 0 && !body.prune_oldest {
            return Err(revision_limit_error(&gateway, &revisions, limit, prune));
        }

        let sequence = revisions
            .first()
            .map(|revision| revision.spec.sequence + 1)
            .unwrap_or(1);

        let bundle = bundle_override
            .clone()
            .unwrap_or_else(|| gateway.spec.bundle.clone());
        let now = Utc::now().to_rfc3339();
        let compiled = compile_for_validation(state, &bundle, gw, sequence, &now).await?;

        let revision_name = format!("{gw}-{sequence:06}");
        let mut labels = BTreeMap::new();
        labels.insert(GATEWAY_LABEL.to_string(), gw.to_string());
        labels.insert("pingoway.dev/publisher".to_string(), auth.0.name.clone());
        // Garbage-collect revisions when the Gateway is removed outside the
        // publisher API (for example `kubectl delete gateway`).
        let owner_references = gateway.metadata.uid.as_deref().map(|uid| {
            vec![OwnerReference {
                api_version: "gateway.pingoway.dev/v1alpha1".to_string(),
                kind: "Gateway".to_string(),
                name: gw.to_string(),
                uid: uid.to_string(),
                controller: Some(true),
                block_owner_deletion: Some(false),
            }]
        });

        let revision = ConfigRevision {
            metadata: ObjectMeta {
                name: Some(revision_name.clone()),
                labels: Some(labels),
                owner_references,
                ..ObjectMeta::default()
            },
            spec: ConfigRevisionSpec {
                gateway: gw.to_string(),
                sequence,
                hash: compiled.hash.clone(),
                message: body.message.clone(),
                author: auth.0.name.clone(),
                created_at: now,
                bundle: bundle.clone(),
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

        let draft = restore_draft.then_some(&bundle);
        patch_active_revision(state, gw, &revision_name, draft).await?;
        state.trigger_reconcile();

        let (pruned, warnings) = if body.prune_oldest {
            prune_revisions(state, gw, &revision_name, limit).await
        } else {
            (Vec::new(), Vec::new())
        };
        if !pruned.is_empty() {
            tracing::info!(
                target: "audit",
                action = "revision.prune",
                actor = %auth.0.name,
                gateway = %gw,
                revision = %revision_name,
                deleted = %pruned.join(","),
                "pruned old revisions"
            );
        }

        tracing::info!(
            target: "audit",
            action = "revision.publish",
            actor = %auth.0.name,
            roles = %auth.0.roles_csv(),
            gateway = %gw,
            revision = %revision_name,
            hash = %compiled.hash,
            pruned = pruned.len(),
            "published revision"
        );

        return Ok(json!({
            "revision": revision_name,
            "sequence": sequence,
            "hash": compiled.hash,
            "summary": snapshot_summary(&compiled),
            "pruned": pruned,
            "warnings": warnings,
        }));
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
        "items": revisions
            .iter()
            .enumerate()
            .map(|(index, revision)| revision_summary(revision, revisions.get(index + 1)))
            .collect::<Vec<_>>(),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RollbackRequest {
    #[serde(default)]
    message: String,
    /// Explicitly allow pruning old revisions when the history is full.
    #[serde(default)]
    prune_oldest: bool,
    /// Replace the gateway draft with the rolled-back bundle. Defaults to true
    /// so the editor and the serving revision cannot drift apart.
    #[serde(default)]
    restore_draft: Option<bool>,
}

async fn rollback(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw, revision_name)): Path<(String, String, String)>,
    body: Option<Json<RollbackRequest>>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;
    let body = body.map(|Json(body)| body).unwrap_or_default();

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

    let restore_draft = body.restore_draft.unwrap_or(true);
    let message = if body.message.trim().is_empty() {
        format!("rollback to {revision_name}")
    } else {
        body.message
    };

    // Roll forward: create a new revision from the old bundle so the snapshot
    // sequence increases. Data planes reject a lower sequence as stale, which
    // would otherwise leave the fleet on the revision being rolled back.
    let mut published = publish_gateway(
        &state,
        &auth,
        &gw,
        PublishRequest {
            message,
            prune_oldest: body.prune_oldest,
        },
        Some(revision.spec.bundle.clone()),
        restore_draft,
    )
    .await?;

    // Keep the pre-roll-forward `activeRevision` field for older clients.
    let active_revision = published.get("revision").cloned().unwrap_or(Value::Null);
    if let Some(object) = published.as_object_mut() {
        object.insert("activeRevision".to_string(), active_revision);
        object.insert("rolledBackTo".to_string(), json!(revision_name.clone()));
        object.insert("restoredDraft".to_string(), json!(restore_draft));
    }

    tracing::info!(
        target: "audit",
        action = "revision.rollback",
        actor = %auth.0.name,
        roles = %auth.0.roles_csv(),
        gateway = %gw,
        source_revision = %revision_name,
        revision = %published.get("revision").and_then(|value| value.as_str()).unwrap_or_default(),
        sequence = published.get("sequence").and_then(|value| value.as_u64()).unwrap_or_default(),
        restored_draft = restore_draft,
        "rolled back as a new revision"
    );

    Ok(Json(published))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateGatewaySettingsRequest {
    #[serde(default)]
    revision_limit: Option<u32>,
    #[serde(default)]
    clear_revision_limit: bool,
}

async fn update_gateway_settings(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
    Json(body): Json<UpdateGatewaySettingsRequest>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let patch = if body.clear_revision_limit {
        json!({ "spec": { "revisionLimit": null } })
    } else if let Some(limit) = body.revision_limit {
        if let Err(message) = crate::config::validate_revision_limit(limit) {
            return Err(ApiError::bad_request(message));
        }
        json!({ "spec": { "revisionLimit": limit } })
    } else {
        return Err(ApiError::bad_request(
            "set revisionLimit or clearRevisionLimit",
        ));
    };

    let updated = state
        .gateway_api()
        .patch(&gw, &PatchParams::default(), &Patch::Merge(&patch))
        .await?;

    tracing::info!(
        target: "audit",
        action = "gateway.settings",
        actor = %auth.0.name,
        gateway = %gw,
        revision_limit = ?updated.spec.revision_limit,
        "gateway settings updated"
    );
    Ok(Json(gateway_summary(
        &updated,
        state.settings.revision_limit,
    )))
}

async fn get_revision(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw, revision_name)): Path<(String, String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;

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

    let bundle = if auth.0.has(Role::Editor) {
        revision.spec.bundle.clone()
    } else {
        redact_bundle(&revision.spec.bundle)
    };

    Ok(Json(json!({
        "name": revision.metadata.name,
        "sequence": revision.spec.sequence,
        "hash": revision.spec.hash,
        "message": revision.spec.message,
        "author": revision.spec.author,
        "createdAt": revision.spec.created_at,
        "policies": revision.spec.bundle.policies.len(),
        "bundle": bundle,
    })))
}

async fn delete_revision(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw, revision_name)): Path<(String, String, String)>,
) -> Result<StatusCode, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let gateway = state.gateway_api().get(&gw).await?;
    if gateway.spec.active_revision.as_deref() == Some(revision_name.as_str()) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "revision_active",
            format!("revision `{revision_name}` is currently serving traffic"),
        ));
    }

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

    state
        .revision_api()
        .delete(&revision_name, &DeleteParams::default())
        .await?;

    tracing::info!(
        target: "audit",
        action = "revision.delete",
        actor = %auth.0.name,
        roles = %auth.0.roles_csv(),
        gateway = %gw,
        revision = %revision_name,
        "deleted revision"
    );
    Ok(StatusCode::NO_CONTENT)
}

async fn snapshot(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, gw)): Path<(String, String)>,
) -> Result<([(axum::http::HeaderName, &'static str); 1], Json<Value>), ApiError> {
    ensure_namespace(&state, &ns)?;
    // The compiled artifact includes policy config, including legacy plaintext
    // `api_key` values. Only roles that may edit configuration can read it.
    auth.require(Role::Editor)?;
    let gateway = state.gateway_api().get(&gw).await?;

    // Prefer the snapshot this replica actually distributed: it carries the
    // live credentials, grants, and auth generation. Recompiling the active
    // revision does not, so it can disagree with what the fleet serves.
    if let Some(message) = state.registry.current(&gw) {
        let compiled = CompiledSnapshot::from_bytes(&message.payload).map_err(|err| {
            tracing::error!(
                gateway = %gw,
                error = %err,
                "distributed snapshot could not be decoded"
            );
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "the distributed snapshot could not be read",
            )
        })?;
        return Ok((
            [(
                axum::http::HeaderName::from_static("x-pingoway-snapshot-source"),
                "registry",
            )],
            Json(serde_json::to_value(compiled).expect("compiled snapshot serializes")),
        ));
    }

    // Nothing has been distributed by this replica yet (typically right after
    // a restart). Fall back to a preview compiled from the active revision.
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

    Ok((
        [(
            axum::http::HeaderName::from_static("x-pingoway-snapshot-source"),
            "preview",
        )],
        Json(serde_json::to_value(compiled).expect("compiled snapshot serializes")),
    ))
}

// ---------------------------------------------------------------------------
// Consumers and credentials
// ---------------------------------------------------------------------------

fn credential_api(state: &AppState) -> kube::Api<Secret> {
    kube::Api::namespaced(state.kube.clone(), &state.settings.namespace)
}

fn configmap_api(state: &AppState) -> kube::Api<ConfigMap> {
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

    let list = state.consumer_api().list(&ListParams::default()).await?;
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
    let owner_sub = body.owner_sub.unwrap_or_default();

    let mut labels = BTreeMap::new();
    if !owner_sub.trim().is_empty() {
        labels.insert(
            CONSUMER_OWNER_LABEL.to_string(),
            owner_sub.trim().to_string(),
        );
    }
    labels.insert(
        CONSUMER_CREATED_BY_LABEL.to_string(),
        "publisher".to_string(),
    );

    let consumer = Consumer {
        metadata: ObjectMeta {
            name: Some(name.clone()),
            labels: Some(labels),
            ..ObjectMeta::default()
        },
        spec: ConsumerSpec {
            display_name,
            owner_sub,
            owner_email: body.owner_email.unwrap_or_default(),
            description: body.description.unwrap_or_default(),
            oauth_client_id: String::new(),
        },
    };

    let created = state
        .consumer_api()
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
    let consumer = state.consumer_api().get(consumer).await?;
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
    state.consumer_api().get(&consumer).await?;

    let mut spec = serde_json::Map::new();
    let mut owner_sub_update: Option<String> = None;
    if let Some(display_name) = body.display_name {
        let display_name = display_name.trim().to_string();
        if display_name.is_empty() {
            return Err(ApiError::bad_request("displayName must not be empty"));
        }
        spec.insert("displayName".into(), json!(display_name));
    }
    if let Some(owner_sub) = body.owner_sub {
        let owner_sub = owner_sub.trim().to_string();
        owner_sub_update = Some(owner_sub.clone());
        spec.insert("ownerSub".into(), json!(owner_sub));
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

    let mut patch = json!({ "spec": spec });
    if let Some(owner_sub) = owner_sub_update {
        let mut labels = serde_json::Map::new();
        labels.insert(
            CONSUMER_OWNER_LABEL.to_string(),
            if owner_sub.is_empty() {
                Value::Null
            } else {
                json!(owner_sub)
            },
        );
        patch["metadata"] = json!({ "labels": labels });
    }

    let updated = state
        .consumer_api()
        .patch(&consumer, &PatchParams::default(), &Patch::Merge(&patch))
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
    let item = state.consumer_api().get(consumer).await?;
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
        .map_err(keycloak_error)?;

    let patch = json!({ "spec": { "oauthClientId": provisioned.client_id } });
    if let Err(err) = state
        .consumer_api()
        .patch(consumer, &PatchParams::default(), &Patch::Merge(&patch))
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
    let item = state.consumer_api().get(consumer).await?;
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
    if let Err(err) = state
        .consumer_api()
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

fn keycloak_error(err: crate::oauth::OAuthError) -> ApiError {
    match err {
        crate::oauth::OAuthError::Exists(client_id) => ApiError::new(
            StatusCode::CONFLICT,
            "oauth_client_exists",
            format!("Keycloak client `{client_id}` already exists"),
        ),
        crate::oauth::OAuthError::NotFound(detail) => {
            // The detail carries an internal admin path; keep it in the log.
            tracing::warn!(error = %detail, "Keycloak object not found");
            ApiError::not_found("the requested object was not found in the identity provider")
        }
        crate::oauth::OAuthError::Keycloak(detail) => {
            tracing::error!(error = %detail, "Keycloak request failed");
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "keycloak",
                "the identity provider request failed",
            )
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
    state.consumer_api().get(consumer).await?;
    ensure_credential_capacity(state, consumer).await?;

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

    let (deleted_credentials, deleted_subscriptions) =
        delete_consumer_core(&state, &consumer, query.force).await?;

    tracing::info!(
        target: "audit",
        action = "consumer.delete",
        actor = %auth.0.name,
        consumer = %consumer,
        credentials = deleted_credentials,
        subscriptions = deleted_subscriptions,
        forced = query.force,
        "consumer deleted"
    );

    Ok(StatusCode::NO_CONTENT)
}

/// Shared deletion path for publishers and self-service developers.
///
/// Subscriptions are removed first so a deleted consumer cannot keep catalog
/// grants alive on the next snapshot.
async fn delete_consumer_core(
    state: &AppState,
    consumer: &str,
    force: bool,
) -> Result<(usize, usize), ApiError> {
    let item = state.consumer_api().get(consumer).await?;

    if !force {
        let references = consumer_references(state, consumer).await?;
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

    let subscriptions = state
        .subscription_api()
        .list(&ListParams::default())
        .await?;
    let mut deleted_subscriptions = 0usize;
    for subscription in subscriptions.items {
        if subscription.spec.consumer != consumer {
            continue;
        }
        if let Some(name) = subscription.metadata.name {
            state
                .subscription_api()
                .delete(&name, &DeleteParams::default())
                .await?;
            state.catalog.remove_subscription(&name);
            deleted_subscriptions += 1;
        }
    }

    let selector = format!("{CREDENTIAL_CONSUMER_LABEL}={consumer}");
    let credentials = credential_api(state)
        .list(&ListParams::default().labels(&selector))
        .await?;
    let mut deleted_credentials = 0usize;
    for credential in credentials.items {
        if let Some(name) = credential.metadata.name {
            credential_api(state)
                .delete(&name, &DeleteParams::default())
                .await?;
            deleted_credentials += 1;
        }
    }

    revoke_oauth_client(state, consumer, &item).await;

    state
        .consumer_api()
        .delete(consumer, &DeleteParams::default())
        .await?;

    state.trigger_reconcile();
    Ok((deleted_credentials, deleted_subscriptions))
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

/// Enforce the per-consumer API-key cap before creating another Secret.
///
/// Two replicas can pass this check at the same time; the cap is therefore a
/// soft limit that converges on the next delete/list, not a hard invariant.
async fn ensure_credential_capacity(state: &AppState, consumer: &str) -> Result<(), ApiError> {
    let limit = state.settings.consumer_key_limit;
    if limit == 0 {
        return Ok(());
    }
    let selector = format!("{CREDENTIAL_CONSUMER_LABEL}={consumer}");
    let existing = credential_api(state)
        .list(&ListParams::default().labels(&selector))
        .await?
        .items
        .len() as u32;
    if existing < limit {
        return Ok(());
    }

    let mut error = ApiError::new(
        StatusCode::CONFLICT,
        "credential_limit_reached",
        format!("consumer `{consumer}` already has {existing} API key(s); the limit is {limit}"),
    );
    error.details = Some(json!({ "limit": limit, "existing": existing }));
    Err(error)
}

/// Enforce the per-consumer pending-subscription cap in the self-service flow.
async fn ensure_pending_subscription_capacity(
    state: &AppState,
    consumer: &str,
) -> Result<(), ApiError> {
    let limit = state.settings.pending_subscription_limit;
    if limit == 0 {
        return Ok(());
    }
    // Read the API server rather than the eventual catalog: the cap is a write
    // guard, and a lagging replica must not undercount pending requests.
    let pending = state
        .subscription_api()
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|subscription| {
            subscription.spec.consumer == consumer
                && subscription
                    .status
                    .as_ref()
                    .map(|status| status.phase == SubscriptionPhase::Pending)
                    .unwrap_or(true)
        })
        .count() as u32;
    if pending < limit {
        return Ok(());
    }

    let mut error = ApiError::new(
        StatusCode::CONFLICT,
        "subscription_limit_reached",
        format!("`{consumer}` already has {pending} pending subscription(s); the limit is {limit}"),
    );
    error.details = Some(json!({ "limit": limit, "pending": pending }));
    Err(error)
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
    let check = dial_upstream(
        &host,
        body.port,
        state.settings.upstream_test_allow_loopback,
    )
    .await;

    Ok(Json(match check {
        UpstreamCheck::Reachable => json!({
            "reachable": true,
            "address": address,
            "latencyMs": started.elapsed().as_millis() as u64,
        }),
        UpstreamCheck::Unreachable(error) => json!({
            "reachable": false,
            "address": address,
            "error": error,
        }),
        UpstreamCheck::TimedOut => json!({
            "reachable": false,
            "address": address,
            "error": "connection timed out after 2s",
        }),
        UpstreamCheck::Forbidden => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "forbidden_destination",
                "this destination is not allowed for upstream checks",
            ));
        }
    }))
}

enum UpstreamCheck {
    Reachable,
    Unreachable(String),
    TimedOut,
    Forbidden,
}

/// Resolve once, reject forbidden ranges, then dial the addresses we checked.
///
/// Resolving before connecting closes the DNS-rebinding window between a
/// hostname check and the actual connection.
async fn dial_upstream(host: &str, port: u16, allow_loopback: bool) -> UpstreamCheck {
    let started = std::time::Instant::now();
    let resolved = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::lookup_host((host, port)),
    )
    .await;

    let addresses: Vec<std::net::SocketAddr> = match resolved {
        Err(_) => return UpstreamCheck::TimedOut,
        Ok(Err(err)) => return UpstreamCheck::Unreachable(err.to_string()),
        Ok(Ok(addresses)) => addresses.collect(),
    };
    if addresses.is_empty() {
        return UpstreamCheck::Unreachable("host did not resolve".to_string());
    }
    if addresses
        .iter()
        .any(|address| forbidden_upstream(address.ip(), allow_loopback))
    {
        return UpstreamCheck::Forbidden;
    }

    let mut last_error = None;
    for address in addresses {
        let remaining = Duration::from_secs(2).saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return UpstreamCheck::TimedOut;
        }
        match tokio::time::timeout(remaining, tokio::net::TcpStream::connect(address)).await {
            Ok(Ok(_)) => return UpstreamCheck::Reachable,
            Ok(Err(err)) => last_error = Some(err.to_string()),
            Err(_) => return UpstreamCheck::TimedOut,
        }
    }

    UpstreamCheck::Unreachable(last_error.unwrap_or_else(|| "connection failed".to_string()))
}

/// Destinations the control plane must never dial for a publisher: its own
/// loopback services and cloud metadata/link-local endpoints.
fn forbidden_upstream(ip: std::net::IpAddr, allow_loopback: bool) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => {
            (!allow_loopback && v4.is_loopback())
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return forbidden_upstream(IpAddr::V4(v4), allow_loopback);
            }
            (!allow_loopback && v6.is_loopback())
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

// ---------------------------------------------------------------------------
// API catalog and subscriptions
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct CatalogListQuery {
    #[serde(default)]
    gateway: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateProductRequest {
    name: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    deprecated: Option<bool>,
    #[serde(default)]
    sunset_at: Option<String>,
    #[serde(default)]
    replacement: Option<String>,
    gateway: String,
    #[serde(default)]
    routes: Vec<String>,
    #[serde(default)]
    docs_url: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    listed: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProductRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    deprecated: Option<bool>,
    #[serde(default)]
    sunset_at: Option<String>,
    #[serde(default)]
    replacement: Option<String>,
    #[serde(default)]
    routes: Option<Vec<String>>,
    #[serde(default)]
    docs_url: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    listed: Option<bool>,
}

fn parse_product_state(
    value: Option<&str>,
    default: ProductState,
) -> Result<ProductState, ApiError> {
    match value {
        None => Ok(default),
        Some(value) => ProductState::parse(value)
            .ok_or_else(|| ApiError::bad_request("state must be `draft` or `published`")),
    }
}

fn parse_subscription_phase(value: Option<&str>) -> Result<Option<SubscriptionPhase>, ApiError> {
    match value {
        None | Some("") | Some("all") => Ok(None),
        Some(value) => SubscriptionPhase::parse(value).map(Some).ok_or_else(|| {
            ApiError::bad_request(
                "phase must be one of pending, approved, rejected, revoked, cancelled",
            )
        }),
    }
}

fn resolve_family(name: &str, family: Option<&str>) -> String {
    family
        .map(str::trim)
        .filter(|family| !family.is_empty())
        .unwrap_or(name)
        .to_string()
}

fn normalize_product_version(raw: &str) -> Result<String, ApiError> {
    ApiVersion::normalize(raw).ok_or_else(|| {
        ApiError::bad_request(format!(
            "version `{raw}` must look like `v1`, `v1beta2`, `v2alpha1`, or a semver pre-release"
        ))
    })
}

async fn ensure_unique_version(
    state: &AppState,
    family: &str,
    version: &str,
    exclude: Option<&str>,
) -> Result<(), ApiError> {
    let products = state.product_api().list(&ListParams::default()).await?;
    for product in products.items {
        let name = product.metadata.name.as_deref().unwrap_or_default();
        if Some(name) == exclude {
            continue;
        }
        let other_family = if product.spec.family.trim().is_empty() {
            name
        } else {
            product.spec.family.as_str()
        };
        if other_family == family && product.spec.version == version {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "version_exists",
                format!("`{family}` already has a `{version}` product (`{name}`)"),
            ));
        }
    }
    Ok(())
}

/// Every route in a URI-versioned product must live under `/<version>`.
async fn ensure_routes_under_version(
    state: &AppState,
    gateway: &str,
    routes: &[String],
    version: &str,
) -> Result<(), ApiError> {
    let Ok(parsed) = ApiVersion::parse(version) else {
        // Legacy free-form versions are metadata only.
        return Ok(());
    };
    let prefix = format!("/{}", parsed.canonical());
    let gateway = state
        .gateway_api()
        .get(gateway)
        .await
        .map_err(|_| ApiError::not_found(format!("gateway `{gateway}` not found")))?;

    let mut mismatched = Vec::new();
    for id in routes {
        let Some(route) = gateway
            .spec
            .bundle
            .routes
            .iter()
            .find(|route| &route.id == id)
        else {
            continue;
        };
        let path = route.path_prefix.trim_end_matches('/');
        if path != prefix && !path.starts_with(&format!("{prefix}/")) {
            mismatched.push(format!("`{}` uses `{}`", id, route.path_prefix));
        }
    }
    if mismatched.is_empty() {
        return Ok(());
    }
    Err(ApiError::bad_request(format!(
        "version `{version}` requires every route to start with `{prefix}`; {}",
        mismatched.join(", ")
    )))
}

/// The single URI version shared by every imported path, if there is one.
fn common_path_version(groups: &[crate::openapi::RouteGroup]) -> Option<String> {
    let mut version: Option<ApiVersion> = None;
    for group in groups {
        let first = group.path.trim_start_matches('/').split('/').next()?;
        let parsed = ApiVersion::parse(first).ok()?;
        match version {
            Some(existing) if existing != parsed => return None,
            Some(_) => {}
            None => version = Some(parsed),
        }
    }
    version.map(ApiVersion::canonical)
}

fn normalize_route_ids(routes: &[String]) -> Vec<String> {
    let mut routes: Vec<String> = routes
        .iter()
        .map(|route| route.trim().to_string())
        .filter(|route| !route.is_empty())
        .collect();
    routes.sort();
    routes.dedup();
    routes
}

/// A product must point at real routes on a real gateway, otherwise publishers
/// create catalog entries that can never grant access.
async fn validate_product_routes(
    state: &AppState,
    gateway: &str,
    routes: &[String],
) -> Result<Vec<String>, ApiError> {
    if gateway.trim().is_empty() {
        return Err(ApiError::bad_request("gateway is required"));
    }
    if routes.is_empty() {
        return Err(ApiError::bad_request(
            "a product needs at least one route from its gateway",
        ));
    }

    let gateway = state
        .gateway_api()
        .get(gateway)
        .await
        .map_err(|_| ApiError::not_found(format!("gateway `{gateway}` not found")))?;
    let known: BTreeSet<&str> = gateway
        .spec
        .bundle
        .routes
        .iter()
        .map(|route| route.id.as_str())
        .collect();
    let missing: Vec<&String> = routes
        .iter()
        .filter(|route| !known.contains(route.as_str()))
        .collect();
    if !missing.is_empty() {
        return Err(ApiError::bad_request(format!(
            "unknown route(s) on gateway `{}`: {}",
            gateway.metadata.name.as_deref().unwrap_or_default(),
            missing
                .iter()
                .map(|route| format!("`{route}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }

    Ok(routes.to_vec())
}

fn product_summary(product: &ApiProduct, state: &AppState) -> Value {
    let name = product.metadata.name.clone().unwrap_or_default();
    let family = if product.spec.family.trim().is_empty() {
        name.clone()
    } else {
        product.spec.family.clone()
    };
    let version = crate::version::ApiVersion::parse(&product.spec.version).ok();
    let subscriptions = state.catalog.subscriptions_for_product(&name);
    let count = |phase: SubscriptionPhase| {
        subscriptions
            .iter()
            .filter(|subscription| {
                subscription
                    .status
                    .as_ref()
                    .map(|status| status.phase)
                    .unwrap_or_default()
                    == phase
            })
            .count()
    };

    json!({
        "name": name,
        "title": product.spec.title,
        "description": product.spec.description,
        "version": product.spec.version,
        "family": family,
        "major": version.map(|value| value.major),
        "stability": version.map(|value| value.stability.as_str()),
        "ordinal": version.and_then(|value| value.ordinal),
        "prerelease": version.map(|value| value.is_prerelease()),
        "deprecated": product.spec.deprecated,
        "sunsetAt": product.spec.sunset_at,
        "replacement": product.spec.replacement,
        "gateway": product.spec.gateway,
        "routes": product.spec.routes,
        "docsUrl": product.spec.docs_url,
        "state": product.spec.state.as_str(),
        "listed": product.spec.listed,
        "subscriptionCount": subscriptions.len(),
        "pendingSubscriptions": count(SubscriptionPhase::Pending),
        "approvedSubscriptions": count(SubscriptionPhase::Approved),
        "operationCount": product.spec.operations.len(),
        "openapi": !product.spec.openapi_config_map.trim().is_empty(),
        "openapiHash": product.spec.openapi_hash,
        "openapiHost": product.spec.openapi_host,
        "openapiUpstream": product.spec.openapi_upstream,
        "openapiPolicies": product.spec.openapi_policies,
        "openapiRoutes": product.spec.openapi_routes,
        "portalPath": format!("/developer/catalog/{name}"),
        "createdAt": product
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|time| time.0.to_string()),
    })
}

fn subscription_summary(subscription: &Subscription, state: &AppState) -> Value {
    let product = state.catalog.product(&subscription.spec.product);
    let status = subscription.status.as_ref();
    let phase = status.map(|status| status.phase).unwrap_or_default();

    json!({
        "name": subscription.metadata.name,
        "consumer": subscription.spec.consumer,
        "product": subscription.spec.product,
        "message": subscription.spec.message,
        "phase": phase.as_str(),
        "reason": status.map(|status| status.reason.clone()).unwrap_or_default(),
        "decidedBy": status.map(|status| status.decided_by.clone()).unwrap_or_default(),
        "decidedAt": status.and_then(|status| status.decided_at.clone()),
        "gateway": product.as_ref().map(|product| product.spec.gateway.clone()),
        "productTitle": product.as_ref().map(|product| product.spec.title.clone()),
        "version": product.as_ref().map(|product| product.spec.version.clone()),
        "routes": product.as_ref().map(|product| product.spec.routes.clone()),
        "docsUrl": product.as_ref().map(|product| product.spec.docs_url.clone()),
        "createdAt": subscription
            .metadata
            .creation_timestamp
            .as_ref()
            .map(|time| time.0.to_string()),
    })
}

fn my_subscription(subscription: Option<&Subscription>) -> Value {
    match subscription {
        None => Value::Null,
        Some(subscription) => {
            let status = subscription.status.as_ref();
            json!({
                "name": subscription.metadata.name,
                "phase": status.map(|status| status.phase).unwrap_or_default().as_str(),
                "reason": status.map(|status| status.reason.clone()).unwrap_or_default(),
            })
        }
    }
}

async fn list_catalog(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
    Query(query): Query<CatalogListQuery>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;

    let page = state.catalog.products_page(
        query.gateway.as_deref(),
        false,
        query.limit,
        query.cursor.as_deref(),
    );
    Ok(Json(json!({
        "items": page.items.iter().map(|product| product_summary(product, &state)).collect::<Vec<_>>(),
        "next": page.next,
        "generation": state.catalog.generation(),
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportOpenApiRequest {
    gateway: String,
    upstream: String,
    name: String,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    policies: Vec<String>,
    #[serde(default)]
    listed: bool,
    spec: String,
    /// Gateway `resourceVersion` the caller last saw, for draft CAS.
    #[serde(default)]
    if_match: Option<String>,
}

async fn import_openapi(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
    Json(body): Json<ImportOpenApiRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    if body.spec.len() > crate::openapi::MAX_SPEC_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "spec_too_large",
            format!(
                "OpenAPI spec exceeds the {} byte limit",
                crate::openapi::MAX_SPEC_BYTES
            ),
        ));
    }

    let name = body.name.trim().to_string();
    if !is_dns_label(&name) {
        return Err(ApiError::bad_request(
            "product name must be a lowercase DNS label (letters, digits, `-`, max 63)",
        ));
    }

    if state.product_api().get(&name).await.is_ok() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "product_exists",
            format!("product `{name}` already exists"),
        ));
    }

    let config_map_name = format!("pingoway-openapi-{name}");
    if configmap_api(&state).get(&config_map_name).await.is_ok() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "openapi_exists",
            format!("OpenAPI ConfigMap `{config_map_name}` already exists"),
        ));
    }

    let parsed = crate::openapi::parse_spec(&body.spec)
        .map_err(|message| ApiError::bad_request(format!("invalid OpenAPI spec: {message}")))?;
    let path_version = common_path_version(&parsed.groups);
    let version = path_version
        .clone()
        .unwrap_or_else(|| parsed.version.clone());
    let family = resolve_family(&name, body.family.as_deref());
    ensure_unique_version(&state, &family, &version, None).await?;

    let mut warnings = parsed.warnings.clone();
    if path_version.is_none() {
        warnings.push(
            "paths are not prefixed with an API version; the product version is metadata only"
                .to_string(),
        );
    } else if let Some(normalized) = ApiVersion::normalize(&parsed.version) {
        if normalized != version {
            warnings.push(format!(
                "spec info.version `{}` does not match the path version `{version}`",
                parsed.version
            ));
        }
    } else if !parsed.version.trim().is_empty() {
        warnings.push(format!(
            "spec info.version `{}` could not be normalized; using `{version}`",
            parsed.version
        ));
    }

    let host = body
        .host
        .as_deref()
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(str::to_string)
        .or(parsed.host.clone())
        .ok_or_else(|| {
            ApiError::bad_request("OpenAPI spec has no absolute server URL; pass `host` explicitly")
        })?;

    let gateway_name = body.gateway.trim().to_string();
    let gateway = state
        .gateway_api()
        .get(&gateway_name)
        .await
        .map_err(|_| ApiError::not_found(format!("gateway `{gateway_name}` not found")))?;
    let upstream = body.upstream.trim().to_string();
    if !gateway
        .spec
        .bundle
        .upstreams
        .iter()
        .any(|known| known.id == upstream)
    {
        return Err(ApiError::bad_request(format!(
            "gateway `{gateway_name}` has no upstream `{upstream}`"
        )));
    }

    let mut policies: Vec<String> = body
        .policies
        .iter()
        .map(|policy| policy.trim().to_string())
        .filter(|policy| !policy.is_empty())
        .collect();
    policies.sort();
    policies.dedup();

    let routes: Vec<RouteSpec> = parsed
        .groups
        .iter()
        .map(|group| RouteSpec {
            id: crate::openapi::route_id(&name, &group.path, group.exact),
            host: Some(host.clone()),
            path_prefix: group.path.clone(),
            exact: group.exact,
            methods: group.methods.clone(),
            priority: 0,
            upstream: upstream.clone(),
            strip_prefix: false,
            policies: policies.clone(),
            timeout_ms: None,
        })
        .collect();
    let route_ids: Vec<String> = routes.iter().map(|route| route.id.clone()).collect();
    ensure_routes_under_version(&state, &gateway_name, &route_ids, &version).await?;

    let mut bundle = gateway.spec.bundle.clone();
    let route_ids_set: BTreeSet<&str> = bundle
        .routes
        .iter()
        .map(|route| route.id.as_str())
        .collect();
    if let Some(collision) = route_ids
        .iter()
        .find(|route| route_ids_set.contains(route.as_str()))
    {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "route_exists",
            format!("route `{collision}` already exists on gateway `{gateway_name}`"),
        ));
    }
    bundle.routes.extend(routes.clone());

    compile_for_validation(&state, &bundle, &gateway_name, 0, &Utc::now().to_rfc3339()).await?;

    let hash = blake3::hash(body.spec.as_bytes()).to_hex().to_string();
    let mut labels = BTreeMap::new();
    labels.insert("pingoway.dev/product".to_string(), name.clone());
    labels.insert("pingoway.dev/openapi".to_string(), "true".to_string());
    let config_map = ConfigMap {
        metadata: ObjectMeta {
            name: Some(config_map_name.clone()),
            labels: Some(labels),
            ..ObjectMeta::default()
        },
        data: Some(BTreeMap::from([("spec".to_string(), body.spec.clone())])),
        ..ConfigMap::default()
    };
    configmap_api(&state)
        .create(&PostParams::default(), &config_map)
        .await?;

    let mut draft_patch = json!({ "spec": { "bundle": bundle } });
    if let Some(expected) = body
        .if_match
        .as_deref()
        .or(gateway.metadata.resource_version.as_deref())
    {
        draft_patch["metadata"] = json!({ "resourceVersion": expected });
    }
    let patched = match state
        .gateway_api()
        .patch(
            &gateway_name,
            &PatchParams::default(),
            &Patch::Merge(&draft_patch),
        )
        .await
    {
        Ok(patched) => patched,
        Err(err) => {
            let _ = configmap_api(&state)
                .delete(&config_map_name, &DeleteParams::default())
                .await;
            return Err(draft_patch_error(err));
        }
    };
    let patched_version = patched.metadata.resource_version;

    let title = body
        .title
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(parsed.title);
    let product = ApiProduct {
        metadata: ObjectMeta {
            name: Some(name.clone()),
            ..ObjectMeta::default()
        },
        spec: ApiProductSpec {
            title,
            description: parsed.description,
            version,
            family,
            gateway: gateway_name.clone(),
            routes: route_ids.clone(),
            docs_url: parsed.docs_url,
            state: ProductState::Draft,
            listed: body.listed,
            operations: parsed.operations,
            openapi_config_map: config_map_name.clone(),
            openapi_hash: hash.clone(),
            openapi_routes: route_ids.clone(),
            openapi_host: host.clone(),
            openapi_upstream: upstream.clone(),
            openapi_policies: policies.clone(),
            deprecated: false,
            sunset_at: None,
            replacement: String::new(),
        },
    };

    let created = match state
        .product_api()
        .create(&PostParams::default(), &product)
        .await
    {
        Ok(created) => created,
        Err(err) => {
            restore_gateway_bundle(
                &state,
                &gateway_name,
                &gateway.spec.bundle,
                patched_version.as_deref(),
            )
            .await;
            let _ = configmap_api(&state)
                .delete(&config_map_name, &DeleteParams::default())
                .await;
            return Err(err.into());
        }
    };

    state.catalog.upsert_product(created.clone());
    state.trigger_reconcile();
    tracing::info!(
        target: "audit",
        action = "catalog.import_openapi",
        actor = %auth.0.name,
        product = %name,
        gateway = %gateway_name,
        operations = created.spec.operations.len(),
        routes = route_ids.len(),
        hash = %hash,
        "imported OpenAPI product"
    );

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "product": product_summary(&created, &state),
            "routes": route_ids,
            "operations": created.spec.operations.len(),
            "warnings": warnings,
        })),
    ))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ReimportMode {
    #[default]
    Draft,
    Publish,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenApiReimportRequest {
    spec: String,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    upstream: Option<String>,
    #[serde(default)]
    policies: Option<Vec<String>>,
    #[serde(default)]
    title: Option<String>,
    /// Delete routes that disappeared from the spec instead of keeping them.
    #[serde(default)]
    prune: bool,
    #[serde(default)]
    mode: ReimportMode,
    /// Gateway `resourceVersion` the caller last saw, for draft CAS.
    #[serde(default)]
    if_match: Option<String>,
    #[serde(default)]
    message: String,
    #[serde(default)]
    prune_oldest: bool,
}

struct ReimportPlan {
    product: ApiProduct,
    gateway: Gateway,
    parsed: crate::openapi::ParsedSpec,
    host: String,
    upstream: String,
    policies: Vec<String>,
    title: String,
    description: String,
    version: String,
    docs_url: String,
    hash: String,
    managed: BTreeSet<String>,
    plan: openapi_diff::Plan,
}

/// Routes this product generated, including any the publisher hid. Legacy
/// products imported before `openapiRoutes` existed fall back to the id prefix.
fn managed_route_ids(product: &ApiProduct) -> BTreeSet<String> {
    if !product.spec.openapi_routes.is_empty() {
        return product.spec.openapi_routes.iter().cloned().collect();
    }
    let name = product.metadata.name.as_deref().unwrap_or_default();
    let prefix = format!("import-{name}-");
    product
        .spec
        .routes
        .iter()
        .filter(|id| id.starts_with(&prefix))
        .cloned()
        .collect()
}

fn resolve_override(value: Option<&String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

async fn prepare_reimport(
    state: &AppState,
    product_name: &str,
    body: &OpenApiReimportRequest,
) -> Result<ReimportPlan, ApiError> {
    if body.spec.len() > crate::openapi::MAX_SPEC_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "spec_too_large",
            format!(
                "OpenAPI spec exceeds the {} byte limit",
                crate::openapi::MAX_SPEC_BYTES
            ),
        ));
    }

    let product = state
        .product_api()
        .get(product_name)
        .await
        .map_err(|_| ApiError::not_found(format!("product `{product_name}` not found")))?;
    if product.spec.openapi_config_map.trim().is_empty() {
        return Err(ApiError::bad_request(format!(
            "product `{product_name}` was not imported from an OpenAPI document"
        )));
    }

    let mut parsed = crate::openapi::parse_spec(&body.spec)
        .map_err(|message| ApiError::bad_request(format!("invalid OpenAPI spec: {message}")))?;

    let path_version = common_path_version(&parsed.groups);
    if let Some(detected) = path_version.as_deref() {
        if detected != product.spec.version {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "version_mismatch",
                format!(
                    "spec paths use `{detected}` but product `{product_name}` is `{}`; create a new product for a new version",
                    product.spec.version
                ),
            ));
        }
    } else if ApiVersion::parse(&product.spec.version).is_ok() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "version_prefix_missing",
            format!(
                "product `{product_name}` is URI-versioned (`{}`); spec paths must start with `/{}`",
                product.spec.version, product.spec.version
            ),
        ));
    }

    if path_version.is_none() {
        parsed.warnings.push(
            "paths are not prefixed with an API version; the product version is metadata only"
                .to_string(),
        );
    } else if let Some(normalized) = ApiVersion::normalize(&parsed.version) {
        if normalized != product.spec.version {
            parsed.warnings.push(format!(
                "spec info.version `{}` does not match the path version `{}`",
                parsed.version, product.spec.version
            ));
        }
    }

    let version = path_version.unwrap_or_else(|| parsed.version.clone());

    let gateway = state
        .gateway_api()
        .get(&product.spec.gateway)
        .await
        .map_err(|_| {
            ApiError::not_found(format!("gateway `{}` not found", product.spec.gateway))
        })?;

    let managed = managed_route_ids(&product);
    let existing: Vec<Existing> = gateway
        .spec
        .bundle
        .routes
        .iter()
        .filter(|route| managed.contains(&route.id))
        .map(|route| Existing {
            spec: route.clone(),
            exposed: product.spec.routes.contains(&route.id),
        })
        .collect();

    let host = resolve_override(body.host.as_ref())
        .or_else(|| resolve_override(Some(&product.spec.openapi_host)))
        .or_else(|| parsed.host.clone())
        .or_else(|| existing.first().and_then(|route| route.spec.host.clone()))
        .ok_or_else(|| {
            ApiError::bad_request("OpenAPI spec has no absolute server URL; pass `host` explicitly")
        })?;

    let upstream = resolve_override(body.upstream.as_ref())
        .or_else(|| resolve_override(Some(&product.spec.openapi_upstream)))
        .or_else(|| existing.first().map(|route| route.spec.upstream.clone()))
        .ok_or_else(|| ApiError::bad_request("upstream is required; pass `upstream` explicitly"))?;
    if !gateway
        .spec
        .bundle
        .upstreams
        .iter()
        .any(|known| known.id == upstream)
    {
        return Err(ApiError::bad_request(format!(
            "gateway `{}` has no upstream `{upstream}`",
            product.spec.gateway
        )));
    }

    let policies = match body.policies.as_ref() {
        Some(policies) => normalize_route_ids(policies),
        None if !product.spec.openapi_policies.is_empty() => product.spec.openapi_policies.clone(),
        None => existing
            .first()
            .map(|route| route.spec.policies.clone())
            .unwrap_or_default(),
    };

    let title = resolve_override(body.title.as_ref()).unwrap_or_else(|| parsed.title.clone());
    let description = if parsed.description.is_empty() {
        product.spec.description.clone()
    } else {
        parsed.description.clone()
    };
    let docs_url = if parsed.docs_url.is_empty() {
        product.spec.docs_url.clone()
    } else {
        parsed.docs_url.clone()
    };

    let plan = openapi_diff::plan(PlanInput {
        product: product_name,
        existing: &existing,
        previous_operations: &product.spec.operations,
        previous_title: &product.spec.title,
        previous_description: &product.spec.description,
        previous_version: &product.spec.version,
        parsed: &parsed,
        host: &host,
        upstream: &upstream,
        policies: &policies,
        title: Some(&title),
        description: Some(&description),
        version: Some(&version),
        prune: body.prune,
    });

    let hash = blake3::hash(body.spec.as_bytes()).to_hex().to_string();

    Ok(ReimportPlan {
        product,
        gateway,
        parsed,
        host,
        upstream,
        policies,
        title,
        description,
        version,
        docs_url,
        hash,
        managed,
        plan,
    })
}

async fn diff_openapi(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, product)): Path<(String, String)>,
    Json(body): Json<OpenApiReimportRequest>,
) -> Result<Json<SpecDiff>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;
    let prepared = prepare_reimport(&state, &product, &body).await?;
    Ok(Json(prepared.plan.diff))
}

async fn reimport_openapi(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, product)): Path<(String, String)>,
    Json(body): Json<OpenApiReimportRequest>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let prepared = prepare_reimport(&state, &product, &body).await?;
    let unchanged =
        prepared.plan.diff.unchanged && prepared.product.spec.openapi_hash == prepared.hash;
    if unchanged {
        return Ok(Json(json!({
            "product": product_summary(&prepared.product, &state),
            "diff": prepared.plan.diff,
            "unchanged": true,
            "pendingPublish": false,
            "revision": Value::Null,
            "pruned": Vec::<String>::new(),
        })));
    }

    // Build the next product route list before touching anything.
    let unmanaged_previous: BTreeSet<String> = prepared
        .product
        .spec
        .routes
        .iter()
        .filter(|id| !prepared.managed.contains(*id))
        .cloned()
        .collect();
    let mut next_product_routes: Vec<String> = unmanaged_previous.into_iter().collect();
    next_product_routes.extend(prepared.plan.product_routes.iter().cloned());
    next_product_routes.sort();
    next_product_routes.dedup();
    if next_product_routes.is_empty() {
        return Err(ApiError::bad_request(
            "reimport would leave the product without any routes",
        ));
    }

    let mut next_bundle = prepared.gateway.spec.bundle.clone();
    next_bundle
        .routes
        .retain(|route| !prepared.managed.contains(&route.id));
    next_bundle
        .routes
        .extend(prepared.plan.routes.iter().cloned());
    for id in &prepared.plan.kept {
        if let Some(route) = prepared
            .gateway
            .spec
            .bundle
            .routes
            .iter()
            .find(|route| &route.id == id)
        {
            next_bundle.routes.push(route.clone());
        }
    }

    // Fail before writing if the resulting bundle cannot compile.
    compile_for_validation(
        &state,
        &next_bundle,
        &prepared.product.spec.gateway,
        0,
        &Utc::now().to_rfc3339(),
    )
    .await?;

    if body.mode == ReimportMode::Publish {
        ensure_publish_capacity(
            &state,
            &prepared.product.spec.gateway,
            &prepared.gateway,
            body.prune_oldest,
        )
        .await?;
    }

    let config_map = prepared.product.spec.openapi_config_map.trim().to_string();
    let original_spec = read_openapi_spec(&state, &config_map).await?;

    if let Err(err) = configmap_api(&state)
        .patch(
            &config_map,
            &PatchParams::default(),
            &Patch::Merge(&json!({ "data": { "spec": body.spec } })),
        )
        .await
    {
        return Err(err.into());
    }

    let mut draft_patch = json!({ "spec": { "bundle": next_bundle.clone() } });
    if let Some(expected) = body.if_match.as_deref() {
        draft_patch["metadata"] = json!({ "resourceVersion": expected });
    }
    let patched = match state
        .gateway_api()
        .patch(
            &prepared.product.spec.gateway,
            &PatchParams::default(),
            &Patch::Merge(&draft_patch),
        )
        .await
    {
        Ok(patched) => patched,
        Err(err) => {
            restore_openapi_spec(&state, &config_map, &original_spec).await;
            return Err(draft_patch_error(err));
        }
    };
    let patched_version = patched.metadata.resource_version;

    let product_patch = json!({
        "title": prepared.title,
        "description": prepared.description,
        "version": prepared.version,
        "docsUrl": prepared.docs_url,
        "routes": next_product_routes,
        "operations": prepared.parsed.operations,
        "openapiHash": prepared.hash,
        "openapiHost": prepared.host,
        "openapiUpstream": prepared.upstream,
        "openapiPolicies": prepared.policies,
        "openapiRoutes": prepared.plan.managed,
    });

    let updated = match state
        .product_api()
        .patch(
            &product,
            &PatchParams::default(),
            &Patch::Merge(&json!({ "spec": product_patch })),
        )
        .await
    {
        Ok(updated) => updated,
        Err(err) => {
            restore_gateway_bundle(
                &state,
                &prepared.product.spec.gateway,
                &prepared.gateway.spec.bundle,
                patched_version.as_deref(),
            )
            .await;
            restore_openapi_spec(&state, &config_map, &original_spec).await;
            return Err(err.into());
        }
    };

    let publish = match body.mode {
        ReimportMode::Draft => Value::Null,
        ReimportMode::Publish => {
            let result = publish_gateway(
                &state,
                &auth,
                &prepared.product.spec.gateway,
                PublishRequest {
                    message: body.message,
                    prune_oldest: body.prune_oldest,
                },
                None,
                false,
            )
            .await;
            match result {
                Ok(value) => value,
                Err(err) => {
                    restore_gateway_bundle(
                        &state,
                        &prepared.product.spec.gateway,
                        &prepared.gateway.spec.bundle,
                        patched_version.as_deref(),
                    )
                    .await;
                    restore_product_spec(
                        &state,
                        &product,
                        &prepared.product.spec,
                        updated.metadata.resource_version.as_deref(),
                    )
                    .await;
                    restore_openapi_spec(&state, &config_map, &original_spec).await;
                    state.catalog.upsert_product(prepared.product.clone());
                    state.trigger_reconcile();
                    return Err(err);
                }
            }
        }
    };

    state.catalog.upsert_product(updated.clone());
    state.trigger_reconcile();

    let pending_publish = match body.mode {
        ReimportMode::Publish => false,
        ReimportMode::Draft => {
            let active_name = prepared.gateway.spec.active_revision.clone();
            let active_bundle = match active_name {
                None => None,
                Some(name) => list_revisions_for(&state, &prepared.product.spec.gateway)
                    .await
                    .ok()
                    .and_then(|revisions| {
                        revisions
                            .into_iter()
                            .find(|revision| revision.metadata.name.as_deref() == Some(&name))
                            .map(|revision| revision.spec.bundle)
                    }),
            };
            active_bundle
                .map(|bundle| bundle != next_bundle)
                .unwrap_or(true)
        }
    };

    tracing::info!(
        target: "audit",
        action = "catalog.reimport_openapi",
        actor = %auth.0.name,
        product = %product,
        gateway = %prepared.product.spec.gateway,
        operations = updated.spec.operations.len(),
        routes = updated.spec.routes.len(),
        added = prepared.plan.diff.routes.added.len(),
        updated = prepared.plan.diff.routes.updated.len(),
        removed = prepared.plan.diff.routes.removed.len(),
        orphaned = prepared.plan.diff.routes.orphaned.len(),
        mode = ?body.mode,
        hash = %prepared.hash,
        "reimported OpenAPI product"
    );

    Ok(Json(json!({
        "product": product_summary(&updated, &state),
        "diff": prepared.plan.diff,
        "unchanged": false,
        "pendingPublish": pending_publish,
        "revision": publish.get("revision").cloned().unwrap_or(Value::Null),
        "pruned": publish.get("pruned").cloned().unwrap_or_else(|| json!([])),
    })))
}

async fn read_openapi_spec(state: &AppState, config_map: &str) -> Result<String, ApiError> {
    let config_map = configmap_api(state).get(config_map).await?;
    config_map
        .data
        .and_then(|data| data.get("spec").cloned())
        .ok_or_else(|| ApiError::not_found("OpenAPI ConfigMap has no `spec` key"))
}

async fn restore_openapi_spec(state: &AppState, config_map: &str, spec: &str) {
    if let Err(err) = configmap_api(state)
        .patch(
            config_map,
            &PatchParams::default(),
            &Patch::Merge(&json!({ "data": { "spec": spec } })),
        )
        .await
    {
        tracing::error!(%config_map, %err, "could not restore the OpenAPI spec after a failed reimport");
    }
}

/// Map a lost optimistic-concurrency race on a draft write to a 409.
fn draft_patch_error(err: kube::Error) -> ApiError {
    match err {
        kube::Error::Api(response) if response.code == 409 => ApiError::new(
            StatusCode::CONFLICT,
            "draft_conflict",
            "the gateway draft changed; retry with the latest resourceVersion",
        ),
        other => other.into(),
    }
}

async fn restore_gateway_bundle(
    state: &AppState,
    gateway: &str,
    bundle: &SpecBundle,
    expected_version: Option<&str>,
) {
    let mut patch = json!({ "spec": { "bundle": bundle } });
    if let Some(expected) = expected_version {
        // Only undo our own write. If another edit landed after it, the patch
        // conflicts and the newer draft is left alone.
        patch["metadata"] = json!({ "resourceVersion": expected });
    }
    if let Err(err) = state
        .gateway_api()
        .patch(gateway, &PatchParams::default(), &Patch::Merge(&patch))
        .await
    {
        tracing::error!(%gateway, %err, "could not restore the gateway draft after a failed reimport");
    }
}

async fn restore_product_spec(
    state: &AppState,
    product: &str,
    spec: &ApiProductSpec,
    expected_version: Option<&str>,
) {
    let Ok(value) = serde_json::to_value(spec) else {
        return;
    };
    let mut patch = json!({ "spec": value });
    if let Some(expected) = expected_version {
        patch["metadata"] = json!({ "resourceVersion": expected });
    }
    if let Err(err) = state
        .product_api()
        .patch(product, &PatchParams::default(), &Patch::Merge(&patch))
        .await
    {
        tracing::error!(%product, %err, "could not restore the product after a failed reimport");
    }
}

#[derive(Debug, Default, Deserialize)]
struct OpenApiQuery {
    /// Return `Content-Disposition: attachment` instead of `inline`.
    /// Accepts `1`, `true`, `yes`, or `on`.
    #[serde(default)]
    download: Option<String>,
}

impl OpenApiQuery {
    fn download(&self) -> bool {
        matches!(self.download.as_deref(), Some("1" | "true" | "yes" | "on"))
    }
}

async fn get_product_openapi(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, product)): Path<(String, String)>,
    Query(query): Query<OpenApiQuery>,
) -> Result<Response, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;
    openapi_response(&state, &product, query.download()).await
}

async fn me_get_product_openapi(
    State(state): State<AppState>,
    auth: Auth,
    Path(product): Path<String>,
    Query(query): Query<OpenApiQuery>,
) -> Result<Response, ApiError> {
    auth.require(Role::Consumer)?;
    let item = state
        .catalog
        .product(&product)
        .filter(|product| product.spec.state == ProductState::Published)
        .ok_or_else(|| ApiError::not_found(format!("product `{product}` not found")))?;
    openapi_response_for(&state, &item, query.download()).await
}

async fn openapi_response(
    state: &AppState,
    product: &str,
    download: bool,
) -> Result<Response, ApiError> {
    let item = state
        .catalog
        .product(product)
        .ok_or_else(|| ApiError::not_found(format!("product `{product}` not found")))?;
    openapi_response_for(state, &item, download).await
}

async fn openapi_response_for(
    state: &AppState,
    product: &ApiProduct,
    download: bool,
) -> Result<Response, ApiError> {
    let name = product
        .metadata
        .name
        .as_deref()
        .ok_or_else(|| ApiError::not_found("product has no name"))?;
    if product.spec.openapi_config_map.trim().is_empty() {
        return Err(ApiError::not_found(format!(
            "product `{name}` has no OpenAPI spec"
        )));
    }
    let config_map = configmap_api(state)
        .get(product.spec.openapi_config_map.trim())
        .await?;
    let spec = config_map
        .data
        .and_then(|data| data.get("spec").cloned())
        .ok_or_else(|| ApiError::not_found("OpenAPI ConfigMap has no `spec` key"))?;
    let (content_type, extension) = if spec.trim_start().starts_with('{') {
        ("application/json", "json")
    } else {
        ("application/yaml", "yaml")
    };
    let disposition = if download { "attachment" } else { "inline" };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(
            header::CONTENT_DISPOSITION,
            format!("{disposition}; filename=\"{name}.openapi.{extension}\""),
        )
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(spec))
        .map_err(|err| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "response",
                err.to_string(),
            )
        })
}

async fn get_product(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, product)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;
    let product = state
        .catalog
        .product(&product)
        .ok_or_else(|| ApiError::not_found(format!("product `{product}` not found")))?;
    let mut summary = product_summary(&product, &state);
    summary["operations"] = json!(product.spec.operations);
    Ok(Json(summary))
}

async fn create_product(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
    Json(body): Json<CreateProductRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let name = body.name.trim().to_string();
    if !is_dns_label(&name) {
        return Err(ApiError::bad_request(
            "product name must be a lowercase DNS label (letters, digits, `-`, max 63)",
        ));
    }
    let routes = normalize_route_ids(&body.routes);
    let routes = validate_product_routes(&state, body.gateway.trim(), &routes).await?;
    let product_state = parse_product_state(body.state.as_deref(), ProductState::Draft)?;

    let version = normalize_product_version(
        body.version
            .as_deref()
            .filter(|version| !version.trim().is_empty())
            .unwrap_or("v1"),
    )?;
    let family = resolve_family(&name, body.family.as_deref());
    ensure_unique_version(&state, &family, &version, None).await?;
    ensure_routes_under_version(&state, body.gateway.trim(), &routes, &version).await?;
    let deprecated = body.deprecated.unwrap_or(false);
    let sunset_at = body
        .sunset_at
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.trim().to_string());
    let replacement = body
        .replacement
        .map(|value| value.trim().to_string())
        .unwrap_or_default();

    let title = body
        .title
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| name.clone());
    let docs_url = body.docs_url.unwrap_or_default().trim().to_string();
    validate_docs_url(&docs_url)?;

    let product = ApiProduct {
        metadata: ObjectMeta {
            name: Some(name.clone()),
            ..ObjectMeta::default()
        },
        spec: ApiProductSpec {
            title,
            description: body.description.unwrap_or_default(),
            version,
            family,
            gateway: body.gateway.trim().to_string(),
            routes,
            docs_url,
            state: product_state,
            listed: body.listed.unwrap_or(false),
            operations: Vec::new(),
            openapi_config_map: String::new(),
            openapi_hash: String::new(),
            openapi_routes: Vec::new(),
            openapi_host: String::new(),
            openapi_upstream: String::new(),
            openapi_policies: Vec::new(),
            deprecated,
            sunset_at,
            replacement,
        },
    };

    let created = state
        .product_api()
        .create(&PostParams::default(), &product)
        .await?;
    state.catalog.upsert_product(created.clone());
    state.trigger_reconcile();

    tracing::info!(
        target: "audit",
        action = "catalog.create",
        actor = %auth.0.name,
        product = %name,
        gateway = %created.spec.gateway,
        "API product created"
    );
    Ok((StatusCode::CREATED, Json(product_summary(&created, &state))))
}

async fn update_product(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, product)): Path<(String, String)>,
    Json(body): Json<UpdateProductRequest>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let existing = state.product_api().get(&product).await?;
    let next_version = match body.version.as_deref() {
        Some(value) => normalize_product_version(value)?,
        None => existing.spec.version.clone(),
    };
    let next_family = match body.family.as_deref() {
        Some(value) => resolve_family(&product, Some(value)),
        None => resolve_family(&product, Some(&existing.spec.family)),
    };

    let mut spec = serde_json::Map::new();

    if let Some(title) = body.title {
        let title = title.trim().to_string();
        if title.is_empty() {
            return Err(ApiError::bad_request("title must not be empty"));
        }
        spec.insert("title".into(), json!(title));
    }
    if let Some(description) = body.description {
        spec.insert("description".into(), json!(description));
    }
    if body.version.is_some() {
        spec.insert("version".into(), json!(next_version.clone()));
    }
    if body.family.is_some() {
        spec.insert("family".into(), json!(next_family.clone()));
    }
    if let Some(deprecated) = body.deprecated {
        spec.insert("deprecated".into(), json!(deprecated));
    }
    if let Some(sunset_at) = body.sunset_at {
        let value = sunset_at.trim();
        if value.is_empty() {
            spec.insert("sunsetAt".into(), Value::Null);
        } else {
            spec.insert("sunsetAt".into(), json!(value));
        }
    }
    if let Some(replacement) = body.replacement {
        spec.insert("replacement".into(), json!(replacement.trim()));
    }
    if let Some(docs_url) = body.docs_url {
        let docs_url = docs_url.trim().to_string();
        validate_docs_url(&docs_url)?;
        spec.insert("docsUrl".into(), json!(docs_url));
    }

    let next_gateway = existing.spec.gateway.clone();
    let next_routes = match body.routes.as_ref() {
        Some(routes) => {
            let routes = normalize_route_ids(routes);
            validate_product_routes(&state, &next_gateway, &routes).await?
        }
        None => existing.spec.routes.clone(),
    };

    let version_changed = next_version != existing.spec.version;
    let family_changed = next_family != existing.spec.family;
    if version_changed || family_changed {
        ensure_unique_version(&state, &next_family, &next_version, Some(&product)).await?;
    }
    // Legacy products may have a URI-shaped version with unversioned routes.
    // Only enforce the prefix when the version changes or routes are edited.
    if version_changed || body.routes.is_some() {
        ensure_routes_under_version(&state, &next_gateway, &next_routes, &next_version).await?;
    }

    let next_state = parse_product_state(body.state.as_deref(), existing.spec.state)?;
    if next_state == ProductState::Published && next_routes.is_empty() {
        return Err(ApiError::bad_request(
            "a published product needs at least one route",
        ));
    }

    let next_listed = body.listed.unwrap_or(existing.spec.listed);
    if body.routes.is_some() {
        spec.insert("routes".into(), json!(next_routes));
    }
    if body.state.is_some() {
        spec.insert("state".into(), json!(next_state.as_str()));
    }
    if body.listed.is_some() {
        spec.insert("listed".into(), json!(next_listed));
    }
    if spec.is_empty() {
        return Err(ApiError::bad_request("nothing to update"));
    }

    let updated = state
        .product_api()
        .patch(
            &product,
            &PatchParams::default(),
            &Patch::Merge(&json!({ "spec": spec })),
        )
        .await?;
    state.catalog.upsert_product(updated.clone());
    state.trigger_reconcile();

    let action = if existing.spec.state != ProductState::Published
        && updated.spec.state == ProductState::Published
    {
        "catalog.publish"
    } else if existing.spec.state == ProductState::Published
        && updated.spec.state != ProductState::Published
    {
        "catalog.unpublish"
    } else if existing.spec.listed != updated.spec.listed {
        if updated.spec.listed {
            "catalog.list"
        } else {
            "catalog.unlist"
        }
    } else {
        "catalog.update"
    };

    tracing::info!(
        target: "audit",
        action = %action,
        actor = %auth.0.name,
        product = %product,
        state = %updated.spec.state.as_str(),
        listed = updated.spec.listed,
        "API product updated"
    );
    Ok(Json(product_summary(&updated, &state)))
}

#[derive(Debug, Deserialize)]
struct ForceCatalogDeleteQuery {
    #[serde(default)]
    force: bool,
}

/// Remove the routes an imported product generated, unless another product
/// still points at them. Only the draft changes; revisions stay immutable.
async fn cleanup_managed_routes(state: &AppState, product: &ApiProduct) -> Result<(), ApiError> {
    if product.spec.openapi_config_map.trim().is_empty() {
        return Ok(());
    }
    let name = product.metadata.name.as_deref().unwrap_or_default();
    let managed = managed_route_ids(product);
    if managed.is_empty() {
        return Ok(());
    }

    let others = state.product_api().list(&ListParams::default()).await?;
    let mut referenced = BTreeSet::new();
    for other in others.items {
        if other.metadata.name.as_deref() == Some(name) {
            continue;
        }
        referenced.extend(other.spec.routes.iter().cloned());
        referenced.extend(other.spec.openapi_routes.iter().cloned());
    }
    let removable: BTreeSet<&String> = managed
        .iter()
        .filter(|id| !referenced.contains(*id))
        .collect();
    if removable.is_empty() {
        return Ok(());
    }

    let gateway = state.gateway_api().get(&product.spec.gateway).await?;
    let mut bundle = gateway.spec.bundle.clone();
    let before = bundle.routes.len();
    bundle.routes.retain(|route| !removable.contains(&route.id));
    if bundle.routes.len() == before {
        return Ok(());
    }

    state
        .gateway_api()
        .patch(
            &product.spec.gateway,
            &PatchParams::default(),
            &Patch::Merge(&json!({ "spec": { "bundle": bundle } })),
        )
        .await?;

    tracing::info!(
        target: "audit",
        action = "catalog.cleanup_routes",
        product = %name,
        gateway = %product.spec.gateway,
        routes = %removable
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>()
            .join(","),
        "removed managed routes for a deleted product"
    );
    Ok(())
}

async fn delete_product(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, product)): Path<(String, String)>,
    Query(query): Query<ForceCatalogDeleteQuery>,
) -> Result<StatusCode, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let subscriptions = delete_product_core(&state, &product, query.force, true).await?;
    state.trigger_reconcile();

    tracing::info!(
        target: "audit",
        action = "catalog.delete",
        actor = %auth.0.name,
        product = %product,
        subscriptions,
        forced = query.force,
        "API product deleted"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// Delete a product and its subscriptions.
///
/// `cleanup_routes` patches the owning gateway's draft to remove imported
/// routes. Gateway deletion passes `false` because the whole gateway is going
/// away anyway.
async fn delete_product_core(
    state: &AppState,
    product: &str,
    force: bool,
    cleanup_routes: bool,
) -> Result<usize, ApiError> {
    let item = state.product_api().get(product).await?;

    // Write paths use the API server directly so a stale index cannot hide a
    // subscription and silently cascade in the wrong direction.
    let subscriptions = state
        .subscription_api()
        .list(&ListParams::default())
        .await?
        .items
        .into_iter()
        .filter(|subscription| subscription.spec.product == product)
        .collect::<Vec<_>>();

    if !subscriptions.is_empty() && !force {
        let mut error = ApiError::new(
            StatusCode::CONFLICT,
            "product_in_use",
            format!(
                "product `{product}` has {} subscription(s); revoke them or retry with ?force=true",
                subscriptions.len()
            ),
        );
        error.details = Some(json!({
            "subscriptions": subscriptions.iter().map(|subscription| json!({
                "name": subscription.metadata.name,
                "consumer": subscription.spec.consumer,
                "phase": subscription.status.as_ref().map(|status| status.phase.as_str()).unwrap_or("pending"),
            })).collect::<Vec<_>>()
        }));
        return Err(error);
    }

    for subscription in &subscriptions {
        if let Some(name) = subscription.metadata.name.as_deref() {
            state
                .subscription_api()
                .delete(name, &DeleteParams::default())
                .await?;
            state.catalog.remove_subscription(name);
        }
    }
    if cleanup_routes {
        cleanup_managed_routes(state, &item).await?;
    }
    state
        .product_api()
        .delete(product, &DeleteParams::default())
        .await?;
    if !item.spec.openapi_config_map.trim().is_empty() {
        let _ = configmap_api(state)
            .delete(
                item.spec.openapi_config_map.trim(),
                &DeleteParams::default(),
            )
            .await;
    }
    state.catalog.remove_product(product);
    Ok(subscriptions.len())
}

#[derive(Debug, Default, Deserialize)]
struct SubscriptionListQuery {
    #[serde(default)]
    gateway: Option<String>,
    #[serde(default)]
    product: Option<String>,
    #[serde(default)]
    consumer: Option<String>,
    #[serde(default)]
    phase: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cursor: Option<String>,
}

async fn list_subscriptions(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
    Query(query): Query<SubscriptionListQuery>,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;

    let phase = parse_subscription_phase(query.phase.as_deref())?;
    let page = state.catalog.subscriptions_page(
        &SubscriptionFilter {
            consumer: query.consumer,
            product: query.product,
            gateway: query.gateway,
            phase,
        },
        query.limit,
        query.cursor.as_deref(),
    );

    Ok(Json(json!({
        "items": page.items.iter().map(|subscription| subscription_summary(subscription, &state)).collect::<Vec<_>>(),
        "next": page.next,
        "generation": state.catalog.generation(),
    })))
}

async fn subscription_summary_counts(
    State(state): State<AppState>,
    auth: Auth,
    Path(ns): Path<String>,
    Query(query): Query<SummaryQuery>,
) -> Result<Json<crate::catalog::SubscriptionCounts>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Viewer)?;
    Ok(Json(
        state.catalog.subscription_counts(query.gateway.as_deref()),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct SummaryQuery {
    #[serde(default)]
    gateway: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionDecisionRequest {
    #[serde(default)]
    reason: String,
}

async fn approve_subscription(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, subscription)): Path<(String, String)>,
    body: Option<Json<SubscriptionDecisionRequest>>,
) -> Result<Json<Value>, ApiError> {
    decide_subscription(
        state,
        auth,
        ns,
        subscription,
        SubscriptionPhase::Approved,
        body.map(|Json(body)| body.reason).unwrap_or_default(),
    )
    .await
}

async fn reject_subscription(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, subscription)): Path<(String, String)>,
    body: Option<Json<SubscriptionDecisionRequest>>,
) -> Result<Json<Value>, ApiError> {
    decide_subscription(
        state,
        auth,
        ns,
        subscription,
        SubscriptionPhase::Rejected,
        body.map(|Json(body)| body.reason).unwrap_or_default(),
    )
    .await
}

async fn revoke_subscription(
    State(state): State<AppState>,
    auth: Auth,
    Path((ns, subscription)): Path<(String, String)>,
    body: Option<Json<SubscriptionDecisionRequest>>,
) -> Result<Json<Value>, ApiError> {
    decide_subscription(
        state,
        auth,
        ns,
        subscription,
        SubscriptionPhase::Revoked,
        body.map(|Json(body)| body.reason).unwrap_or_default(),
    )
    .await
}

/// Map a lost optimistic-concurrency race to the same 409 as an invalid
/// transition, so a concurrent decision never silently overwrites another.
fn conflict_to_invalid_transition(err: kube::Error) -> ApiError {
    match &err {
        kube::Error::Api(response) if response.code == 409 => ApiError::new(
            StatusCode::CONFLICT,
            "invalid_transition",
            "the subscription changed while it was being updated; retry",
        ),
        _ => err.into(),
    }
}

async fn decide_subscription(
    state: AppState,
    auth: Auth,
    ns: String,
    subscription: String,
    decision: SubscriptionPhase,
    reason: String,
) -> Result<Json<Value>, ApiError> {
    ensure_namespace(&state, &ns)?;
    auth.require(Role::Publisher)?;

    let current = state.subscription_api().get(&subscription).await?;
    let phase = current
        .status
        .as_ref()
        .map(|status| status.phase)
        .unwrap_or_default();
    let allowed = match decision {
        SubscriptionPhase::Approved => phase == SubscriptionPhase::Pending,
        SubscriptionPhase::Rejected => phase == SubscriptionPhase::Pending,
        SubscriptionPhase::Revoked => phase == SubscriptionPhase::Approved,
        _ => false,
    };
    if !allowed {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "invalid_transition",
            format!(
                "cannot move subscription `{subscription}` from `{}` to `{}`",
                phase.as_str(),
                decision.as_str()
            ),
        ));
    }

    let resource_version = current.metadata.resource_version.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "subscription has no resource version",
        )
    })?;

    let updated = state
        .subscription_api()
        .patch_status(
            &subscription,
            &PatchParams::default(),
            &Patch::Merge(&json!({
                "metadata": { "resourceVersion": resource_version },
                "status": {
                    "phase": decision.as_str(),
                    "reason": reason.trim(),
                    "decidedBy": auth.0.name,
                    "decidedAt": Utc::now().to_rfc3339(),
                }
            })),
        )
        .await
        .map_err(conflict_to_invalid_transition)?;

    state.catalog.upsert_subscription(updated.clone());
    state.trigger_reconcile();

    tracing::info!(
        target: "audit",
        action = "subscription.decide",
        actor = %auth.0.name,
        subscription = %subscription,
        consumer = %current.spec.consumer,
        product = %current.spec.product,
        phase = %decision.as_str(),
        reason = %reason,
        "subscription decided"
    );
    Ok(Json(subscription_summary(&updated, &state)))
}

// ---------------------------------------------------------------------------
// Developer catalog (owner-scoped)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct DeveloperCatalogQuery {
    #[serde(default)]
    consumer: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSubscriptionRequest {
    product: String,
    consumer: String,
    #[serde(default)]
    message: String,
}

async fn me_catalog(
    State(state): State<AppState>,
    auth: Auth,
    Query(query): Query<DeveloperCatalogQuery>,
) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Consumer)?;

    let consumer = match query.consumer.as_deref() {
        Some(consumer) if !consumer.is_empty() => {
            Some(require_owned_consumer(&state, &auth, consumer).await?)
        }
        _ => None,
    };

    let page = state
        .catalog
        .products_page(None, true, query.limit, query.cursor.as_deref());
    let items: Vec<Value> = page
        .items
        .iter()
        .map(|product| {
            let name = product.metadata.name.clone().unwrap_or_default();
            let subscription = consumer.as_ref().and_then(|consumer| {
                state
                    .catalog
                    .subscription_for(consumer.metadata.name.as_deref().unwrap_or_default(), &name)
            });
            let mut summary = product_summary(product, &state);
            summary["subscription"] = my_subscription(subscription.as_ref());
            summary
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "next": page.next,
    })))
}

async fn me_catalog_product(
    State(state): State<AppState>,
    auth: Auth,
    Path(product): Path<String>,
    Query(query): Query<DeveloperCatalogQuery>,
) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Consumer)?;

    let product = state
        .catalog
        .product(&product)
        .filter(|product| product.spec.state == ProductState::Published)
        .ok_or_else(|| ApiError::not_found(format!("product `{product}` not found")))?;

    let consumer = match query.consumer.as_deref() {
        Some(consumer) if !consumer.is_empty() => {
            Some(require_owned_consumer(&state, &auth, consumer).await?)
        }
        _ => None,
    };
    let name = product.metadata.name.clone().unwrap_or_default();
    let subscription = consumer.as_ref().and_then(|consumer| {
        state
            .catalog
            .subscription_for(consumer.metadata.name.as_deref().unwrap_or_default(), &name)
    });

    let mut summary = product_summary(&product, &state);
    summary["operations"] = json!(product.spec.operations);
    summary["subscription"] = my_subscription(subscription.as_ref());
    Ok(Json(summary))
}

async fn me_subscriptions(
    State(state): State<AppState>,
    auth: Auth,
    Query(query): Query<DeveloperCatalogQuery>,
) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Consumer)?;

    let consumers: BTreeSet<String> = match query.consumer.as_deref() {
        Some(consumer) if !consumer.is_empty() => {
            let consumer = require_owned_consumer(&state, &auth, consumer).await?;
            BTreeSet::from([consumer.metadata.name.unwrap_or_default()])
        }
        _ => {
            let list = state.consumer_api().list(&ListParams::default()).await?;
            list.items
                .iter()
                .filter(|consumer| owns_consumer(&auth, consumer))
                .filter_map(|consumer| consumer.metadata.name.clone())
                .collect()
        }
    };

    let page =
        state
            .catalog
            .subscriptions_for_consumers(&consumers, query.limit, query.cursor.as_deref());
    Ok(Json(json!({
        "items": page.items.iter().map(|subscription| subscription_summary(subscription, &state)).collect::<Vec<_>>(),
        "next": page.next,
    })))
}

async fn me_create_subscription(
    State(state): State<AppState>,
    auth: Auth,
    Json(body): Json<CreateSubscriptionRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let consumer = require_owned_consumer(&state, &auth, body.consumer.trim()).await?;
    let consumer_name = consumer.metadata.name.clone().unwrap_or_default();
    let product_name = body.product.trim().to_string();
    let product = state
        .catalog
        .product(&product_name)
        .filter(|product| product.spec.state == ProductState::Published)
        .ok_or_else(|| {
            ApiError::not_found(format!("published product `{product_name}` not found"))
        })?;

    if product.spec.deprecated {
        let replacement = product.spec.replacement.trim();
        let message = if replacement.is_empty() {
            format!("`{product_name}` is deprecated and no longer accepts new subscriptions")
        } else {
            format!("`{product_name}` is deprecated; subscribe to `{replacement}` instead")
        };
        let mut error = ApiError::new(StatusCode::CONFLICT, "product_deprecated", message);
        error.details = Some(json!({
            "replacement": product.spec.replacement,
            "sunsetAt": product.spec.sunset_at,
        }));
        return Err(error);
    }

    let name = format!("sub-{consumer_name}-{product_name}");
    let message = body.message.trim().to_string();

    ensure_pending_subscription_capacity(&state, &consumer_name).await?;

    // Read the existing pair from the API server, not the possibly lagging
    // in-memory catalog. The derived name is the common case; a legacy or
    // hand-created subscription may use a different name, so fall back to the
    // index only to discover it, then read the live object.
    let existing = match state.subscription_api().get_opt(&name).await? {
        Some(subscription) => Some(subscription),
        None => {
            let found = state
                .catalog
                .subscription_for(&consumer_name, &product_name)
                .and_then(|subscription| subscription.metadata.name);
            match found {
                Some(found) => state.subscription_api().get(&found).await.ok(),
                None => None,
            }
        }
    };
    if let Some(existing) = existing {
        let existing_name = existing
            .metadata
            .name
            .clone()
            .unwrap_or_else(|| name.clone());
        let phase = existing
            .status
            .as_ref()
            .map(|status| status.phase)
            .unwrap_or_default();
        if matches!(
            phase,
            SubscriptionPhase::Pending | SubscriptionPhase::Approved
        ) {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "subscription_exists",
                format!(
                    "`{consumer_name}` already has a `{}` subscription to `{product_name}`",
                    phase.as_str()
                ),
            ));
        }

        let resource_version = existing.metadata.resource_version.clone().ok_or_else(|| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "subscription has no resource version",
            )
        })?;
        // A rejected, revoked, or cancelled request can be resubmitted.
        let patched = state
            .subscription_api()
            .patch(
                &existing_name,
                &PatchParams::default(),
                &Patch::Merge(&json!({
                    "metadata": { "resourceVersion": resource_version },
                    "spec": { "message": message },
                })),
            )
            .await
            .map_err(conflict_to_invalid_transition)?;
        let patched_version = patched
            .metadata
            .resource_version
            .clone()
            .unwrap_or_default();
        let updated = state
            .subscription_api()
            .patch_status(
                &existing_name,
                &PatchParams::default(),
                &Patch::Merge(&json!({
                    "metadata": { "resourceVersion": patched_version },
                    "status": {
                        "phase": SubscriptionPhase::Pending.as_str(),
                        "reason": "",
                        "decidedBy": "",
                        "decidedAt": null,
                    }
                })),
            )
            .await
            .map_err(conflict_to_invalid_transition)?;
        state.catalog.upsert_subscription(updated.clone());
        state.trigger_reconcile();

        tracing::info!(
            target: "audit",
            action = "subscription.resubmit",
            actor = %auth.0.name,
            consumer = %consumer_name,
            product = %product_name,
            "subscription resubmitted"
        );
        return Ok((
            StatusCode::CREATED,
            Json(subscription_summary(&updated, &state)),
        ));
    }

    let subscription = Subscription {
        metadata: ObjectMeta {
            name: Some(name.clone()),
            ..ObjectMeta::default()
        },
        spec: SubscriptionSpec {
            consumer: consumer_name.clone(),
            product: product_name.clone(),
            message,
        },
        status: Some(SubscriptionStatus {
            phase: SubscriptionPhase::Pending,
            ..SubscriptionStatus::default()
        }),
    };

    match state
        .subscription_api()
        .create(&PostParams::default(), &subscription)
        .await
    {
        Ok(created) => {
            state.catalog.upsert_subscription(created.clone());
            state.trigger_reconcile();
            tracing::info!(
                target: "audit",
                action = "subscription.request",
                actor = %auth.0.name,
                consumer = %consumer_name,
                product = %product_name,
                "subscription requested"
            );
            Ok((
                StatusCode::CREATED,
                Json(subscription_summary(&created, &state)),
            ))
        }
        Err(kube::Error::Api(response)) if response.code == 409 => {
            // Names are derived as `sub-{consumer}-{product}`, so two different
            // pairs can collide (consumer `a`, product `b-c` vs `a-b`, `c`).
            // Say which case it is instead of naming an unrelated subscription.
            match state.subscription_api().get(&name).await {
                Ok(existing)
                    if existing.spec.consumer == consumer_name
                        && existing.spec.product == product_name =>
                {
                    Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "subscription_exists",
                        format!("subscription `{name}` already exists"),
                    ))
                }
                Ok(_) | Err(_) => Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "subscription_name_conflict",
                    format!(
                        "the generated name `{name}` is already used by a different \
                         consumer/product pair; rename one of them before retrying"
                    ),
                )),
            }
        }
        Err(err) => Err(err.into()),
    }
}

async fn me_cancel_subscription(
    State(state): State<AppState>,
    auth: Auth,
    Path(subscription): Path<String>,
) -> Result<StatusCode, ApiError> {
    // Write paths read the API server directly: a phase check against the
    // in-memory catalog could act on a stale status from another replica.
    let current = state.subscription_api().get(&subscription).await?;
    require_owned_consumer(&state, &auth, &current.spec.consumer).await?;

    let phase = current
        .status
        .as_ref()
        .map(|status| status.phase)
        .unwrap_or_default();
    if phase == SubscriptionPhase::Cancelled {
        return Ok(StatusCode::NO_CONTENT);
    }
    if !matches!(
        phase,
        SubscriptionPhase::Pending | SubscriptionPhase::Approved
    ) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "invalid_transition",
            format!("a `{}` subscription cannot be cancelled", phase.as_str()),
        ));
    }

    let resource_version = current.metadata.resource_version.clone().ok_or_else(|| {
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "subscription has no resource version",
        )
    })?;
    let updated = state
        .subscription_api()
        .patch_status(
            &subscription,
            &PatchParams::default(),
            &Patch::Merge(&json!({
                "metadata": { "resourceVersion": resource_version },
                "status": {
                    "phase": SubscriptionPhase::Cancelled.as_str(),
                    "reason": "cancelled by developer",
                    "decidedBy": auth.0.name,
                    "decidedAt": Utc::now().to_rfc3339(),
                }
            })),
        )
        .await
        .map_err(conflict_to_invalid_transition)?;
    state.catalog.upsert_subscription(updated);
    state.trigger_reconcile();

    tracing::info!(
        target: "audit",
        action = "subscription.cancel",
        actor = %auth.0.name,
        subscription = %subscription,
        consumer = %current.spec.consumer,
        product = %current.spec.product,
        "subscription cancelled"
    );
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Admin (Keycloak users, groups, quotas)
// ---------------------------------------------------------------------------

const MANAGED_GROUPS: [&str; 4] = ["pending", "developers", "publishers", "admins"];

#[derive(Debug, Default, Deserialize)]
struct AdminUsersQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    offset: Option<usize>,
}

fn admin_required(state: &AppState) -> Result<&crate::oauth::KeycloakUserAdmin, ApiError> {
    state.user_admin.as_deref().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "admin_not_configured",
            "Keycloak user administration is not configured on this control plane",
        )
    })
}

/// Next Keycloak `first=` offset for the admin user list.
///
/// Advance by the raw rows Keycloak returned, not the filtered page: users are
/// removed after fetching (service accounts), so using the filtered length
/// either re-fetches rows or stalls forever on a page with no visible users.
fn next_user_offset(offset: usize, fetched: usize, limit: usize, total: u64) -> Option<usize> {
    if fetched == 0 || fetched < limit {
        return None;
    }
    let next = offset + fetched;
    ((next as u64) < total).then_some(next)
}

async fn admin_list_users(
    State(state): State<AppState>,
    auth: Auth,
    Query(query): Query<AdminUsersQuery>,
) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Admin)?;
    let admin = admin_required(&state)?;

    let groups = admin.list_groups().await.map_err(keycloak_error)?;
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let offset = query.offset.unwrap_or(0);
    let page = admin
        .list_users(&groups, query.q.as_deref(), limit, offset)
        .await
        .map_err(keycloak_error)?;
    let total = admin
        .count_users(query.q.as_deref())
        .await
        .map_err(keycloak_error)?;
    let next_offset = next_user_offset(offset, page.fetched, limit, total);
    let users = page.users;
    let page_len = users.len();

    let consumers = state.consumer_api().list(&ListParams::default()).await?;
    let mut used: BTreeMap<String, usize> = BTreeMap::new();
    for consumer in consumers.items {
        *used
            .entry(consumer.spec.owner_sub.trim().to_string())
            .or_default() += 1;
    }

    let items: Vec<Value> = users
        .iter()
        .map(|user| {
            let primary_group = user
                .groups
                .iter()
                .find(|group| MANAGED_GROUPS.contains(&group.name.as_str()))
                .map(|group| group.name.clone());
            json!({
                "id": user.id,
                "username": user.username,
                "email": user.email,
                "firstName": user.first_name,
                "lastName": user.last_name,
                "enabled": user.enabled,
                "groups": user.groups,
                "primaryGroup": primary_group,
                "consumerLimit": user.consumer_limit,
                "consumerLimitEffective": user.consumer_limit.unwrap_or(state.settings.self_service_consumer_limit),
                "consumersUsed": used.get(&user.id).copied().unwrap_or(0),
            })
        })
        .collect();

    Ok(Json(json!({
        "items": items,
        "groups": groups,
        "defaultConsumerLimit": state.settings.self_service_consumer_limit,
        "total": total,
        "offset": offset,
        "limit": limit,
        "nextOffset": next_offset,
        "pageSize": page_len,
    })))
}

async fn admin_list_groups(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Admin)?;
    let admin = admin_required(&state)?;
    Ok(Json(json!({
        "items": admin.list_groups().await.map_err(keycloak_error)?,
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminUpdateUserRequest {
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    consumer_limit: Option<u32>,
    #[serde(default)]
    clear_consumer_limit: bool,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn admin_update_user(
    State(state): State<AppState>,
    auth: Auth,
    Path(user): Path<String>,
    Json(body): Json<AdminUpdateUserRequest>,
) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Admin)?;
    let admin = admin_required(&state)?;

    if body.group.is_none()
        && body.consumer_limit.is_none()
        && !body.clear_consumer_limit
        && body.enabled.is_none()
    {
        return Err(ApiError::bad_request("nothing to update"));
    }
    if body.clear_consumer_limit && body.consumer_limit.is_some() {
        return Err(ApiError::bad_request(
            "set consumerLimit or clearConsumerLimit, not both",
        ));
    }

    let groups = admin.list_groups().await.map_err(keycloak_error)?;
    let managed: Vec<_> = groups
        .iter()
        .filter(|group| MANAGED_GROUPS.contains(&group.name.as_str()))
        .cloned()
        .collect();

    if let Some(name) = body.group.as_deref() {
        let name = name.trim();
        if name.is_empty() {
            admin
                .clear_user_group(&user, &managed)
                .await
                .map_err(keycloak_error)?;
        } else {
            let target = managed
                .iter()
                .find(|group| group.name == name)
                .ok_or_else(|| {
                    ApiError::bad_request(format!(
                        "group `{name}` is not one of {}",
                        MANAGED_GROUPS.join(", ")
                    ))
                })?;
            admin
                .set_user_group(&user, target, &managed)
                .await
                .map_err(keycloak_error)?;
        }
    }

    if body.clear_consumer_limit {
        admin
            .set_consumer_limit(&user, None)
            .await
            .map_err(keycloak_error)?;
    } else if let Some(limit) = body.consumer_limit {
        admin
            .set_consumer_limit(&user, Some(limit))
            .await
            .map_err(keycloak_error)?;
    }

    if let Some(enabled) = body.enabled {
        admin
            .set_enabled(&user, enabled)
            .await
            .map_err(keycloak_error)?;
    }

    tracing::info!(
        target: "audit",
        action = "admin.user_update",
        actor = %auth.0.name,
        roles = %auth.0.roles_csv(),
        user = %user,
        group = ?body.group,
        consumer_limit = ?body.consumer_limit,
        clear_consumer_limit = body.clear_consumer_limit,
        enabled = ?body.enabled,
        "admin updated user"
    );
    Ok(Json(json!({ "updated": true })))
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
    let consumer = state.consumer_api().get(name).await?;
    if !owns_consumer(auth, &consumer) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_owner",
            format!("consumer `{name}` is not owned by this identity"),
        ));
    }
    Ok(consumer)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateMyConsumerRequest {
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Clone)]
struct ConsumerQuota {
    limit: u32,
    used: usize,
    source: &'static str,
    email: String,
}

impl ConsumerQuota {
    fn remaining(&self) -> u32 {
        self.limit.saturating_sub(self.used as u32)
    }

    fn to_json(&self) -> Value {
        json!({
            "limit": self.limit,
            "used": self.used,
            "remaining": self.remaining(),
            "source": self.source,
            "enabled": self.limit > 0,
        })
    }
}

async fn owned_consumer_count(state: &AppState, subject: &str) -> Result<usize, ApiError> {
    let list = state.consumer_api().list(&ListParams::default()).await?;
    Ok(list
        .items
        .iter()
        .filter(|consumer| consumer.spec.owner_sub.trim() == subject)
        .count())
}

/// Resolve the effective self-service limit for the caller.
///
/// The limit is read from the Keycloak user attribute on every strict call
/// (creating a consumer), so an admin change applies immediately. Non-strict
/// callers (listing) fall back to the default if Keycloak is unavailable.
async fn consumer_quota(
    state: &AppState,
    auth: &Auth,
    strict: bool,
) -> Result<Option<ConsumerQuota>, ApiError> {
    let Some(subject) = auth
        .0
        .subject
        .as_deref()
        .filter(|subject| !subject.is_empty())
    else {
        if strict {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "subject_required",
                "self-service consumer creation requires a Keycloak identity with a subject",
            ));
        }
        return Ok(None);
    };

    let mut limit = state.settings.self_service_consumer_limit;
    let mut source = "default";
    let mut email = String::new();

    match state.keycloak.as_ref() {
        Some(admin) => match admin.user_by_subject(subject).await {
            Ok(Some(user)) => {
                email = user.email;
                if let Some(custom) = user.consumer_limit {
                    limit = custom;
                    source = "user";
                }
            }
            Ok(None) if strict => {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "unknown_identity",
                    "your Keycloak account could not be found",
                ));
            }
            Ok(None) => {}
            Err(err) if strict => {
                return Err(ApiError::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "quota_unavailable",
                    format!("could not read your consumer limit from Keycloak: {err}"),
                ));
            }
            Err(err) => {
                tracing::warn!(error = %err, "could not read per-user consumer limit");
            }
        },
        None if strict => {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "quota_unavailable",
                "self-service consumer creation requires Keycloak provisioning to be configured",
            ));
        }
        None => {}
    }

    let used = owned_consumer_count(state, subject).await?;
    Ok(Some(ConsumerQuota {
        limit,
        used,
        source,
        email,
    }))
}

fn quota_exceeded(quota: &ConsumerQuota) -> ApiError {
    let mut error = ApiError::new(
        StatusCode::CONFLICT,
        "consumer_quota_exceeded",
        format!(
            "you have reached the limit of {} consumer(s); delete one or ask an admin to raise your limit",
            quota.limit
        ),
    );
    error.details = Some(json!({
        "limit": quota.limit,
        "used": quota.used,
    }));
    error
}

async fn me_list_consumers(
    State(state): State<AppState>,
    auth: Auth,
) -> Result<Json<Value>, ApiError> {
    auth.require(Role::Consumer)?;
    let list = state.consumer_api().list(&ListParams::default()).await?;
    let items: Vec<Value> = list
        .items
        .iter()
        .filter(|consumer| owns_consumer(&auth, consumer))
        .map(consumer_summary)
        .collect();
    let quota = consumer_quota(&state, &auth, false).await?;
    Ok(Json(json!({
        "items": items,
        "quota": quota.as_ref().map(ConsumerQuota::to_json),
    })))
}

async fn me_create_consumer(
    State(state): State<AppState>,
    auth: Auth,
    Json(body): Json<CreateMyConsumerRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    auth.require(Role::Consumer)?;

    let Some(subject) = auth.0.subject.clone().filter(|subject| !subject.is_empty()) else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "subject_required",
            "self-service consumer creation requires a Keycloak identity with a subject",
        ));
    };

    let quota = consumer_quota(&state, &auth, true).await?.ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "quota_unavailable",
            "quota unavailable",
        )
    })?;
    if quota.limit == 0 {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "self_service_disabled",
            "self-service consumer creation is disabled for your account",
        ));
    }
    if quota.used >= quota.limit as usize {
        return Err(quota_exceeded(&quota));
    }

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

    let mut labels = BTreeMap::new();
    labels.insert(CONSUMER_OWNER_LABEL.to_string(), subject.clone());
    labels.insert(
        CONSUMER_CREATED_BY_LABEL.to_string(),
        "self-service".to_string(),
    );

    let consumer = Consumer {
        metadata: ObjectMeta {
            name: Some(name.clone()),
            labels: Some(labels),
            ..ObjectMeta::default()
        },
        spec: ConsumerSpec {
            display_name,
            owner_sub: subject.clone(),
            owner_email: quota.email.clone(),
            description: body.description.unwrap_or_default(),
            oauth_client_id: String::new(),
        },
    };

    let created = match state
        .consumer_api()
        .create(&PostParams::default(), &consumer)
        .await
    {
        Ok(created) => created,
        Err(kube::Error::Api(response)) if response.code == 409 => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "consumer_exists",
                format!("consumer `{name}` already exists"),
            ));
        }
        Err(err) => return Err(err.into()),
    };

    // Two replicas can pass the pre-check at the same time. Re-count after the
    // create and roll back the loser so the fleet converges to the limit.
    let used_after = owned_consumer_count(&state, &subject).await?;
    if used_after > quota.limit as usize {
        if let Err(err) = state
            .consumer_api()
            .delete(&name, &DeleteParams::default())
            .await
        {
            tracing::error!(
                consumer = %name,
                error = %err,
                "could not roll back a consumer created over quota"
            );
        }
        return Err(quota_exceeded(&ConsumerQuota {
            used: used_after.saturating_sub(1),
            ..quota
        }));
    }

    tracing::info!(
        target: "audit",
        action = "consumer.self_create",
        actor = %auth.0.name,
        subject = %subject,
        consumer = %name,
        limit = quota.limit,
        "consumer created by developer"
    );

    Ok((StatusCode::CREATED, Json(consumer_summary(&created))))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateMyConsumerRequest {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

async fn me_update_consumer(
    State(state): State<AppState>,
    auth: Auth,
    Path(consumer): Path<String>,
    Json(body): Json<UpdateMyConsumerRequest>,
) -> Result<Json<Value>, ApiError> {
    require_owned_consumer(&state, &auth, &consumer).await?;

    let mut spec = serde_json::Map::new();
    if let Some(display_name) = body.display_name {
        let display_name = display_name.trim().to_string();
        if display_name.is_empty() {
            return Err(ApiError::bad_request("displayName must not be empty"));
        }
        spec.insert("displayName".into(), json!(display_name));
    }
    if let Some(description) = body.description {
        spec.insert("description".into(), json!(description.trim()));
    }
    if spec.is_empty() {
        return Err(ApiError::bad_request("nothing to update"));
    }

    let updated = state
        .consumer_api()
        .patch(
            &consumer,
            &PatchParams::default(),
            &Patch::Merge(&json!({ "spec": spec })),
        )
        .await?;

    tracing::info!(
        target: "audit",
        action = "consumer.self_update",
        actor = %auth.0.name,
        consumer = %consumer,
        "consumer updated by developer"
    );
    Ok(Json(consumer_summary(&updated)))
}

async fn me_delete_consumer(
    State(state): State<AppState>,
    auth: Auth,
    Path(consumer): Path<String>,
) -> Result<StatusCode, ApiError> {
    require_owned_consumer(&state, &auth, &consumer).await?;
    let (credentials, subscriptions) = delete_consumer_core(&state, &consumer, false).await?;

    tracing::info!(
        target: "audit",
        action = "consumer.self_delete",
        actor = %auth.0.name,
        consumer = %consumer,
        credentials,
        subscriptions,
        "consumer deleted by developer"
    );
    Ok(StatusCode::NO_CONTENT)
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
        "createdBy": consumer
            .metadata
            .labels
            .as_ref()
            .and_then(|labels| labels.get(CONSUMER_CREATED_BY_LABEL))
            .cloned(),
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

fn is_dns_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
}

/// Docs links are rendered as `href`s in the portal. Accept only absolute
/// http(s) URLs so stored data cannot introduce another scheme.
fn validate_docs_url(value: &str) -> Result<(), ApiError> {
    if value.is_empty() {
        return Ok(());
    }
    let ok = url::Url::parse(value)
        .map(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .unwrap_or(false);
    if !ok {
        return Err(ApiError::bad_request(
            "docsUrl must be an absolute http(s) URL",
        ));
    }
    Ok(())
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

fn gateway_summary(gateway: &Gateway, default_revision_limit: u32) -> Value {
    json!({
        "name": gateway.metadata.name,
        "namespace": gateway.metadata.namespace,
        "activeRevision": gateway.spec.active_revision,
        "revisionLimit": gateway.spec.revision_limit,
        "revisionLimitEffective": gateway
            .spec
            .revision_limit
            .unwrap_or(default_revision_limit),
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

#[derive(Debug, Default, PartialEq, Eq)]
struct PolicyDiff {
    added: Vec<String>,
    removed: Vec<String>,
    changed: Vec<String>,
}

/// Compare policy sets by id so revision history can show what a publish
/// changed without exposing policy config (which may contain secrets).
fn policy_diff(previous: &[PolicySpec], current: &[PolicySpec]) -> PolicyDiff {
    let previous_by_id: BTreeMap<&str, &PolicySpec> = previous
        .iter()
        .map(|policy| (policy.id.as_str(), policy))
        .collect();
    let current_by_id: BTreeMap<&str, &PolicySpec> = current
        .iter()
        .map(|policy| (policy.id.as_str(), policy))
        .collect();

    let mut diff = PolicyDiff::default();
    for (id, policy) in &current_by_id {
        match previous_by_id.get(id) {
            None => diff.added.push((*id).to_string()),
            Some(previous) if previous.kind != policy.kind || previous.config != policy.config => {
                diff.changed.push((*id).to_string());
            }
            Some(_) => {}
        }
    }
    for id in previous_by_id.keys() {
        if !current_by_id.contains_key(id) {
            diff.removed.push((*id).to_string());
        }
    }
    diff
}

fn revision_summary(revision: &ConfigRevision, previous: Option<&ConfigRevision>) -> Value {
    let previous_policies = previous
        .map(|previous| previous.spec.bundle.policies.as_slice())
        .unwrap_or(&[]);
    let changes = policy_diff(previous_policies, &revision.spec.bundle.policies);

    json!({
        "name": revision.metadata.name,
        "sequence": revision.spec.sequence,
        "hash": revision.spec.hash,
        "message": revision.spec.message,
        "author": revision.spec.author,
        "createdAt": revision.spec.created_at,
        "policies": revision.spec.bundle.policies.len(),
        "policyChanges": {
            "added": changes.added,
            "removed": changes.removed,
            "changed": changes.changed,
        },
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
    use gateway_config::{EndpointSpec, LbAlgorithm, PolicyKind, RouteSpec, UpstreamSpec};

    #[test]
    fn user_pagination_advances_by_the_raw_page() {
        // Mid-list: advance by the rows Keycloak returned.
        assert_eq!(next_user_offset(0, 50, 50, 120), Some(50));
        assert_eq!(next_user_offset(50, 50, 50, 120), Some(100));
        // Short page (or no rows) means the end.
        assert_eq!(next_user_offset(100, 20, 50, 120), None);
        assert_eq!(next_user_offset(100, 0, 50, 120), None);
        // The page is full but the raw count is exhausted.
        assert_eq!(next_user_offset(70, 50, 50, 120), None);
        // A page made entirely of filtered service accounts still advances the
        // cursor instead of stalling: raw rows were fetched even though the
        // filtered page is empty.
        assert_eq!(next_user_offset(0, 50, 50, 120), Some(50));
    }

    #[test]
    fn summary_counts_sections() {
        let bundle = SpecBundle {
            routes: vec![RouteSpec {
                id: "r".into(),
                host: None,
                path_prefix: "/".into(),
                exact: false,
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

    #[test]
    fn revision_prune_counts_get_back_under_the_limit() {
        assert_eq!(revisions_to_prune(4, 5), 0);
        assert_eq!(revisions_to_prune(5, 5), 1);
        assert_eq!(revisions_to_prune(10, 5), 6);
        assert_eq!(revisions_to_prune(100, 0), 0);
    }

    fn policy(id: &str, kind: PolicyKind, config: Value) -> PolicySpec {
        PolicySpec {
            id: id.into(),
            kind,
            config,
        }
    }

    #[test]
    fn policy_diff_reports_added_removed_and_changed_ids() {
        let previous = vec![
            policy("auth", PolicyKind::ConsumerAuth, json!({})),
            policy(
                "cors",
                PolicyKind::Cors,
                json!({ "allowOrigin": "https://old.example.com" }),
            ),
        ];
        let current = vec![
            policy("auth", PolicyKind::ConsumerAuth, json!({})),
            policy(
                "cors",
                PolicyKind::Cors,
                json!({ "allowOrigin": "https://new.example.com" }),
            ),
            policy("burst", PolicyKind::RateLimit, json!({ "rps": 25 })),
        ];

        assert_eq!(
            policy_diff(&previous, &current),
            PolicyDiff {
                added: vec!["burst".into()],
                removed: vec![],
                changed: vec!["cors".into()],
            }
        );
        assert_eq!(
            policy_diff(&current, &previous),
            PolicyDiff {
                added: vec![],
                removed: vec!["burst".into()],
                changed: vec!["cors".into()],
            }
        );
    }

    #[test]
    fn policy_diff_ignores_reordering_and_kind_changes_are_changes() {
        let first = policy("a", PolicyKind::RateLimit, json!({ "rps": 10 }));
        let second = policy("b", PolicyKind::Cors, json!({}));
        assert_eq!(
            policy_diff(&[first.clone(), second.clone()], &[second, first]),
            PolicyDiff::default()
        );

        let changed_kind = policy("a", PolicyKind::Cors, json!({}));
        assert_eq!(
            policy_diff(
                &[policy("a", PolicyKind::RateLimit, json!({ "rps": 10 }))],
                &[changed_kind]
            )
            .changed,
            vec!["a".to_string()]
        );
    }

    #[test]
    fn redacts_legacy_api_keys_but_keeps_other_policies() {
        let bundle: SpecBundle = serde_json::from_value(json!({
            "policies": [
                {
                    "id": "keys",
                    "kind": "api_key",
                    "config": { "header": "x-api-key", "keys": ["a", "b"] }
                },
                {
                    "id": "auth",
                    "kind": "consumer_auth",
                    "config": { "methods": ["api_key"] }
                }
            ]
        }))
        .unwrap();

        let redacted = redact_bundle(&bundle);
        assert!(redacted.policies[0].config.get("keys").is_none());
        assert_eq!(redacted.policies[0].config["keysRedacted"], json!(2));
        assert_eq!(redacted.policies[0].config["header"], json!("x-api-key"));
        assert_eq!(redacted.policies[1].config["methods"], json!(["api_key"]));
        // Redaction must not mutate the caller's bundle.
        assert!(bundle.policies[0].config.get("keys").is_some());
    }

    #[test]
    fn only_absolute_http_docs_urls_are_allowed() {
        assert!(validate_docs_url("").is_ok());
        assert!(validate_docs_url("https://docs.example.com/guide").is_ok());
        assert!(validate_docs_url("http://docs.example.com").is_ok());
        assert!(validate_docs_url("javascript:alert(1)").is_err());
        assert!(validate_docs_url("data:text/html,<script>alert(1)</script>").is_err());
        assert!(validate_docs_url("//evil.test/docs").is_err());
        assert!(validate_docs_url("relative/path").is_err());
    }

    #[test]
    fn blocks_loopback_link_local_and_metadata_destinations() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

        for ip in [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)),
            IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 1)),
            IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xa9fe, 0xa9fe)),
        ] {
            assert!(forbidden_upstream(ip, false), "{ip} should be blocked");
        }

        // Loopback is opt-in for local development.
        assert!(!forbidden_upstream(IpAddr::V4(Ipv4Addr::LOCALHOST), true));

        for ip in [
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        ] {
            assert!(!forbidden_upstream(ip, false), "{ip} should be allowed");
        }
    }
}
