# Getting started

Run Pingoway as three bare processes against a kind cluster. This is the fastest
loop for working on the Rust crates; for the one-script cluster deployment, see
[Deploying](./deploying.md).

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

The portal expects Node 26 or newer (see `portal/.nvmrc`).

## 1. Cluster and CRDs

```bash
kind create cluster --name pingoway
kubectl apply -f deploy/crds/
kubectl get crd | grep gateway.pingoway.dev
```

## 2. Control plane

It uses your kubeconfig, reconciles `default`, and requires a bearer token:

```bash
PINGOWAY_NAMESPACE=default PINGOWAY_PORTAL_TOKEN=dev cargo run -p control-plane
```

## 3. Create and publish a gateway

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

## 4. Data plane

```bash
PINGOWAY_CONTROL_PLANE=http://127.0.0.1:50051 \
PINGOWAY_GATEWAY=edge \
PINGOWAY_STATE_DIR=$PWD/data \
cargo run -p data-plane
```

## 5. Send a request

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

Roll back to the first revision by name (`edge-000001`). Rollback is
roll-forward: the old bundle is published as a new revision, and the response
names it.

```bash
curl -sS -X POST localhost:8080/v1/namespaces/default/gateways/edge/rollback/edge-000001 \
  -H 'authorization: Bearer dev'
```

## 6. Portal

```bash
cd portal
# Node 26 or newer; .nvmrc pins the expected line.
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
  -t ghcr.io/naingyeminn/pingoway-portal:1.0.5 portal/
```

## Next steps

- [Publisher API](./api.md) — endpoints, roles, revisions.
- [Consumers](./consumers.md) — API keys and OAuth2 clients.
- [Catalog](./catalog.md) — products, subscriptions, versioning.
- [Configuration](./configuration.md) — route and policy reference.
