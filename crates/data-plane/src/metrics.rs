use std::net::SocketAddr;
use std::sync::Arc;

use axum::routing::get;
use axum::Router;
use prometheus::{IntCounterVec, Opts, Registry};

/// Per-route request counters, plus the registry the scrape endpoint renders.
pub struct GatewayMetrics {
    registry: Registry,
    requests: IntCounterVec,
    upstream_failures: IntCounterVec,
    upstream_ejections: IntCounterVec,
}

impl GatewayMetrics {
    pub fn new() -> Self {
        let registry = Registry::new();
        let requests = IntCounterVec::new(
            Opts::new(
                "pingoway_requests_total",
                "Requests handled by the data plane, by route and status code",
            ),
            &["route", "code"],
        )
        .expect("valid metric definition");
        let upstream_failures = IntCounterVec::new(
            Opts::new(
                "pingoway_upstream_connect_failures_total",
                "Upstream connect failures, by upstream",
            ),
            &["upstream"],
        )
        .expect("valid metric definition");
        let upstream_ejections = IntCounterVec::new(
            Opts::new(
                "pingoway_upstream_ejections_total",
                "Upstream endpoints ejected after repeated connect failures",
            ),
            &["upstream"],
        )
        .expect("valid metric definition");

        registry
            .register(Box::new(requests.clone()))
            .expect("metric can be registered once");
        registry
            .register(Box::new(upstream_failures.clone()))
            .expect("metric can be registered once");
        registry
            .register(Box::new(upstream_ejections.clone()))
            .expect("metric can be registered once");

        Self {
            registry,
            requests,
            upstream_failures,
            upstream_ejections,
        }
    }

    pub fn observe(&self, route: &str, code: u16) {
        let code = code.to_string();
        self.requests
            .with_label_values(&[route, code.as_str()])
            .inc();
    }

    pub fn observe_upstream_failure(&self, upstream: &str) {
        self.upstream_failures.with_label_values(&[upstream]).inc();
    }

    pub fn observe_upstream_ejection(&self, upstream: &str) {
        self.upstream_ejections.with_label_values(&[upstream]).inc();
    }

    pub fn render(&self) -> String {
        let encoder = prometheus::TextEncoder::new();
        encoder
            .encode_to_string(&self.registry.gather())
            .unwrap_or_default()
    }
}

impl Default for GatewayMetrics {
    fn default() -> Self {
        Self::new()
    }
}

pub async fn serve(addr: SocketAddr, metrics: Arc<GatewayMetrics>) -> anyhow::Result<()> {
    let app = Router::new().route(
        "/metrics",
        get(move || {
            let metrics = metrics.clone();
            async move { metrics.render() }
        }),
    );

    let listener = tokio::net::TcpListener::bind(addr).await?;
    log::info!("metrics listening on {addr}");
    axum::serve(listener, app).await?;
    Ok(())
}
