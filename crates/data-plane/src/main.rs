mod config;
mod credentials;
mod file_watch;
mod limits;
mod metrics;
mod oauth;
mod proxy;
mod routing;
mod signature;
mod store;
mod token;
mod watch;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let config = config::Config::from_env()?;
    log::info!(
        "starting data plane node={} gateway={} proxy={} source={:?} control_plane={}",
        config.node_id,
        config.gateway,
        config.proxy_addr,
        config.source,
        config.control_plane
    );

    let store = Arc::new(store::SnapshotStore::new(&config.gateway));
    match store.restore(&config.state_dir) {
        Ok(true) => {}
        Ok(false) => log::info!("no cached snapshot; waiting for the control plane"),
        Err(err) => log::warn!("could not restore cached snapshot: {err:#}"),
    }

    let metrics = Arc::new(metrics::GatewayMetrics::new());
    let token = token::TokenProxy::new(
        config.token_ca.as_deref(),
        config.token_cors_origins.clone(),
        config.token_rps,
    )?;
    let proxy = proxy::GatewayProxy::new(
        store.clone(),
        metrics.clone(),
        Arc::new(limits::RateLimiter::default()),
        oauth::OAuthCaches::new(config.state_dir.clone(), config.oidc_ca.clone()),
        token,
        config.upstream.clone(),
    );

    // Pingora owns its own runtime, so it gets a dedicated thread and the
    // control/telemetry tasks run on a separate tokio runtime.
    let proxy_addr = config.proxy_addr.clone();
    let proxy_tls = config.proxy_tls.clone();
    std::thread::Builder::new()
        .name("pingora".to_string())
        .spawn(move || proxy::run(proxy, &proxy_addr, proxy_tls.as_ref()))?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let watcher: Pin<Box<dyn Future<Output = anyhow::Result<()>>>> = match config.source {
            config::SnapshotSource::File => {
                Box::pin(file_watch::run(config.clone(), store.clone()))
            }
            config::SnapshotSource::Grpc => Box::pin(watch::run(config.clone(), store.clone())),
        };
        let metrics_server = metrics::serve(config.metrics_addr, metrics.clone());
        tokio::select! {
            result = watcher => result,
            result = metrics_server => result,
        }
    })
}
