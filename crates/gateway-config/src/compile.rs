use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::error::ValidationError;
use crate::snapshot::{
    CompiledCredential, CompiledGrant, CompiledOAuth, CompiledPolicy, CompiledRoute,
    CompiledSnapshot, CompiledUpstream, Endpoint, SCHEMA_VERSION,
};
use crate::spec::{EndpointSpec, LbAlgorithm, PolicyKind, PolicySpec, RouteSpec, SpecBundle};

const ALLOWED_METHODS: &[&str] = &[
    "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT",
];

/// Turn a publisher's [`SpecBundle`] into a data-plane [`CompiledSnapshot`].
///
/// Deterministic: the same inputs always produce the same bytes and hash, which
/// is what makes a `ConfigRevision` and a distributed snapshot comparable.
/// Returns *all* validation problems at once so the portal can show a full list
/// instead of one error per save.
pub fn compile(
    bundle: &SpecBundle,
    gateway: &str,
    sequence: u64,
    generated_at: &str,
) -> Result<CompiledSnapshot, Vec<ValidationError>> {
    compile_with_credentials(bundle, gateway, sequence, generated_at, &[])
}

/// Like [`compile`], but includes hashed consumer credentials in the snapshot.
/// Credentials are not part of the publisher bundle; the control plane reads
/// them from Secrets and passes them here.
pub fn compile_with_credentials(
    bundle: &SpecBundle,
    gateway: &str,
    sequence: u64,
    generated_at: &str,
    credentials: &[CompiledCredential],
) -> Result<CompiledSnapshot, Vec<ValidationError>> {
    compile_with_auth(bundle, gateway, sequence, generated_at, credentials, None)
}

/// Like [`compile_with_credentials`], but also embeds the OAuth2 provider and
/// client mapping. `oauth2` policies are rejected when no provider is supplied,
/// so a published route can never be unable to authenticate.
pub fn compile_with_auth(
    bundle: &SpecBundle,
    gateway: &str,
    sequence: u64,
    generated_at: &str,
    credentials: &[CompiledCredential],
    oauth: Option<CompiledOAuth>,
) -> Result<CompiledSnapshot, Vec<ValidationError>> {
    compile_with_context(
        bundle,
        gateway,
        sequence,
        generated_at,
        credentials,
        oauth,
        &[],
    )
}

/// Full compile: credentials, OAuth2 provider, and catalog subscription grants.
///
/// Grants are filtered to routes that actually exist in this bundle, so a stale
/// subscription can never grant a route that was removed from the gateway.
pub fn compile_with_context(
    bundle: &SpecBundle,
    gateway: &str,
    sequence: u64,
    generated_at: &str,
    credentials: &[CompiledCredential],
    oauth: Option<CompiledOAuth>,
    grants: &[CompiledGrant],
) -> Result<CompiledSnapshot, Vec<ValidationError>> {
    let mut errors = Vec::new();

    let upstreams = compile_upstreams(bundle, &mut errors);
    let policies = compile_policies(bundle, oauth.is_some(), &mut errors);
    let routes = compile_routes(bundle, &upstreams, &policies, &mut errors);
    let grants = compile_grants(grants, &routes, &mut errors);

    if let Some(oauth) = oauth.as_ref() {
        if oauth.issuer.trim().is_empty() {
            errors.push(ValidationError::new("oauth.issuer", "issuer is required"));
        }
        if oauth.jwks.trim().is_empty() {
            errors.push(ValidationError::new(
                "oauth.jwks",
                "JWKS location is required",
            ));
        }
        if oauth.audiences.is_empty() {
            errors.push(ValidationError::new(
                "oauth.audiences",
                "at least one audience is required",
            ));
        }
        for (i, client) in oauth.clients.iter().enumerate() {
            if client.client_id.trim().is_empty() || client.consumer.trim().is_empty() {
                errors.push(ValidationError::new(
                    format!("oauth.clients[{i}]"),
                    "client id and consumer are required",
                ));
            }
        }
    }

    let oauth = oauth.map(|mut oauth| {
        oauth.clients.sort_by(|a, b| a.client_id.cmp(&b.client_id));
        oauth.clients.dedup_by(|a, b| a.client_id == b.client_id);
        oauth.audiences.sort();
        oauth.audiences.dedup();
        oauth
    });

    if !errors.is_empty() {
        return Err(errors);
    }

    let mut credentials: Vec<CompiledCredential> = credentials
        .iter()
        .filter(|credential| !credential.prefix.is_empty() && !credential.hash.is_empty())
        .cloned()
        .collect();
    credentials.sort_by(|a, b| a.prefix.cmp(&b.prefix));
    credentials.dedup_by(|a, b| a.prefix == b.prefix);

    Ok(CompiledSnapshot {
        schema_version: SCHEMA_VERSION,
        gateway: gateway.to_string(),
        gateway_uid: String::new(),
        gateway_created_at_ms: 0,
        sequence,
        auth_generation: 0,
        hash: String::new(),
        generated_at: generated_at.to_string(),
        routes,
        upstreams,
        policies,
        credentials,
        oauth,
        grants,
    }
    .seal())
}

