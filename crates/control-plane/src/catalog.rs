//! In-memory read model for the API catalog.
//!
//! `ApiProduct` and `Subscription` CRs remain the source of truth. Portal and
//! developer reads are served from this index so browsing never turns into a
//! Kubernetes LIST per request. The reconcile loop refreshes it after any
//! watch event (and on the 300s safety resync); writes also update it
//! optimistically so the caller sees its own change immediately.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::RwLock;

use gateway_config::CompiledGrant;
use serde::Serialize;

use crate::crd::{ApiProduct, ProductState, Subscription, SubscriptionPhase};

pub const DEFAULT_PAGE_SIZE: usize = 50;
pub const MAX_PAGE_SIZE: usize = 200;

/// Kubernetes resourceVersions are numeric on etcd-backed clusters. A
/// non-numeric value is ignored rather than guessed; callers keep the previous
/// generation and remain monotonic.
pub fn parse_resource_version(value: Option<&str>) -> u64 {
    value.and_then(|value| value.parse().ok()).unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubscriptionFilter {
    pub consumer: Option<String>,
    pub product: Option<String>,
    pub gateway: Option<String>,
    pub phase: Option<SubscriptionPhase>,
}

impl Default for SubscriptionFilter {
    fn default() -> Self {
        Self {
            consumer: None,
            product: None,
            gateway: None,
            phase: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionCounts {
    pub pending: usize,
    pub approved: usize,
    pub rejected: usize,
    pub revoked: usize,
    pub cancelled: usize,
}

impl SubscriptionCounts {
    fn add(&mut self, phase: SubscriptionPhase) {
        match phase {
            SubscriptionPhase::Pending => self.pending += 1,
            SubscriptionPhase::Approved => self.approved += 1,
            SubscriptionPhase::Rejected => self.rejected += 1,
            SubscriptionPhase::Revoked => self.revoked += 1,
            SubscriptionPhase::Cancelled => self.cancelled += 1,
        }
    }

    #[cfg(test)]
    pub fn total(&self) -> usize {
        self.pending + self.approved + self.rejected + self.revoked + self.cancelled
    }
}

#[derive(Default)]
struct CatalogInner {
    products: BTreeMap<String, ApiProduct>,
    subscriptions: BTreeMap<String, Subscription>,
    products_by_gateway: HashMap<String, BTreeSet<String>>,
    subscriptions_by_consumer: HashMap<String, BTreeSet<String>>,
    subscriptions_by_product: HashMap<String, BTreeSet<String>>,
    generation: u64,
    /// Monotonic generation derived from the API server's collection
    /// resourceVersion. Included in snapshots so grant revocations cannot be
    /// rolled back by a lagging replica with the same gateway sequence.
    auth_generation: u64,
}

#[derive(Default)]
pub struct CatalogStore {
    inner: RwLock<CatalogInner>,
}

fn name_of<T>(item: &T) -> Option<&str>
where
    T: kube::Resource<DynamicType = ()>,
{
    item.meta().name.as_deref()
}

impl CatalogInner {
    fn clear(&mut self) {
        self.products.clear();
        self.subscriptions.clear();
        self.products_by_gateway.clear();
        self.subscriptions_by_consumer.clear();
        self.subscriptions_by_product.clear();
    }

    fn index_product(&mut self, name: &str, product: &ApiProduct) {
        self.products_by_gateway
            .entry(product.spec.gateway.clone())
            .or_default()
            .insert(name.to_string());
    }

    fn unindex_product(&mut self, name: &str, product: &ApiProduct) {
        if let Some(names) = self.products_by_gateway.get_mut(&product.spec.gateway) {
            names.remove(name);
            if names.is_empty() {
                self.products_by_gateway.remove(&product.spec.gateway);
            }
        }
    }

    fn index_subscription(&mut self, name: &str, subscription: &Subscription) {
        self.subscriptions_by_consumer
            .entry(subscription.spec.consumer.clone())
            .or_default()
            .insert(name.to_string());
        self.subscriptions_by_product
            .entry(subscription.spec.product.clone())
            .or_default()
            .insert(name.to_string());
    }

    fn unindex_subscription(&mut self, name: &str, subscription: &Subscription) {
        for (index, key) in [
            (
                &mut self.subscriptions_by_consumer,
                subscription.spec.consumer.clone(),
            ),
            (
                &mut self.subscriptions_by_product,
                subscription.spec.product.clone(),
            ),
        ] {
            if let Some(names) = index.get_mut(&key) {
                names.remove(name);
                if names.is_empty() {
                    index.remove(&key);
                }
            }
        }
    }
}

impl CatalogStore {
    /// Replace the whole index from a controller LIST.
    ///
    /// The reconcile loop owns this call; API handlers only apply single-object
    /// updates.
    #[cfg(test)]
    pub fn replace(&self, products: Vec<ApiProduct>, subscriptions: Vec<Subscription>) {
        self.replace_with_generation(products, subscriptions, 0);
    }

    /// Like [`replace`](Self::replace), and advances the auth generation to at
    /// least `resource_version`.
    pub fn replace_with_generation(
        &self,
        products: Vec<ApiProduct>,
        subscriptions: Vec<Subscription>,
        resource_version: u64,
    ) {
        let mut inner = self.inner.write().expect("catalog store poisoned");
        inner.clear();

        for product in products {
            let Some(name) = name_of(&product).map(str::to_string) else {
                continue;
            };
            inner.index_product(&name, &product);
            inner.products.insert(name, product);
        }
        for subscription in subscriptions {
            let Some(name) = name_of(&subscription).map(str::to_string) else {
                continue;
            };
            inner.index_subscription(&name, &subscription);
            inner.subscriptions.insert(name, subscription);
        }

        inner.generation = inner.generation.saturating_add(1);
        inner.auth_generation = inner.auth_generation.max(resource_version);
    }

    pub fn upsert_product(&self, product: ApiProduct) {
        let Some(name) = name_of(&product).map(str::to_string) else {
            return;
        };
        let mut inner = self.inner.write().expect("catalog store poisoned");
        if let Some(previous) = inner.products.get(&name).cloned() {
            inner.unindex_product(&name, &previous);
        }
        inner.index_product(&name, &product);
        inner.products.insert(name, product);
        inner.generation = inner.generation.saturating_add(1);
    }

    pub fn remove_product(&self, name: &str) {
        let mut inner = self.inner.write().expect("catalog store poisoned");
        if let Some(previous) = inner.products.remove(name) {
            inner.unindex_product(name, &previous);
        }
        inner.generation = inner.generation.saturating_add(1);
    }

    pub fn upsert_subscription(&self, subscription: Subscription) {
        let Some(name) = name_of(&subscription).map(str::to_string) else {
            return;
        };
        let mut inner = self.inner.write().expect("catalog store poisoned");
        if let Some(previous) = inner.subscriptions.get(&name).cloned() {
            inner.unindex_subscription(&name, &previous);
        }
        inner.index_subscription(&name, &subscription);
        inner.subscriptions.insert(name, subscription);
        inner.generation = inner.generation.saturating_add(1);
    }

    pub fn remove_subscription(&self, name: &str) {
        let mut inner = self.inner.write().expect("catalog store poisoned");
        if let Some(previous) = inner.subscriptions.remove(name) {
            inner.unindex_subscription(name, &previous);
        }
        inner.generation = inner.generation.saturating_add(1);
    }

    pub fn generation(&self) -> u64 {
        self.inner
            .read()
            .expect("catalog store poisoned")
            .generation
    }

    pub fn auth_generation(&self) -> u64 {
        self.inner
            .read()
            .expect("catalog store poisoned")
            .auth_generation
    }

    pub fn product(&self, name: &str) -> Option<ApiProduct> {
        self.inner
            .read()
            .expect("catalog store poisoned")
            .products
            .get(name)
            .cloned()
    }

    pub fn subscription(&self, name: &str) -> Option<Subscription> {
        self.inner
            .read()
            .expect("catalog store poisoned")
            .subscriptions
            .get(name)
            .cloned()
    }

    pub fn products_page(
        &self,
        gateway: Option<&str>,
        visible_only: bool,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> Page<ApiProduct> {
        let inner = self.inner.read().expect("catalog store poisoned");
        let bound = cursor.map_or(Unbounded, Excluded);

        let iter: Box<dyn Iterator<Item = &ApiProduct> + '_> = match gateway {
            Some(gateway) => match inner.products_by_gateway.get(gateway) {
                Some(names) => Box::new(
                    names
                        .range::<str, _>((bound, Unbounded))
                        .filter_map(|name| inner.products.get(name)),
                ),
                None => Box::new(std::iter::empty()),
            },
            None => Box::new(
                inner
                    .products
                    .range::<str, _>((bound, Unbounded))
                    .map(|(_, product)| product),
            ),
        };

        let iter = iter.filter(|product| {
            !visible_only || (product.spec.state == ProductState::Published && product.spec.listed)
        });
        take_page(iter, limit, |product| {
            product.metadata.name.clone().unwrap_or_default()
        })
    }

    pub fn subscriptions_page(
        &self,
        filter: &SubscriptionFilter,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> Page<Subscription> {
        let inner = self.inner.read().expect("catalog store poisoned");
        let bound = cursor.map_or(Unbounded, Excluded);

        let iter: Box<dyn Iterator<Item = &Subscription> + '_> = match filter.consumer.as_deref() {
            Some(consumer) => match inner.subscriptions_by_consumer.get(consumer) {
                Some(names) => Box::new(
                    names
                        .range::<str, _>((bound, Unbounded))
                        .filter_map(|name| inner.subscriptions.get(name)),
                ),
                None => Box::new(std::iter::empty()),
            },
            None => match filter.product.as_deref() {
                Some(product) => match inner.subscriptions_by_product.get(product) {
                    Some(names) => Box::new(
                        names
                            .range::<str, _>((bound, Unbounded))
                            .filter_map(|name| inner.subscriptions.get(name)),
                    ),
                    None => Box::new(std::iter::empty()),
                },
                None => Box::new(
                    inner
                        .subscriptions
                        .range::<str, _>((bound, Unbounded))
                        .map(|(_, subscription)| subscription),
                ),
            },
        };

        let iter = iter.filter(|subscription| {
            let phase = subscription
                .status
                .as_ref()
                .map(|status| status.phase)
                .unwrap_or_default();
            if filter.phase.is_some_and(|wanted| wanted != phase) {
                return false;
            }
            if let Some(product) = filter.product.as_deref() {
                if subscription.spec.product != product {
                    return false;
                }
            }
            if let Some(gateway) = filter.gateway.as_deref() {
                let Some(product) = inner.products.get(&subscription.spec.product) else {
                    return false;
                };
                if product.spec.gateway != gateway {
                    return false;
                }
            }
            true
        });

        take_page(iter, limit, |subscription| {
            subscription.metadata.name.clone().unwrap_or_default()
        })
    }

    pub fn subscriptions_for_product(&self, product: &str) -> Vec<Subscription> {
        let inner = self.inner.read().expect("catalog store poisoned");
        inner
            .subscriptions_by_product
            .get(product)
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| inner.subscriptions.get(name).cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn subscription_for(&self, consumer: &str, product: &str) -> Option<Subscription> {
        let inner = self.inner.read().expect("catalog store poisoned");
        inner
            .subscriptions_by_consumer
            .get(consumer)?
            .iter()
            .filter_map(|name| inner.subscriptions.get(name))
            .find(|subscription| subscription.spec.product == product)
            .cloned()
    }

    /// Subscriptions belonging to any of `consumers`, newest name order.
    pub fn subscriptions_for_consumers(
        &self,
        consumers: &BTreeSet<String>,
        limit: Option<usize>,
        cursor: Option<&str>,
    ) -> Page<Subscription> {
        let inner = self.inner.read().expect("catalog store poisoned");
        let mut names: Vec<&String> = consumers
            .iter()
            .filter_map(|consumer| inner.subscriptions_by_consumer.get(consumer))
            .flat_map(|names| names.iter())
            .filter(|name| cursor.is_none_or(|cursor| name.as_str() > cursor))
            .collect();
        names.sort();

        take_page(
            names
                .into_iter()
                .filter_map(|name| inner.subscriptions.get(name)),
            limit,
            |subscription| subscription.metadata.name.clone().unwrap_or_default(),
        )
    }

    pub fn product_count(&self) -> usize {
        self.inner
            .read()
            .expect("catalog store poisoned")
            .products
            .len()
    }

    /// Subscription counts for one gateway, or the whole namespace.
    pub fn subscription_counts(&self, gateway: Option<&str>) -> SubscriptionCounts {
        let inner = self.inner.read().expect("catalog store poisoned");
        let product_names: Vec<&String> = match gateway {
            Some(gateway) => inner
                .products_by_gateway
                .get(gateway)
                .map(|names| names.iter().collect())
                .unwrap_or_default(),
            None => inner.products.keys().collect(),
        };

        let mut counts = SubscriptionCounts::default();
        for product in product_names {
            let Some(subscriptions) = inner.subscriptions_by_product.get(product) else {
                continue;
            };
            for name in subscriptions {
                let Some(subscription) = inner.subscriptions.get(name) else {
                    continue;
                };
                counts.add(
                    subscription
                        .status
                        .as_ref()
                        .map(|status| status.phase)
                        .unwrap_or_default(),
                );
            }
        }
        counts
    }

    /// Build snapshot grants for one gateway, restricted to routes that exist
    /// in the active revision. Only published products and approved
    /// subscriptions contribute.
    pub fn grants_for(&self, gateway: &str, route_ids: &BTreeSet<String>) -> Vec<CompiledGrant> {
        let inner = self.inner.read().expect("catalog store poisoned");
        let Some(product_names) = inner.products_by_gateway.get(gateway) else {
            return Vec::new();
        };

        let mut by_consumer: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for product_name in product_names {
            let Some(product) = inner.products.get(product_name) else {
                continue;
            };
            if product.spec.state != ProductState::Published {
                continue;
            }
            let routes: Vec<&String> = product
                .spec
                .routes
                .iter()
                .filter(|route| route_ids.contains(route.as_str()))
                .collect();
            if routes.is_empty() {
                continue;
            }

            let Some(subscription_names) = inner.subscriptions_by_product.get(product_name) else {
                continue;
            };
            for subscription_name in subscription_names {
                let Some(subscription) = inner.subscriptions.get(subscription_name) else {
                    continue;
                };
                let approved = subscription
                    .status
                    .as_ref()
                    .map(|status| status.phase == SubscriptionPhase::Approved)
                    .unwrap_or(false);
                if !approved {
                    continue;
                }
                let entry = by_consumer
                    .entry(subscription.spec.consumer.clone())
                    .or_default();
                for route in &routes {
                    entry.insert((*route).clone());
                }
            }
        }

        by_consumer
            .into_iter()
            .map(|(consumer, routes)| CompiledGrant {
                consumer,
                routes: routes.into_iter().collect(),
            })
            .collect()
    }
}

fn take_page<'a, T, I, F>(iter: I, limit: Option<usize>, key: F) -> Page<T>
where
    T: Clone + 'a,
    I: Iterator<Item = &'a T>,
    F: Fn(&T) -> String,
{
    let limit = limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE);
    let mut items = Vec::with_capacity(limit);
    let mut next = None;

    for item in iter {
        if items.len() == limit {
            next = items.last().map(|item| key(item));
            break;
        }
        items.push(item.clone());
    }

    Page { items, next }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crd::{ApiProductSpec, SubscriptionSpec, SubscriptionStatus};
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

    fn product(name: &str, gateway: &str, state: ProductState, routes: &[&str]) -> ApiProduct {
        ApiProduct {
            metadata: ObjectMeta {
                name: Some(name.into()),
                ..ObjectMeta::default()
            },
            spec: ApiProductSpec {
                title: name.into(),
                gateway: gateway.into(),
                routes: routes.iter().map(|route| route.to_string()).collect(),
                state,
                ..ApiProductSpec::default()
            },
        }
    }

    fn subscription(
        name: &str,
        consumer: &str,
        product: &str,
        phase: SubscriptionPhase,
    ) -> Subscription {
        Subscription {
            metadata: ObjectMeta {
                name: Some(name.into()),
                ..ObjectMeta::default()
            },
            spec: SubscriptionSpec {
                consumer: consumer.into(),
                product: product.into(),
                message: String::new(),
            },
            status: Some(SubscriptionStatus {
                phase,
                ..SubscriptionStatus::default()
            }),
        }
    }

    #[test]
    fn pages_products_and_filters_gateway() {
        let store = CatalogStore::default();
        store.replace(
            vec![
                product("alpha", "edge", ProductState::Published, &["r1"]),
                product("beta", "edge", ProductState::Published, &["r2"]),
                product("gamma", "other", ProductState::Draft, &["r3"]),
            ],
            vec![],
        );

        let first = store.products_page(Some("edge"), false, Some(1), None);
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].metadata.name.as_deref(), Some("alpha"));
        assert_eq!(first.next.as_deref(), Some("alpha"));

        let second = store.products_page(Some("edge"), false, Some(10), first.next.as_deref());
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].metadata.name.as_deref(), Some("beta"));
        assert!(second.next.is_none());
    }

    #[test]
    fn builds_grants_only_from_published_products_and_approved_subscriptions() {
        let store = CatalogStore::default();
        store.replace(
            vec![
                product("weather", "edge", ProductState::Published, &["r1", "gone"]),
                product("draft", "edge", ProductState::Draft, &["r2"]),
            ],
            vec![
                subscription("s1", "acme", "weather", SubscriptionPhase::Approved),
                subscription("s2", "beta", "weather", SubscriptionPhase::Pending),
                subscription("s3", "acme", "draft", SubscriptionPhase::Approved),
            ],
        );

        let routes = BTreeSet::from(["r1".to_string(), "r2".to_string()]);
        let grants = store.grants_for("edge", &routes);
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].consumer, "acme");
        assert_eq!(grants[0].routes, ["r1"]);
    }

    #[test]
    fn filters_subscriptions_by_phase_and_product() {
        let store = CatalogStore::default();
        store.replace(
            vec![
                product("weather", "edge", ProductState::Published, &["r1"]),
                product("maps", "edge", ProductState::Published, &["r2"]),
            ],
            vec![
                subscription("s1", "acme", "weather", SubscriptionPhase::Pending),
                subscription("s2", "acme", "maps", SubscriptionPhase::Approved),
            ],
        );

        let page = store.subscriptions_page(
            &SubscriptionFilter {
                phase: Some(SubscriptionPhase::Pending),
                ..SubscriptionFilter::default()
            },
            None,
            None,
        );
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].metadata.name.as_deref(), Some("s1"));

        let page = store.subscriptions_page(
            &SubscriptionFilter {
                gateway: Some("edge".into()),
                ..SubscriptionFilter::default()
            },
            None,
            None,
        );
        assert_eq!(page.items.len(), 2);
    }

    #[test]
    fn counts_subscriptions_by_gateway() {
        let store = CatalogStore::default();
        store.replace(
            vec![
                product("weather", "edge", ProductState::Published, &["r1"]),
                product("maps", "other", ProductState::Published, &["r2"]),
            ],
            vec![
                subscription("s1", "acme", "weather", SubscriptionPhase::Pending),
                subscription("s2", "beta", "weather", SubscriptionPhase::Approved),
                subscription("s3", "acme", "maps", SubscriptionPhase::Rejected),
            ],
        );

        let edge = store.subscription_counts(Some("edge"));
        assert_eq!(edge.pending, 1);
        assert_eq!(edge.approved, 1);
        assert_eq!(edge.total(), 2);

        let all = store.subscription_counts(None);
        assert_eq!(all.total(), 3);
    }

    #[test]
    fn large_lists_page_with_a_cursor_and_cap_the_limit() {
        let products: Vec<ApiProduct> = (0..250)
            .map(|index| {
                product(
                    &format!("product-{index:03}"),
                    "edge",
                    ProductState::Published,
                    &["r1"],
                )
            })
            .collect();
        let store = CatalogStore::default();
        store.replace(products, vec![]);

        // 1000 is clamped to MAX_PAGE_SIZE.
        let first = store.products_page(None, false, Some(1000), None);
        assert_eq!(first.items.len(), MAX_PAGE_SIZE);
        assert_eq!(first.items[0].metadata.name.as_deref(), Some("product-000"));
        let cursor = first.next.expect("more products");

        let second = store.products_page(None, false, Some(1000), Some(&cursor));
        assert_eq!(second.items.len(), 50);
        assert!(second.next.is_none());
        assert_eq!(
            second.items[0].metadata.name.as_deref(),
            Some("product-200")
        );
    }

    #[test]
    fn visible_only_requires_published_and_listed() {
        let store = CatalogStore::default();
        let mut draft = product("draft", "edge", ProductState::Draft, &["r1"]);
        draft.spec.listed = true;
        let mut listed = product("listed", "edge", ProductState::Published, &["r1"]);
        listed.spec.listed = true;
        let mut unlisted = product("unlisted", "edge", ProductState::Published, &["r1"]);
        unlisted.spec.listed = false;
        store.replace(vec![draft, listed, unlisted], vec![]);

        let page = store.products_page(None, true, None, None);
        let names: Vec<_> = page
            .items
            .iter()
            .map(|product| product.metadata.name.clone().unwrap())
            .collect();
        assert_eq!(names, ["listed"]);
    }
}
