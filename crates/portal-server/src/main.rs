use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use portal_server::config::Config;
use portal_server::router::{build_router, tls_router};
use portal_server::{build_state, tls};

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("portal-server: {error}");
            std::process::exit(2);
        }
    };

    let state = build_state(&config);
    let listener = match TcpListener::bind(("0.0.0.0", config.port)).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("portal-server: cannot bind port {}: {error}", config.port);
            std::process::exit(2);
        }
    };
    tracing::info!(port = config.port, "portal server listening");

    // One signal drives both listeners.
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    let plain = {
        let router = build_router(state.clone());
        let mut shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = shutdown.wait_for(|shutting_down| *shutting_down).await;
            })
            .await
        })
    };

    let tls = if let Some(settings) = config.tls.clone() {
        let rustls = match tls::load(&settings).await {
            Ok(config) => config,
            Err(error) => {
                eprintln!("portal-server: {error}");
                std::process::exit(2);
            }
        };
        tls::spawn_reload(settings.clone(), rustls.clone());

        let handle = axum_server::Handle::new();
        let shutdown_handle = handle.clone();
        let mut shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            let _ = shutdown.wait_for(|shutting_down| *shutting_down).await;
            shutdown_handle.graceful_shutdown(Some(Duration::from_secs(10)));
        });

        let router = tls_router(state);
        tracing::info!(addr = %settings.addr, "portal TLS listener");
        Some(tokio::spawn(async move {
            axum_server::bind_rustls(settings.addr, rustls)
                .handle(handle)
                .serve(router.into_make_service_with_connect_info::<SocketAddr>())
                .await
        }))
    } else {
        None
    };

    let _ = plain.await;
    if let Some(tls) = tls {
        let _ = tls.await;
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    tracing::info!("shutting down");
}