fn compile_upstreams(
    bundle: &SpecBundle,
    errors: &mut Vec<ValidationError>,
) -> BTreeMap<String, CompiledUpstream> {
    let mut out = BTreeMap::new();

    for (i, upstream) in bundle.upstreams.iter().enumerate() {
        let path = format!("upstreams[{i}]");
        check_id(&path, &upstream.id, errors);

        if out.contains_key(&upstream.id) {
            errors.push(ValidationError::new(
                format!("{path}.id"),
                format!("duplicate upstream id `{}`", upstream.id),
            ));
        }

        if upstream.endpoints.is_empty() {
            errors.push(ValidationError::new(
                format!("{path}.endpoints"),
                "an upstream needs at least one endpoint",
            ));
        }

        let endpoints = upstream
            .endpoints
            .iter()
            .enumerate()
            .map(|(j, endpoint)| {
                validate_endpoint(&format!("{path}.endpoints[{j}]"), endpoint, errors)
            })
            .collect();

        out.insert(
            upstream.id.clone(),
            CompiledUpstream {
                id: upstream.id.clone(),
                endpoints,
                tls: upstream.tls,
                lb: upstream.lb,
            },
        );
    }

    out
}

fn validate_endpoint(
    path: &str,
    endpoint: &EndpointSpec,
    errors: &mut Vec<ValidationError>,
) -> Endpoint {
    let host = endpoint.host.trim().to_ascii_lowercase();
    if host.is_empty() {
        errors.push(ValidationError::new(
            format!("{path}.host"),
            "endpoint host is required",
        ));
    } else if host.contains('/') || host.contains("://") {
        errors.push(ValidationError::new(
            format!("{path}.host"),
            "endpoint host must be a hostname or IP, not a URL",
        ));
    }
    if endpoint.port == 0 {
        errors.push(ValidationError::new(
            format!("{path}.port"),
            "endpoint port must be between 1 and 65535",
        ));
    }
    if endpoint.weight == 0 {
        errors.push(ValidationError::new(
            format!("{path}.weight"),
            "endpoint weight must be at least 1",
        ));
    }

    Endpoint {
        host,
        port: endpoint.port,
        weight: endpoint.weight,
    }
}

fn compile_policies(
    bundle: &SpecBundle,
    oauth_configured: bool,
    errors: &mut Vec<ValidationError>,
) -> BTreeMap<String, CompiledPolicy> {
    let mut out = BTreeMap::new();

    for (i, policy) in bundle.policies.iter().enumerate() {
        let path = format!("policies[{i}]");
        check_id(&path, &policy.id, errors);

        if out.contains_key(&policy.id) {
            errors.push(ValidationError::new(
                format!("{path}.id"),
                format!("duplicate policy id `{}`", policy.id),
            ));
        }

        validate_policy_config(&path, policy, oauth_configured, errors);

        out.insert(
            policy.id.clone(),
            CompiledPolicy {
                id: policy.id.clone(),
                kind: policy.kind,
                config: policy.config.clone(),
            },
        );
    }

    out
}

