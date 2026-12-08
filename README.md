# Pingoway

[![ci](https://github.com/naingyeminn/Pingoway/actions/workflows/ci.yml/badge.svg)](https://github.com/naingyeminn/Pingoway/actions/workflows/ci.yml)

Pingoway is a programmable API gateway: a Rust control plane with a publisher
portal, and a [Pingora](https://github.com/cloudflare/pingora) data plane.

```mermaid
flowchart LR
  publisher["Publisher"]
  developer["Developer / consumer"]

  portal["React portal"]
  publisher -->|"browser login"| portal
  developer -->|"developer console"| portal

  subgraph iam["Keycloak (IAM)"]
    kc["OIDC / OAuth2<br/>realm · clients · groups"]
  end

  subgraph cp["Control plane (axum)"]
    api["Publisher API"]
    ctrl["Reconcile loop"]
    comp["Snapshot compiler"]
    dist["gRPC distributor"]
    api --> ctrl --> comp --> dist
  end

  subgraph etcd["kube-apiserver + etcd"]
    gw["Gateway CR"]
    rev["ConfigRevision CRs"]
    consumer["Consumer CRs"]
  end

  subgraph fleet["Pingora data plane"]
    p1["pod"]
    p2["pod"]
  end

  portal -->|"HTTPS /v1 · /auth"| api
  portal -->|"/iam proxy"| kc
  api -->|"OIDC JWKS · Admin API"| kc
  developer -->|"client credentials<br/>(/token)"| kc
  developer -->|"API key / OAuth2 JWT"| p1
  ctrl <-->|"CRDs"| etcd
  dist -->|"watch stream"| p1
  dist -->|"watch stream"| p2
  p1 -.->|"JWKS for consumer OAuth2"| kc
  p1 -.->|"acks + metrics scrape"| api
```

Keycloak is the IAM: OIDC for the publisher, developer, and admin consoles,
OAuth2 client credentials for consumers, and the admin API for provisioning.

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

## How it works

- **Control plane** (`axum`): publisher API, a Kubernetes controller that
  reconciles the CRDs, the snapshot compiler, and the gRPC distributor.
- **Data plane** (`Pingora`): one outbound watch stream (or a signed snapshot
  file in disconnected mode), an `ArcSwap` snapshot, per-instance rate limiting,
  and a last-known-good snapshot on disk.
- **Portal** (Vite + React): draft editing, validation, publish and rollback,
  catalog and consumer management, plus the developer console.

A configuration change moves through five steps:

1. **Draft** — the portal or API writes routes, upstreams, and policies to the
   `Gateway` CR.
2. **Validate** — the compiler checks references, ordering, and constraints and
   returns every error at once (`422`).
3. **Publish** — the bundle is frozen into an immutable `ConfigRevision` and
   `activeRevision` moves atomically.
4. **Distribute** — the control plane compiles a content-addressed snapshot and
   streams it to every data plane over gRPC.
5. **Roll back** — moving `activeRevision` to an older revision re-publishes it
   without re-applying anything.

## Deployment modes

| Mode | How config reaches the data plane |
| --- | --- |
| **Connected** (default) | Kubernetes CRDs → control-plane compiler → gRPC watch stream |
| **Disconnected** | CI or a bastion compiles a signed snapshot with `pgwctl`; the data plane verifies the signature and watches the file. No control plane, Kubernetes, or CRD access at runtime. |

Disconnected planes still enforce consumer auth: the snapshot carries the
issuer, JWKS, and consumer client mappings, so OAuth2 tokens are validated
locally and `/token` is proxied when a token endpoint is configured. See
[Disconnected data planes](./docs/disconnected.md).

## Portal

One origin serves three consoles: the publisher workspace, the developer
console, and the admin console. The screenshots below come from the demo stack
(`alice` publisher, `bob` developer, `carol` admin).

<table>
  <tr>
    <td width="50%" align="center">
      <a href="docs/images/portal/publisher-routes.webp"><img src="docs/images/portal/publisher-routes.webp" alt="Publisher console: gateway routes and revision history" width="460"></a><br>
      <sub>Publisher · routes and revisions</sub>
    </td>
    <td width="50%" align="center">
      <a href="docs/images/portal/publisher-upstreams.webp"><img src="docs/images/portal/publisher-upstreams.webp" alt="Publisher console: upstreams and load balancing" width="460"></a><br>
      <sub>Publisher · upstreams</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <a href="docs/images/portal/publisher-policies.webp"><img src="docs/images/portal/publisher-policies.webp" alt="Publisher console: consumer-auth policy" width="460"></a><br>
      <sub>Publisher · policies</sub>
    </td>
    <td width="50%" align="center">
      <a href="docs/images/portal/publisher-consumers.webp"><img src="docs/images/portal/publisher-consumers.webp" alt="Publisher console: consumers, API keys, and OAuth2 clients" width="460"></a><br>
      <sub>Publisher · consumers and credentials</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <a href="docs/images/portal/publisher-catalog.webp"><img src="docs/images/portal/publisher-catalog.webp" alt="Publisher console: API catalog and products" width="460"></a><br>
      <sub>Publisher · catalog</sub>
    </td>
    <td width="50%" align="center">
      <a href="docs/images/portal/publisher-subscriptions.webp"><img src="docs/images/portal/publisher-subscriptions.webp" alt="Publisher console: subscription approvals" width="460"></a><br>
      <sub>Publisher · subscriptions</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <a href="docs/images/portal/developer-console.webp"><img src="docs/images/portal/developer-console.webp" alt="Developer console: consumer credentials and API keys" width="460"></a><br>
      <sub>Developer · credentials</sub>
    </td>
    <td width="50%" align="center">
      <a href="docs/images/portal/developer-catalog.webp"><img src="docs/images/portal/developer-catalog.webp" alt="Developer console: API catalog" width="460"></a><br>
      <sub>Developer · API catalog</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <a href="docs/images/portal/developer-subscriptions.webp"><img src="docs/images/portal/developer-subscriptions.webp" alt="Developer console: my subscriptions" width="460"></a><br>
      <sub>Developer · my subscriptions</sub>
    </td>
    <td width="50%" align="center">
      <a href="docs/images/portal/admin-console.webp"><img src="docs/images/portal/admin-console.webp" alt="Admin console: users, groups, and consumer limits" width="460"></a><br>
      <sub>Admin · users and groups</sub>
    </td>
  </tr>
</table>

## Repository layout

```
crates/gateway-config/   # the contract: SpecBundle, CompiledSnapshot, compile()
crates/gateway-proto/    # distribution.proto -> tonic client/server
crates/gateway-jwks/     # JWKS fetch, cache, refresh, and on-disk persistence
crates/control-plane/    # axum publisher API, CRD controller, gRPC distributor
crates/data-plane/       # Pingora proxy, ArcSwap snapshot, watch client
crates/portal-server/    # portal static server and same-origin API proxy
proto/distribution.proto
deploy/crds/             # Gateway, ConfigRevision, Consumer, ApiProduct, Subscription
deploy/base/             # namespace, RBAC, control-plane, data-plane, portal, demo app
deploy/overlays/         # PoC and hardened prod kustomize overlays
deploy/mtls/             # patches that switch distribution to mTLS
deploy/keycloak/         # Keycloak demo and non-HA production profiles
deploy/helm/             # Helm charts for control-plane, data-plane, Keycloak, ingress, stack
deploy/optional/         # ServiceMonitor, Gateway API ingress
deploy/samples/          # example gateways and versioned OpenAPI documents
portal/                  # Vite + React publisher portal and developer console
scripts/                 # kind deploy, demos, smoke tests, TLS and mTLS helpers
docs/                    # topic guides (see below)
```

## Prerequisites

- Rust **1.95+** (`kube 5.2` MSRV; Pingora's is lower)
- `protoc` (proto codegen)
- `cmake` (transitive native dependency: `libz-ng-sys`)
- OpenSSL development headers (`libssl-dev` / `openssl`)
- Node 22+ for the portal
- `kubectl` and a cluster (kind is enough)

Install commands are in
[Getting started](./docs/getting-started.md#prerequisites).

## Quickstart

One script builds the images, loads them into a kind cluster, applies the CRDs
and workloads, publishes the sample gateway, and verifies traffic:

```bash
./scripts/kind-deploy.sh     # or: make kind-up
```

It creates a cluster named `pingoway`, deploys into the `pingoway` namespace with
a bundled nginx demo backend, creates consumer `demo`, issues an API key, and
checks that the gateway returns `401` without a key and `200` with it. It also
installs MetalLB in L2 mode, so the data-plane `LoadBalancer` service gets a real
address on the kind Docker network.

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

Helm charts are available under [`deploy/helm`](./deploy/helm/README.md) for the
control plane, data plane, Keycloak, ingress, and the single-cluster stack. The
umbrella chart accepts a custom domain:

```bash
make helm-deps
helm upgrade --install pingoway deploy/helm/pingoway-stack \
  -n pingoway --create-namespace \
  -f deploy/helm/pingoway-stack/values-kind.yaml \
  --set global.domain=example.test
```

For the bare-process development loop, see
[Getting started](./docs/getting-started.md).

## Documentation

| Guide | Covers |
| --- | --- |
| [Getting started](./docs/getting-started.md) | Prerequisites, running the control plane, data plane, and portal locally |
| [Deploying](./docs/deploying.md) | kind, MetalLB, Gateway API ingress with TLS, images, troubleshooting |
| [Manual deployment](./docs/manual-deployment.md) | PoC and hardened prod kustomize overlays, Secrets, mTLS, upgrades |
| [Publisher API](./docs/api.md) | Endpoints, roles, revision retention, error format |
| [Consumers](./docs/consumers.md) | API keys, `consumer_auth`, OAuth2 clients, developer console, self-service |
| [Catalog](./docs/catalog.md) | API products, subscriptions, versioning, OpenAPI import |
| [Identity](./docs/identity.md) | OIDC, Keycloak, groups, admin console, browser login, JWKS resilience |
| [Disconnected data planes](./docs/disconnected.md) | Signed snapshots, `pgwctl`, offline deployment, `/token` proxy, optional listener TLS |
| [Configuration](./docs/configuration.md) | Bundle schema (routes, policies) and every environment variable |
| [Operations](./docs/operations.md) | Failure behaviour, observability, tests, cross-cluster distribution |
| [Security](./docs/security.md) | Security posture, known limitations, roadmap |

## Contributing

[`AGENTS.md`](./AGENTS.md) is the task-to-file map, the verification gates, and
the environment traps — written for coding agents, useful to humans. Deep
operational notes (kind, Keycloak imports, CI workflows) live in
[`AGENT-NOTES.md`](./AGENT-NOTES.md). One branch per change, conventional commit
subjects, `make verify` before merging.

## Status

Pingoway is a working vertical slice, not a hardened deployment. See
[Security](./docs/security.md) for the assumptions and limits.
