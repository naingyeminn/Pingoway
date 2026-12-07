mod api;
mod auth;
mod bff;
mod catalog;
mod config;
mod controller;
mod crd;
mod distributor;
mod error;
mod ids;
mod jwks;
mod leader;
mod oauth;
mod openapi;
mod openapi_diff;
mod state;
mod version;

use tracing_subscriber::EnvFilter;

use crate::config::Settings;
use crate::state::AppState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let settings = Settings::from_env()?;
    tracing::info!(
        namespace = %settings.namespace,
        http = %settings.http_addr,
        grpc = %settings.grpc_addr,
        auth = if settings.tokens_file.is_some() { "tokens-file" }
            else if settings.portal_token.is_some() { "single-token" }
            else { "open" },
        "starting control plane"
    );

    if let Some(oidc) = &settings.oidc {
        tracing::info!(
            issuer = %oidc.issuer,
            audience = %oidc.audience,
            jwks = %oidc.jwks,
            roles_claim = %oidc.roles_claim,
            "OIDC token validation enabled"
        );
    }

    if let Some(bff) = &settings.bff {
        tracing::info!(
            issuer = %bff.issuer,
            client_id = %bff.client_id,
            redirect = %bff.redirect_url,
            "browser login enabled"
        );
    }

    let kube = kube::Client::try_default().await?;
    let state = AppState::new(kube, settings).await?;

    tracing::info!(
        mode = state.authenticator.mode(),
        tokens = ?state.settings.tokens_file,
        "publisher authentication configured"
    );

    leader::spawn(state.clone());
    controller::spawn(state.clone());

    tokio::try_join!(api::serve(state.clone()), distributor::serve(state))?;
    Ok(())
}