fn validate_policy_config(
    path: &str,
    policy: &PolicySpec,
    oauth_configured: bool,
    errors: &mut Vec<ValidationError>,
) {
    let config_path = format!("{path}.config");
    match policy.kind {
        PolicyKind::ApiKey => {
            let keys = policy
                .config
                .get("keys")
                .and_then(|value| value.as_array())
                .filter(|keys| !keys.is_empty() && keys.iter().all(|key| key.is_string()));

            if keys.is_none() {
                errors.push(ValidationError::new(
                    format!("{config_path}.keys"),
                    "api_key policies need a non-empty `keys` array of strings",
                ));
            }
        }
        PolicyKind::ConsumerAuth => {
            let config_path = format!("{path}.config");
            if let Some(consumers) = policy.config.get("consumers") {
                let valid = consumers
                    .as_array()
                    .is_some_and(|items| items.iter().all(|item| item.is_string()));
                if !valid {
                    errors.push(ValidationError::new(
                        format!("{config_path}.consumers"),
                        "`consumers` must be an array of consumer names",
                    ));
                }
            }
            let mut uses_oauth2 = false;
            if let Some(methods) = policy.config.get("methods") {
                let valid = methods.as_array().is_some_and(|items| {
                    !items.is_empty()
                        && items
                            .iter()
                            .filter_map(|item| item.as_str())
                            .all(|method| matches!(method, "api_key" | "oauth2"))
                });
                if !valid {
                    errors.push(ValidationError::new(
                        format!("{config_path}.methods"),
                        "`methods` must contain `api_key` and/or `oauth2`",
                    ));
                }
                uses_oauth2 = methods
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item.as_str() == Some("oauth2")));
            }
            if uses_oauth2 && !oauth_configured {
                errors.push(ValidationError::new(
                    format!("{config_path}.methods"),
                    "`oauth2` requires OAuth provider configuration on the control plane",
                ));
            }
            if let Some(scopes) = policy.config.get("scopes") {
                let valid = scopes
                    .as_array()
                    .is_some_and(|items| items.iter().all(|item| item.is_string()));
                if !valid {
                    errors.push(ValidationError::new(
                        format!("{config_path}.scopes"),
                        "`scopes` must be an array of strings",
                    ));
                }
            }
            if let Some(header) = policy.config.get("header") {
                if !header.is_string() {
                    errors.push(ValidationError::new(
                        format!("{config_path}.header"),
                        "`header` must be a string",
                    ));
                }
            }
            if let Some(subscriptions) = policy.config.get("subscriptions") {
                if !subscriptions.is_boolean() {
                    errors.push(ValidationError::new(
                        format!("{config_path}.subscriptions"),
                        "`subscriptions` must be a boolean",
                    ));
                }
            }
        }
        PolicyKind::RateLimit => {
            let rps = policy.config.get("rps").and_then(|value| value.as_u64());
            if rps.unwrap_or(0) == 0 {
                errors.push(ValidationError::new(
                    format!("{config_path}.rps"),
                    "rate_limit policies need `rps` greater than zero",
                ));
            }
        }
        PolicyKind::Cors => {
            if let Some(origin) = policy.config.get("allowOrigin") {
                if !origin.is_string() {
                    errors.push(ValidationError::new(
                        format!("{config_path}.allowOrigin"),
                        "`allowOrigin` must be a string",
                    ));
                }
            }
        }
        PolicyKind::HeaderTransform => {
            // `requestSet` is applied upstream, `responseSet` downstream; both
            // use the same shape, and both must be rejected at compile time so
            // a typo cannot silently no-op in the proxy.
            for (field, set) in [
                ("requestSet", policy.config.get("requestSet")),
                ("responseSet", policy.config.get("responseSet")),
            ] {
                if let Some(set) = set {
                    let valid = set
                        .as_object()
                        .is_some_and(|map| map.values().all(|value| value.is_string()));
                    if !valid {
                        errors.push(ValidationError::new(
                            format!("{config_path}.{field}"),
                            format!("`{field}` must be an object of header name to string value"),
                        ));
                    }
                }
            }
        }
    }
}

fn compile_grants(
    grants: &[CompiledGrant],
    routes: &[CompiledRoute],
    errors: &mut Vec<ValidationError>,
) -> Vec<CompiledGrant> {
    let route_ids: BTreeSet<&str> = routes.iter().map(|route| route.id.as_str()).collect();
    let mut merged: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();

    for (i, grant) in grants.iter().enumerate() {
        let consumer = grant.consumer.trim();
        if consumer.is_empty() {
            errors.push(ValidationError::new(
                format!("grants[{i}].consumer"),
                "consumer is required",
            ));
            continue;
        }
        let entry = merged.entry(consumer).or_default();
        for route in &grant.routes {
            let route = route.trim();
            if route.is_empty() {
                errors.push(ValidationError::new(
                    format!("grants[{i}].routes"),
                    "route ids must not be empty",
                ));
                continue;
            }
            // Grants for routes that no longer exist are dropped rather than
            // rejected: removing a route must not invalidate an old revision.
            if route_ids.contains(route) {
                entry.insert(route.to_string());
            }
        }
    }

    merged
        .into_iter()
        .filter(|(_, routes)| !routes.is_empty())
        .map(|(consumer, routes)| CompiledGrant {
            consumer: consumer.to_string(),
            routes: routes.into_iter().collect(),
        })
        .collect()
}

