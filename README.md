# Pingoway

Pingoway is a programmable API gateway: a Rust control plane with a publisher
portal, and a [Pingora](https://github.com/cloudflare/pingora) data plane.

```d2
direction: right

publisher: Publisher {
  portal: React portal
}

cp: Control plane (axum) {
  api: Publisher API
  ctrl: Reconcile loop
  comp: Snapshot compiler
  dist: gRPC distributor
  api -> ctrl
  ctrl -> comp
  comp -> dist
}

etcd: kube-apiserver + etcd {
  gw: Gateway CR {shape: document}
  rev: ConfigRevision CRs {shape: documents}
}

fleet: Pingora data plane {
  p1: pod
  p2: pod
}

portal -> cp.api: HTTPS /v1
cp.ctrl <-> etcd: CRDs
cp.dist -> fleet.p1: watch stream
cp.dist -> fleet.p2: watch stream
fleet -> cp.api: acks + metrics scrape
```

The data plane never reads Postgres, etcd, or the control plane's database. It
receives an immutable, content-addressed **compiled snapshot** and swaps it into
memory atomically.

## Design decisions

| Decision | Why |
| --- | --- |
| Config lives in **CRDs** (so, in the cluster's etcd) | You already operate etcd's backups, TLS, compaction and RBAC. Direct etcd access would bypass admission and RBAC and is unavailable on managed clusters. |
| **Immutable `ConfigRevision` + `activeRevision` pointer** | etcd keeps only the latest object, so publish history is modelled explicitly. Publish and rollback are one atomic pointer move, not a re-apply of many objects. |
| **Compiled snapshots**, not raw specs, reach the data plane | Routing decisions are pre-flattened and pre-sorted; the hot path does no referencing, validation, or database lookups. |
| **blake3 hash identity** | Health, acks, dedupe and rollback all key off one value. A data plane refuses a payload whose hash does not match. |
| **gRPC watch + Kubernetes watches** | Sub-second propagation, idempotent reconnects via `last_hash`, a periodic full resync (default 300s) as a safety net, and a data-plane sequence guard against lagging replicas. |
| **No Kubernetes credentials in the data plane** | It opens one outbound gRPC stream. Compromising a data plane pod does not give cluster access. |
| **Last-known-good snapshot on disk** | Control plane outage does not become an outage. Cold-started pods still serve the last config they saw. |
| **Analytics stay out of etcd** | Prometheus scrapes `/metrics`; request logs are stdout. etcd is config storage, not a time-series store. |

## Repository layout

```
crates/gateway-config/   # the contract: SpecBundle, CompiledSnapshot, compile()
crates/gateway-proto/    # distribution.proto -> tonic client/server
crates/control-plane/    # axum publisher API, CRD controller, gRPC distributor
crates/data-plane/       # Pingora proxy, ArcSwap snapshot, watch client
proto/distribution.proto
deploy/crds/             # Gateway, ConfigRevision, Consumer, ApiProduct, Subscription CRDs
deploy/base/             # namespace, RBAC, control-plane, data-plane
deploy/samples/          # an example published gateway
deploy/optional/         # ServiceMonitor, Keycloak Operator + CNPG, Gateway API ingress
portal/                  # Vite + React publisher portal
scripts/                 # kind deploy + MetalLB + forward, end-to-end smoke test
```

## Prerequisites

- Rust **1.95+** (`kube 5.2` MSRV; Pingora's is lower)
- `protoc` (proto codegen)
- `cmake` (transitive native dependency: `libz-ng-sys`)
- OpenSSL development headers (`libssl-dev` / `openssl`)
- Node 22+ for the portal
- `kubectl` and a cluster (kind is enough)

```bash
# Arch
sudo pacman -S protobuf cmake openssl nodejs npm
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

## Quickstart

### 1. Cluster and CRDs

```bash
kind create cluster --name pingoway
kubectl apply -f deploy/crds/
kubectl get crd | grep gateway.pingoway.dev
```

### 2. Control plane

It uses your kubeconfig, reconciles `default`, and requires a bearer token:

```bash
PINGOWAY_NAMESPACE=default PINGOWAY_PORTAL_TOKEN=dev cargo run -p control-plane
```

### 3. Create and publish a gateway

Give the data plane something to proxy to:

```bash
python3 -m http.server 9000 --directory /tmp
```

Create the gateway draft:

```bash
curl -sS -X POST localhost:8080/v1/namespaces/default/gateways \
  -H 'authorization: Bearer dev' \
  -H 'content-type: application/json' \
  -d '{
    "name": "edge",
    "bundle": {
      "upstreams": [
        { "id": "files", "endpoints": [{ "host": "127.0.0.1", "port": 9000, "weight": 1 }] }
      ],
      "policies": [
        { "id": "branding", "kind": "header_transform",
          "config": { "responseSet": { "x-served-by": "pingoway" } } }
      ],
      "routes": [
        { "id": "root", "pathPrefix": "/", "upstream": "files", "policies": ["branding"] }
      ]
    }
  }'
```

Publish it:

```bash
curl -sS -X POST localhost:8080/v1/namespaces/default/gateways/edge/publish \
  -H 'authorization: Bearer dev' \
  -H 'content-type: application/json' \
  -H 'x-publisher: you' \
  -d '{"message":"first publish"}'
```

### 4. Data plane

```bash
PINGOWAY_CONTROL_PLANE=http://127.0.0.1:50051 \
PINGOWAY_GATEWAY=edge \
PINGOWAY_STATE_DIR=$PWD/data \
cargo run -p data-plane
```

### 5. Send a request

```bash
curl -i localhost:8000/
```

Expect the directory listing, plus:

- `x-served-by: pingoway` (the header-transform policy)
- `x-pingoway-snapshot: <hash>` (which snapshot served the request)
- `server: pingoway`

Publish a change, then watch the hash flip without restarting anything:

```bash
curl -sS -X POST localhost:8080/v1/namespaces/default/gateways/edge/publish \
  -H 'authorization: Bearer dev' -H 'content-type: application/json' \
  -d '{"message":"second publish"}'
watch -n1 'curl -sI localhost:8000/ | grep x-pingoway-snapshot'
```

Roll back to the first revision by name (`edge-000001`):

```bash
curl -sS -X POST localhost:8080/v1/namespaces/default/gateways/edge/rollback/edge-000001 \
  -H 'authorization: Bearer dev'
```

### 6. Portal

```bash
cd portal
npm install
npm run dev   # http://localhost:5173, token "dev"
```

The portal calls the control plane through the Vite proxy. It covers draft
editing (routes, upstreams, policies), validation, publish with a message,
revision history and rollback. The Policies tab uses kind-specific forms
(consumer auth, rate limits, CORS, response headers, legacy inline keys), shows
which routes use each policy, and keeps a JSON escape hatch per policy.

When building the container image for a cluster namespace other than `default`,
bake the namespace in, since Vite inlines it at build time:

```bash
docker build -f portal/Dockerfile \
  --build-arg VITE_NAMESPACE=pingoway \
  -t pingoway/portal:0.1.0 portal/
```

## Deploy on kind

One script builds the images, loads them into a kind cluster, applies the CRDs
and workloads, publishes the sample gateway, and verifies traffic:

```bash
./scripts/kind-deploy.sh     # or: make kind-up
```

It creates a cluster named `pingoway`, deploys into the `pingoway` namespace with a
bundled nginx demo backend, creates consumer `demo`, issues an API key, and
checks that the gateway returns `401` without a key and `200` with it. The key
is printed at the end. It also installs MetalLB in L2 mode, so the data-plane
`LoadBalancer` service gets a real address on the kind Docker network.

Interactive access:

```bash
./scripts/kind-forward.sh    # or: make kind-forward
# portal        http://127.0.0.1:15173
#   dev-token    publisher
#   editor-token editor
#   viewer-token viewer
# control API   http://127.0.0.1:18080
# data plane    http://127.0.0.1:18000
#   curl -H 'Host: api.pingoway.test' -H "x-api-key: ${API_KEY}" http://127.0.0.1:18000/
```

`make kind-status` shows the CRs and pods; `make kind-down` deletes the cluster.

### LoadBalancer (MetalLB L2)

`scripts/install-metallb.sh` (or `make metallb`) installs MetalLB and advertises
a pool carved from the kind Docker network. The pool is derived from
`docker network inspect kind` — the high addresses of the last `/24` — so it does
not collide with Docker IPAM, and the subnet is on the same L2 segment as the
host, which makes the VIP directly reachable:

```bash
kubectl -n pingoway get svc data-plane
# NAME         TYPE           CLUSTER-IP     EXTERNAL-IP      PORT(S)
# data-plane   LoadBalancer   10.96.144.63   172.18.255.204   80:31997/TCP

curl -i -H 'Host: api.pingoway.test' -H "x-api-key: ${API_KEY}" \
  http://172.18.255.204/
```

MetalLB resources live in `metallb-system`: `kind-pool` (IPAddressPool) and
`kind-l2` (L2Advertisement). If you move to a different network, edit the pool
range to match. Only the proxy port is exposed; Prometheus scrapes the separate
`data-plane-metrics` ClusterIP service.

This assumes a Linux host, where the kind bridge is L2-adjacent to the host, so
the VIP answers ARP and is reachable directly. On Docker Desktop (macOS or
Windows) add a route for the pool via the Docker VM, or use the port-forward.

Images built: `pingoway/control-plane:0.1.0`, `pingoway/data-plane:0.1.0`,
`pingoway/portal:0.1.0`. Point the manifests at a registry instead if you are not
using kind.

If `kind load docker-image` ever fails with `content digest …: not found`,
Docker is attaching provenance/SBOM attestation manifests; build with
`--provenance=false --sbom=false` (the script already does).

If the portal returns `401`, it is not sending a token. Paste the value from

```bash
kubectl -n pingoway get secret control-plane -o jsonpath='{.data.portal-token}' | base64 -d
```

into the portal's **token** field (top right). The deploy script sets it to
`dev-token`. The control plane logs these rejections with the request path.

If you apply `deploy/base` by hand rather than through the script, replace the
placeholder `portal-token` in the `control-plane` Secret before relying on the
publisher API.

## Gateway API ingress (TLS)

`scripts/gateway-ingress.sh` installs Envoy Gateway, creates one Gateway
(`pingoway`) with a MetalLB VIP, terminates TLS with a local CA, and routes:

| Host | Backend |
| --- | --- |
| `portal.pingoway.test` | portal (nginx → control plane) |
| `keycloak.pingoway.test` | Keycloak |
| `api.pingoway.test` | Pingora data plane |

HTTP is redirected to HTTPS; the certificate covers all three names. Add the
printed VIP to `/etc/hosts`:

```
<vip>  portal.pingoway.test
<vip>  keycloak.pingoway.test
<vip>  api.pingoway.test
```

Trust `.local/tls/ca.crt` in your browser (it is a local CA), then open
`https://portal.pingoway.test` and sign in with Keycloak. Verify headlessly:

```bash
./scripts/gateway-ingress.sh      # install + configure + publish
./scripts/ingress-smoke.sh        # endpoints + BFF login + publish
```

Notes:

- TLS terminates at Envoy Gateway; traffic inside the cluster stays HTTP.
- Keycloak and the BFF are reconfigured for HTTPS (secure session cookie), so
  the plain port-forward login is no longer the primary path.
- The self-signed CA is for development; use cert-manager or a real certificate
  in a shared environment.
- Gateway API adds a `Gateway` kind, which makes `kubectl get gateway` ambiguous.
  Use `gw` (Pingoway's short name) for the gateway CRD.
- The data-plane LoadBalancer VIP remains as a direct alternative; the Gateway
  VIP is the single public entry point.

## Publisher API

All `/v1` routes require `Authorization: Bearer <PINGOWAY_PORTAL_TOKEN>` when the
token is configured.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/healthz` | liveness (unauthenticated) |
| GET | `/readyz` | readiness + JWKS state (unauthenticated) |
| GET | `/v1/whoami` | caller name, roles, auth mode |
| GET | `/v1/status` | JWKS, reconcile, catalog, consumer, gateway, and revision counts |
| GET/POST | `/v1/namespaces/{ns}/gateways` | list / create |
| GET/PATCH | `/v1/namespaces/{ns}/gateways/{gw}` | detail + bundle + revisions; patch `revisionLimit` |
| PUT | `/v1/namespaces/{ns}/gateways/{gw}/draft` | validate then save draft |
| POST | `/v1/namespaces/{ns}/gateways/{gw}/validate` | compile without saving |
| POST | `/v1/namespaces/{ns}/gateways/{gw}/publish` | freeze a revision and serve it (`pruneOldest` opt-in) |
| GET | `/v1/namespaces/{ns}/gateways/{gw}/revisions` | history |
| DELETE | `/v1/namespaces/{ns}/gateways/{gw}/revisions/{rev}` | delete a non-active revision |
| POST | `/v1/namespaces/{ns}/gateways/{gw}/rollback/{rev}` | serve an old revision |
| GET | `/v1/namespaces/{ns}/gateways/{gw}/snapshot` | the compiled artifact |
| POST | `/v1/namespaces/{ns}/gateways/{gw}/validate-upstream` | dial an endpoint (`host`, `port`) before publishing |
| GET/POST | `/v1/namespaces/{ns}/consumers` | list / create consumers |
| GET/PATCH | `/v1/namespaces/{ns}/consumers/{consumer}` | detail + credential prefixes + route access; patch owner/display fields |
| DELETE | `/v1/namespaces/{ns}/consumers/{consumer}` | delete a consumer and its keys (`?force=true` skips the reference check) |
| POST | `/v1/namespaces/{ns}/consumers/{consumer}/keys` | issue a key (shown once) |
| DELETE | `/v1/namespaces/{ns}/consumers/{consumer}/keys/{id}` | revoke a key |
| POST | `/v1/namespaces/{ns}/consumers/{consumer}/oauth-client` | provision a Keycloak client (secret shown once) |
| DELETE | `/v1/namespaces/{ns}/consumers/{consumer}/oauth-client` | delete the Keycloak client and revoke its tokens |
| GET/POST | `/v1/me/consumers` | list owned consumers + quota / create a consumer |
| GET/PATCH/DELETE | `/v1/me/consumers/{consumer}` | owned consumer detail / edit display metadata / delete it and its credentials |
| POST/DELETE | `/v1/me/consumers/{consumer}/keys[/{id}]` | issue / revoke an owned consumer's key |
| POST/DELETE | `/v1/me/consumers/{consumer}/oauth-client` | manage an owned consumer's Keycloak client |
| GET/POST | `/v1/namespaces/{ns}/catalog` | list / create API products |
| POST | `/v1/namespaces/{ns}/catalog/import-openapi` | import an OpenAPI 3 spec into draft routes and a draft product |
| GET | `/v1/namespaces/{ns}/catalog/{product}/openapi` | raw imported OpenAPI document |
| PUT | `/v1/namespaces/{ns}/catalog/{product}/openapi` | reimport a spec (draft or publish) |
| POST | `/v1/namespaces/{ns}/catalog/{product}/openapi/diff` | preview a reimport without writing |
| GET/PATCH/DELETE | `/v1/namespaces/{ns}/catalog/{product}` | product detail, publish/unlist, delete (`?force=true` cascades subscriptions) |
| GET | `/v1/namespaces/{ns}/subscriptions` | subscription queue (`phase`, `gateway`, `product`, `consumer`) |
| GET | `/v1/namespaces/{ns}/subscriptions/summary` | pending/approved/rejected/revoked/cancelled counts |
| POST | `/v1/namespaces/{ns}/subscriptions/{name}/approve\|reject\|revoke` | decide a request |
| GET | `/v1/me/catalog` | published + listed products (`?consumer=` adds your status) |
| GET | `/v1/me/catalog/{product}` | direct-link detail for any published product |
| GET | `/v1/me/catalog/{product}/openapi` | raw OpenAPI document for a published product |
| GET/POST | `/v1/me/subscriptions` | own subscriptions / request access |
| DELETE | `/v1/me/subscriptions/{name}` | cancel a pending or approved subscription |
| GET | `/v1/admin/users` | list Keycloak users, groups, quotas, and ownership (`offset`, `limit`, `q`) |
| GET | `/v1/admin/groups` | managed Keycloak groups |
| PATCH | `/v1/admin/users/{id}` | assign group, set/clear consumer limit, enable/disable |

Validation failures return `422` with every problem at once:

```json
{
  "error": {
    "code": "invalid_spec",
    "message": "the spec has validation errors",
    "details": {
      "errors": [
        { "path": "routes[0].upstream", "message": "route references unknown upstream `files`" }
      ]
    }
  }
}
```

`GET /v1/whoami` returns the caller's identity, which the portal uses to gate
buttons:

```json
{ "name": "publisher", "roles": ["publisher"], "mode": "token" }
```

### Publisher roles

| Role | Can |
| --- | --- |
| `consumer` | developer console: list and manage only consumers whose `ownerSub` matches the caller's `sub` |
| `viewer` | list, read gateways, revisions, snapshots |
| `editor` | everything a viewer can, plus save drafts and validate |
| `publisher` | everything an editor can, plus create gateways, publish and roll back, and manage consumers/keys |
| `admin` | everything a publisher can, plus Keycloak user/group administration; intended for the `/admins` group |

With Keycloak, `pingoway-developer` maps to `consumer`, `pingoway-publisher`
maps to `publisher`, and `pingoway-admin` maps to `admin`. A user in several
groups gets the union of their realm roles.

Tokens live in a JSON file (`PINGOWAY_TOKENS_FILE`), normally mounted from the
`control-plane` Secret:

```json
{
  "tokens": [
    { "token": "…", "name": "alice", "roles": ["publisher"] },
    { "token": "…", "name": "bob",   "roles": ["editor"] },
    { "token": "…", "name": "carol", "roles": ["viewer"] }
  ]
}
```

`PINGOWAY_PORTAL_TOKEN` still works for local development: one token, publisher
role. With neither configured the API is open (anonymous publisher). Mutating
requests emit `target: "audit"` events with actor, roles, gateway, revision and
hash, so `RUST_LOG=audit=info` gives a clean audit stream.

### Revision retention

Each gateway keeps a bounded revision history. The default is **5**, set with
`PINGOWAY_REVISION_LIMIT`; `0` means unlimited. A gateway can override it:

```yaml
spec:
  revisionLimit: 3
```

Publishing at the limit returns `409 revision_limit_reached` instead of
silently deleting history:

```json
{
  "error": {
    "code": "revision_limit_reached",
    "message": "revision limit 5 reached; retry with pruneOldest=true …",
    "details": {
      "limit": 5,
      "count": 5,
      "activeRevision": "edge-000005",
      "pruneCount": 1,
      "oldest": { "name": "edge-000001", "sequence": 1, "message": "…" }
    }
  }
}
```

The portal asks first. Confirming sends:

```json
{ "message": "…", "pruneOldest": true }
```

Automation that should not prompt must send `pruneOldest: true` explicitly;
the demo scripts do this.

Publishing then:

1. creates the new revision,
2. moves `activeRevision` to it,
3. deletes enough oldest non-active revisions to return to the limit.

The active revision is never deleted. A publisher can also delete any
non-active revision manually:

```http
DELETE /v1/namespaces/{ns}/gateways/{gw}/revisions/{rev}
```

Active revisions return `409 revision_active`.

Set a per-gateway limit:

```http
PATCH /v1/namespaces/{ns}/gateways/{gw}
{ "revisionLimit": 10 }
```

Use `{"clearRevisionLimit": true}` to fall back to the control-plane default.

```bash
./scripts/revision-limit-demo.sh
```

### Consumers and credentials

A `Consumer` is an application that calls published APIs. Credentials are never
stored in the gateway bundle:

- API keys look like `pk_live_<prefix>_<secret>` and are shown **once**.
- Only the SHA-256 hash and lookup prefix live in a labelled Secret.
- The control plane reads those secrets and includes hashes in the data-plane
  snapshot; plaintext never enters etcd or revision history.
- Adding or revoking a key produces a new snapshot without creating a revision.

Route them with `consumer_auth`:

```json
{
  "id": "partner-auth",
  "kind": "consumer_auth",
  "config": { "consumers": ["acme"], "methods": ["api_key"] }
}
```

```bash
./scripts/consumer-demo.sh   # create demo consumer + key, migrate the route, test 401/200
make consumer-demo
```

The portal’s **Consumers** tab creates consumers, issues/revokes keys, and shows
each key once. A consumer can carry an owner email, a description, and a
Keycloak `sub` for self-service login. The tab also lists which routes currently
allow the consumer, and warns when a new consumer has no route access yet —
creating a key does not authorize it on a route.

Deleting a consumer removes its credential Secrets, catalog subscriptions, and
the `Consumer` CR. It refuses with `409 consumer_in_use` when a `consumer_auth`
policy still lists the consumer; `?force=true` deletes anyway. Policies keep the
name so the removal stays visible in config history, and that consumer simply
stops authenticating.

```json
{
  "error": {
    "code": "consumer_in_use",
    "message": "consumer `acme` is referenced by 1 consumer_auth policy(ies); …",
    "details": {
      "references": [{ "gateway": "edge", "policyId": "partner-auth", "routes": ["example-api"] }]
    }
  }
}
```

`401` responses from the data plane carry a reason:

```json
{ "error": "invalid_api_key", "reason": "consumer_not_allowed" }
```

Reasons: `missing_key`, `malformed_key`, `unknown_key`,
`consumer_not_allowed`, `invalid_key`.

### Developer console

Consumers can sign in at `https://portal.pingoway.test/developer`. The console
uses a second Keycloak BFF client (`pingoway-consumers`) and a separate
encrypted cookie, and only shows consumers whose `spec.ownerSub` equals the
Keycloak `sub`.

The active view and selected consumer live in the URL, so reloads and shared
links keep their place:

```text
/developer?view=subscriptions&consumer=bob
/developer/catalog/{product}
/developer/catalog/{product}/docs
```

Publishers assign ownership in the Consumers tab (Owner subject) or via:

```bash
curl -sS -X PATCH \
  -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"ownerEmail":"bob@example.com","ownerSub":"<keycloak-sub>"}' \
  https://portal.pingoway.test/v1/namespaces/pingoway/consumers/knowyourlinux
```

The developer can then issue/revoke API keys and create/delete the OAuth2
client. `/v1/me` is the only consumer API; a consumer session receives `403` on
the publisher `/v1/namespaces/...` routes.

#### Self-service consumers

Developers can create their own consumers from the portal sidebar or API:

```bash
POST   /v1/me/consumers
{ "name": "my-app", "displayName": "My app", "description": "…" }

PATCH  /v1/me/consumers/my-app
{ "displayName": "My app v2", "description": "…" }

DELETE /v1/me/consumers/my-app
```

Ownership is always set from the Keycloak `sub`; clients cannot choose another
owner. Names are globally unique in the namespace and collisions return
`409 consumer_exists`. The consumer is labelled
`pingoway.dev/created-by=self-service` so publishers can tell it apart.

The default limit is **5 consumers per developer**, configurable with
`PINGOWAY_SELF_SERVICE_CONSUMER_LIMIT`. Per-user overrides live in Keycloak:

```text
Users → select user → Attributes
pingowayConsumerLimit = 10
```

- absent: use the control-plane default
- `0`: disable self-service creation for that user
- positive integer: custom limit

The control plane reads the attribute from the Keycloak Admin API on each
create, so changes do not require a new token. The setup scripts grant the
control-plane service account `view-users` and set the realm user profile to
`ADMIN_EDIT`, so only admins can change the attribute.

Quota responses:

```text
409 consumer_quota_exceeded    limit reached
403 self_service_disabled     per-user limit is 0
409 consumer_exists           name already taken
403 subject_required          static token, no Keycloak subject
503 quota_unavailable         Keycloak lookup failed
```

`GET /v1/me/consumers` returns the effective quota:

```json
{ "quota": { "limit": 5, "used": 2, "remaining": 3, "source": "default", "enabled": true } }
```

`source` is `user` when the Keycloak attribute supplied the limit.

```bash
./scripts/consumer-self-service-demo.sh
```

`scripts/bff-demo.sh` provisions the developer BFF client, the `/developers`
group and `pingoway-developer` realm role, and demo user `bob` / `bob`. The
consumer BFF is configured with `PINGOWAY_CONSUMER_BFF_*` variables (`ISSUER`,
`CLIENT_ID`, `CLIENT_SECRET`, `JWKS`, `TOKEN_ENDPOINT`, `REDIRECT_URL`,
`SESSION_KEY`, `COOKIE_NAME`, `TTL_SECS`, `SECURE`).

### API catalog and subscriptions

Publishers describe routes as **API products**. Developers browse the catalog,
request access with an owned consumer, and a publisher approves the request.
The gateway then enforces the approved grant on any `consumer_auth` policy that
sets `"subscriptions": true`.

```json
{
  "id": "catalog-auth",
  "kind": "consumer_auth",
  "config": { "methods": ["api_key", "oauth2"], "subscriptions": true }
}
```

Access is the union of the policy's explicit `consumers` list and approved
grants. A policy with `subscriptions: true` and no explicit consumers allows
only approved subscribers. Credentials and OAuth2 tokens are still required:
grants are authorization, not authentication.

Products live in the `ApiProduct` CR and subscriptions in `Subscription` CRs.
Two independent flags control a product:

- `state: draft | published` — only published products can be subscribed to and
  only published products produce grants.
- `listed: true | false` — controls developer-portal discovery. Unlisted
  products remain published and reachable by direct link
  (`/developer/catalog/{product}`); existing subscribers keep access.

Unlisted is a discoverability aid, **not** an authorization boundary. Product
names are guessable; approval is still required.

```bash
./scripts/subscription-demo.sh
```

The demo adds a subscription-gated route, publishes `weather-api`, requests it
as consumer `subscriber`, verifies `401` → approve → `200`, unlists/re-lists it,
then revokes and rejects to show the full lifecycle.

Publisher API:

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

Developer API:

```bash
GET  /v1/me/catalog?consumer=acme
GET  /v1/me/catalog/weather-api?consumer=acme
GET  /v1/me/subscriptions?consumer=acme
POST /v1/me/subscriptions  {"product":"weather-api","consumer":"acme","message":"…"}
DELETE /v1/me/subscriptions/sub-acme-weather-api
```

Lifecycle: `pending → approved | rejected`, `approved → revoked`, and
`pending|approved → cancelled` by the developer. A rejected, revoked, or
cancelled request can be resubmitted, which moves it back to `pending`.

**Reads are served from an in-memory catalog index**, not from an API-server
LIST per portal request. The controller refreshes the index from the
`ApiProduct` and `Subscription` watches (plus the periodic safety resync), and
writes update it optimistically. Pending queues, browsing, and direct links are
index queries with `limit`/`cursor` pagination.

Approval does not create a gateway revision. The controller recompiles grants
into the next snapshot; every data-plane replica rejects an older snapshot
sequence **or an older catalog/credential generation at the same sequence**, so
a revocation propagates without a publish step and cannot be rolled back by a
lagging control-plane replica. Grants are filtered to routes that exist in the
active revision.

### API versioning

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

The portal's product **Lifecycle** action edits `family`, `version`,
`deprecated`, `sunsetAt`, and `replacement`. Pre-release versions are hidden
behind a filter in the developer catalog.

#### Sample versioned APIs

`deploy/samples/versioning/` contains three OpenAPI documents; the idempotent
demo publishes them on the `edge` gateway:

```bash
make versioning-demo
```

| Product | Version | Path |
| --- | --- | --- |
| `greetings-v1` | `v1` stable, deprecated | `/v1/greetings` |
| `greetings-v2beta1` | `v2beta1` beta | `/v2beta1/greetings` |
| `greetings-v2` | `v2` stable | `/v2/greetings` |

The sample routes add `x-greetings-version`, so routing is visible even though
the nginx demo upstream returns 404 for these paths. The script also deprecates
v1 with a 2027-06-01 sunset and replacement `greetings-v2`, verifies that a new
subscription to v1 returns `409 product_deprecated`, and confirms v2 accepts
one. In the developer catalog, `greetings-v2beta1` is behind the pre-release
filter.

### OpenAPI import

Publishers can import an OpenAPI 3.x JSON or YAML document into a draft:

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

- parses `info`, `servers`, `externalDocs`, paths, methods, operation IDs, summaries, and tags;
- turns each path into an exact route: templates stay templates, literal paths match exactly;
- groups methods by path and gives each route an id derived from the path pattern;
- adds draft routes to the selected gateway;
- creates a draft `ApiProduct` with operation metadata;
- stores the raw document in a ConfigMap named `pingoway-openapi-<product>`;
- validates/compiles the generated bundle before saving.

It never publishes automatically. The publisher reviews the generated routes and
publishes the gateway revision and product explicitly.

#### Reimporting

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
  document or renaming a parameter (`{id}` → `{userId}`) keeps the route id and
  its grants.
- An identical document is a no-op: the response reports `unchanged: true` and
  nothing is written.
- `mode: "draft"` (default) updates the gateway draft and product metadata;
  `mode: "publish"` also creates a revision atomically.
- Routes that disappeared from the spec are reported as `orphaned` and kept.
  Send `"prune": true` to delete them instead.
- `breaking` lists removed operations, changed path matching, and host changes.
- `ifMatch` rejects the write with `409 draft_conflict` if another publisher
  changed the draft in the meantime.
- Product metadata exposes `openapiHash`, `openapiHost`, `openapiUpstream`,
  `openapiPolicies`, and `openapiRoutes` so later reimports and cleanup do not
  need to re-specify them.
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

The portal's **raw spec** action fetches the document with the current session,
so it works with both Keycloak and pasted-token auth, and offers copy, download,
and open-in-new-tab. Direct API responses carry a filename in
`Content-Disposition` and `Cache-Control: private, no-store`; `?download=1`
switches the disposition to `attachment`.

The portal includes an embedded **API reference** (Swagger UI) for imported
products. Developers switch to it from a product page, or open
`/developer/catalog/{product}/docs` directly. Publishers can preview the same
view from the Catalog tab before publishing. It is read-only: *Try it out* is
disabled because API keys are shown once and are not available to the docs page.
Raw spec links remain available.

Limitations:

- Whole-segment OpenAPI templates such as `/pets/{id}` become exact routes.
- Mixed segments such as `/files/{name}.json` fall back to their static prefix
  with a warning.
- Breaking-change detection works at the operation and route level; required
  parameters and schema changes are not compared yet.
- External `$ref` URLs are not resolved.
- Specs are capped at 512 KiB.
- There is no scheduled pull or Git webhook; call the reimport endpoint from CI
  or the portal.

### OAuth2 client credentials

Consumers can also authenticate machine-to-machine with Keycloak tokens.
Provisioning is done from the control plane:

```bash
curl -sS -X POST \
  -H "authorization: Bearer $TOKEN" \
  https://portal.pingoway.test/v1/namespaces/pingoway/consumers/acme/oauth-client
```

The response contains `clientId` and `clientSecret` once. Keycloak creates a
confidential client with service accounts enabled and an audience mapper for
`PINGOWAY_OAUTH_AUDIENCE` (default `pingoway-api`). The client id is stored on
the `Consumer`; the secret stays in Keycloak.

```bash
./scripts/oauth-demo.sh   # enables oauth2 for demo, provisions a client, calls the API

TOKEN=$(curl -s -X POST https://api.pingoway.test/token \
  -d grant_type=client_credentials \
  -d client_id=pingoway-consumer-acme \
  -d client_secret="$CLIENT_SECRET" | jq -r .access_token)

curl -H "authorization: Bearer $TOKEN" https://api.pingoway.test/
```

`api.pingoway.test/token` is an ingress alias for Keycloak's token endpoint
(`deploy/optional/gateway.yaml`, HTTPRoute `api-token`). It rewrites the path and
Host, so the token issuer stays `https://keycloak.pingoway.test/realms/pingoway`.
The full Keycloak URL keeps working, and OIDC discovery still points at Keycloak.
`/token` is reserved on the API host.

A route opts in per consumer:

```json
{
  "id": "partner-auth",
  "kind": "consumer_auth",
  "config": {
    "methods": ["api_key", "oauth2"],
    "consumers": ["acme"],
    "scopes": ["read"]
  }
}
```

The data plane validates the JWT against a shared JWKS cache (same refresh and
offline behaviour as publisher OIDC), maps `azp` to the consumer, and enforces
`scopes`. `api_key` and `oauth2` may be enabled together or separately.

Provisioning requires a Keycloak admin client. `scripts/bff-demo.sh` creates
`pingoway-control-plane` with `manage-clients` on the `realm-management` client,
assigns the `kc-admin-api` client scope (required by Keycloak 26.8+), and creates
the `pingoway-api` audience scope. It then sets:

| Variable | Meaning |
| --- | --- |
| `PINGOWAY_KEYCLOAK_URL` | in-cluster Keycloak base URL |
| `PINGOWAY_KEYCLOAK_REALM` | realm, default `pingoway` |
| `PINGOWAY_KEYCLOAK_CLIENT_ID` / `_SECRET` | admin service account |
| `PINGOWAY_OAUTH_ISSUER` | public issuer for consumer tokens |
| `PINGOWAY_OAUTH_JWKS` | JWKS URL reachable from data planes |
| `PINGOWAY_OAUTH_AUDIENCE` | accepted audience, default `pingoway-api` |
| `PINGOWAY_OAUTH_CLIENT_SCOPE` | Keycloak client scope that adds the audience, default same as audience |
| `PINGOWAY_OAUTH_TOKEN_ENDPOINT` | endpoint returned to consumers, default `{issuer}/protocol/openid-connect/token`; the demo sets `https://api.pingoway.test/token` |

The legacy `api_key` policy (inline plaintext keys) remains for
compatibility and is deprecated.

### OIDC

Set `PINGOWAY_OIDC_ISSUER`, `PINGOWAY_OIDC_AUDIENCE` and `PINGOWAY_OIDC_JWKS`
together to accept OIDC ID tokens in addition to static tokens:

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_OIDC_ISSUER` | — | expected `iss` |
| `PINGOWAY_OIDC_AUDIENCE` | — | expected `aud` (client id) |
| `PINGOWAY_OIDC_JWKS` | — | JWKS file path or http(s) URL (`..._JWKS_FILE` also accepted) |
| `PINGOWAY_OIDC_ROLES_CLAIM` | `groups` | dot path, e.g. `realm_access.roles` |
| `PINGOWAY_OIDC_NAME_CLAIM` | `preferred_username` | falls back to `sub` |
| `PINGOWAY_OIDC_ROLE_PREFIX` | `pingoway-` | accept `pingoway-publisher` or `publisher` |

Only asymmetric algorithms are accepted (RS256/384/512, ES256/384); `exp`, `iss`
and `aud` are required, with 30s leeway. The JWKS is refreshed in the
background, so key rotation does not require a restart.

### Identity provider resilience

The control plane never fails startup because Keycloak is unavailable.

- The last good JWKS is kept in memory and in a ConfigMap
  (`control-plane-jwks-<hash>`) in the control-plane namespace.
- A background task refreshes it every 5 minutes. Failures keep the previous
  keys and retry with `5s → 10s → 20s → 40s → 60s` backoff.
- If the first fetch fails and there is no cache, the API still starts; OIDC
  requests fail closed until a refresh succeeds.
- `/readyz` returns `200` with `status: degraded` while keys are stale or
  missing. Static tokens, existing sessions, and the last published snapshot
  keep working. Set `PINGOWAY_REQUIRE_JWKS=true` to return `503` instead when a
  configured JWKS has no keys.
- `/v1/status` shows refresh timestamps, the last error, and the cache source.

| Variable | Default | Meaning |
| --- | --- | --- |
| `PINGOWAY_JWKS_REFRESH_SECS` | `300` | normal refresh interval |
| `PINGOWAY_JWKS_RETRY_MAX_SECS` | `60` | retry backoff cap |
| `PINGOWAY_JWKS_TIMEOUT_SECS` | `5` | per-fetch timeout |
| `PINGOWAY_JWKS_CACHE` | `configmap` | `configmap` or `none` |
| `PINGOWAY_REQUIRE_JWKS` | `false` | strict readiness when keys are missing |

`scripts/oidc-demo.sh` generates a throwaway key and token to exercise the path
without an IdP:

```bash
./scripts/oidc-demo.sh            # prints whoami and a JWT to paste in the portal
PUBLISH=1 ./scripts/oidc-demo.sh  # also publish with the JWT
```

### Keycloak

Keycloak runs under the **Keycloak Operator**, backed by a
**CloudNativePG** PostgreSQL cluster:

- 2 Keycloak replicas, `keycloak-service:8080` internally
- 3 PostgreSQL instances managed by CNPG
- public issuer `https://keycloak.pingoway.test`; Envoy terminates TLS
- realm `pingoway` with demo users `alice` (publisher), `bob` (developer), and
  `carol` (admin)
- JWKS and token endpoints remain reachable from the control plane

Install the operators once:

```bash
./scripts/install-keycloak-operators.sh
```

Then configure the realm and point the control plane at it:

```bash
./scripts/keycloak-demo.sh            # prints whoami and a token
PUBLISH=1 ./scripts/keycloak-demo.sh  # also publish as alice
```

`scripts/bff-demo.sh` calls `keycloak-demo.sh` automatically on a fresh cluster.
The admin bootstrap credentials are in the `keycloak-admin` Secret; the database
credentials and service endpoints are generated by CNPG (`keycloak-db-app`,
`keycloak-db-rw`).

`deploy/optional/keycloak.yaml` contains the `Cluster` and `Keycloak` resources.
The old single-pod H2 deployment is gone. With one kind node the three CNPG
instances are co-located for testing; production should use node anti-affinity
and object-store backups.

#### Users, groups, and self-registration

Keycloak groups are the assignment surface; realm roles are the application
contract. `scripts/keycloak-demo.sh` creates this mapping:

| Group | Realm role | Capability |
| --- | --- | --- |
| `/admins` | `pingoway-admin` | user administration, plus all publisher capabilities |
| `/publishers` | `pingoway-publisher` | publish gateways, manage catalog and subscriptions |
| `/developers` | `pingoway-developer` | developer console, owned consumers, catalog subscriptions |
| `/pending` | — | registered but not approved |

Users can belong to several groups; realm roles are the union, and tokens still
carry `realm_access.roles`. `pingoway-developer` maps to the control plane's
`consumer` role; the legacy `pingoway-consumer` role is still accepted.

Self-registration is enabled in the demo realm:

```text
registrationAllowed          = true
registrationEmailAsUsername  = true
verifyEmail                  = false   # demo only; use SMTP in production
defaultGroups                = ["/pending"]
```

A new account therefore lands in `/pending` and must be approved before it can
use the developer workspace. To grant developer access immediately instead:

```bash
DEFAULT_GROUP=/developers ./scripts/keycloak-demo.sh
```

Pending users can sign in, but the portal shows an approval screen instead of
the developer workspace.

Administrators manage membership in the Keycloak console:

```text
https://keycloak.pingoway.test/admin/pingoway/console
carol / carol
```

The `/admins` group has only `view-users`, `query-users`, `manage-users`,
`view-realm`, and `query-groups` on the `realm-management` client. It is not a
realm superuser. The bootstrap `admin` / `admin` account remains the break-glass
credential in the master realm.

The realm user profile uses `unmanagedAttributePolicy=ADMIN_EDIT`, so the
`pingowayConsumerLimit` attribute is visible and editable to admins but not
editable from the user account console. The control-plane service account also
has `view-users`, which lets it read that attribute for self-service quotas.

Roles are baked into tokens and the BFF session. After an admin changes a
user's group, the user clicks **Refresh permissions** in the portal (or signs
out and back in) to obtain a new token. The portal shows this action on the
approval screen and in the header.

Production should enable SMTP + email verification, require OTP for `/admins`,
and keep registration invitation-only if the portal is not public.

#### Pingoway admin console

Administrators can manage users without opening the Keycloak console:

```text
https://portal.pingoway.test/admin
carol / carol
```

The page lists Keycloak users with their managed group, enabled state, owned
consumers, and effective consumer limit. It can:

- move a user between `/pending`, `/developers`, `/publishers`, and `/admins`
- set a per-user `pingowayConsumerLimit`, or clear it to use the default
- disable or enable an account
- search by username or email

Role changes still require the user to click **Refresh permissions** or sign in
again. Consumer-limit changes apply immediately because the control plane reads
the Keycloak attribute at creation time.

The admin page uses a dedicated Keycloak service account, separate from the
OAuth-client provisioner:

| Variable | Purpose |
| --- | --- |
| `PINGOWAY_KEYCLOAK_USER_ADMIN_URL` | Keycloak base URL; falls back to `PINGOWAY_KEYCLOAK_URL` |
| `PINGOWAY_KEYCLOAK_USER_ADMIN_REALM` | realm; falls back to `PINGOWAY_KEYCLOAK_REALM` |
| `PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_ID` | `pingoway-user-admin` |
| `PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_SECRET` | service-account secret |

`scripts/bff-demo.sh` creates that client and grants only `manage-users`,
`view-users`, `query-users`, `view-realm`, and `query-groups`. If the variables
are missing, `/v1/admin` returns `503 admin_not_configured`; the rest of the
control plane keeps working.

The admin console uses the publisher BFF session. Static bearer tokens with the
`admin` role can call the `/v1/admin` API, but the browser page itself requires
browser login.

### Browser login (BFF)

`scripts/bff-demo.sh` turns the portal's paste-token field into Keycloak login:

- confidential client `pingoway-publishers` with authorization code + PKCE
- realm-role mapper into the ID token
- encrypted HttpOnly session cookie plus a CSRF token for mutations
- separate browser-facing issuer and in-cluster JWKS/token endpoint

```bash
./scripts/bff-demo.sh
# open https://portal.pingoway.test and sign in as alice / alice
# developer console: /developer (bob / bob)
# Keycloak admin console: /admin/pingoway/console (carol / carol)
```

The login page also offers self-registration. New accounts land in the
`/pending` group by default and must be approved in the Pingoway admin console;
see the group section above.

The flow is verifiable without a browser:

```bash
./scripts/ingress-smoke.sh   # bff-smoke.sh is a compatibility alias
# drives Keycloak's login form, completes the exchange, publishes via session
```

The portal calls the API with the session cookie; publishing still requires the
`publisher` role. Bearer tokens remain supported for automation, and the portal
offers "Use a token instead" as a fallback. The redirect URI is derived from the
request origin (allowlisted), so `localhost` and `127.0.0.1` both work; Keycloak
must have the matching callback registered.

If login lands back on the callback URL with a connection error, the port-forward
died (usually because a pod rolled) — restart `./scripts/kind-forward.sh`.
Callback failures otherwise redirect to the portal with a `login_error` message. Relevant settings:

| Variable | Meaning |
| --- | --- |
| `PINGOWAY_BFF_ISSUER` | issuer the browser sees (token `iss`) |
| `PINGOWAY_BFF_CLIENT_ID` / `_SECRET` | confidential client |
| `PINGOWAY_BFF_JWKS` | in-cluster JWKS URL |
| `PINGOWAY_BFF_TOKEN_ENDPOINT` | in-cluster code-exchange endpoint |
| `PINGOWAY_BFF_REDIRECT_URL` | external `.../auth/callback` |
| `PINGOWAY_BFF_END_SESSION_ENDPOINT` | Keycloak logout endpoint; defaults to `{issuer}/protocol/openid-connect/logout` |
| `PINGOWAY_BFF_LOGOUT_REDIRECT_URL` | where Keycloak returns after logout; defaults to the portal origin |
| `PINGOWAY_BFF_SESSION_KEY` | ≥64 bytes hex; cookie encryption |
| `PINGOWAY_BFF_TTL_SECS` / `_SECURE` | session lifetime / Secure cookie |

Sign-out clears the local encrypted session cookie and then redirects the
browser to Keycloak's RP-initiated logout endpoint with the ID token as
`id_token_hint`, so the Keycloak SSO session is terminated too. The ID token is
kept inside the encrypted session cookie; it is never exposed to the portal.
`scripts/bff-demo.sh` registers the portal root as a valid logout redirect and
sets `post.logout.redirect.uris=+`.

## Bundle reference

### Route

| Field | Notes |
| --- | --- |
| `id` | unique; used in metrics and errors |
| `host` | exact host, port stripped; omit to match any host |
| `pathPrefix` | prefix by default; whole `{name}` segments make it an exact template |
| `exact` | match a no-parameter path exactly instead of as a prefix |
| `methods` | empty means any |
| `priority` | tie-breaker after path specificity |
| `upstream` | upstream id |
| `stripPrefix` | remove the prefix before forwarding |
| `policies` | policy ids |
| `timeoutMs` | compiled today; enforcement is on the roadmap |

Matching is specificity-aware:

1. exact host before wildcard host;
2. literal segments before parameter segments before prefix wildcards;
3. longer matching patterns;
4. higher `priority`;
5. route id for deterministic ties.

Examples:

```json
{ "id": "user",    "pathPrefix": "/v1/users/{id}", "upstream": "app" }
{ "id": "me",      "pathPrefix": "/v1/users/me",   "exact": true, "upstream": "app" }
{ "id": "users",   "pathPrefix": "/v1/users",      "upstream": "app" }
```

`/v1/users/me` selects `me`, `/v1/users/42` selects `user`, and `/v1/users`
selects `users`. Parameters are whole segments only; mixed segments such as
`/files/{name}.json` are rejected. `stripPrefix` strips the static prefix before
the first parameter.

### Policy config

```json
{ "id": "keys",  "kind": "api_key",         "config": { "header": "x-api-key", "keys": ["k_live_abc"] } }
{ "id": "auth",  "kind": "consumer_auth",   "config": { "methods": ["api_key", "oauth2"], "subscriptions": true } }
{ "id": "burst", "kind": "rate_limit",      "config": { "rps": 50 } }
{ "id": "cors",  "kind": "cors",            "config": { "allowOrigin": "https://app.example.com" } }
{ "id": "brand", "kind": "header_transform", "config": { "requestSet": {}, "responseSet": { "x-served-by": "pingoway" } } }
```

## Failure behaviour

| Failure | What happens |
| --- | --- |
| Control plane down | Data planes keep serving; they retry the stream with capped backoff |
| Data plane restarted | Restores the last snapshot from `/var/lib/pingoway/<gateway>.json` |
| Control plane restarted | Recompiles every active revision from CRDs and repopulates the stream |
| Keycloak / JWKS unavailable | Control plane starts, keeps the last keys from its ConfigMap, `/readyz` reports `degraded`, and refresh retries with backoff |
| Bad draft | Rejected with `422`; nothing is persisted or distributed |
| Bad active revision | Status flips to `Invalid`; the previously distributed snapshot is untouched |
| Schema mismatch | Data plane refuses the payload and keeps its current snapshot |

## Observability

```bash
curl -s localhost:9090/metrics | grep pingoway_requests_total
kubectl get gw -n pingoway
kubectl get rev -n pingoway
```

Every response carries `x-pingoway-snapshot`, which is the cheapest way to confirm
which config served a request. Counters are per instance; fleet aggregation is
Prometheus's job.

## Tests

```bash
cargo test -p gateway-config   # compiler: validation, ordering, hashing
cargo test -p gateway-jwks     # cache refresh, persistence, backoff
cargo test -p data-plane       # routing, path rewrite, limiter, disk restore, OAuth2
cargo test -p control-plane    # settings, token compare, catalog index, summaries, Keycloak client
```

The compiler tests are the important ones: they pin down ordering and hash
determinism, which the publish/rollback story depends on.

With the control plane, data plane and a local upstream running, the full loop
is one script:

```bash
./scripts/smoke.sh
```

## Security posture

This is a working vertical slice, not a hardened deployment.

- Publisher access uses bearer tokens mapped to viewer/editor/publisher roles in
  `PINGOWAY_TOKENS_FILE`. Replace the static token file with OIDC ID-token
  validation (mapping claims to the same roles) before exposing it widely.
- The distribution stream is plaintext by default. TLS and client-certificate
  verification are available for cross-cluster use; see
  [Cross-cluster distribution](#cross-cluster-distribution).
- CORS is wide open for the Vite dev server. Restrict it in production.
- Certs and secrets never enter the bundle; they belong in `Secret`s.
- The data plane runs with `automountServiceAccountToken: false`.

### Cross-cluster distribution

The data plane can run in a different cluster from the control plane. It needs
no Kubernetes credentials: it opens one outbound gRPC watch stream, caches the
last snapshot on disk, and reconnects with backoff while continuing to serve.

Control plane:

| Variable | Meaning |
| --- | --- |
| `PINGOWAY_GRPC_TLS_CERT` / `PINGOWAY_GRPC_TLS_KEY` | server identity; both enable TLS |
| `PINGOWAY_GRPC_TLS_CLIENT_CA` | require and verify data-plane client certificates |
| `PINGOWAY_GRPC_ALLOWED_CLIENT_FINGERPRINTS` | optional comma-separated SHA-256 pins of allowed client certificates |

Data plane:

| Variable | Meaning |
| --- | --- |
| `PINGOWAY_CONTROL_PLANE` | `https://…:50051` for a TLS/mTLS stream |
| `PINGOWAY_CONTROL_PLANE_CA` | CA used to verify the control plane |
| `PINGOWAY_CONTROL_PLANE_CERT` / `_KEY` | client certificate presented to the control plane |
| `PINGOWAY_CONTROL_PLANE_DOMAIN` | SNI/verification name when the endpoint is an IP or alias |

`make mtls-demo` generates a local CA, server certificate, and data-plane
client certificate, patches both deployments (`deploy/mtls/`), pins the client
fingerprint, and verifies the handshake. The deployment stays on mTLS; re-run
`make kind-up` for the plaintext default.

For a real multi-cluster deployment:

- expose the control-plane gRPC port through an L4 internal load balancer,
  PrivateLink, or a private overlay; do not expose plaintext `:50051`;
- allow data-plane egress to the control plane, the JWKS endpoint, upstreams,
  and DNS;
- upstream hostnames must resolve from every data-plane cluster, or run a
  separate `Gateway` per cluster with cluster-local upstreams;
- issue one client certificate per data-plane cluster and keep the fingerprint
  allowlist current;
- upgrade the control plane and data planes together when the snapshot schema
  changes; a data plane holds its last-known-good snapshot while disconnected.

The watch stream carries hashed credentials and catalog grants. Protect it with
mTLS and network policy, and do not terminate TLS at a shared proxy that strips
client certificates.

## Known limitations

- `least_conn` is accepted by the compiler but the data plane still balances
  round-robin.
- Rate limits are per data plane instance, not fleet-global.
- Consumer self-service uses `Consumer.spec.ownerSub`; a publisher must assign the
  Keycloak subject before the developer sees the consumer.
- The legacy inline `api_key` policy still exists for compatibility; use
  `consumer_auth` for new routes.
- Credentials are part of the snapshot hash but not of a revision, so adding or
  revoking a key changes the served snapshot without creating a revision.
- Per-route `timeoutMs` is compiled but not enforced.
- Path parameters are whole-segment only; no partial-segment, regex, or catch-all
  parameters.
- Exact-host and path matching only; no wildcard hosts or header/query matching.
- Snapshot payload is canonical JSON. That is deliberate for one source of truth;
  swap in protobuf when size or CPU warrants it.
- Upstream DNS is resolved per request (Pingora's `HttpPeer::new` path). Fine for
  a demo, but production needs a service-discovery integration or a DNS cache.
- The control plane runs two active-active replicas. Each watches and compiles
  independently; a `coordination.k8s.io/v1` Lease elects one replica to write
  gateway status. Data planes reject a snapshot with a lower `sequence`, so a
  reconnect to a lagging replica cannot roll traffic back.
- The HA guarantee is only as good as the node topology. The demo kind cluster
  has one node, so both replicas can be lost together; production needs
  multiple nodes and a stricter topology spread/anti-affinity policy.
- `/readyz` returns `503 starting` until the first successful reconcile, so a
  new replica does not receive data-plane streams with an empty registry.
- The demo kind cluster runs Keycloak and CNPG on one node, so it does not
  provide node-level HA even though both are replicated. Production needs
  multiple nodes, anti-affinity, and CNPG object-store backups.
- The control-plane watches Gateway, ConfigRevision, Consumer, ApiProduct,
  Subscription and credential Secrets. `PINGOWAY_RECONCILE_SECS` (default 300)
  is only the safety resync; `/v1/status` reports last reconcile duration,
  trigger and error.
- Catalog reads come from a per-replica in-memory index, so a change is visible
  after the watch event rather than transactionally. Subscription counts and
  browsing are eventually consistent; approval and revocation apply on the next
  snapshot.
- Catalog grants are authorization only. The consumer still needs a live API
  key or OAuth2 client mapping; deleting a consumer removes both halves.
- Data planes in separate clusters need reachable JWKS and upstream endpoints;
  there is no per-cluster upstream overlay. Fleet acks are logged, not
  persisted, so there is no cross-cluster node inventory yet.

## Roadmap

1. Per-gateway authorization and persisted fleet status for multi-cluster data planes.
2. Path trie, wildcard hosts, partial-segment parameters, and header/query matchers.
3. Schema-level OpenAPI diffing.
4. Fleet-global quotas (Redis) and circuit breaking.
5. Per-route timeouts, retries, and real `least_conn`.
6. Helm chart and a GitOps-friendly `kubectl apply` path (CRDs already support
   it; the portal is not the only authoring surface).
