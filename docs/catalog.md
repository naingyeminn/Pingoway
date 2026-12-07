# API catalog and subscriptions

Publishers describe routes as **API products**. Developers browse the catalog,
request access with an owned consumer, and a publisher approves the request. The
gateway then enforces the approved grant on any `consumer_auth` policy that sets
`"subscriptions": true`.

```json
{
  "id": "catalog-auth",
  "kind": "consumer_auth",
  "config": { "methods": ["api_key", "oauth2"], "subscriptions": true }
}
```

Access is the union of the policy's explicit `consumers` list and approved grants.
A policy with `subscriptions: true` and no explicit consumers allows only approved
subscribers. Credentials and OAuth2 tokens are still required: grants are
authorization, not authentication. See [Consumers](./consumers.md#route-access) for
issuing credentials and the base `consumer_auth` policy.

Products live in the `ApiProduct` CR and subscriptions in `Subscription` CRs. Two
independent flags control a product:

- `state: draft | published` — only published products can be subscribed to and
  only published products produce grants.
- `listed: true | false` — controls developer-portal discovery. Unlisted products
  remain published and reachable by direct link
  (`/developer/catalog/{product}`); existing subscribers keep access.

Unlisted is a discoverability aid, **not** an authorization boundary. Product
names are guessable; approval is still required.

```bash
./scripts/subscription-demo.sh
```

The demo adds a subscription-gated route, publishes `weather-api`, requests it as
consumer `subscriber`, verifies `401` → approve → `200`, unlists/re-lists it, then
revokes and rejects to show the full lifecycle.

## Publisher API

```bash
# create a draft product for two routes on the edge gateway
curl -sS -X POST -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' \
  -d '{"name":"weather-api","title":"Weather API","gateway":"edge",
       "routes":["example-api"],"listed":true}' \
  https://portal.pingoway.test/v1/namespaces/pingoway/catalog

# publish it and opt into developer-portal listing
curl -sS -X PATCH -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' \
  -d '{"state":"published","listed":true}' \
  https://portal.pingoway.test/v1/namespaces/pingoway/catalog/weather-api

# decide the queue
curl -sS -X POST -H "authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' -d '{"reason":"approved"}' \
  https://portal.pingoway.test/v1/namespaces/pingoway/subscriptions/sub-acme-weather-api/approve
```

## Developer API

```bash
GET  /v1/me/catalog?consumer=acme
GET  /v1/me/catalog/weather-api?consumer=acme
GET  /v1/me/subscriptions?consumer=acme
POST /v1/me/subscriptions  {"product":"weather-api","consumer":"acme","message":"…"}
DELETE /v1/me/subscriptions/sub-acme-weather-api
```

## Lifecycle

`pending → approved | rejected`, `approved → revoked`, and
`pending|approved → cancelled` by the developer. A rejected, revoked, or cancelled
request can be resubmitted, which moves it back to `pending`.

## Catalog index

**Reads are served from an in-memory catalog index**, not from an API-server LIST
per portal request. The controller refreshes the index from the `ApiProduct` and
`Subscription` watches (plus the periodic safety resync), and writes update it
optimistically. Pending queues, browsing, and direct links are index queries with
`limit`/`cursor` pagination.

Approval does not create a gateway revision. The controller recompiles grants into
the next snapshot; every data-plane replica rejects an older snapshot sequence
**or an older catalog/credential generation at the same sequence**, so a
revocation propagates without a publish step and cannot be rolled back by a
lagging control-plane replica. Grants are filtered to routes that exist in the
active revision.

## API versioning

Versions live in the URI path, as a whole first segment:

```text
/v1/orders
/v1beta2/orders
/v2alpha1/orders
```

Accepted version strings:

```text
v<major>[alpha|beta|rc<ordinal>]
```

`v1`, `v1beta2`, `v2alpha1`, and `v2rc1` are valid. Semver pre-releases such as
`2.0.0-beta.1` normalize to `v2beta1`.

The catalog stores one product per version string and groups them by `family`
(`orders-v1`, `orders-v2beta1`, `orders-v2` with `family: orders`). Ordering is
major descending, then stability (`stable` > `rc` > `beta` > `alpha`), then
ordinal descending. `latest` means the highest stable version; pre-releases are
opt-in in the developer catalog.

Rules:

- every route in a versioned product must start with `/<version>`;
- `(family, version)` is unique;
- reimporting a different version into an existing product returns
  `409 version_mismatch`; create a new product instead;
- breaking changes within one version create a new version string;
- deprecated versions remain published so existing subscriptions keep working,
  but new subscriptions return `409 product_deprecated`;
- `sunsetAt` and `replacement` drive the developer migration banner.

The portal's product **Lifecycle** action edits `family`, `version`, `deprecated`,
`sunsetAt`, and `replacement`. Pre-release versions are hidden behind a filter in
the developer catalog.

### Sample versioned APIs

`deploy/samples/versioning/` contains three OpenAPI documents; the idempotent demo
publishes them on the `edge` gateway:

```bash
make versioning-demo
```

| Product | Version | Path |
| --- | --- | --- |
| `greetings-v1` | `v1` stable, deprecated | `/v1/greetings` |
| `greetings-v2beta1` | `v2beta1` beta | `/v2beta1/greetings` |
| `greetings-v2` | `v2` stable | `/v2/greetings` |

The sample routes add `x-greetings-version`, so routing is visible even though the
nginx demo upstream returns 404 for these paths. The script also deprecates v1
with a 2027-06-01 sunset and replacement `greetings-v2`, verifies that a new
subscription to v1 returns `409 product_deprecated`, and confirms v2 accepts one.
In the developer catalog, `greetings-v2beta1` is behind the pre-release filter.

## OpenAPI import

Publishers can import an OpenAPI 3.x JSON or YAML document into a draft. YAML
is parsed with a bounded anchor/alias expansion budget, so a small document
cannot expand into millions of nodes; oversized expansions are rejected.
For example:

```http
POST /v1/namespaces/{ns}/catalog/import-openapi
{
  "gateway": "edge",
  "upstream": "example-app",
  "name": "weather-api",
  "host": "api.pingoway.test",
  "policies": ["catalog-auth"],
  "listed": true,
  "spec": "openapi: 3.0.3\n…"
}
```

The import:

- parses `info`, `servers`, `externalDocs`, paths, methods, operation IDs,
  summaries, and tags;
- turns each path into an exact route: templates stay templates, literal paths
  match exactly;
- groups methods by path and gives each route an id derived from the path pattern;
- adds draft routes to the selected gateway;
- creates a draft `ApiProduct` with operation metadata;
- stores the raw document in a ConfigMap named `pingoway-openapi-<product>`;
- validates/compiles the generated bundle before saving.

It never publishes automatically. The publisher reviews the generated routes and
publishes the gateway revision and product explicitly.

The portal's Routes tab can group routes by **Product** or **OpenAPI import**.
Product groups include manual and imported products; import groups include only
OpenAPI imports. Each group shows the title, version, and draft/published state.
Routes with no product are grouped separately, and imported routes whose product
was removed are called out as orphaned imports.

### Reimporting

Reimports are previewable and idempotent:

```http
POST /v1/namespaces/{ns}/catalog/{product}/openapi/diff
{ "spec": "openapi: 3.0.3\n…", "prune": false }

PUT /v1/namespaces/{ns}/catalog/{product}/openapi
{
  "spec": "openapi: 3.0.3\n…",
  "mode": "publish",
  "prune": false,
  "ifMatch": "<gateway resourceVersion>"
}
```

- Routes are matched on the parameter-erased path pattern, so reordering the
  document or renaming a parameter (`{id}` → `{userId}`) keeps the route id and its
  grants.
- An identical document is a no-op: the response reports `unchanged: true` and
  nothing is written.
- `mode: "draft"` (default) updates the gateway draft and product metadata;
  `mode: "publish"` also creates a revision atomically.
- Routes that disappeared from the spec are reported as `orphaned` and kept. Send
  `"prune": true` to delete them instead.
- `breaking` lists removed operations, changed path matching, and host changes.
- `ifMatch` rejects the write with `409 draft_conflict` if another publisher
  changed the draft in the meantime.
- Product metadata exposes `openapiHash`, `openapiHost`, `openapiUpstream`,
  `openapiPolicies`, and `openapiRoutes` so later reimports and cleanup do not need
  to re-specify them.
- Deleting the product removes its generated routes from the draft when no other
  product references them.

```bash
./scripts/openapi-demo.sh
```

The raw document is available at:

```text
GET /v1/namespaces/{ns}/catalog/{product}/openapi
GET /v1/me/catalog/{product}/openapi
GET …/openapi?download=1
```

The portal's **raw spec** action fetches the document with the current session, so
it works with both Keycloak and pasted-token auth, and offers copy, download, and
open-in-new-tab. Direct API responses carry a filename in `Content-Disposition`
and `Cache-Control: private, no-store`; `?download=1` switches the disposition to
`attachment`.

### API reference viewer

The portal includes an embedded **API reference** (Swagger UI) for imported
products. Developers switch to it from a product page, or open
`/developer/catalog/{product}/docs` directly. Publishers can preview the same view
from the Catalog tab before publishing. It is read-only: *Try it out* is disabled
because API keys are shown once and are not available to the docs page. Raw spec
links remain available.

### Limitations

- Whole-segment OpenAPI templates such as `/pets/{id}` become exact routes.
- Mixed segments such as `/files/{name}.json` fall back to their static prefix
  with a warning.
- Breaking-change detection works at the operation and route level; required
  parameters and schema changes are not compared yet.
- External `$ref` URLs are not resolved.
- Specs are capped at 512 KiB.
- There is no scheduled pull or Git webhook; call the reimport endpoint from CI or
  the portal.