fn compile_routes(
    bundle: &SpecBundle,
    upstreams: &BTreeMap<String, CompiledUpstream>,
    policies: &BTreeMap<String, CompiledPolicy>,
    errors: &mut Vec<ValidationError>,
) -> Vec<CompiledRoute> {
    let mut routes = Vec::new();
    let mut seen_ids = BTreeSet::new();
    // Normalized methods parallel to `bundle.routes`, so collision checks
    // compare apples to apples.
    let mut normalized_methods: Vec<Vec<String>> = Vec::with_capacity(bundle.routes.len());
    // Prefix routes: (host, prefix) -> indexes.
    let mut matchers: HashMap<(Option<String>, String), Vec<usize>> = HashMap::new();
    // Exact/template routes: (host, pattern with `{}` params) -> indexes.
    let mut templates: HashMap<(Option<String>, String), Vec<usize>> = HashMap::new();

    for (i, route) in bundle.routes.iter().enumerate() {
        let path = format!("routes[{i}]");
        check_id(&path, &route.id, errors);

        if !seen_ids.insert(route.id.clone()) {
            errors.push(ValidationError::new(
                format!("{path}.id"),
                format!("duplicate route id `{}`", route.id),
            ));
        }

        let host = normalize_host(&path, route, errors);
        let (path_prefix, path_template, path_segments) =
            normalize_route_path(&path, route, errors);
        let methods = normalize_methods(&path, &route.methods, errors);
        let exact = path_template.is_some();

        if !upstreams.contains_key(&route.upstream) {
            errors.push(ValidationError::new(
                format!("{path}.upstream"),
                format!("route references unknown upstream `{}`", route.upstream),
            ));
        }

        for policy in &route.policies {
            if !policies.contains_key(policy) {
                errors.push(ValidationError::new(
                    format!("{path}.policies"),
                    format!("route references unknown policy `{policy}`"),
                ));
            }
        }

        if let Some(timeout) = route.timeout_ms {
            if timeout == 0 {
                errors.push(ValidationError::new(
                    format!("{path}.timeoutMs"),
                    "timeout must be greater than zero",
                ));
            }
        }

        if exact {
            let key = (host.clone(), template_key(&path_segments));
            if let Some(same_pattern) = templates.get(&key) {
                for other in same_pattern {
                    let other_route = &bundle.routes[*other];
                    if methods_overlap(&methods, &normalized_methods[*other]) {
                        errors.push(ValidationError::new(
                            format!("{path}.methods"),
                            format!(
                                "overlaps route `{}` on the same exact path pattern; \
                                 make the methods disjoint",
                                other_route.id
                            ),
                        ));
                        break;
                    }
                }
            }
            templates.entry(key).or_default().push(i);
        } else {
            if let Some(same_matcher) = matchers.get(&(host.clone(), path_prefix.clone())) {
                for other in same_matcher {
                    let other_route = &bundle.routes[*other];
                    if methods_overlap(&methods, &normalized_methods[*other]) {
                        errors.push(ValidationError::new(
                            format!("{path}.methods"),
                            format!(
                                "overlaps route `{}` on the same host and path prefix; \
                                 make the prefixes or methods disjoint",
                                other_route.id
                            ),
                        ));
                        break;
                    }
                }
            }
            matchers
                .entry((host.clone(), path_prefix.clone()))
                .or_default()
                .push(i);
        }
        normalized_methods.push(methods.clone());

        routes.push(CompiledRoute {
            id: route.id.clone(),
            host,
            path_prefix,
            path_template,
            path_segments,
            exact,
            methods,
            priority: route.priority,
            upstream: route.upstream.clone(),
            strip_prefix: route.strip_prefix,
            policies: route.policies.clone(),
            timeout_ms: route.timeout_ms,
        });
    }

    // Most specific first. The data plane also scores matches, but this order
    // remains part of the deterministic snapshot hash and the wire contract.
    routes.sort_by(|a, b| {
        b.host
            .is_some()
            .cmp(&a.host.is_some())
            .then_with(|| route_specificity(b).cmp(&route_specificity(a)))
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| a.id.cmp(&b.id))
    });

    routes
}

