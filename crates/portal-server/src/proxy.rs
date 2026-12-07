use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{self, HeaderName, HeaderValue};
use axum::http::{HeaderMap, StatusCode, Uri, Version};
use axum::response::{IntoResponse, Response};

use crate::headers::forwarded_proto;
use crate::{AppState, Scheme, Upstream};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Headers that apply to a single connection and must not be forwarded.
const HOP_BY_HOP: [HeaderName; 9] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-authenticate"),
    HeaderName::from_static("proxy-authorization"),
    HeaderName::from_static("proxy-connection"),
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
];

const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");
const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

pub async fn control_plane(
    State(state): State<AppState>,
    connect: ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    forward(&state.control_plane, request, connect.0.ip()).await
}

pub async fn keycloak(
    State(state): State<AppState>,
    connect: ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    match &state.keycloak {
        Some(upstream) => forward(upstream, request, connect.0.ip()).await,
        // `/iam` is an identity namespace, not a client-side route: never let
        // it fall through to the SPA.
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

async fn forward(upstream: &Upstream, request: Request, peer: IpAddr) -> Response {
    let scheme = request
        .extensions()
        .get::<Scheme>()
        .copied()
        .unwrap_or(Scheme::Http);
    match try_forward(upstream, request, scheme, peer).await {
        Ok(response) => response,
        Err(status) => status.into_response(),
    }
}

async fn try_forward(
    upstream: &Upstream,
    request: Request,
    scheme: Scheme,
    peer: IpAddr,
) -> Result<Response, StatusCode> {
    let (mut parts, body) = request.into_parts();

    let original_host = parts.headers.get(header::HOST).cloned().or_else(|| {
        parts
            .uri
            .authority()
            .and_then(|authority| HeaderValue::from_str(authority.as_str()).ok())
    });
    let forwarded_proto = forwarded_proto(&parts.headers, scheme);

    strip_hop_by_hop(&mut parts.headers);
    if let Some(host) = &original_host {
        parts.headers.insert(header::HOST, host.clone());
        parts.headers.insert(X_FORWARDED_HOST, host.clone());
    }
    parts.headers.insert(
        HeaderName::from_static("x-forwarded-proto"),
        forwarded_proto,
    );
    parts
        .headers
        .insert(X_FORWARDED_FOR, append_forwarded_for(&parts.headers, peer));

    let path = parts
        .uri
        .path_and_query()
        .map(|path| path.as_str())
        .unwrap_or("/");
    let uri = upstream_uri(&upstream.base, path).ok_or(StatusCode::BAD_GATEWAY)?;

    let mut outgoing = Request::new(body);
    *outgoing.method_mut() = parts.method;
    *outgoing.uri_mut() = uri;
    *outgoing.headers_mut() = parts.headers;
    // The client is HTTP/1.1 only; never forward an HTTP/2 version.
    *outgoing.version_mut() = Version::HTTP_11;

    let response =
        match tokio::time::timeout(REQUEST_TIMEOUT, upstream.client.request(outgoing)).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                tracing::warn!(error = %error, "upstream request failed");
                return Err(StatusCode::BAD_GATEWAY);
            }
            Err(_) => {
                tracing::warn!("upstream request timed out");
                return Err(StatusCode::GATEWAY_TIMEOUT);
            }
        };

    let (mut parts, body) = response.into_parts();
    strip_hop_by_hop(&mut parts.headers);
    Ok(Response::from_parts(parts, Body::new(body)))
}

/// Preserve the client chain from an upstream proxy and append the peer that
/// connected to us. Without this, a no-Gateway install makes Keycloak see the
/// portal pod as every client's address.
fn append_forwarded_for(headers: &HeaderMap, peer: IpAddr) -> HeaderValue {
    let existing = headers
        .get(&X_FORWARDED_FOR)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let value = match existing {
        Some(existing) => format!("{existing}, {peer}"),
        None => peer.to_string(),
    };
    HeaderValue::from_str(&value).expect("an IP address is a valid header value")
}

fn upstream_uri(base: &Uri, path_and_query: &str) -> Option<Uri> {
    let mut parts = base.clone().into_parts();
    let path_and_query = path_and_query.parse().ok()?;
    parts.path_and_query = Some(path_and_query);
    Uri::from_parts(parts).ok()
}

/// Drop hop-by-hop headers, including any header named by `Connection`.
fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let mut named = Vec::new();
    for value in headers.get_all(header::CONNECTION).iter() {
        if let Ok(value) = value.to_str() {
            for token in value.split(',') {
                let token = token.trim();
                if token.is_empty() {
                    continue;
                }
                if let Ok(name) = HeaderName::from_bytes(token.as_bytes()) {
                    named.push(name);
                }
            }
        }
    }
    for name in named {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_hop_by_hop_and_connection_tokens() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONNECTION, HeaderValue::from_static("x-remove"));
        headers.insert(
            HeaderName::from_static("x-remove"),
            HeaderValue::from_static("1"),
        );
        headers.insert(
            HeaderName::from_static("x-keep"),
            HeaderValue::from_static("1"),
        );
        headers.insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );

        strip_hop_by_hop(&mut headers);

        assert!(!headers.contains_key("x-remove"));
        assert!(!headers.contains_key(header::TRANSFER_ENCODING));
        assert!(!headers.contains_key(header::CONNECTION));
        assert!(headers.contains_key("x-keep"));
    }

    #[test]
    fn keeps_end_to_end_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("portal.test"));
        headers.insert(header::COOKIE, HeaderValue::from_static("a=b"));
        headers.insert(
            HeaderName::from_static("x-forwarded-proto"),
            HeaderValue::from_static("https"),
        );

        strip_hop_by_hop(&mut headers);

        assert!(headers.contains_key(header::HOST));
        assert!(headers.contains_key(header::COOKIE));
        assert!(headers.contains_key("x-forwarded-proto"));
    }

    #[test]
    fn appends_the_peer_to_forwarded_for() {
        let mut headers = HeaderMap::new();
        headers.insert(X_FORWARDED_FOR, HeaderValue::from_static("203.0.113.9"));
        assert_eq!(
            append_forwarded_for(&headers, "10.0.0.1".parse().unwrap()),
            "203.0.113.9, 10.0.0.1"
        );
    }

    #[test]
    fn sets_forwarded_for_from_the_peer() {
        assert_eq!(
            append_forwarded_for(&HeaderMap::new(), "10.0.0.1".parse().unwrap()),
            "10.0.0.1"
        );
    }

    #[test]
    fn builds_upstream_uri_without_rewriting_the_path() {
        let base: Uri = "http://control-plane:8080".parse().unwrap();
        let uri = upstream_uri(&base, "/v1/namespaces/x?limit=2").unwrap();
        assert_eq!(uri, "http://control-plane:8080/v1/namespaces/x?limit=2");
    }
}
