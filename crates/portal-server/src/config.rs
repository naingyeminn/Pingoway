use std::net::SocketAddr;
use std::path::PathBuf;

use axum::http::Uri;

/// Runtime configuration, read once from the environment.
#[derive(Debug, Clone)]
pub struct Config {
    pub control_plane_upstream: Uri,
    /// Optional: when unset, `/iam` returns 404 instead of serving the SPA.
    pub keycloak_upstream: Option<Uri>,
    pub port: u16,
    pub root: PathBuf,
    pub tls: Option<TlsSettings>,
    /// `PORTAL_HSTS_MAX_AGE`; unset means no Strict-Transport-Security header.
    pub hsts_max_age: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsSettings {
    pub addr: SocketAddr,
    pub cert: PathBuf,
    pub key: PathBuf,
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Splits parsing from the environment so tests can inject values.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let control_plane = get("CONTROL_PLANE_UPSTREAM")
            .unwrap_or_else(|| "http://control-plane:8080".to_string());
        let control_plane_upstream = parse_upstream("CONTROL_PLANE_UPSTREAM", &control_plane)?;

        let keycloak_upstream = match non_empty(get("KEYCLOAK_UPSTREAM")) {
            Some(value) => Some(parse_upstream("KEYCLOAK_UPSTREAM", &value)?),
            None => None,
        };

        let port = match non_empty(get("PORT")) {
            Some(value) => value
                .parse()
                .map_err(|_| format!("PORT: not a port number: {value:?}"))?,
            None => 8080,
        };

        let root = PathBuf::from(non_empty(get("PORTAL_ROOT")).unwrap_or_else(|| "/srv".into()));

        let hsts_max_age = match non_empty(get("PORTAL_HSTS_MAX_AGE")) {
            Some(value) => Some(
                value
                    .parse()
                    .map_err(|_| format!("PORTAL_HSTS_MAX_AGE: not a number: {value:?}"))?,
            ),
            None => None,
        };

        let tls = match non_empty(get("PORTAL_TLS_ADDR")) {
            Some(addr) => {
                let addr = addr
                    .parse()
                    .map_err(|_| format!("PORTAL_TLS_ADDR: not a socket address: {addr:?}"))?;
                let cert = non_empty(get("PORTAL_TLS_CERT"))
                    .ok_or("PORTAL_TLS_CERT is required when PORTAL_TLS_ADDR is set")?;
                let key = non_empty(get("PORTAL_TLS_KEY"))
                    .ok_or("PORTAL_TLS_KEY is required when PORTAL_TLS_ADDR is set")?;
                Some(TlsSettings {
                    addr,
                    cert: PathBuf::from(cert),
                    key: PathBuf::from(key),
                })
            }
            None => None,
        };

        Ok(Self {
            control_plane_upstream,
            keycloak_upstream,
            port,
            root,
            tls,
            hsts_max_age,
        })
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

fn parse_upstream(name: &str, value: &str) -> Result<Uri, String> {
    let uri: Uri = value
        .parse()
        .map_err(|error| format!("{name}: invalid URI {value:?}: {error}"))?;
    if uri.scheme_str() != Some("http") {
        return Err(format!(
            "{name}: only http:// upstreams are supported (got {value:?})"
        ));
    }
    if uri.authority().is_none() {
        return Err(format!("{name}: missing host in {value:?}"));
    }
    if uri.path() != "/" {
        return Err(format!(
            "{name}: must not contain a path (got {value:?}); paths are forwarded unchanged"
        ));
    }
    Ok(uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(values: &[(&str, &str)]) -> Result<Config, String> {
        Config::from_lookup(|key| {
            values
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_string())
        })
    }

    #[test]
    fn defaults_are_sane() {
        let config = config(&[]).expect("defaults");
        assert_eq!(config.control_plane_upstream, "http://control-plane:8080");
        assert!(config.keycloak_upstream.is_none());
        assert_eq!(config.port, 8080);
        assert_eq!(config.root, PathBuf::from("/srv"));
        assert!(config.tls.is_none());
        assert!(config.hsts_max_age.is_none());
    }

    #[test]
    fn reads_keycloak_and_hsts() {
        let config = config(&[
            ("KEYCLOAK_UPSTREAM", "http://keycloak-service:8080"),
            ("PORTAL_HSTS_MAX_AGE", "31536000"),
        ])
        .expect("config");
        assert_eq!(
            config.keycloak_upstream.unwrap(),
            "http://keycloak-service:8080"
        );
        assert_eq!(config.hsts_max_age, Some(31_536_000));
    }

    #[test]
    fn empty_values_are_ignored() {
        let config = config(&[("KEYCLOAK_UPSTREAM", "  ")]).expect("config");
        assert!(config.keycloak_upstream.is_none());
    }

    #[test]
    fn tls_requires_cert_and_key() {
        let error = config(&[("PORTAL_TLS_ADDR", "0.0.0.0:8443")]).unwrap_err();
        assert!(error.contains("PORTAL_TLS_CERT"), "{error}");
    }

    #[test]
    fn tls_settings_parse() {
        let config = config(&[
            ("PORTAL_TLS_ADDR", "0.0.0.0:8443"),
            ("PORTAL_TLS_CERT", "/etc/tls/tls.crt"),
            ("PORTAL_TLS_KEY", "/etc/tls/tls.key"),
        ])
        .expect("config");
        let tls = config.tls.expect("tls");
        assert_eq!(tls.addr, "0.0.0.0:8443".parse().unwrap());
        assert_eq!(tls.cert, PathBuf::from("/etc/tls/tls.crt"));
    }

    #[test]
    fn rejects_https_upstreams() {
        let error =
            config(&[("CONTROL_PLANE_UPSTREAM", "https://control-plane:8080")]).unwrap_err();
        assert!(error.contains("only http://"), "{error}");
    }

    #[test]
    fn rejects_upstream_paths() {
        let error = config(&[("KEYCLOAK_UPSTREAM", "http://keycloak:8080/iam")]).unwrap_err();
        assert!(error.contains("must not contain a path"), "{error}");
    }

    #[test]
    fn rejects_bad_port() {
        let error = config(&[("PORT", "eighty")]).unwrap_err();
        assert!(error.contains("PORT"), "{error}");
    }
}
