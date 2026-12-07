//! Minimal OpenAPI 3.x import.
//!
//! Whole-segment path templates such as `/pets/{id}` become exact gateway
//! routes. Paths that mix a parameter into a segment (for example
//! `/files/{name}.json`) fall back to their static prefix with a warning. The
//! full operations are kept as product metadata for the developer portal.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use saphyr_parser::{Event, EventReceiver, Parser};
use serde_json::Value;

use crate::crd::ApiOperation;

pub const MAX_SPEC_BYTES: usize = 512 * 1024;

/// Expanded-node budget for one YAML import. Anchors and aliases can turn a
/// small document into millions of nodes, so a pre-scan accounts for expansion
/// before anything materializes a `serde_json::Value`.
const MAX_YAML_NODES: u64 = 250_000;

/// Defensive cap on parser events; the input itself is already capped.
const MAX_YAML_EVENTS: u64 = 2_000_000;

/// Reject YAML whose anchors/aliases expand past the node budget.
///
/// This pass only does accounting: syntax errors are left to `serde_yaml`,
/// which reports them in the caller's wording, and the document is parsed
/// again only after the budget check passes.
fn guard_yaml_expansion(raw: &str) -> Result<(), String> {
    let mut guard = ExpansionGuard::default();
    let _ = Parser::new_from_str(raw).load(&mut guard, false);
    match guard.violation {
        Some(reason) => Err(reason.to_string()),
        None => Ok(()),
    }
}

#[derive(Debug, Default)]
struct ExpansionGuard {
    /// Expanded node count of each completed anchor.
    anchors: HashMap<usize, u64>,
    /// Open collections: (anchor id, descendants counted so far).
    frames: Vec<(Option<usize>, u64)>,
    /// Expanded nodes encountered so far.
    nodes: u64,
    events: u64,
    violation: Option<&'static str>,
}

impl ExpansionGuard {
    /// Count `count` nodes that belong to the current (innermost) collection.
    fn bump(&mut self, count: u64) {
        self.nodes = self.nodes.saturating_add(count);
        if let Some((_, frame)) = self.frames.last_mut() {
            *frame = frame.saturating_add(count);
        }
        if self.nodes > MAX_YAML_NODES {
            self.violation.get_or_insert(
                "the YAML document expands to too many nodes; remove anchors and aliases",
            );
        }
    }
}

