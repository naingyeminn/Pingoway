use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use base64::Engine as _;
use portal_server::config::Config;
use portal_server::{
    build_state,
    router::{build_router, tls_router},
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tower::ServiceExt;

const INDEX: &str = "<!doctype html><title>portal</title>";

fn config(root: PathBuf, upstream: SocketAddr) -> Config {
    Config {
        control_plane_upstream: format!("http://{upstream}").parse().unwrap(),
        keycloak_upstream: None,
        port: 0,
        root,
        tls: None,
        hsts_max_age: None,
    }
}

fn write_site(root: &Path) {
    fs::create_dir_all(root.join("assets")).unwrap();
    fs::write(root.join("index.html"), INDEX).unwrap();
    fs::write(root.join("config.js"), "window.__CONFIG__={}").unwrap();
    fs::write(root.join("assets/app-123.js"), "console.log(1)").unwrap();
}

#[derive(Clone, Debug)]
struct Captured {
    path: String,
    headers: HeaderMap,
}

struct Stub {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Captured>>>,
}

async fn stub(status: StatusCode, body: &'static str) -> Stub {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captured = seen.clone();
    let app = Router::new().fallback(any(move |request: Request| {
        let captured = captured.clone();
        async move {
            captured.lock().unwrap().push(Captured {
                path: request
                    .uri()
                    .path_and_query()
                    .map(|path| path.as_str().to_string())
                    .unwrap_or_default(),
                headers: request.headers().clone(),
            });
            (status, body).into_response()
        }
    }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Stub { addr, seen }
}

impl Stub {
    fn last(&self) -> Captured {
        self.seen
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("no request")
    }
}

async fn call(router: &Router, uri: &str, headers: &[(&'static str, &'static str)]) -> Response {
    let mut builder = Request::builder().uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let mut request = builder.body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 4242))));
    router.clone().oneshot(request).await.unwrap()
}

async fn body_text(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn site() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    write_site(dir.path());
    let root = dir.path().to_path_buf();
    (dir, root)
}

#[tokio::test]
async fn serves_the_spa_for_client_routes() {
    let upstream = stub(StatusCode::OK, "upstream").await;
    let (_dir, root) = site();
    let router = build_router(build_state(&config(root, upstream.addr)));

    let response = call(&router, "/gateways/demo", &[]).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers().get(header::CACHE_CONTROL), None);
    assert_eq!(body_text(response).await, INDEX);
}

#[tokio::test]
async fn caches_hashed_assets_and_never_the_entry_document() {
    let upstream = stub(StatusCode::OK, "upstream").await;
    let (_dir, root) = site();
    let router = build_router(build_state(&config(root, upstream.addr)));

    let asset = call(&router, "/assets/app-123.js", &[]).await;
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        asset.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );

    for path in ["/index.html", "/config.js"] {
        let response = call(&router, path, &[]).await;
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
    }
}