/// Parse a prefix or a whole-segment template into its static prefix, optional
/// template, and segment pattern.
fn normalize_route_path(
    path: &str,
    route: &RouteSpec,
    errors: &mut Vec<ValidationError>,
) -> (String, Option<String>, Vec<String>) {
    let field = format!("{path}.pathPrefix");
    let raw = route.path_prefix.trim();

    if raw.is_empty() {
        errors.push(ValidationError::new(&field, "path is required"));
        return ("/".to_string(), None, Vec::new());
    }
    if !raw.starts_with('/') {
        errors.push(ValidationError::new(&field, "path must start with `/`"));
    }
    if raw.contains('?') || raw.contains('#') {
        errors.push(ValidationError::new(
            &field,
            "paths cannot contain a query or fragment",
        ));
    }

    let normalized = if raw.len() > 1 {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    let stripped = normalized.strip_prefix('/').unwrap_or(normalized);
    let raw_segments: Vec<&str> = if stripped.is_empty() {
        Vec::new()
    } else {
        stripped.split('/').collect()
    };
    if raw_segments.iter().any(|segment| segment.is_empty()) {
        errors.push(ValidationError::new(
            &field,
            "paths cannot contain empty segments",
        ));
    }

    let mut params = BTreeSet::new();
    let mut first_param = None;
    let mut has_param = false;
    let mut segments = Vec::with_capacity(raw_segments.len());

    for (index, segment) in raw_segments.iter().enumerate() {
        if segment.contains('{') || segment.contains('}') {
            let is_param = segment.starts_with('{')
                && segment.ends_with('}')
                && segment.matches('{').count() == 1
                && segment.matches('}').count() == 1;
            if !is_param || segment.len() <= 2 {
                errors.push(ValidationError::new(
                    format!("{field}.{index}"),
                    "parameters must be whole path segments named `{name}`",
                ));
                segments.push((*segment).to_string());
                continue;
            }
            let name = &segment[1..segment.len() - 1];
            if !is_param_name(name) {
                errors.push(ValidationError::new(
                    format!("{field}.{index}"),
                    "parameter names must start with a letter or `_` and contain only letters, digits and `_`",
                ));
            }
            if !params.insert(name.to_string()) {
                errors.push(ValidationError::new(
                    format!("{field}.{index}"),
                    format!("duplicate parameter `{name}`"),
                ));
            }
            has_param = true;
            first_param.get_or_insert(index);
            segments.push(segment.to_string());
        } else {
            segments.push((*segment).to_string());
        }
    }

    if has_param {
        let static_prefix = match first_param {
            Some(0) | None => "/".to_string(),
            Some(index) => format!("/{}", raw_segments[..index].join("/")),
        };
        (static_prefix, Some(normalized.to_string()), segments)
    } else if route.exact {
        (
            normalized.to_string(),
            Some(normalized.to_string()),
            segments,
        )
    } else {
        (normalized.to_string(), None, Vec::new())
    }
}

fn is_param_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn template_key(segments: &[String]) -> String {
    segments
        .iter()
        .map(|segment| {
            if segment.starts_with('{') && segment.ends_with('}') {
                "{}".to_string()
            } else {
                segment.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Specificity vector used for deterministic ordering. Exact/template routes
/// end with `3`; prefix routes end with `0` (the wildcard remainder).
fn route_specificity(route: &CompiledRoute) -> Vec<u8> {
    if route.exact {
        let mut score: Vec<u8> = route
            .path_segments
            .iter()
            .map(|segment| {
                if segment.starts_with('{') && segment.ends_with('}') {
                    1
                } else {
                    2
                }
            })
            .collect();
        score.push(3);
        score
    } else {
        let stripped = route.path_prefix.trim_matches('/');
        let mut score: Vec<u8> = if stripped.is_empty() {
            Vec::new()
        } else {
            stripped.split('/').map(|_| 2).collect()
        };
        score.push(0);
        score
    }
}

fn check_id(path: &str, id: &str, errors: &mut Vec<ValidationError>) {
    if id.trim().is_empty() {
        errors.push(ValidationError::new(format!("{path}.id"), "id is required"));
    } else if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        errors.push(ValidationError::new(
            format!("{path}.id"),
            "ids may only contain letters, digits, `-`, `_` and `.`",
        ));
    }
}

fn normalize_host(
    path: &str,
    route: &RouteSpec,
    errors: &mut Vec<ValidationError>,
) -> Option<String> {
    let host = route.host.as_ref()?.trim().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    if host.contains('/') || host.contains("://") {
        errors.push(ValidationError::new(
            format!("{path}.host"),
            "host must be a hostname, not a URL",
        ));
    }
    if host.contains('*') {
        errors.push(ValidationError::new(
            format!("{path}.host"),
            "wildcard hosts are not supported yet; omit `host` to match any host",
        ));
    }
    Some(host)
}

fn normalize_methods(
    path: &str,
    methods: &[String],
    errors: &mut Vec<ValidationError>,
) -> Vec<String> {
    let mut out = BTreeSet::new();
    for method in methods {
        let upper = method.trim().to_ascii_uppercase();
        if !ALLOWED_METHODS.contains(&upper.as_str()) {
            errors.push(ValidationError::new(
                format!("{path}.methods"),
                format!("`{method}` is not a supported HTTP method"),
            ));
            continue;
        }
        out.insert(upper);
    }
    out.into_iter().collect()
}

fn methods_overlap(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    a.iter().any(|method| b.iter().any(|other| other == method))
}

/// Round-robin helper shared by the data plane; kept here so tests cover the
/// same arithmetic the proxy uses.
pub fn pick_endpoint(endpoints: &[Endpoint], counter: u64) -> Option<&Endpoint> {
    if endpoints.is_empty() {
        return None;
    }
    let total: u64 = endpoints
        .iter()
        .map(|endpoint| u64::from(endpoint.weight.max(1)))
        .sum();
    if total == 0 {
        return None;
    }
    let mut slot = counter % total;
    for endpoint in endpoints {
        let weight = u64::from(endpoint.weight.max(1));
        if slot < weight {
            return Some(endpoint);
        }
        slot -= weight;
    }
    endpoints.last()
}

/// Exposed for the control plane's status message.
pub fn describe_algorithm(algorithm: LbAlgorithm) -> &'static str {
    match algorithm {
        LbAlgorithm::RoundRobin => "round_robin",
        LbAlgorithm::LeastConn => "least_conn",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::CompiledOAuthClient;
    use crate::spec::UpstreamSpec;
    use serde_json::json;

    fn upstream(id: &str) -> UpstreamSpec {
        UpstreamSpec {
            id: id.to_string(),
            endpoints: vec![EndpointSpec {
                host: "10.0.0.1".into(),
                port: 8080,
                weight: 1,
            }],
            tls: false,
            lb: LbAlgorithm::RoundRobin,
        }
    }

    fn route(id: &str, host: Option<&str>, prefix: &str) -> RouteSpec {
        RouteSpec {
            id: id.to_string(),
            host: host.map(ToString::to_string),
            path_prefix: prefix.to_string(),
            exact: false,
            methods: vec![],
            priority: 0,
            upstream: "app".into(),
            strip_prefix: false,
            policies: vec![],
            timeout_ms: None,
        }
    }

    fn bundle(routes: Vec<RouteSpec>) -> SpecBundle {
        SpecBundle {
            routes,
            upstreams: vec![upstream("app")],
            policies: vec![],
        }
    }

    #[test]
    fn compiles_a_minimal_bundle() {
        let snapshot = compile(
            &bundle(vec![route("r1", Some("api.example.com"), "/v1")]),
            "edge",
            1,
            "now",
        )
        .expect("valid bundle");

        assert_eq!(snapshot.schema_version, SCHEMA_VERSION);
        assert_eq!(snapshot.routes.len(), 1);
        assert!(snapshot.verify());
        assert_eq!(snapshot.routes[0].path_prefix, "/v1");
    }

    #[test]
    fn hash_is_stable_and_detects_tampering() {
        let first = compile(&bundle(vec![route("r1", None, "/")]), "edge", 1, "now").unwrap();
        let second = compile(&bundle(vec![route("r1", None, "/")]), "edge", 1, "now").unwrap();
        assert_eq!(first.hash, second.hash);

        let mut tampered = first.clone();
        tampered.routes[0].upstream = "other".into();
        assert!(!tampered.verify());
    }

    #[test]
    fn rejects_unknown_upstream() {
        let mut b = bundle(vec![route("r1", None, "/")]);
        b.routes[0].upstream = "missing".into();
        let errors = compile(&b, "edge", 1, "now").unwrap_err();
        assert!(errors.iter().any(|e| e.path == "routes[0].upstream"));
    }

    #[test]
    fn rejects_colliding_routes_but_allows_disjoint_methods() {
        let mut colliding = bundle(vec![
            route("a", Some("x.test"), "/v1"),
            route("b", Some("x.test"), "/v1/"),
        ]);
        let errors = compile(&colliding, "edge", 1, "now").unwrap_err();
        assert!(errors.iter().any(|e| e.path.starts_with("routes[1]")));

        colliding.routes[0].methods = vec!["GET".into()];
        colliding.routes[1].methods = vec!["POST".into()];
        assert!(compile(&colliding, "edge", 1, "now").is_ok());
    }

    #[test]
    fn longer_prefixes_and_specific_hosts_sort_first() {
        let snapshot = compile(
            &bundle(vec![
                route("wildcard", None, "/"),
                route("short", Some("a.test"), "/v1"),
                route("long", Some("a.test"), "/v1/users"),
            ]),
            "edge",
            1,
            "now",
        )
        .unwrap();

        let ids: Vec<_> = snapshot.routes.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["long", "short", "wildcard"]);
    }

    #[test]
    fn validates_policy_configs() {
        let mut b = bundle(vec![route("r1", None, "/")]);
        b.policies.push(PolicySpec {
            id: "keys".into(),
            kind: PolicyKind::ApiKey,
            config: json!({}),
        });
        b.routes[0].policies = vec!["keys".into()];

        let errors = compile(&b, "edge", 1, "now").unwrap_err();
        assert!(errors.iter().any(|e| e.path == "policies[0].config.keys"));
    }

    #[test]
    fn validates_consumer_auth_config() {
        let mut b = bundle(vec![route("r1", None, "/")]);
        b.policies.push(PolicySpec {
            id: "auth".into(),
            kind: PolicyKind::ConsumerAuth,
            config: json!({ "consumers": "not-an-array" }),
        });
        b.routes[0].policies = vec!["auth".into()];

        let errors = compile(&b, "edge", 1, "now").unwrap_err();
        assert!(errors
            .iter()
            .any(|e| e.path == "policies[0].config.consumers"));
    }

    #[test]
    fn includes_sorted_credentials_in_the_hash() {
        let credentials = vec![
            CompiledCredential {
                consumer: "beta".into(),
                prefix: "zzzzzzzz".into(),
                hash: "11".repeat(32),
                scopes: vec![],
            },
            CompiledCredential {
                consumer: "alpha".into(),
                prefix: "aaaaaaaa".into(),
                hash: "22".repeat(32),
                scopes: vec!["orders:read".into()],
            },
        ];

        let without = compile(&bundle(vec![route("r1", None, "/")]), "edge", 1, "now").unwrap();
        let with = compile_with_credentials(
            &bundle(vec![route("r1", None, "/")]),
            "edge",
            1,
            "now",
            &credentials,
        )
        .unwrap();

        assert_eq!(with.credentials[0].prefix, "aaaaaaaa");
        assert_eq!(with.credentials[1].prefix, "zzzzzzzz");
        assert_ne!(with.hash, without.hash);
        assert!(with.find_credential("aaaaaaaa").is_some());
        assert!(with.find_credential("zzzzzzzz").is_some());
        assert!(with.find_credential("mmmmmmmm").is_none());
    }

    #[test]
    fn weighted_pick_covers_every_endpoint() {
        let endpoints = vec![
            Endpoint {
                host: "a".into(),
                port: 80,
                weight: 1,
            },
            Endpoint {
                host: "b".into(),
                port: 80,
                weight: 2,
            },
        ];
        let picks: Vec<_> = (0..3)
            .map(|i| pick_endpoint(&endpoints, i).unwrap().host.as_str())
            .collect();
        assert_eq!(picks, ["a", "b", "b"]);
    }
    #[test]
    fn oauth2_policies_require_a_provider() {
        let mut b = bundle(vec![route("r1", None, "/")]);
        b.policies.push(PolicySpec {
            id: "auth".into(),
            kind: PolicyKind::ConsumerAuth,
            config: json!({ "methods": ["oauth2"], "consumers": ["acme"] }),
        });
        b.routes[0].policies = vec!["auth".into()];

        let errors = compile(&b, "edge", 1, "now").unwrap_err();
        assert!(errors
            .iter()
            .any(|e| e.path == "policies[0].config.methods"));
    }

    #[test]
    fn embeds_and_normalizes_oauth_provider() {
        let mut b = bundle(vec![route("r1", None, "/")]);
        b.policies.push(PolicySpec {
            id: "auth".into(),
            kind: PolicyKind::ConsumerAuth,
            config: json!({
                "methods": ["oauth2"],
                "consumers": ["acme"],
                "scopes": ["read"]
            }),
        });
        b.routes[0].policies = vec!["auth".into()];

        let oauth = CompiledOAuth {
            issuer: "https://issuer.test".into(),
            jwks: "https://issuer.test/certs".into(),
            token_endpoint: None,
            audiences: vec!["b".into(), "a".into(), "a".into()],
            clients: vec![
                CompiledOAuthClient {
                    client_id: "z-client".into(),
                    consumer: "zeta".into(),
                },
                CompiledOAuthClient {
                    client_id: "a-client".into(),
                    consumer: "acme".into(),
                },
            ],
        };

        let snapshot = compile_with_auth(&b, "edge", 1, "now", &[], Some(oauth)).unwrap();
        let embedded = snapshot.oauth.clone().expect("oauth provider");
        assert_eq!(embedded.audiences, ["a", "b"]);
        assert_eq!(embedded.clients[0].client_id, "a-client");
        assert_eq!(embedded.clients[1].client_id, "z-client");
        assert!(snapshot.verify());
    }

    #[test]
    fn compiles_path_templates_and_exact_routes() {
        let mut b = bundle(vec![
            route("prefix", None, "/v1/users"),
            route("param", None, "/v1/users/{id}"),
            route("literal", None, "/v1/users/me"),
            route("orders", None, "/v1/users/{id}/orders"),
        ]);
        b.routes[2].exact = true;

        let snapshot = compile(&b, "edge", 1, "now").expect("valid templates");
        let by_id = |id: &str| {
            snapshot
                .routes
                .iter()
                .find(|route| route.id == id)
                .expect(id)
        };

        let param = by_id("param");
        assert_eq!(param.path_prefix, "/v1/users");
        assert_eq!(param.path_template.as_deref(), Some("/v1/users/{id}"));
        assert_eq!(param.path_segments, ["v1", "users", "{id}"]);
        assert!(param.exact);

        let literal = by_id("literal");
        assert_eq!(literal.path_prefix, "/v1/users/me");
        assert!(literal.exact);

        let prefix = by_id("prefix");
        assert_eq!(prefix.path_prefix, "/v1/users");
        assert!(!prefix.exact);
        assert!(prefix.path_segments.is_empty());
    }

    #[test]
    fn validates_parameter_syntax_and_equivalent_templates() {
        let invalid = bundle(vec![route("bad", None, "/files/{name}.json")]);
        let errors = compile(&invalid, "edge", 1, "now").unwrap_err();
        assert!(errors.iter().any(|error| error.path.contains("pathPrefix")));

        let duplicate = bundle(vec![route("bad", None, "/a/{id}/{id}")]);
        let errors = compile(&duplicate, "edge", 1, "now").unwrap_err();
        assert!(errors
            .iter()
            .any(|error| error.message.contains("duplicate parameter")));

        let equivalent = bundle(vec![
            route("a", None, "/a/{id}"),
            route("b", None, "/a/{name}"),
        ]);
        let errors = compile(&equivalent, "edge", 1, "now").unwrap_err();
        assert!(errors
            .iter()
            .any(|error| error.message.contains("exact path pattern")));

        // Same static prefix, different specificity: allowed.
        let mixed = bundle(vec![
            route("prefix", None, "/a"),
            route("param", None, "/a/{id}"),
            route("literal", None, "/a/me"),
        ]);
        assert!(compile(&mixed, "edge", 1, "now").is_ok());
    }

    #[test]
    fn validates_header_transform_sets() {
        let cases = [
            ("responseSet", json!({ "x-frame-options": "DENY" }), None),
            (
                "responseSet",
                json!({ "x-frame-options": 3 }),
                Some("responseSet"),
            ),
            ("requestSet", json!({ "x-request-id": "abc" }), None),
            ("requestSet", json!(["x"]), Some("requestSet")),
        ];

        for (field, value, expected_error) in cases {
            let mut b = bundle(vec![route("r1", None, "/")]);
            b.policies.push(PolicySpec {
                id: "headers".into(),
                kind: PolicyKind::HeaderTransform,
                config: json!({ (field): value }),
            });
            b.routes[0].policies = vec!["headers".into()];

            match expected_error {
                None => assert!(
                    compile(&b, "edge", 1, "now").is_ok(),
                    "{field} should be accepted"
                ),
                Some(path) => {
                    let errors = compile(&b, "edge", 1, "now").unwrap_err();
                    assert!(
                        errors
                            .iter()
                            .any(|error| error.path == format!("policies[0].config.{path}")),
                        "{field} should be rejected, got {errors:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn validates_oauth_scopes() {
        let mut b = bundle(vec![route("r1", None, "/")]);
        b.policies.push(PolicySpec {
            id: "auth".into(),
            kind: PolicyKind::ConsumerAuth,
            config: json!({ "methods": ["oauth2"], "scopes": "read" }),
        });
        b.routes[0].policies = vec!["auth".into()];
        let oauth = CompiledOAuth {
            issuer: "https://issuer.test".into(),
            jwks: "https://issuer.test/certs".into(),
            token_endpoint: None,
            audiences: vec!["api".into()],
            clients: vec![],
        };
        let errors = compile_with_auth(&b, "edge", 1, "now", &[], Some(oauth)).unwrap_err();
        assert!(errors.iter().any(|e| e.path == "policies[0].config.scopes"));
    }

    #[test]
    fn auth_generation_reseals_the_hash() {
        let snapshot = compile(&bundle(vec![route("r1", None, "/")]), "edge", 1, "now").unwrap();
        let stamped = snapshot.clone().with_auth_generation(42);

        assert_eq!(stamped.auth_generation, 42);
        assert_ne!(stamped.hash, snapshot.hash);
        assert!(stamped.verify());
    }

    #[test]
    fn gateway_instance_does_not_change_the_config_hash() {
        let snapshot = compile(&bundle(vec![route("r1", None, "/")]), "edge", 1, "now").unwrap();
        let stamped = snapshot
            .clone()
            .with_gateway_instance("gateway-uid", 1_700_000_000_000);

        assert_eq!(stamped.gateway_uid, "gateway-uid");
        assert_eq!(stamped.gateway_created_at_ms, 1_700_000_000_000);
        assert_eq!(stamped.hash, snapshot.hash);
        assert!(stamped.verify());

        // Older payloads omit both fields; newer ones carry them without
        // changing the config hash.
        let plain = serde_json::to_value(&snapshot).unwrap();
        assert!(plain.get("gatewayUid").is_none());
        assert!(plain.get("gatewayCreatedAtMs").is_none());
        let stamped_json = serde_json::to_value(&stamped).unwrap();
        assert_eq!(stamped_json["gatewayUid"], "gateway-uid");
        assert_eq!(stamped_json["gatewayCreatedAtMs"], 1_700_000_000_000_i64);
    }

    #[test]
    fn validates_subscription_flag() {
        let mut b = bundle(vec![route("r1", None, "/")]);
        b.policies.push(PolicySpec {
            id: "auth".into(),
            kind: PolicyKind::ConsumerAuth,
            config: json!({ "subscriptions": "yes" }),
        });
        b.routes[0].policies = vec!["auth".into()];

        let errors = compile(&b, "edge", 1, "now").unwrap_err();
        assert!(errors
            .iter()
            .any(|e| e.path == "policies[0].config.subscriptions"));
    }

    #[test]
    fn compiles_grants_filtered_to_existing_routes() {
        let grants = vec![
            CompiledGrant {
                consumer: "zeta".into(),
                routes: vec!["r1".into(), "missing".into()],
            },
            CompiledGrant {
                consumer: "acme".into(),
                routes: vec!["r1".into(), "r1".into()],
            },
        ];

        let snapshot = compile_with_context(
            &bundle(vec![route("r1", None, "/")]),
            "edge",
            1,
            "now",
            &[],
            None,
            &grants,
        )
        .unwrap();

        assert_eq!(snapshot.grants.len(), 2);
        assert_eq!(snapshot.grants[0].consumer, "acme");
        assert_eq!(snapshot.grants[0].routes, ["r1"]);
        assert_eq!(snapshot.grants[1].consumer, "zeta");
        assert_eq!(snapshot.grants[1].routes, ["r1"]);
        assert!(snapshot.has_grant("acme", "r1"));
        assert!(!snapshot.has_grant("acme", "missing"));
        assert_eq!(snapshot.granted_consumers("r1"), ["acme", "zeta"]);
        assert!(snapshot.verify());
    }
}
