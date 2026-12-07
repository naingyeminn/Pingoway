use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;

use crate::{AppState, Scheme};

/// Allows the inline theme bootstrap in `portal/index.html` by hash. The
/// `csp_hash_matches_index` test recomputes it from that file; change both
/// together.
pub const CSP: &str = "default-src 'self'; script-src 'self' 'sha256-RN6C3adTiRLmIE5HO5V91/DYpRcirWiZO0tqHYq3ywI='; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self'; object-src 'none'; frame-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'; worker-src 'none'";

const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

pub async fn security_headers(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let scheme = request
        .extensions()
        .get::<Scheme>()
        .copied()
        .unwrap_or(Scheme::Http);

    let mut response = next.run(request).await;
    let headers = response.headers_mut();

    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=(), usb=()"),
    );

    if let Some(value) = cache_control(&path) {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(header::CACHE_CONTROL, value);
        }
    }

    // HSTS is opt-in, and only when this listener actually terminates TLS.
    if scheme == Scheme::Https {
        if let Some(max_age) = state.hsts_max_age {
            if let Ok(value) = HeaderValue::from_str(&format!("max-age={max_age}")) {
                headers.insert(header::STRICT_TRANSPORT_SECURITY, value);
            }
        }
    }

    response
}

/// Cache policy by path. The SPA entry document must never be cached; Vite
/// assets are content-hashed and can be cached forever.
pub fn cache_control(path: &str) -> Option<&'static str> {
    if path.starts_with("/assets/") {
        Some("public, max-age=31536000, immutable")
    } else if path == "/index.html" || path == "/config.js" {
        Some("no-store")
    } else {
        None
    }
}

/// `X-Forwarded-Proto` is end-to-end here: if a gateway already set it, keep
/// it; otherwise the listener scheme decides.
pub fn forwarded_proto(headers: &HeaderMap, scheme: Scheme) -> HeaderValue {
    headers
        .get(&X_FORWARDED_PROTO)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static(scheme.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_cache_is_immutable() {
        assert_eq!(
            cache_control("/assets/index-abc123.js"),
            Some("public, max-age=31536000, immutable")
        );
    }

    #[test]
    fn documents_are_not_cached() {
        assert_eq!(cache_control("/index.html"), Some("no-store"));
        assert_eq!(cache_control("/config.js"), Some("no-store"));
    }

    #[test]
    fn spa_routes_have_no_cache_override() {
        assert_eq!(cache_control("/gateways/demo"), None);
        assert_eq!(cache_control("/"), None);
    }

    #[test]
    fn forwarded_proto_preserves_incoming_value() {
        let mut headers = HeaderMap::new();
        headers.insert(X_FORWARDED_PROTO, HeaderValue::from_static("https"));
        assert_eq!(
            forwarded_proto(&headers, Scheme::Http),
            HeaderValue::from_static("https")
        );
    }

    #[test]
    fn forwarded_proto_defaults_to_listener_scheme() {
        assert_eq!(
            forwarded_proto(&HeaderMap::new(), Scheme::Https),
            HeaderValue::from_static("https")
        );
        assert_eq!(
            forwarded_proto(&HeaderMap::new(), Scheme::Http),
            HeaderValue::from_static("http")
        );
    }
}
