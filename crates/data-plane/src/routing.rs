use gateway_config::{CompiledRoute, CompiledSnapshot};

/// Pick the most specific matching route.
///
/// Exact/template routes are compared segment by segment: a literal beats a
/// parameter, and a parameter beats a prefix wildcard. Host-specific routes
/// always beat wildcard-host routes; priority and then id break ties.
pub fn match_route<'a>(
    snapshot: &'a CompiledSnapshot,
    host: Option<&str>,
    path: &str,
    method: &str,
) -> Option<&'a CompiledRoute> {
    let host = host.map(normalize_host);
    let segments = split_path(path);

    snapshot
        .routes
        .iter()
        .filter_map(|route| {
            route
                .host
                .as_deref()
                .is_none_or(|route_host| host.as_deref() == Some(route_host))
                .then_some(route)
                .and_then(|route| method_matches(&route.methods, method).then_some(route))
                .and_then(|route| match_score(route, path, &segments).map(|score| (route, score)))
        })
        .max_by(|(a, a_score), (b, b_score)| {
            a.host
                .is_some()
                .cmp(&b.host.is_some())
                .then_with(|| a_score.cmp(b_score))
                .then_with(|| a.priority.cmp(&b.priority))
                .then_with(|| b.id.cmp(&a.id))
        })
        .map(|(route, _)| route)
}

fn match_score(route: &CompiledRoute, path: &str, segments: &[&str]) -> Option<Vec<u8>> {
    if route.exact {
        if route.path_segments.len() != segments.len() {
            return None;
        }
        let mut score = Vec::with_capacity(route.path_segments.len() + 1);
        for (pattern, actual) in route.path_segments.iter().zip(segments) {
            if pattern.starts_with('{') && pattern.ends_with('}') {
                if actual.is_empty() {
                    return None;
                }
                score.push(1);
            } else if pattern != actual {
                return None;
            } else {
                score.push(2);
            }
        }
        score.push(3);
        Some(score)
    } else {
        if !prefix_matches(&route.path_prefix, path) {
            return None;
        }
        let mut score: Vec<u8> = split_path(&route.path_prefix).iter().map(|_| 2).collect();
        score.push(0);
        Some(score)
    }
}

fn split_path(path: &str) -> Vec<&str> {
    let stripped = path.strip_prefix('/').unwrap_or(path);
    let trimmed = stripped.trim_end_matches('/');
    if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    }
}

/// Lowercase and drop the port. Handles bracketed IPv6 literals.
pub fn normalize_host(host: &str) -> String {
    let host = host.trim().to_ascii_lowercase();

    if host.starts_with('[') {
        if let Some(end) = host.find(']') {
            return host[..=end].to_string();
        }
    }

    match host.rsplit_once(':') {
        Some((head, tail)) if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) => {
            head.to_string()
        }
        _ => host,
    }
}

/// `/api` matches `/api` and `/api/users`, never `/apix`.
pub fn prefix_matches(prefix: &str, path: &str) -> bool {
    if prefix == "/" {
        return true;
    }
    path == prefix || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

fn method_matches(methods: &[String], method: &str) -> bool {
    methods.is_empty()
        || methods
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(method))
}

