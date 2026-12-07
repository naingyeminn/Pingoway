use axum::body::Body;
use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::any;
use axum::Router;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

use crate::headers;
use crate::{proxy, AppState, Scheme};

/// Serves the built portal and proxies the API prefixes. The SPA fallback is
/// only reached for paths that are not routed above it.
pub fn build_router(state: AppState) -> Router {
    let index = state.root.join("index.html");
    let files = ServeDir::new(&state.root)
        .precompressed_br()
        .precompressed_gzip()
        // `not_found_service` forces a 404; the SPA fallback must keep the
        // file's 200 so client-side routes look like normal page loads.
        .fallback(ServeFile::new(index));

    Router::new()
        .route("/v1", any(proxy::control_plane))
        .route("/v1/{*path}", any(proxy::control_plane))
        .route("/auth", any(proxy::control_plane))
        .route("/auth/{*path}", any(proxy::control_plane))
        .route("/healthz", any(proxy::control_plane))
        .route("/readyz", any(proxy::control_plane))
        .route("/iam", any(proxy::keycloak))
        .route("/iam/{*path}", any(proxy::keycloak))
        .fallback_service(files)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            headers::security_headers,
        ))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<Body>| {
                // Log the path only: `/auth` and `/iam` carry codes in the query.
                tracing::info_span!(
                    "request",
                    method = %request.method(),
                    path = request.uri().path()
                )
            }),
        )
        .with_state(state)
}

/// The same router for the TLS listener: marks the request scheme so the proxy
/// forwards `X-Forwarded-Proto: https` and the header layer can add HSTS.
pub fn tls_router(state: AppState) -> Router {
    build_router(state).layer(middleware::from_fn(mark_https))
}

async fn mark_https(mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(Scheme::Https);
    next.run(request).await
}
