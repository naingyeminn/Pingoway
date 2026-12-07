use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use gateway_config::{
    CompiledPolicy, CompiledRoute, CompiledUpstream, Endpoint, LbAlgorithm, PolicyKind,
};
use pingora_core::upstreams::peer::HttpPeer;
use pingora_core::{Error, InternalError, Result};
use pingora_http::{RequestHeader, ResponseHeader};
use pingora_proxy::{ProxyHttp, Session};

use crate::config::UpstreamConfig;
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

/// Identity used for a rate-limit bucket.
///
/// Authenticated requests use the consumer. Unauthenticated requests use the
/// client IP, never a request header: otherwise a client could rotate
/// `x-api-key` to get a fresh bucket per request. The trade-off is that
/// clients behind one NAT share a quota.
fn rate_limit_client(consumer: Option<&str>, client_ip: Option<std::net::IpAddr>) -> String {
    consumer
        .map(str::to_string)
        .or_else(|| client_ip.map(|ip| ip.to_string()))
        .unwrap_or_else(|| "anonymous".to_string())
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct EndpointKey {
    upstream: String,
    host: String,
    port: u16,
}

impl EndpointKey {
    fn new(upstream: &str, endpoint: &Endpoint) -> Self {
        Self {
            upstream: upstream.to_string(),
            host: endpoint.host.clone(),
            port: endpoint.port,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct EndpointHealth {
    failures: u32,
    ejected_until: Option<Instant>,
}

impl EndpointHealth {
    fn is_ejected(&self, now: Instant) -> bool {
        self.ejected_until.is_some_and(|until| until > now)
    }
}

#[derive(Default)]
struct BalanceState {
    cursors: HashMap<String, u64>,
    health: HashMap<EndpointKey, EndpointHealth>,
    in_flight: HashMap<EndpointKey, u64>,
}

pub struct GatewayProxy {
    store: Arc<SnapshotStore>,
    metrics: Arc<GatewayMetrics>,
    limiter: Arc<RateLimiter>,
    oauth: OAuthCaches,
    token: TokenProxy,
    upstream: UpstreamConfig,
    balance: Mutex<BalanceState>,
}

impl GatewayProxy {
    pub fn new(
        store: Arc<SnapshotStore>,
        metrics: Arc<GatewayMetrics>,
        limiter: Arc<RateLimiter>,
        oauth: OAuthCaches,
        token: TokenProxy,
        upstream: UpstreamConfig,
    ) -> Self {
        Self {
            store,
            metrics,
            limiter,
            oauth,
            token,
            upstream,
            balance: Mutex::new(BalanceState::default()),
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
    endpoint: Option<EndpointKey>,
    failed_endpoints: Vec<EndpointKey>,
    connect_retries: u32,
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

        // Then quotas, keyed by consumer identity where we have one. Never key
        // on an attacker-supplied header: a route without an auth policy would
        // otherwise hand out a fresh bucket for every rotating `x-api-key`.
        let client_ip = session
            .client_addr()
            .and_then(|addr| addr.as_inet().map(|addr| addr.ip()));
        let client = rate_limit_client(ctx.consumer.as_deref(), client_ip);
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

        let now = Instant::now();
        let (endpoint, key) = {
            let mut state = self.balance.lock().unwrap_or_else(|err| err.into_inner());
            let selected = select_endpoint(
                &mut state,
                upstream,
                &ctx.failed_endpoints,
                ctx.connect_retries == 0,
                now,
            )
            .ok_or_else(|| Error::new_str("upstream has no usable endpoints"))?;
            *state.in_flight.entry(selected.1.clone()).or_insert(0) += 1;
            selected
        };

        ctx.endpoint = Some(key);

        let mut peer = HttpPeer::new(
            (endpoint.host.clone(), endpoint.port),
            upstream.tls,
            endpoint.host.clone(),
        );
        peer.options.connection_timeout = self.upstream.connect_timeout;
        peer.options.total_connection_timeout = self.upstream.connect_timeout;

        Ok(Box::new(peer))
    }

    fn fail_to_connect(
        &self,
        session: &mut Session,
        _peer: &HttpPeer,
        ctx: &mut Self::CTX,
        mut error: Box<Error>,
    ) -> Box<Error> {
        let Some(failed) = ctx.endpoint.take() else {
            error.set_retry(false);
            return error;
        };

        let upstream_id = ctx.upstream.as_ref().map(|upstream| upstream.id.clone());
        let now = Instant::now();
        ctx.failed_endpoints.push(failed.clone());
        ctx.connect_retries += 1;

        let (ejected, alternative) = {
            let mut state = self.balance.lock().unwrap_or_else(|err| err.into_inner());
            if let Some(count) = state.in_flight.get_mut(&failed) {
                *count = count.saturating_sub(1);
            }
            let ejected = mark_failure(&mut state, &failed, now, &self.upstream);
            let alternative = ctx.upstream.as_ref().is_some_and(|upstream| {
                has_alternative(&state, upstream, &ctx.failed_endpoints, now)
            });
            (ejected, alternative)
        };

        if let Some(upstream_id) = upstream_id.as_deref() {
            self.metrics.observe_upstream_failure(upstream_id);
            if ejected {
                self.metrics.observe_upstream_ejection(upstream_id);
            }
        }

        let can_retry = ctx.connect_retries <= self.upstream.max_retries
            && alternative
            && !session.as_ref().retry_buffer_truncated();
        error.set_retry(can_retry);
        error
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

    async fn logging(&self, session: &mut Session, error: Option<&Error>, ctx: &mut Self::CTX) {
        if let Some(endpoint) = ctx.endpoint.take() {
            let mut state = self.balance.lock().unwrap_or_else(|err| err.into_inner());
            if let Some(count) = state.in_flight.get_mut(&endpoint) {
                *count = count.saturating_sub(1);
            }
            if error.is_none() {
                state.health.remove(&endpoint);
            }
        }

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

fn is_available(
    state: &BalanceState,
    upstream: &CompiledUpstream,
    endpoint: &Endpoint,
    excluded: &[EndpointKey],
    now: Instant,
) -> bool {
    let key = EndpointKey::new(&upstream.id, endpoint);
    !excluded.iter().any(|excluded| excluded == &key)
        && !state
            .health
            .get(&key)
            .is_some_and(|health| health.is_ejected(now))
}

fn has_alternative(
    state: &BalanceState,
    upstream: &CompiledUpstream,
    excluded: &[EndpointKey],
    now: Instant,
) -> bool {
    upstream
        .endpoints
        .iter()
        .any(|endpoint| is_available(state, upstream, endpoint, excluded, now))
}

fn mark_failure(
    state: &mut BalanceState,
    key: &EndpointKey,
    now: Instant,
    config: &UpstreamConfig,
) -> bool {
    if config.failure_threshold == 0 {
        return false;
    }
    let health = state.health.entry(key.clone()).or_default();
    health.failures = health.failures.saturating_add(1);
    if health.failures >= config.failure_threshold {
        health.failures = 0;
        health.ejected_until = Some(now + config.ejection);
        true
    } else {
        false
    }
}

/// Pick an endpoint for one request.
///
/// Round-robin uses a cursor per upstream. Least-conn uses the in-flight counts
/// and the same cursor only as a tie-breaker. Ejected endpoints are skipped;
/// the initial attempt may fall back to all endpoints if every endpoint is
/// ejected, so a total outage does not turn into a permanent black hole.
fn select_endpoint(
    state: &mut BalanceState,
    upstream: &CompiledUpstream,
    excluded: &[EndpointKey],
    allow_fallback: bool,
    now: Instant,
) -> Option<(Endpoint, EndpointKey)> {
    if upstream.endpoints.is_empty() {
        return None;
    }

    let cursor = {
        let cursor = state.cursors.entry(upstream.id.clone()).or_insert(0);
        let current = *cursor;
        *cursor = cursor.wrapping_add(1);
        current
    };

    let mut candidates: Vec<&Endpoint> = upstream
        .endpoints
        .iter()
        .filter(|endpoint| is_available(state, upstream, endpoint, excluded, now))
        .collect();

    if candidates.is_empty() && allow_fallback {
        candidates = upstream
            .endpoints
            .iter()
            .filter(|endpoint| {
                !excluded
                    .iter()
                    .any(|excluded| excluded == &EndpointKey::new(&upstream.id, endpoint))
            })
            .collect();
    }

    if candidates.is_empty() {
        return None;
    }

    let chosen = match upstream.lb {
        LbAlgorithm::RoundRobin => {
            let total: u64 = candidates
                .iter()
                .map(|endpoint| u64::from(endpoint.weight.max(1)))
                .sum();
            if total == 0 {
                return None;
            }
            let mut slot = cursor % total;
            let mut chosen = candidates[0];
            for endpoint in candidates.iter().copied() {
                let weight = u64::from(endpoint.weight.max(1));
                if slot < weight {
                    chosen = endpoint;
                    break;
                }
                slot -= weight;
            }
            chosen
        }
        LbAlgorithm::LeastConn => {
            let mut best = Vec::new();
            let mut best_score = u128::MAX;
            for endpoint in candidates.iter().copied() {
                let key = EndpointKey::new(&upstream.id, endpoint);
                let in_flight = *state.in_flight.get(&key).unwrap_or(&0);
                let weight = u64::from(endpoint.weight.max(1));
                let score = (u128::from(in_flight) + 1) * 1_000_000 / u128::from(weight);
                if score < best_score {
                    best.clear();
                    best.push(endpoint);
                    best_score = score;
                } else if score == best_score {
                    best.push(endpoint);
                }
            }
            *best.get(cursor as usize % best.len())?
        }
    };

    Some((chosen.clone(), EndpointKey::new(&upstream.id, chosen)))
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

    #[test]
    fn rate_limit_identity_ignores_headers() {
        let ip: std::net::IpAddr = "203.0.113.7".parse().unwrap();
        assert_eq!(rate_limit_client(Some("acme"), Some(ip)), "acme");
        assert_eq!(rate_limit_client(None, Some(ip)), "203.0.113.7");
        assert_eq!(rate_limit_client(None, None), "anonymous");
    }

    fn balance_upstream(
        id: &str,
        lb: LbAlgorithm,
        endpoints: &[(&str, u16, u32)],
    ) -> CompiledUpstream {
        CompiledUpstream {
            id: id.into(),
            endpoints: endpoints
                .iter()
                .map(|(host, port, weight)| Endpoint {
                    host: (*host).into(),
                    port: *port,
                    weight: *weight,
                })
                .collect(),
            tls: false,
            lb,
        }
    }

    fn pick_host(
        state: &mut BalanceState,
        upstream: &CompiledUpstream,
        excluded: &[EndpointKey],
        allow_fallback: bool,
    ) -> Option<String> {
        select_endpoint(state, upstream, excluded, allow_fallback, Instant::now())
            .map(|(endpoint, _)| endpoint.host)
    }

    #[test]
    fn per_upstream_cursors_do_not_share_a_sequence() {
        let a = balance_upstream(
            "a",
            LbAlgorithm::RoundRobin,
            &[("a1", 80, 1), ("a2", 80, 1)],
        );
        let b = balance_upstream(
            "b",
            LbAlgorithm::RoundRobin,
            &[("b1", 80, 1), ("b2", 80, 1)],
        );
        let mut state = BalanceState::default();

        assert_eq!(pick_host(&mut state, &a, &[], true).as_deref(), Some("a1"));
        assert_eq!(pick_host(&mut state, &b, &[], true).as_deref(), Some("b1"));
        // A second request to `a` must not be affected by the request to `b`.
        assert_eq!(pick_host(&mut state, &a, &[], true).as_deref(), Some("a2"));
        assert_eq!(pick_host(&mut state, &b, &[], true).as_deref(), Some("b2"));
    }

    #[test]
    fn round_robin_respects_weights() {
        let upstream =
            balance_upstream("u", LbAlgorithm::RoundRobin, &[("a", 80, 1), ("b", 80, 2)]);
        let mut state = BalanceState::default();
        let mut a = 0;
        let mut b = 0;
        for _ in 0..6 {
            match pick_host(&mut state, &upstream, &[], true).as_deref() {
                Some("a") => a += 1,
                Some("b") => b += 1,
                other => panic!("unexpected endpoint {other:?}"),
            }
        }
        assert_eq!((a, b), (2, 4));
    }

    #[test]
    fn least_conn_prefers_the_endpoint_with_fewer_requests() {
        let upstream = balance_upstream("u", LbAlgorithm::LeastConn, &[("a", 80, 1), ("b", 80, 1)]);
        let mut state = BalanceState::default();
        let a = EndpointKey::new("u", &upstream.endpoints[0]);
        let b = EndpointKey::new("u", &upstream.endpoints[1]);
        state.in_flight.insert(a, 2);
        state.in_flight.insert(b, 0);

        assert_eq!(
            pick_host(&mut state, &upstream, &[], true).as_deref(),
            Some("b")
        );
    }

    #[test]
    fn least_conn_uses_the_cursor_to_break_ties() {
        let upstream = balance_upstream("u", LbAlgorithm::LeastConn, &[("a", 80, 1), ("b", 80, 1)]);
        let mut state = BalanceState::default();

        assert_eq!(
            pick_host(&mut state, &upstream, &[], true).as_deref(),
            Some("a")
        );
        assert_eq!(
            pick_host(&mut state, &upstream, &[], true).as_deref(),
            Some("b")
        );
    }

    #[test]
    fn repeated_failures_eject_an_endpoint() {
        let upstream =
            balance_upstream("u", LbAlgorithm::RoundRobin, &[("a", 80, 1), ("b", 80, 1)]);
        let mut state = BalanceState::default();
        let a = EndpointKey::new("u", &upstream.endpoints[0]);
        let now = Instant::now();

        let tuning = UpstreamConfig::default();
        assert!(!mark_failure(&mut state, &a, now, &tuning));
        assert!(!mark_failure(&mut state, &a, now, &tuning));
        assert!(mark_failure(&mut state, &a, now, &tuning));
        assert!(state.health.get(&a).unwrap().is_ejected(now));
        assert_eq!(
            pick_host(&mut state, &upstream, &[], true).as_deref(),
            Some("b")
        );
    }

    #[test]
    fn a_threshold_of_one_ejects_on_the_first_failure() {
        let upstream =
            balance_upstream("u", LbAlgorithm::RoundRobin, &[("a", 80, 1), ("b", 80, 1)]);
        let mut state = BalanceState::default();
        let a = EndpointKey::new("u", &upstream.endpoints[0]);
        let now = Instant::now();
        let tuning = UpstreamConfig {
            failure_threshold: 1,
            ..UpstreamConfig::default()
        };

        assert!(mark_failure(&mut state, &a, now, &tuning));
        assert!(state.health.get(&a).unwrap().is_ejected(now));
    }

    #[test]
    fn a_zero_threshold_disables_ejection() {
        let upstream =
            balance_upstream("u", LbAlgorithm::RoundRobin, &[("a", 80, 1), ("b", 80, 1)]);
        let mut state = BalanceState::default();
        let a = EndpointKey::new("u", &upstream.endpoints[0]);
        let now = Instant::now();
        let tuning = UpstreamConfig {
            failure_threshold: 0,
            ..UpstreamConfig::default()
        };

        for _ in 0..10 {
            assert!(!mark_failure(&mut state, &a, now, &tuning));
        }
        assert!(!state.health.contains_key(&a));
        assert!(has_alternative(&state, &upstream, &[], now));
    }

    #[test]
    fn failover_excludes_attempted_endpoints_and_checks_for_an_alternative() {
        let upstream =
            balance_upstream("u", LbAlgorithm::RoundRobin, &[("a", 80, 1), ("b", 80, 1)]);
        let mut state = BalanceState::default();
        let a = EndpointKey::new("u", &upstream.endpoints[0]);
        let b = EndpointKey::new("u", &upstream.endpoints[1]);
        let now = Instant::now();

        assert!(has_alternative(
            &state,
            &upstream,
            std::slice::from_ref(&a),
            now
        ));
        assert_eq!(
            pick_host(&mut state, &upstream, std::slice::from_ref(&a), false).as_deref(),
            Some("b")
        );
        assert!(!has_alternative(
            &state,
            &upstream,
            &[a.clone(), b.clone()],
            now
        ));
        assert_eq!(pick_host(&mut state, &upstream, &[a, b], false), None);
    }

    #[test]
    fn all_ejected_endpoints_still_get_an_initial_fallback() {
        let upstream =
            balance_upstream("u", LbAlgorithm::RoundRobin, &[("a", 80, 1), ("b", 80, 1)]);
        let mut state = BalanceState::default();
        let now = Instant::now();
        let tuning = UpstreamConfig::default();
        for endpoint in &upstream.endpoints {
            let key = EndpointKey::new("u", endpoint);
            for _ in 0..tuning.failure_threshold {
                mark_failure(&mut state, &key, now, &tuning);
            }
        }

        assert!(pick_host(&mut state, &upstream, &[], true).is_some());
        assert!(!has_alternative(&state, &upstream, &[], now));
    }
}
