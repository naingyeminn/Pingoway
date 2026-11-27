mod config;
mod credentials;
mod limits;
mod metrics;
mod oauth;
mod proxy;
mod routing;
mod store;
mod watch;

use std::sync::Arc;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let config = config::Config::from_env()?;
    log::info!(
        "starting data plane node={} gateway={} proxy={} control_plane={}",
        config.node_id,
        config.gateway,
        config.proxy_addr,
        config.control_plane
    );

    let store = Arc::new(store::SnapshotStore::new(&config.gateway));
    match store.restore(&config.state_dir) {
        Ok(true) => {}
        Ok(false) => log::info!("no cached snapshot; waiting for the control plane"),
        Err(err) => log::warn!("could not restore cached snapshot: {err:#}"),
    }

    let metrics = Arc::new(metrics::GatewayMetrics::new());
    let proxy = proxy::GatewayProxy::new(
        store.clone(),
        metrics.clone(),
        Arc::new(limits::RateLimiter::default()),
        oauth::OAuthCaches::new(config.state_dir.clone()),
    );

    // Pingora owns its own runtime, so it gets a dedicated thread and the
    // control/telemetry tasks run on a separate tokio runtime.
    let proxy_addr = config.proxy_addr.clone();
    std::thread::Builder::new()
        .name("pingora".to_string())
        .spawn(move || proxy::run(proxy, &proxy_addr))?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let watcher = watch::run(config.clone(), store.clone());
        let metrics_server = metrics::serve(config.metrics_addr, metrics.clone());
        tokio::select! {
            result = watcher => result,
            result = metrics_server => result,
        }
    })
}
