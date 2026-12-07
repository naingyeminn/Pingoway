use std::path::Path;
use std::time::{Duration, SystemTime};

use axum_server::tls_rustls::RustlsConfig;

use crate::config::TlsSettings;

/// Load the certificate and key referenced by `PORTAL_TLS_CERT`/`PORTAL_TLS_KEY`.
pub async fn load(settings: &TlsSettings) -> Result<RustlsConfig, String> {
    RustlsConfig::from_pem_file(&settings.cert, &settings.key)
        .await
        .map_err(|error| {
            format!(
                "cannot load TLS certificate {} and key {}: {error}",
                settings.cert.display(),
                settings.key.display()
            )
        })
}

/// Periodically reload the certificate when the mounted files change. Secrets
/// mounted by Kubernetes update in place; without this, rotation needs a pod
/// restart.
pub fn spawn_reload(settings: TlsSettings, config: RustlsConfig) {
    tokio::spawn(async move {
        let mut seen = mtimes(&settings);
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let current = mtimes(&settings);
            if current == seen {
                continue;
            }
            match config
                .reload_from_pem_file(&settings.cert, &settings.key)
                .await
            {
                Ok(()) => {
                    seen = current;
                    tracing::info!("reloaded the portal TLS certificate");
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot reload the portal TLS certificate");
                }
            }
        }
    });
}

fn mtimes(settings: &TlsSettings) -> (Option<SystemTime>, Option<SystemTime>) {
    (modified(&settings.cert), modified(&settings.key))
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
}
