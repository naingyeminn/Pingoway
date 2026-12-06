use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use gateway_config::{CompiledPolicy, CompiledRoute, CompiledUpstream, Endpoint, PolicyKind};
use pingora_core::upstreams::peer::HttpPeer;
use pingora_core::{Error, InternalError, Result};
use pingora_http::{RequestHeader, ResponseHeader};
use pingora_proxy::{ProxyHttp, Session};

use crate::credentials;
use crate::limits::RateLimiter;
use crate::metrics::GatewayMetrics;
use crate::oauth::OAuthCaches;
use crate::routing;
use crate::store::SnapshotStore;
use crate::token::TokenProxy;

/// Access is the union of explicitly listed consumers and approved catalog
/// grants for this route. Without the subscription flag, an empty list keeps
/// the historical "any authenticated consumer" behaviour.
fn allowed_consumers(
    policy: &CompiledPolicy,
    granted: impl IntoIterator<Item = String>,
) -> Option<Vec<String>> {
    let mut allowed: Vec<String> = policy
        .config
        .get("consumers")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let subscription_gated = policy
        .config
        .get("subscriptions")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    if subscription_gated {
        for consumer in granted {
            if !allowed.iter().any(|known| known == &consumer) {
                allowed.push(consumer);
            }
        }
    }
    if !subscription_gated && allowed.is_empty() {
        None
    } else {
        Some(allowed)
    }
}

pub struct GatewayProxy {
    store: Arc<SnapshotStore>,
    metrics: Arc<GatewayMetrics>,
    limiter: Arc<RateLimiter>,
    oauth: OAuthCaches,
    token: TokenProxy,
    /// Global round-robin cursor. Per-upstream cursors are a later refinement.
    cursor: AtomicU64,
}

impl GatewayProxy {
    pub fn new(
        store: Arc<SnapshotStore>,
        metrics: Arc<GatewayMetrics>,
        limiter: Arc<RateLimiter>,
        oauth: OAuthCaches,
        token: TokenProxy,
    ) -> Self {
        Self {
            store,
            metrics,
            limiter,
            oauth,
            token,
            cursor: AtomicU64::new(0),
        }
    }
}

#[derive(Default)]
pub struct RequestContext {
    route: Option<CompiledRoute>,
    upstream: Option<CompiledUpstream>,
    policies: Vec<CompiledPolicy>,
    consumer: Option<String>,
    snapshot_hash: String,
}

