use gateway_config::{CompiledRoute, CompiledSnapshot};

/// First match wins. The compiler orders routes most-specific-first, so this
/// is a linear scan over a pre-sorted, usually small table. Replace with a
/// path trie when route counts justify it; the ordering contract stays.
pub fn match_route<'a>(
    snapshot: &'a CompiledSnapshot,
    host: Option<&str>,
    path: &str,
    method: &str,
) -> Option<&'a CompiledRoute> {
    let host = host.map(normalize_host);

    snapshot.routes.iter().find(|route| {
        route
            .host
            .as_deref()
            .is_none_or(|route_host| host.as_deref() == Some(route_host))
            && prefix_matches(&route.path_prefix, path)
            && method_matches(&route.methods, method)
    })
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
    methods.is_empty() || methods.iter().any(|allowed| allowed.eq_ignore_ascii_case(method))
}

/// Strip the route prefix while preserving the query string.
pub fn rewrite_path(route: &CompiledRoute, path: &str, query: Option<&str>) -> Option<String> {
    if !route.strip_prefix {
        return None;
    }

    let rest = path.strip_prefix(route.path_prefix.as_str()).unwrap_or(path);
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

        let route = match_route(&snapshot, Some("api.example.com:443"), "/v1/users/7", "GET").unwrap();
        assert_eq!(route.id, "users");

        let route = match_route(&snapshot, Some("api.example.com"), "/v1/orders", "POST").unwrap();
        assert_eq!(route.id, "api");

        let route = match_route(&snapshot, Some("other.example.com"), "/v1/orders", "POST").unwrap();
        assert_eq!(route.id, "wild");
    }

    #[test]
    fn respects_method_constraints() {
        let snapshot = snapshot();
        let route = match_route(&snapshot, Some("api.example.com"), "/v1/users/7", "DELETE").unwrap();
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
}