#[tokio::test]
async fn adds_security_headers_to_static_and_proxied_responses() {
    let upstream = stub(StatusCode::OK, "upstream").await;
    let (_dir, root) = site();
    let router = build_router(build_state(&config(root, upstream.addr)));

    for path in ["/", "/v1/things"] {
        let response = call(&router, path, &[]).await;
        let headers = response.headers();
        assert!(
            headers.contains_key(header::CONTENT_SECURITY_POLICY),
            "{path}"
        );
        assert_eq!(headers.get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
        assert_eq!(
            headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
    }
}

#[tokio::test]
async fn proxies_without_rewriting_and_forwards_identity_headers() {
    let upstream = stub(StatusCode::OK, "from-upstream").await;
    let (_dir, root) = site();
    let router = build_router(build_state(&config(root, upstream.addr)));

    let response = call(
        &router,
        "/v1/namespaces/demo/things?limit=2",
        &[
            ("host", "portal.test"),
            ("x-forwarded-proto", "https"),
            ("connection", "x-remove"),
            ("x-remove", "1"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(response).await, "from-upstream");

    let seen = upstream.last();
    assert_eq!(seen.path, "/v1/namespaces/demo/things?limit=2");
    assert_eq!(seen.headers.get(header::HOST).unwrap(), "portal.test");
    assert_eq!(seen.headers.get("x-forwarded-proto").unwrap(), "https");
    assert_eq!(seen.headers.get("x-forwarded-host").unwrap(), "portal.test");
    assert!(!seen.headers.contains_key("x-remove"));
    assert!(!seen.headers.contains_key(header::CONNECTION));
}

#[tokio::test]
async fn appends_the_client_address_to_forwarded_for() {
    let upstream = stub(StatusCode::OK, "ok").await;
    let (_dir, root) = site();
    let router = build_router(build_state(&config(root, upstream.addr)));

    let response = call(&router, "/v1/things", &[("x-forwarded-for", "203.0.113.9")]).await;
    assert_eq!(response.status(), StatusCode::OK);

    assert_eq!(
        upstream.last().headers.get("x-forwarded-for").unwrap(),
        "203.0.113.9, 10.0.0.1"
    );
}

#[tokio::test]
async fn defaults_forwarded_proto_to_the_listener_scheme() {
    let upstream = stub(StatusCode::OK, "ok").await;
    let (_dir, root) = site();
    let plain = build_router(build_state(&config(root.clone(), upstream.addr)));
    call(&plain, "/v1/x", &[]).await;
    assert_eq!(
        upstream.last().headers.get("x-forwarded-proto").unwrap(),
        "http"
    );

    let tls = tls_router(build_state(&config(root, upstream.addr)));
    call(&tls, "/v1/y", &[]).await;
    assert_eq!(
        upstream.last().headers.get("x-forwarded-proto").unwrap(),
        "https"
    );
}

#[tokio::test]
async fn hsts_is_opt_in_and_only_on_the_tls_listener() {
    let upstream = stub(StatusCode::OK, "ok").await;
    let (_dir, root) = site();
    let mut cfg = config(root, upstream.addr);
    cfg.hsts_max_age = Some(60);

    let plain = build_router(build_state(&cfg));
    assert!(!call(&plain, "/", &[])
        .await
        .headers()
        .contains_key(header::STRICT_TRANSPORT_SECURITY));

    let tls = tls_router(build_state(&cfg));
    assert_eq!(
        call(&tls, "/", &[])
            .await
            .headers()
            .get(header::STRICT_TRANSPORT_SECURITY)
            .unwrap(),
        "max-age=60"
    );
}

#[tokio::test]
async fn unknown_api_paths_do_not_fall_back_to_the_spa() {
    let upstream = stub(StatusCode::NOT_FOUND, "upstream-missing").await;
    let (_dir, root) = site();
    let router = build_router(build_state(&config(root, upstream.addr)));

    let response = call(&router, "/v1/no-such-endpoint", &[]).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_text(response).await, "upstream-missing");
}

#[tokio::test]
async fn iam_is_reserved_even_without_a_keycloak_upstream() {
    let upstream = stub(StatusCode::OK, "upstream").await;
    let (_dir, root) = site();
    let router = build_router(build_state(&config(root, upstream.addr)));

    let response = call(&router, "/iam/realms/pingoway", &[]).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_ne!(body_text(response).await, INDEX);
}

#[tokio::test]
async fn proxies_iam_when_keycloak_is_configured() {
    let control_plane = stub(StatusCode::OK, "control-plane").await;
    let keycloak = stub(StatusCode::OK, "keycloak").await;
    let (_dir, root) = site();
    let mut cfg = config(root, control_plane.addr);
    cfg.keycloak_upstream = Some(format!("http://{}", keycloak.addr).parse().unwrap());
    let router = build_router(build_state(&cfg));

    let response = call(
        &router,
        "/iam/realms/pingoway/.well-known/openid-configuration",
        &[("host", "portal.test")],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(response).await, "keycloak");
    assert_eq!(
        keycloak.last().path,
        "/iam/realms/pingoway/.well-known/openid-configuration"
    );
}

#[tokio::test]
async fn reports_bad_gateway_when_the_upstream_is_down() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let (_dir, root) = site();
    let mut cfg = config(root, "127.0.0.1:1".parse().unwrap());
    cfg.control_plane_upstream = format!("http://127.0.0.1:{port}").parse().unwrap();
    let router = build_router(build_state(&cfg));

    let response = call(&router, "/v1/things", &[]).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
}

#[test]
fn csp_hash_matches_the_portal_entry_document() {
    let index = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../portal/index.html");
    let raw = fs::read_to_string(&index).unwrap();
    let start = raw.find("<script>").expect("inline script") + "<script>".len();
    let end = raw[start..].find("</script>").expect("inline script end") + start;

    let digest = Sha256::digest(&raw.as_bytes()[start..end]);
    let hash = format!(
        "sha256-{}",
        base64::engine::general_purpose::STANDARD.encode(digest)
    );
    assert!(
        portal_server::headers::CSP.contains(&hash),
        "CSP hash is stale; portal/index.html needs {hash}"
    );
}
