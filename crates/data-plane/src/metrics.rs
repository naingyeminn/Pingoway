use std::net::SocketAddr;
use std::sync::Arc;

use axum::routing::get;
use axum::Router;
use prometheus::{IntCounterVec, Opts, Registry};

/// Per-route request counters, plus the registry the scrape endpoint renders.
pub struct GatewayMetrics {
    registry: Registry,
    requests: IntCounterVec,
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

        registry
            .register(Box::new(requests.clone()))
            .expect("metric can be registered once");

        Self { registry, requests }
    }

    pub fn observe(&self, route: &str, code: u16) {
        let code = code.to_string();
        self.requests
            .with_label_values(&[route, code.as_str()])
            .inc();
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