/// Strip the route prefix while preserving the query string.
pub fn rewrite_path(route: &CompiledRoute, path: &str, query: Option<&str>) -> Option<String> {
    if !route.strip_prefix {
        return None;
    }

    let rest = path
        .strip_prefix(route.path_prefix.as_str())
        .unwrap_or(path);
    let rest = if rest.is_empty() {
        "/".to_string()
    } else if rest.starts_with('/') {
        rest.to_string()
    } else {
        format!("/{rest}")
    };

    Some(match query {
        Some(query) if !query.is_empty() => format!("{rest}?{query}"),
        _ => rest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gateway_config::{compile, SpecBundle};

    fn snapshot() -> CompiledSnapshot {
        let bundle: SpecBundle = serde_json::from_value(serde_json::json!({
            "upstreams": [{"id": "app", "endpoints": [{"host": "10.0.0.1", "port": 8080}]}],
            "routes": [
                {"id": "wild", "pathPrefix": "/", "upstream": "app"},
                {"id": "api", "host": "api.example.com", "pathPrefix": "/v1", "upstream": "app", "stripPrefix": true},
                {"id": "users", "host": "api.example.com", "pathPrefix": "/v1/users", "methods": ["GET"], "upstream": "app"}
            ]
        }))
        .unwrap();
        compile(&bundle, "edge", 1, "now").unwrap()
    }

    #[test]
    fn prefers_specific_hosts_and_longer_prefixes() {
        let snapshot = snapshot();

        let route =
            match_route(&snapshot, Some("api.example.com:443"), "/v1/users/7", "GET").unwrap();
        assert_eq!(route.id, "users");

        let route = match_route(&snapshot, Some("api.example.com"), "/v1/orders", "POST").unwrap();
        assert_eq!(route.id, "api");

        let route =
            match_route(&snapshot, Some("other.example.com"), "/v1/orders", "POST").unwrap();
        assert_eq!(route.id, "wild");
    }

    #[test]
    fn respects_method_constraints() {
        let snapshot = snapshot();
        let route =
            match_route(&snapshot, Some("api.example.com"), "/v1/users/7", "DELETE").unwrap();
        assert_eq!(route.id, "api");
    }

    #[test]
    fn prefix_matches_whole_segments_only() {
        assert!(prefix_matches("/api", "/api"));
        assert!(prefix_matches("/api", "/api/x"));
        assert!(!prefix_matches("/api", "/apix"));
    }

    #[test]
    fn rewrites_stripped_prefix_and_keeps_query() {
        let snapshot = snapshot();
        let route = &snapshot.routes[1];
        assert_eq!(
            rewrite_path(route, "/v1/orders/7", Some("page=2")).as_deref(),
            Some("/orders/7?page=2")
        );
        assert_eq!(rewrite_path(route, "/v1", None).as_deref(), Some("/"));
    }

    fn template_snapshot() -> CompiledSnapshot {
        let bundle: SpecBundle = serde_json::from_value(serde_json::json!({
            "upstreams": [{"id": "app", "endpoints": [{"host": "10.0.0.1", "port": 8080}]}],
            "routes": [
                {"id": "prefix", "pathPrefix": "/v1/users", "upstream": "app"},
                {"id": "list", "pathPrefix": "/v1/users/{id}", "upstream": "app"},
                {"id": "literal", "pathPrefix": "/v1/users/me", "exact": true, "upstream": "app"},
                {"id": "orders", "pathPrefix": "/v1/users/{id}/orders", "upstream": "app"}
            ]
        }))
        .unwrap();
        compile(&bundle, "edge", 1, "now").unwrap()
    }

    #[test]
    fn literal_beats_parameter_and_parameter_beats_prefix() {
        let snapshot = template_snapshot();
        assert_eq!(
            match_route(&snapshot, None, "/v1/users/me", "GET")
                .unwrap()
                .id,
            "literal"
        );
        assert_eq!(
            match_route(&snapshot, None, "/v1/users/42", "GET")
                .unwrap()
                .id,
            "list"
        );
        assert_eq!(
            match_route(&snapshot, None, "/v1/users", "GET").unwrap().id,
            "prefix"
        );
        assert_eq!(
            match_route(&snapshot, None, "/v1/users/42/orders", "GET")
                .unwrap()
                .id,
            "orders"
        );
    }

    #[test]
    fn templates_require_the_same_segment_count_and_non_empty_params() {
        let snapshot = template_snapshot();
        assert_eq!(
            match_route(&snapshot, None, "/v1/users/42/extra", "GET")
                .unwrap()
                .id,
            "prefix"
        );
        assert_eq!(
            match_route(&snapshot, None, "/v1/users//orders", "GET")
                .unwrap()
                .id,
            "prefix"
        );
    }
}