impl<'input> EventReceiver<'input> for ExpansionGuard {
    fn on_event(&mut self, event: Event<'input>) {
        self.events = self.events.saturating_add(1);
        if self.events > MAX_YAML_EVENTS {
            self.violation
                .get_or_insert("the YAML document produces too many events");
            return;
        }

        match event {
            Event::Scalar(_, _, anchor, _) => {
                self.bump(1);
                if anchor != 0 {
                    self.anchors.insert(anchor, 1);
                }
            }
            Event::SequenceStart(anchor, _) | Event::MappingStart(anchor, _) => {
                // The collection node belongs to its parent; its descendants
                // are accumulated in the frame pushed below.
                self.bump(1);
                self.frames.push(((anchor != 0).then_some(anchor), 0));
            }
            Event::SequenceEnd | Event::MappingEnd => {
                if let Some((anchor, descendants)) = self.frames.pop() {
                    if let Some(anchor) = anchor {
                        self.anchors.insert(anchor, descendants.saturating_add(1));
                    }
                    if let Some((_, parent)) = self.frames.last_mut() {
                        *parent = parent.saturating_add(descendants);
                    }
                }
            }
            Event::Alias(id) => match self.anchors.get(&id).copied() {
                Some(cost) => self.bump(cost),
                None => {
                    // The anchor is undefined or still open, which means a
                    // recursive structure; neither is a valid OpenAPI document.
                    self.violation
                        .get_or_insert("recursive or undefined YAML aliases are not supported");
                }
            },
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteGroup {
    pub path: String,
    pub exact: bool,
    pub methods: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSpec {
    pub title: String,
    pub version: String,
    pub description: String,
    pub docs_url: String,
    pub host: Option<String>,
    pub operations: Vec<ApiOperation>,
    pub groups: Vec<RouteGroup>,
    pub warnings: Vec<String>,
}

pub fn parse_spec(raw: &str) -> Result<ParsedSpec, String> {
    if raw.trim().is_empty() {
        return Err("spec is empty".to_string());
    }
    if raw.len() > MAX_SPEC_BYTES {
        return Err(format!(
            "spec is larger than the {MAX_SPEC_BYTES} byte limit"
        ));
    }

    let value: Value = match serde_json::from_str(raw) {
        Ok(value) => value,
        Err(_) => {
            guard_yaml_expansion(raw)?;
            serde_yaml::from_str(raw)
                .map_err(|err| format!("could not parse JSON or YAML: {err}"))?
        }
    };
    let object = value
        .as_object()
        .ok_or_else(|| "OpenAPI document must be an object".to_string())?;

    let version_field = object
        .get("openapi")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing `openapi` version field".to_string())?;
    if !version_field.starts_with("3.") {
        return Err(format!(
            "only OpenAPI 3.x is supported, got `{version_field}`"
        ));
    }

    let info = object.get("info").and_then(Value::as_object);
    let title = info
        .and_then(|info| info.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Untitled API")
        .to_string();
    let version = info
        .and_then(|info| info.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("v1")
        .to_string();
    let description = info
        .and_then(|info| info.get("description"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let docs_url = object
        .get("externalDocs")
        .and_then(Value::as_object)
        .and_then(|docs| docs.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if !docs_url.is_empty()
        && !url::Url::parse(&docs_url)
            .map(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
            .unwrap_or(false)
    {
        return Err("externalDocs.url must be an absolute http(s) URL".to_string());
    }

    let server = object
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|servers| servers.first())
        .and_then(|server| server.get("url"))
        .and_then(Value::as_str)
        .and_then(server_from_url);
    let host = server.as_ref().map(|(host, _)| host.clone());
    let base_path = server.map(|(_, base)| base).unwrap_or_default();

    let paths = object
        .get("paths")
        .and_then(Value::as_object)
        .ok_or_else(|| "missing `paths` object".to_string())?;

    let mut operations = Vec::new();
    // key -> (route path, exact, methods)
    let mut groups: BTreeMap<String, (String, bool, BTreeSet<String>)> = BTreeMap::new();
    let mut warnings = BTreeSet::new();

    for (path, item) in paths {
        if !path.starts_with('/') {
            warnings.insert(format!("ignored non-absolute path `{path}`"));
            continue;
        }
        let Some(item) = item.as_object() else {
            continue;
        };
        if item.contains_key("$ref") {
            warnings.insert(format!(
                "ignored `{path}`: path-level $ref is not supported"
            ));
            continue;
        }
        let path = join_base(&base_path, path);

        let (route_path, exact) = match template_segments(&path) {
            Some(_) => (path.clone(), true),
            None => {
                let prefix = static_prefix(&path);
                warnings.insert(format!(
                    "`{path}` uses a parameter inside a segment; routed by static prefix `{prefix}`"
                ));
                (prefix, false)
            }
        };
        let key = pattern_key(&route_path, exact);

        for method in [
            "get", "put", "post", "delete", "options", "head", "patch", "trace",
        ] {
            let Some(operation) = item.get(method).and_then(Value::as_object) else {
                continue;
            };
            let method = method.to_ascii_uppercase();
            operations.push(ApiOperation {
                method: method.clone(),
                path: path.clone(),
                operation_id: operation
                    .get("operationId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                summary: operation
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                tags: operation
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|tags| {
                        tags.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
            });
            groups
                .entry(key.clone())
                .or_insert_with(|| (route_path.clone(), exact, BTreeSet::new()))
                .2
                .insert(method);
        }
    }

    if operations.is_empty() {
        return Err("spec contains no supported operations".to_string());
    }

    operations.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.method.cmp(&b.method)));
    let groups = groups
        .into_iter()
        .map(|(_, (path, exact, methods))| RouteGroup {
            path,
            exact,
            methods: methods.into_iter().collect(),
        })
        .collect();

    Ok(ParsedSpec {
        title,
        version,
        description,
        docs_url,
        host,
        operations,
        groups,
        warnings: warnings.into_iter().collect(),
    })
}

/// Stable diff key for a route path: parameter names are erased so a rename
/// (`{id}` → `{userId}`) is seen as the same pattern.
pub fn pattern_key(path: &str, exact: bool) -> String {
    let marker = if exact { "exact" } else { "prefix" };
    let trimmed = path.trim_end_matches('/');
    let stripped = trimmed.strip_prefix('/').unwrap_or(trimmed);
    let segments: Vec<String> = if stripped.is_empty() {
        Vec::new()
    } else {
        stripped
            .split('/')
            .map(|segment| {
                if segment.starts_with('{') && segment.ends_with('}') {
                    "{}".to_string()
                } else {
                    segment.to_string()
                }
            })
            .collect()
    };
    format!("{marker}:{}", segments.join("/"))
}

/// Route id derived from the parameter-erased path, so reordering a spec or
/// renaming a parameter keeps the id and therefore grants.
pub fn route_id(product: &str, path: &str, exact: bool) -> String {
    let key = pattern_key(path, exact);
    let digest = blake3::hash(key.as_bytes()).to_hex().to_string();
    format!(
        "import-{product}-{}-{}",
        path_slug(path),
        &digest[..6.min(digest.len())]
    )
}

/// Literal segments, lowercased and hyphenated, capped at 40 characters so ids
/// stay readable. Parameter segments are skipped: their names are not part of
/// a route's identity.
fn path_slug(path: &str) -> String {
    let mut slug = String::new();
    for segment in path.trim_matches('/').split('/') {
        if segment.is_empty() || (segment.starts_with('{') && segment.ends_with('}')) {
            continue;
        }
        let cleaned: String = segment
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let cleaned = cleaned.trim_matches('-');
        if cleaned.is_empty() {
            continue;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(cleaned);
    }
    if slug.is_empty() {
        return "root".to_string();
    }
    if slug.len() > 40 {
        slug.truncate(40);
        slug.truncate(slug.trim_end_matches('-').len());
    }
    slug
}

fn template_segments(path: &str) -> Option<(Vec<String>, bool)> {
    let stripped = path.strip_prefix('/')?;
    let trimmed = stripped.trim_end_matches('/');
    let raw: Vec<&str> = if trimmed.is_empty() {
        Vec::new()
    } else {
        trimmed.split('/').collect()
    };
    if raw.iter().any(|segment| segment.is_empty()) {
        return None;
    }

    let mut segments = Vec::with_capacity(raw.len());
    let mut has_param = false;
    for segment in raw {
        if segment.contains('{') || segment.contains('}') {
            if !segment.starts_with('{')
                || !segment.ends_with('}')
                || segment.matches('{').count() != 1
                || segment.matches('}').count() != 1
            {
                return None;
            }
            let name = &segment[1..segment.len() - 1];
            let mut chars = name.chars();
            let first = chars.next()?;
            if !(first.is_ascii_alphabetic() || first == '_')
                || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            {
                return None;
            }
            has_param = true;
        }
        segments.push(segment.to_string());
    }
    Some((segments, has_param))
}

pub fn static_prefix(path: &str) -> String {
    let head = path.split('{').next().unwrap_or(path);
    let trimmed = head.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

fn server_from_url(value: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(value).ok()?;
    let host = parsed.host_str()?.to_string();
    let base = parsed.path().trim_end_matches('/').to_string();
    Some((host, base))
}

fn join_base(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.is_empty() {
        path.to_string()
    } else {
        format!("{base}{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r#"
openapi: 3.0.3
info:
  title: Weather API
  version: "1.2"
  description: Conditions and forecasts
externalDocs:
  url: https://docs.example.com/weather
servers:
  - url: https://api.example.com/v1
paths:
  /weather:
    get:
      operationId: getWeather
      summary: Current conditions
      tags: [weather]
  /forecast/{city}:
    get:
      summary: Forecast
  /health:
    get:
      summary: Health
    head:
      summary: Health head
"#;

    #[test]
    fn rejects_unsafe_external_docs_urls() {
        let spec = SPEC.replace(
            "https://docs.example.com/weather",
            "javascript:alert(document.domain)",
        );
        assert!(parse_spec(&spec).is_err());
    }

    #[test]
    fn bounds_yaml_alias_expansion() {
        // Nine aliases per level multiply into far more nodes than the budget.
        let bomb = r#"
a: &a [x,x,x,x,x,x,x,x,x]
b: &b [*a,*a,*a,*a,*a,*a,*a,*a,*a]
c: &c [*b,*b,*b,*b,*b,*b,*b,*b,*b]
d: &d [*c,*c,*c,*c,*c,*c,*c,*c,*c]
e: &e [*d,*d,*d,*d,*d,*d,*d,*d,*d]
f: &f [*e,*e,*e,*e,*e,*e,*e,*e,*e]
"#;
        let error = parse_spec(bomb).unwrap_err();
        assert!(
            error.contains("too many nodes"),
            "expected an expansion error, got {error}"
        );

        // Anchors and aliases within the budget are still accepted.
        let shared = r#"
openapi: 3.0.3
info: {title: Shared, version: "1"}
servers: [{url: https://api.example.com}]
paths:
  /pets:
    get:
      responses:
        "200": &ok
          description: ok
  /pets/{id}:
    get:
      responses:
        "200": *ok
"#;
        let parsed = parse_spec(shared).expect("in-budget aliases parse");
        assert_eq!(parsed.title, "Shared");
    }

    #[test]
    fn parses_yaml_and_groups_routes() {
        let parsed = parse_spec(SPEC).unwrap();
        assert_eq!(parsed.title, "Weather API");
        assert_eq!(parsed.version, "1.2");
        assert_eq!(parsed.host.as_deref(), Some("api.example.com"));
        assert_eq!(parsed.operations.len(), 4);
        let groups = parsed
            .groups
            .iter()
            .map(|group| (group.path.as_str(), group.exact, group.methods.clone()))
            .collect::<Vec<_>>();
        assert!(groups.contains(&("/v1/weather", true, vec!["GET".to_string()])));
        assert!(groups.contains(&("/v1/forecast/{city}", true, vec!["GET".to_string()])));
        assert!(groups.contains(&(
            "/v1/health",
            true,
            vec!["GET".to_string(), "HEAD".to_string()]
        )));
    }

    #[test]
    fn mixed_parameter_segments_fall_back_to_a_prefix() {
        let spec = r#"
openapi: 3.0.3
info: {title: Files, version: "1"}
paths:
  /files/{name}.json:
    get:
      summary: File
"#;
        let parsed = parse_spec(spec).unwrap();
        assert_eq!(parsed.groups.len(), 1);
        assert_eq!(parsed.groups[0].path, "/files");
        assert!(!parsed.groups[0].exact);
        assert!(parsed
            .warnings
            .iter()
            .any(|warning| warning.contains("/files/{name}.json")));
    }

    #[test]
    fn parses_json_and_rejects_swagger_2() {
        let json = r#"{"openapi":"3.1.0","info":{"title":"Pets","version":"1"},"paths":{"/pets":{"get":{"summary":"List"}}}}"#;
        assert_eq!(parse_spec(json).unwrap().title, "Pets");

        let swagger = r#"{"swagger":"2.0","info":{"title":"Old"},"paths":{}}"#;
        assert!(parse_spec(swagger).is_err());
    }

    #[test]
    fn pattern_keys_erase_parameter_names() {
        assert_eq!(
            pattern_key("/v1/users/{id}", true),
            pattern_key("/v1/users/{userId}", true)
        );
        assert_eq!(pattern_key("/v1/users/", false), "prefix:v1/users");
        assert_eq!(pattern_key("/", false), "prefix:");
        assert_ne!(
            pattern_key("/v1/users", true),
            pattern_key("/v1/users", false)
        );
    }

    #[test]
    fn route_ids_are_stable_across_order_and_parameter_renames() {
        assert_eq!(
            route_id("pets", "/v1/users/{id}", true),
            route_id("pets", "/v1/users/{userId}", true)
        );
        assert_eq!(
            route_id("pets", "/v1/users", true),
            route_id("pets", "/v1/users/", true)
        );
        assert_ne!(
            route_id("pets", "/v1/users", true),
            route_id("pets", "/v1/users", false)
        );
        assert!(route_id("pets", "/v1/users/{id}", true).starts_with("import-pets-v1-users-"));
        assert!(route_id("pets", "/", false).starts_with("import-pets-root-"));
    }
}