fn header_value(session: &Session, name: &str) -> Option<String> {
    session
        .req_header()
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

#[async_trait]
impl ProxyHttp for GatewayProxy {
    type CTX = RequestContext;

    fn new_ctx(&self) -> Self::CTX {
        RequestContext::default()
    }

    async fn request_filter(&self, session: &mut Session, ctx: &mut Self::CTX) -> Result<bool> {
        let snapshot = self.store.load();

        if self
            .token
            .handle(session, &self.limiter, &snapshot)
            .await
            .map_err(|err| Error::because(InternalError, "token proxy failed", err))?
        {
            return Ok(true);
        }

        let (host, path, method) = {
            let request = session.req_header();
            (
                request
                    .headers
                    .get("host")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned),
                request.uri.path().to_owned(),
                request.method.as_str().to_owned(),
            )
        };

        let Some(route) = routing::match_route(&snapshot, host.as_deref(), &path, &method) else {
            session.respond_error(404).await?;
            return Ok(true);
        };

        // Record the match before any policy can short-circuit, so 401/429
        // responses are attributed to the right route in logs and metrics.
        ctx.route = Some(route.clone());
        ctx.snapshot_hash = snapshot.hash.clone();

        let policies: Vec<CompiledPolicy> = route
            .policies
            .iter()
            .filter_map(|id| snapshot.policies.get(id).cloned())
            .collect();

        // Auth before anything expensive: legacy inline keys first, then
        // hashed consumer credentials.
        for policy in &policies {
            match policy.kind {
                PolicyKind::ApiKey => {
                    let header = policy
                        .config
                        .get("header")
                        .and_then(|value| value.as_str())
                        .unwrap_or("x-api-key");
                    let provided = header_value(session, header).unwrap_or_default();
                    let allowed = policy
                        .config
                        .get("keys")
                        .and_then(|value| value.as_array())
                        .is_some_and(|keys| {
                            keys.iter()
                                .any(|key| key.as_str() == Some(provided.as_str()))
                        });

                    if !allowed {
                        session.respond_error(401).await?;
                        return Ok(true);
                    }
                }
                PolicyKind::ConsumerAuth => {
                    let methods = policy
                        .config
                        .get("methods")
                        .and_then(|value| value.as_array());
                    let accepts_api_key = methods.is_none_or(|methods| {
                        methods
                            .iter()
                            .any(|method| method.as_str() == Some("api_key"))
                    });
                    let accepts_oauth = methods.is_some_and(|methods| {
                        methods
                            .iter()
                            .any(|method| method.as_str() == Some("oauth2"))
                    });
                    let allowed = allowed_consumers(
                        policy,
                        snapshot
                            .granted_consumers(&route.id)
                            .into_iter()
                            .map(str::to_string),
                    );

                    let scopes: Vec<String> = policy
                        .config
                        .get("scopes")
                        .and_then(|value| value.as_array())
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();

                    let bearer = header_value(session, "authorization").and_then(|value| {
                        value
                            .strip_prefix("Bearer ")
                            .map(str::trim)
                            .map(str::to_string)
                    });

                    if accepts_oauth {
                        if let Some(token) = bearer.as_deref() {
                            match crate::oauth::verify(
                                &snapshot,
                                &self.oauth,
                                token,
                                allowed.as_deref(),
                                &scopes,
                            )
                            .await
                            {
                                Ok(identity) => {
                                    ctx.consumer = Some(identity.consumer);
                                }
                                Err(reason) => {
                                    let body = format!(
                                        "{{\"error\":\"oauth2\",\"reason\":\"{}\"}}",
                                        reason.as_str()
                                    );
                                    session
                                        .respond_error_with_body(
                                            reason.status(),
                                            bytes::Bytes::from(body),
                                        )
                                        .await?;
                                    return Ok(true);
                                }
                            }
                            continue;
                        }
                    }

                    if !accepts_api_key {
                        session.respond_error(401).await?;
                        return Ok(true);
                    }

                    let header = policy
                        .config
                        .get("header")
                        .and_then(|value| value.as_str())
                        .unwrap_or("x-api-key");
                    let provided = header_value(session, header).unwrap_or_default();

                    match credentials::verify(&snapshot, allowed.as_deref(), &provided) {
                        Ok(credential) => {
                            ctx.consumer = Some(credential.consumer.clone());
                        }
                        Err(reason) => {
                            let body = format!(
                                "{{\"error\":\"invalid_api_key\",\"reason\":\"{}\"}}",
                                reason.as_str()
                            );
                            session
                                .respond_error_with_body(401, bytes::Bytes::from(body))
                                .await?;
                            return Ok(true);
                        }
                    }
                }
                _ => {}
            }
        }

        // Then quotas, keyed by consumer identity where we have one.
        let client = ctx
            .consumer
            .clone()
            .or_else(|| header_value(session, "x-api-key"))
            .unwrap_or_else(|| "anonymous".to_string());
        for policy in &policies {
            if policy.kind != PolicyKind::RateLimit {
                continue;
            }
            let rps = policy
                .config
                .get("rps")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            let key = format!("{}:{}:{}", route.id, policy.id, client);
            if !self.limiter.allow(&key, rps) {
                session.respond_error(429).await?;
                return Ok(true);
            }
        }

        let Some(upstream) = snapshot.upstreams.get(&route.upstream).cloned() else {
            session.respond_error(502).await?;
            return Ok(true);
        };

        ctx.upstream = Some(upstream);
        ctx.policies = policies;

        Ok(false)
    }

    async fn upstream_peer(
        &self,
        _session: &mut Session,
        ctx: &mut Self::CTX,
    ) -> Result<Box<HttpPeer>> {
        let upstream = ctx
            .upstream
            .as_ref()
            .ok_or_else(|| Error::new_str("route has no upstream"))?;

        let counter = self.cursor.fetch_add(1, Ordering::Relaxed);
        let endpoint = pick(&upstream.endpoints, counter)
            .ok_or_else(|| Error::new_str("upstream has no usable endpoints"))?;

        let peer = HttpPeer::new(
            (endpoint.host.clone(), endpoint.port),
            upstream.tls,
            endpoint.host.clone(),
        );

        Ok(Box::new(peer))
    }

    async fn upstream_request_filter(
        &self,
        _session: &mut Session,
        upstream_request: &mut RequestHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        if let Some(route) = ctx.route.as_ref() {
            let query = upstream_request.uri.query().map(str::to_owned);
            if let Some(rewritten) =
                routing::rewrite_path(route, upstream_request.uri.path(), query.as_deref())
            {
                if let Ok(uri) = rewritten.parse::<http::Uri>() {
                    let _ = upstream_request.set_uri(uri);
                }
            }
        }

        for policy in &ctx.policies {
            if policy.kind != PolicyKind::HeaderTransform {
                continue;
            }
            let Some(set) = policy
                .config
                .get("requestSet")
                .and_then(|value| value.as_object())
            else {
                continue;
            };
            for (name, value) in set {
                let (Ok(name), Some(value)) = (
                    name.parse::<http::HeaderName>(),
                    value
                        .as_str()
                        .and_then(|value| http::HeaderValue::from_str(value).ok()),
                ) else {
                    continue;
                };
                let _ = upstream_request.insert_header(name, value);
            }
        }

        Ok(())
    }

    async fn response_filter(
        &self,
        _session: &mut Session,
        upstream_response: &mut ResponseHeader,
        ctx: &mut Self::CTX,
    ) -> Result<()> {
        let _ = upstream_response.insert_header("server", "pingoway");

        if !ctx.snapshot_hash.is_empty() {
            if let Ok(value) = http::HeaderValue::from_str(&ctx.snapshot_hash) {
                let _ = upstream_response.insert_header(
                    http::header::HeaderName::from_static("x-pingoway-snapshot"),
                    value,
                );
            }
        }

        for policy in &ctx.policies {
            match policy.kind {
                PolicyKind::Cors => {
                    let origin = policy
                        .config
                        .get("allowOrigin")
                        .and_then(|value| value.as_str())
                        .unwrap_or("*");
                    if let Ok(value) = http::HeaderValue::from_str(origin) {
                        let _ = upstream_response
                            .insert_header(http::header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
                    }
                }
                PolicyKind::HeaderTransform => {
                    let Some(set) = policy
                        .config
                        .get("responseSet")
                        .and_then(|value| value.as_object())
                    else {
                        continue;
                    };
                    for (name, value) in set {
                        let (Ok(name), Some(value)) = (
                            name.parse::<http::HeaderName>(),
                            value
                                .as_str()
                                .and_then(|value| http::HeaderValue::from_str(value).ok()),
                        ) else {
                            continue;
                        };
                        let _ = upstream_response.insert_header(name, value);
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }

    async fn logging(&self, session: &mut Session, _error: Option<&Error>, ctx: &mut Self::CTX) {
        let code = session
            .response_written()
            .map_or(0, |response| response.status.as_u16());
        let route = ctx
            .route
            .as_ref()
            .map_or("unmatched", |route| route.id.as_str());
        self.metrics.observe(route, code);

        log::info!(
            "{} {} -> {} route={} consumer={} snapshot={}",
            session.req_header().method,
            session.req_header().uri.path(),
            code,
            route,
            ctx.consumer.as_deref().unwrap_or("-"),
            ctx.snapshot_hash
        );
    }
}

/// Weighted round-robin; weights are part of the compiled contract.
fn pick<'a>(endpoints: &'a [Endpoint], counter: u64) -> Option<&'a Endpoint> {
    gateway_config::compile::pick_endpoint(endpoints, counter)
}

pub fn run(proxy: GatewayProxy, addr: &str, tls: Option<&crate::config::ProxyTlsConfig>) {
    let mut server =
        pingora_core::server::Server::new(None::<pingora_core::server::configuration::Opt>)
            .expect("pingora server");

    // panic=abort style: if the data plane cannot bootstrap, crash loudly so the
    // supervisor restarts it instead of serving an empty config.
    server.bootstrap();

    let mut service = pingora_proxy::http_proxy_service(&server.configuration, proxy);
    service.add_tcp(addr);
    if let Some(tls) = tls {
        if let Err(err) = service.add_tls(&tls.addr, &tls.cert, &tls.key) {
            panic!("add downstream TLS listener {}: {err}", tls.addr);
        }
        log::info!("proxy TLS listening on {}", tls.addr);
    }
    server.add_service(service);

    log::info!("proxy listening on {addr}");
    server.run_forever();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::VerifyError;
    use gateway_config::{
        compile_with_credentials, CompiledCredential, CompiledSnapshot, EndpointSpec, LbAlgorithm,
        PolicySpec, RouteSpec, SpecBundle, UpstreamSpec,
    };
    use serde_json::json;
    use sha2::{Digest, Sha256};

    fn snapshot(
        consumers: &[&str],
        subscriptions: bool,
        credential_consumer: &str,
        key: &str,
    ) -> CompiledSnapshot {
        let bundle = SpecBundle {
            routes: vec![RouteSpec {
                id: "r".into(),
                host: None,
                path_prefix: "/".into(),
                exact: false,
                methods: vec![],
                priority: 0,
                upstream: "u".into(),
                strip_prefix: false,
                policies: vec!["auth".into()],
                timeout_ms: None,
            }],
            upstreams: vec![UpstreamSpec {
                id: "u".into(),
                endpoints: vec![EndpointSpec {
                    host: "127.0.0.1".into(),
                    port: 9000,
                    weight: 1,
                }],
                tls: false,
                lb: LbAlgorithm::RoundRobin,
            }],
            policies: vec![PolicySpec {
                id: "auth".into(),
                kind: PolicyKind::ConsumerAuth,
                config: json!({
                    "methods": ["api_key"],
                    "consumers": consumers,
                    "subscriptions": subscriptions,
                }),
            }],
        };
        let credential = CompiledCredential {
            consumer: credential_consumer.into(),
            prefix: "abcd1234".into(),
            hash: hex::encode(Sha256::digest(key.as_bytes())),
            scopes: vec![],
        };
        compile_with_credentials(&bundle, "edge", 1, "now", &[credential]).unwrap()
    }

    fn policy(snapshot: &CompiledSnapshot) -> &CompiledPolicy {
        snapshot.policies.get("auth").expect("auth policy")
    }

    #[test]
    fn old_revision_without_the_consumer_denies_it() {
        let key = "pk_live_abcd1234_secretsecretsecretsecret";
        let old = snapshot(&["acme"], false, "newco", key);
        let new = snapshot(&["acme", "newco"], false, "newco", key);

        let old_allowed = allowed_consumers(policy(&old), Vec::<String>::new());
        assert_eq!(
            credentials::verify(&old, old_allowed.as_deref(), key).unwrap_err(),
            VerifyError::ConsumerNotAllowed
        );

        let new_allowed = allowed_consumers(policy(&new), Vec::<String>::new());
        assert!(credentials::verify(&new, new_allowed.as_deref(), key).is_ok());
    }

    #[test]
    fn subscriptions_extend_the_explicit_consumer_list() {
        let key = "pk_live_abcd1234_secretsecretsecretsecret";
        let snap = snapshot(&["acme"], true, "newco", key);
        let allowed = allowed_consumers(policy(&snap), vec!["newco".to_string()]);
        assert_eq!(
            allowed.unwrap(),
            vec!["acme".to_string(), "newco".to_string()]
        );
    }

    #[test]
    fn an_empty_list_without_subscriptions_means_any_authenticated_consumer() {
        let key = "pk_live_abcd1234_secretsecretsecretsecret";
        let snap = snapshot(&[], false, "newco", key);
        assert_eq!(allowed_consumers(policy(&snap), Vec::<String>::new()), None);
    }
}
