//! Static file server and same-origin proxy for the Pingoway portal.
//!
//! The browser talks to one origin: `ServeDir` serves the Vite build and the
//! proxy forwards `/v1`, `/auth`, and the health endpoints to the control plane,
//! plus `/iam` to Keycloak when that upstream is configured.

pub mod config;
pub mod headers;
pub mod proxy;
pub mod router;
pub mod tls;

use std::path::PathBuf;
use std::time::Duration;

use axum::body::Body;
use axum::http::Uri;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;

pub use config::Config;

/// The listener a request arrived on. The proxy uses it to default
/// `X-Forwarded-Proto`; the header middleware uses it to decide on HSTS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }
}

/// A resolved upstream and its pooled HTTP/1.1 client.
#[derive(Clone)]
pub struct Upstream {
    pub base: Uri,
    pub client: Client<HttpConnector, Body>,
}

impl Upstream {
    pub fn new(base: Uri) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(Duration::from_secs(5)));
        connector.enforce_http(true);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(Duration::from_secs(90))
            .build(connector);
        Self { base, client }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub control_plane: Upstream,
    pub keycloak: Option<Upstream>,
    pub root: PathBuf,
    pub hsts_max_age: Option<u64>,
}

pub fn build_state(config: &Config) -> AppState {
    AppState {
        control_plane: Upstream::new(config.control_plane_upstream.clone()),
        keycloak: config.keycloak_upstream.clone().map(Upstream::new),
        root: config.root.clone(),
        hsts_max_age: config.hsts_max_age,
    }
}
