//! Diff an OpenAPI document against a product's imported routes.
//!
//! The diff is deliberately route-centric: it answers "what happens to the
//! gateway draft if I apply this spec?" rather than "what text changed". It is
//! pure so the portal can preview without writing anything.

use std::collections::{BTreeMap, BTreeSet};

use gateway_config::RouteSpec;
use serde::Serialize;

use crate::crd::ApiOperation;
use crate::openapi::{self, ParsedSpec, RouteGroup};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Change<T> {
    pub from: T,
    pub to: T,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MetadataDiff {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Change<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Change<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<Change<String>>,
}

impl MetadataDiff {
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.description.is_none() && self.version.is_none()
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OperationChange {
    pub method: String,
    /// New path.
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_change: Option<Change<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<Change<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<Change<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Change<Vec<String>>>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OperationDiff {
    pub added: Vec<ApiOperation>,
    pub removed: Vec<ApiOperation>,
    pub changed: Vec<OperationChange>,
}

impl OperationDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RouteInfo {
    pub id: String,
    pub path: String,
    pub exact: bool,
    pub methods: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RouteChange {
    pub field: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RouteUpdate {
    pub id: String,
    pub path: String,
    pub changes: Vec<RouteChange>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RouteDiff {
    pub added: Vec<RouteInfo>,
    pub updated: Vec<RouteUpdate>,
    /// Removed because `prune` was requested.
    pub removed: Vec<RouteInfo>,
    /// No longer in the spec but kept because `prune` was false.
    pub orphaned: Vec<RouteInfo>,
}

impl RouteDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.updated.is_empty()
            && self.removed.is_empty()
            && self.orphaned.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SpecDiff {
    pub unchanged: bool,
    pub metadata: MetadataDiff,
    pub operations: OperationDiff,
    pub routes: RouteDiff,
    pub breaking: Vec<String>,
    pub warnings: Vec<String>,
}

/// A route currently managed by the product on the gateway draft.
#[derive(Debug, Clone)]
pub struct Existing {
    pub spec: RouteSpec,
    /// Whether the product exposes this route to developers.
    pub exposed: bool,
}

pub struct PlanInput<'a> {
    pub product: &'a str,
    pub existing: &'a [Existing],
    pub previous_operations: &'a [ApiOperation],
    pub previous_title: &'a str,
    pub previous_description: &'a str,
    pub previous_version: &'a str,
    pub parsed: &'a ParsedSpec,
    pub host: &'a str,
    pub upstream: &'a str,
    pub policies: &'a [String],
    /// Optional title override; defaults to the spec title.
    pub title: Option<&'a str>,
    /// Optional description override; defaults to the spec description.
    pub description: Option<&'a str>,
    /// Optional version override; defaults to the spec version.
    pub version: Option<&'a str>,
    pub prune: bool,
}

/// What applying the spec would do.
#[derive(Debug, Clone)]
pub struct Plan {
    pub diff: SpecDiff,
    /// Final managed routes to write (existing ids preserved).
    pub routes: Vec<RouteSpec>,
    /// Route ids kept because `prune` was false.
    pub kept: Vec<String>,
    /// All managed ids after the change (written to `spec.openapiRoutes`).
    pub managed: Vec<String>,
    /// Managed subset of `spec.routes` after the change.
    pub product_routes: Vec<String>,
}

#[derive(Debug, Clone)]
struct Candidate<'a> {
    group: &'a RouteGroup,
    key: String,
}

pub fn plan(input: PlanInput<'_>) -> Plan {
    let candidates: Vec<Candidate<'_>> = input
        .parsed
        .groups
        .iter()
        .map(|group| Candidate {
            group,
            key: openapi::pattern_key(&group.path, group.exact),
        })
        .collect();

    let existing_keys: Vec<String> = input
        .existing
        .iter()
        .map(|route| openapi::pattern_key(&route.spec.path_prefix, route.spec.exact))
        .collect();
    let mut claimed = vec![false; input.existing.len()];
    let mut matched: Vec<Option<usize>> = vec![None; candidates.len()];

    // Pass 1: identical pattern (parameter names erased).
    for (index, candidate) in candidates.iter().enumerate() {
        let found = (0..input.existing.len())
            .find(|&slot| !claimed[slot] && existing_keys[slot] == candidate.key);
        if let Some(slot) = found {
            claimed[slot] = true;
            matched[index] = Some(slot);
        }
    }

    // Pass 2: same literal path. Upgrades legacy prefix routes to exact ones
    // (`/pets` prefix → `/pets` exact) and keeps their ids.
    for (index, candidate) in candidates.iter().enumerate() {
        if matched[index].is_some() {
            continue;
        }
        let found = (0..input.existing.len()).find(|&slot| {
            !claimed[slot] && input.existing[slot].spec.path_prefix == candidate.group.path
        });
        if let Some(slot) = found {
            claimed[slot] = true;
            matched[index] = Some(slot);
        }
    }

    // Pass 3: a legacy prefix that was collapsed at the first parameter now
    // becomes the template (`/pets` prefix → `/pets/{id}` template).
    for (index, candidate) in candidates.iter().enumerate() {
        if matched[index].is_some() || !candidate.group.path.contains('{') {
            continue;
        }
        let prefix = openapi::static_prefix(&candidate.group.path);
        let found = (0..input.existing.len()).find(|&slot| {
            !claimed[slot]
                && !input.existing[slot].spec.exact
                && input.existing[slot].spec.path_prefix == prefix
        });
        if let Some(slot) = found {
            claimed[slot] = true;
            matched[index] = Some(slot);
        }
    }

    let mut used_ids: BTreeSet<String> = input
        .existing
        .iter()
        .map(|route| route.spec.id.clone())
        .collect();

    let mut routes = Vec::with_capacity(candidates.len());
    let mut updates = Vec::new();
    let mut added = Vec::new();
    let mut breaking = BTreeSet::new();
    let mut warnings: BTreeSet<String> = input.parsed.warnings.iter().cloned().collect();
    let mut product_routes = BTreeSet::new();

    for (index, candidate) in candidates.iter().enumerate() {
        let group = candidate.group;
        let previous = matched[index].map(|slot| &input.existing[slot]);
        let id = match previous {
            Some(route) => route.spec.id.clone(),
            None => unique_id(input.product, group, &used_ids),
        };
        used_ids.insert(id.clone());

        let route = build_route(group, &id, previous.map(|route| &route.spec), &input);

        match previous {
            Some(previous) => {
                let changes = field_changes(&previous.spec, &route);
                if !changes.is_empty() {
                    if changes.iter().any(|change| change.field == "path") {
                        breaking.insert(format!(
                            "route `{}` now matches `{}` instead of `{}`",
                            id, route.path_prefix, previous.spec.path_prefix
                        ));
                        if previous.spec.exact && route.exact {
                            warnings.insert(format!(
                                "route `{id}` keeps its id but its path template changed"
                            ));
                        }
                    }
                    if changes.iter().any(|change| change.field == "exact") {
                        breaking.insert(format!(
                            "route `{}` changed between prefix and exact matching",
                            id
                        ));
                    }
                    if changes.iter().any(|change| change.field == "host") {
                        breaking.insert(format!(
                            "host changed from `{}` to `{}`",
                            previous.spec.host.as_deref().unwrap_or("any"),
                            input.host
                        ));
                    }
                    updates.push(RouteUpdate {
                        id: id.clone(),
                        path: route.path_prefix.clone(),
                        changes,
                    });
                }
                if previous.exposed {
                    product_routes.insert(id.clone());
                }
            }
            None => {
                added.push(info(&route));
                product_routes.insert(id.clone());
            }
        }

        routes.push(route);
    }

    let mut removed = Vec::new();
    let mut orphaned = Vec::new();
    let mut kept = Vec::new();
    for (slot, route) in input.existing.iter().enumerate() {
        if claimed[slot] {
            continue;
        }
        if input.prune {
            removed.push(info(&route.spec));
            breaking.insert(format!(
                "route `{}` (`{}`) removed",
                route.spec.id, route.spec.path_prefix
            ));
        } else {
            orphaned.push(info(&route.spec));
            kept.push(route.spec.id.clone());
            if route.exposed {
                product_routes.insert(route.spec.id.clone());
            }
            warnings.insert(format!(
                "route `{}` (`{}`) is no longer in the spec; it was kept because `prune` is false",
                route.spec.id, route.spec.path_prefix
            ));
        }
    }

    let operations = diff_operations(input.previous_operations, &input.parsed.operations);
    for operation in &operations.removed {
        breaking.insert(format!(
            "removed operation {} {}",
            operation.method, operation.path
        ));
    }

    added.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    removed.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    orphaned.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
    updates.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));

    let metadata = metadata_diff(
        input.previous_title,
        input.previous_description,
        input.previous_version,
        &input,
    );
    let routes_diff = RouteDiff {
        added,
        updated: updates,
        removed,
        orphaned,
    };
    let unchanged = metadata.is_empty() && operations.is_empty() && routes_diff.is_empty();

    let mut managed: Vec<String> = routes.iter().map(|route| route.id.clone()).collect();
    managed.extend(kept.iter().cloned());
    managed.sort();
    managed.dedup();

    Plan {
        diff: SpecDiff {
            unchanged,
            metadata,
            operations,
            routes: routes_diff,
            breaking: breaking.into_iter().collect(),
            warnings: warnings.into_iter().collect(),
        },
        routes,
        kept,
        managed,
        product_routes: product_routes.into_iter().collect(),
    }
}

fn metadata_diff(
    previous_title: &str,
    previous_description: &str,
    previous_version: &str,
    input: &PlanInput<'_>,
) -> MetadataDiff {
    let title = input.title.unwrap_or(&input.parsed.title);
    let description = input.description.unwrap_or(&input.parsed.description);
    let version = input.version.unwrap_or(&input.parsed.version);

    MetadataDiff {
        title: (previous_title != title).then(|| Change {
            from: previous_title.to_string(),
            to: title.to_string(),
        }),
        description: (previous_description != description).then(|| Change {
            from: previous_description.to_string(),
            to: description.to_string(),
        }),
        version: (previous_version != version).then(|| Change {
            from: previous_version.to_string(),
            to: version.to_string(),
        }),
    }
}

fn unique_id(product: &str, group: &RouteGroup, used: &BTreeSet<String>) -> String {
    let base = openapi::route_id(product, &group.path, group.exact);
    if !used.contains(&base) {
        return base;
    }
    for suffix in 2.. {
        let candidate = format!("{base}-{suffix}");
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!("suffix loop always returns")
}

fn build_route(
    group: &RouteGroup,
    id: &str,
    previous: Option<&RouteSpec>,
    input: &PlanInput<'_>,
) -> RouteSpec {
    RouteSpec {
        id: id.to_string(),
        host: Some(input.host.to_string()),
        path_prefix: group.path.clone(),
        exact: group.exact,
        methods: group.methods.clone(),
        priority: previous.map(|route| route.priority).unwrap_or(0),
        upstream: input.upstream.to_string(),
        strip_prefix: previous.map(|route| route.strip_prefix).unwrap_or(false),
        policies: input.policies.to_vec(),
        timeout_ms: previous.and_then(|route| route.timeout_ms),
    }
}

fn field_changes(previous: &RouteSpec, next: &RouteSpec) -> Vec<RouteChange> {
    let mut changes = Vec::new();
    let mut push = |field: &str, from: String, to: String| {
        if from != to {
            changes.push(RouteChange {
                field: field.to_string(),
                from,
                to,
            });
        }
    };

    push(
        "path",
        previous.path_prefix.clone(),
        next.path_prefix.clone(),
    );
    push("exact", previous.exact.to_string(), next.exact.to_string());
    push(
        "methods",
        previous.methods.join(", "),
        next.methods.join(", "),
    );
    push(
        "host",
        previous.host.clone().unwrap_or_else(|| "any".to_string()),
        next.host.clone().unwrap_or_else(|| "any".to_string()),
    );
    push("upstream", previous.upstream.clone(), next.upstream.clone());
    push(
        "policies",
        previous.policies.join(", "),
        next.policies.join(", "),
    );

    changes
}

fn info(route: &RouteSpec) -> RouteInfo {
    RouteInfo {
        id: route.id.clone(),
        path: route.path_prefix.clone(),
        exact: route.exact,
        methods: route.methods.clone(),
    }
}

fn diff_operations(previous: &[ApiOperation], next: &[ApiOperation]) -> OperationDiff {
    let key = |operation: &ApiOperation| {
        (
            operation.method.clone(),
            openapi::pattern_key(&operation.path, true),
        )
    };

    let previous_by_key: BTreeMap<(String, String), &ApiOperation> = previous
        .iter()
        .map(|operation| (key(operation), operation))
        .collect();
    let next_by_key: BTreeMap<(String, String), &ApiOperation> = next
        .iter()
        .map(|operation| (key(operation), operation))
        .collect();

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();

    for (operation_key, operation) in &next_by_key {
        match previous_by_key.get(operation_key) {
            None => added.push((*operation).clone()),
            Some(before) => {
                let path_change = (before.path != operation.path).then(|| Change {
                    from: before.path.clone(),
                    to: operation.path.clone(),
                });
                let operation_id =
                    (before.operation_id != operation.operation_id).then(|| Change {
                        from: before.operation_id.clone(),
                        to: operation.operation_id.clone(),
                    });
                let summary = (before.summary != operation.summary).then(|| Change {
                    from: before.summary.clone(),
                    to: operation.summary.clone(),
                });
                let tags = (before.tags != operation.tags).then(|| Change {
                    from: before.tags.clone(),
                    to: operation.tags.clone(),
                });
                if path_change.is_some()
                    || operation_id.is_some()
                    || summary.is_some()
                    || tags.is_some()
                {
                    changed.push(OperationChange {
                        method: operation.method.clone(),
                        path: operation.path.clone(),
                        path_change,
                        operation_id,
                        summary,
                        tags,
                    });
                }
            }
        }
    }

    for (operation_key, operation) in &previous_by_key {
        if !next_by_key.contains_key(operation_key) {
            removed.push((*operation).clone());
        }
    }

    added.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.method.cmp(&b.method)));
    removed.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.method.cmp(&b.method)));
    changed.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.method.cmp(&b.method)));

    OperationDiff {
        added,
        removed,
        changed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openapi::{parse_spec, ParsedSpec};
    use serde_json::Value;

    fn parsed(paths: Value) -> ParsedSpec {
        let spec = serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "T", "version": "1" },
            "paths": paths,
        });
        parse_spec(&spec.to_string()).unwrap()
    }

    fn existing(id: &str, path: &str, exact: bool, methods: &[&str]) -> Existing {
        Existing {
            spec: RouteSpec {
                id: id.to_string(),
                host: Some("api.example.com".to_string()),
                path_prefix: path.to_string(),
                exact,
                methods: methods.iter().map(|method| method.to_string()).collect(),
                priority: 0,
                upstream: "app".to_string(),
                strip_prefix: false,
                policies: Vec::new(),
                timeout_ms: None,
            },
            exposed: true,
        }
    }

    fn plan_for<'a>(
        product: &'a str,
        existing: &'a [Existing],
        previous: &'a ParsedSpec,
        next: &'a ParsedSpec,
        prune: bool,
    ) -> Plan {
        plan(PlanInput {
            product,
            existing,
            previous_operations: &previous.operations,
            previous_title: "T",
            previous_description: "",
            previous_version: "1",
            parsed: next,
            host: "api.example.com",
            upstream: "app",
            policies: &[],
            title: None,
            description: None,
            version: None,
            prune,
        })
    }

    fn empty_parsed() -> ParsedSpec {
        ParsedSpec {
            title: "T".to_string(),
            version: "1".to_string(),
            description: String::new(),
            docs_url: String::new(),
            host: None,
            operations: Vec::new(),
            groups: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn reordering_paths_is_not_a_change() {
        let old = parsed(serde_json::json!({
            "/a": { "get": { "summary": "A" } },
            "/b": { "get": { "summary": "B" } },
        }));
        let new = parsed(serde_json::json!({
            "/b": { "get": { "summary": "B" } },
            "/a": { "get": { "summary": "A" } },
        }));
        let routes = [
            existing("only-a", "/a", true, &["GET"]),
            existing("only-b", "/b", true, &["GET"]),
        ];
        let plan = plan_for("p", &routes, &old, &new, false);
        assert!(plan.diff.unchanged, "{:?}", plan.diff);
        assert_eq!(plan.routes.len(), 2);
    }

    #[test]
    fn parameter_rename_keeps_the_route_id() {
        let old = parsed(serde_json::json!({
            "/users/{id}": { "get": { "summary": "Get" } },
        }));
        let new = parsed(serde_json::json!({
            "/users/{userId}": { "get": { "summary": "Get" } },
        }));
        let routes = [existing("legacy-1", "/users/{id}", true, &["GET"])];
        let plan = plan_for("p", &routes, &old, &new, false);

        assert!(!plan.diff.unchanged);
        assert_eq!(plan.routes[0].id, "legacy-1");
        assert_eq!(plan.routes[0].path_prefix, "/users/{userId}");
        assert_eq!(plan.diff.routes.updated.len(), 1);
        assert!(plan.diff.routes.updated[0]
            .changes
            .iter()
            .any(|change| change.field == "path"));
    }

    #[test]
    fn legacy_collapsed_prefix_becomes_the_template_in_place() {
        let old = parsed(serde_json::json!({
            "/pets/{id}": { "get": { "summary": "Get" } },
        }));
        let new = parsed(serde_json::json!({
            "/pets/{id}": { "get": { "summary": "Get" } },
        }));
        let routes = [existing("legacy-1", "/pets", false, &["GET"])];
        let plan = plan_for("p", &routes, &old, &new, false);

        assert_eq!(plan.routes.len(), 1);
        assert_eq!(plan.routes[0].id, "legacy-1");
        assert_eq!(plan.routes[0].path_prefix, "/pets/{id}");
        assert!(plan.routes[0].exact);
        assert!(plan.diff.routes.added.is_empty());
        assert!(plan.diff.routes.removed.is_empty());
    }

    #[test]
    fn missing_paths_are_orphaned_or_pruned() {
        let old = parsed(serde_json::json!({
            "/a": { "get": { "summary": "A" } },
            "/gone": { "get": { "summary": "Gone" } },
        }));
        let new = parsed(serde_json::json!({
            "/a": { "get": { "summary": "A" } },
        }));
        let routes = [
            existing("a", "/a", true, &["GET"]),
            existing("gone", "/gone", true, &["GET"]),
        ];

        let kept = plan_for("p", &routes, &old, &new, false);
        assert_eq!(kept.diff.routes.orphaned.len(), 1);
        assert!(kept.diff.routes.removed.is_empty());
        assert_eq!(kept.kept, ["gone"]);
        assert!(kept.product_routes.contains(&"gone".to_string()));
        assert!(kept
            .diff
            .warnings
            .iter()
            .any(|warning| warning.contains("no longer in the spec")));

        let pruned = plan_for("p", &routes, &old, &new, true);
        assert!(pruned.diff.routes.orphaned.is_empty());
        assert_eq!(pruned.diff.routes.removed.len(), 1);
        assert!(!pruned.managed.contains(&"gone".to_string()));
        assert!(pruned
            .diff
            .breaking
            .iter()
            .any(|message| message.contains("removed")));
    }

    #[test]
    fn added_paths_get_stable_ids() {
        let old = empty_parsed();
        let new = parsed(serde_json::json!({
            "/pets/{id}": { "get": { "summary": "Get" } },
        }));
        let first = plan_for("pets", &[], &old, &new, false);
        let second = plan_for("pets", &[], &old, &new, false);

        assert_eq!(first.diff.routes.added.len(), 1);
        assert_eq!(first.routes[0].id, second.routes[0].id);
        assert!(first.routes[0].id.starts_with("import-pets-pets-"));
    }

    #[test]
    fn hidden_routes_are_updated_but_stay_hidden() {
        let old = parsed(serde_json::json!({
            "/a": { "get": { "summary": "A" }, "post": { "summary": "Create" } },
        }));
        let new = parsed(serde_json::json!({
            "/a": { "get": { "summary": "A" }, "post": { "summary": "Create" }, "delete": { "summary": "Delete" } },
        }));
        let mut route = existing("a", "/a", true, &["GET", "POST"]);
        route.exposed = false;
        let plan = plan_for("p", &[route], &old, &new, false);

        assert_eq!(plan.routes[0].methods, ["DELETE", "GET", "POST"]);
        assert!(!plan.product_routes.contains(&"a".to_string()));
        assert_eq!(plan.diff.routes.updated[0].id, "a");
    }

    #[test]
    fn removed_operations_are_breaking() {
        let old = parsed(serde_json::json!({
            "/a": { "get": { "summary": "A" }, "delete": { "summary": "Remove" } },
        }));
        let new = parsed(serde_json::json!({
            "/a": { "get": { "summary": "A" } },
        }));
        let routes = [existing("a", "/a", true, &["DELETE", "GET"])];
        let plan = plan_for("p", &routes, &old, &new, false);

        assert_eq!(plan.diff.operations.removed.len(), 1);
        assert!(plan
            .diff
            .breaking
            .iter()
            .any(|message| message.contains("removed operation DELETE /a")));
    }

    #[test]
    fn metadata_changes_are_reported() {
        let old = empty_parsed();
        let spec = r#"
openapi: 3.0.3
info: {title: New title, version: "2", description: Fresh}
paths:
  /a:
    get: {summary: A}
"#;
        let new = parse_spec(spec).unwrap();
        let routes = [existing("a", "/a", true, &["GET"])];
        let plan = plan_for("p", &routes, &old, &new, false);

        assert_eq!(plan.diff.metadata.title.as_ref().unwrap().to, "New title");
        assert_eq!(plan.diff.metadata.version.as_ref().unwrap().to, "2");
        assert!(!plan.diff.unchanged);
    }
}
