# Deploying

The [README Quickstart](../README.md#quickstart) covers the one-script kind
deploy and local access. This guide covers the pieces around it.

## What the script deploys

`./scripts/kind-deploy.sh` (or `make kind-up`) builds the images, loads them into
a kind cluster, applies the CRDs and workloads, publishes the sample gateway, and
verifies traffic.

It creates a cluster named `pingoway`, deploys into the `pingoway` namespace with
a bundled nginx demo backend, creates consumer `demo`, issues an API key, and
checks that the gateway returns `401` without a key and `200` with it. The key is
printed at the end. It also installs MetalLB in L2 mode, so the data-plane
`LoadBalancer` service gets a real address on the kind Docker network.

`make kind-status` shows the CRs and pods; `make kind-down` deletes the cluster.

## Manual deployment

For any cluster other than kind, use the manual guide and the two kustomize
overlays. The overlays expect the `control-plane` Secret and, for prod, the gRPC
TLS Secrets to exist first. The published images are public, so no image pull
Secret is required:

```bash
kubectl apply -f deploy/crds/
kubectl apply -k deploy/overlays/poc     # demo / single node
kubectl apply -k deploy/overlays/prod    # hardened, multi-node
```

See [Manual deployment](./manual-deployment.md) for prerequisites, Secrets,
mTLS certificates, verification, upgrades, and troubleshooting.

## LoadBalancer (MetalLB L2)

`scripts/install-metallb.sh` (or `make metallb`) installs MetalLB and advertises a
pool carved from the kind Docker network. The pool is derived from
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

## Gateway API ingress (TLS)

`scripts/gateway-ingress.sh` installs Envoy Gateway, creates one Gateway
(`pingoway`) with a MetalLB VIP, terminates TLS with a local CA, and routes:

| Host / path | Backend |
| --- | --- |
| `portal.pingoway.test` | portal (static + API proxy) |
| `portal.pingoway.test/iam` | portal → Keycloak (same origin) |
| `api.pingoway.test` | Pingora data plane |

The Helm charts can install Envoy Gateway through the separate
`pingoway-operators` release, with `ingress.gatewayClass.create=true` on the
application release. Use either the script or the Helm operator release, not
both on the same cluster.

HTTP is redirected to HTTPS; the certificate covers the portal and API names.
Add the printed VIP to `/etc/hosts`:

```
<vip>  portal.pingoway.test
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
- Keycloak and the BFF are reconfigured for HTTPS (secure session cookie), so the
  plain port-forward login is no longer the primary path.
- The self-signed CA is for development; use cert-manager or a real certificate
  in a shared environment.
- Gateway API adds a `Gateway` kind, which makes `kubectl get gateway` ambiguous.
  Use `gw` (Pingoway's short name) for the gateway CRD.
- The data-plane LoadBalancer VIP remains as a direct alternative; the Gateway
  VIP is the single public entry point.

## Images

Local builds use the GHCR names:

```text
ghcr.io/naingyeminn/pingoway-control-plane:1.1.0
ghcr.io/naingyeminn/pingoway-data-plane:1.1.0
ghcr.io/naingyeminn/pingoway-portal:1.1.0
```

The Helm charts default to these names through `global.imageRegistry`. For a
mirror, override that value or edit the kustomize `images` entries.

CI (`.github/workflows/ci.yml`) tests the workspace and publishes four images to
GitHub Container Registry:

```text
ghcr.io/naingyeminn/pingoway-control-plane
ghcr.io/naingyeminn/pingoway-data-plane
ghcr.io/naingyeminn/pingoway-pgwctl
ghcr.io/naingyeminn/pingoway-portal
```

| Trigger | Result |
| --- | --- |
| pull request with source changes | tests, builds only the images whose inputs changed, does not push |
| docs/scripts/deploy-only change | no workflow run |
| push to `main` | tests, builds the changed images, pushes `main`, `sha-…`, and `latest` for them |
| push a `v*` tag | tests, builds and pushes all four images with the semver tags (`1.1.0`, `1.1`, `1`), `sha-…`, and `latest` |
| manual dispatch | builds all four; add `publish=true` to push branch-tagged images |

Which images a change affects is decided by `scripts/changed-images.sh`:
a component directory rebuilds that image; `Cargo.toml`/`Cargo.lock`,
`proto/**`, and the shared `crates/gateway-*` crates rebuild every Rust image;
a portal-only change rebuilds only the portal. Any unrecognized `crates/**`
path falls back to all images, so a new crate cannot silently skip a rebuild.

Path filters keep docs, scripts, and deploy-only changes from rebuilding
images. The filter covers `crates/**`, `proto/**`, `Cargo.*`, the Dockerfiles,
`portal/**`, `.dockerignore`, and `.github/workflows/**`, so a pipeline change
is exercised by its PR. Tag pushes are exempt from path filters, and the
`changes` job expands a tag to every image, so a `v*` tag always builds all
four.

To test the push path without merging:

```bash
gh workflow run ci.yml --ref ci/ghcr-images -f publish=true
```

That publishes `ci-ghcr-images` and `sha-…` tags, never `main` or `latest`.

The portal image bakes `VITE_NAMESPACE` and `VITE_TITLE` at build time. Set the
repository variable `PINGOWAY_NAMESPACE` before building if the target namespace
is not `pingoway`; the workflow falls back to `pingoway`. The Helm chart overrides
both at runtime through `config.js`, so deployments can set
`controlPlane.portal.namespace` and `global.portalTitle` without rebuilding the
image. `controlPlane.portal.title` overrides the title for the portal only.

The portal image runs `crates/portal-server` on a distroless base, with no shell
or package manager: it serves the SPA and proxies `/v1`, `/auth`, `/healthz`, and
`/readyz` to `CONTROL_PLANE_UPSTREAM`, so the browser stays on one origin. The
Gateway only routes the portal host to the portal; the portal proxies `/iam` to
Keycloak. The stack sets `controlPlane.portal.keycloakUpstream` for the
in-cluster service; unset it when Keycloak is not installed. Keycloak must trust
the portal as a proxy: include the portal pod CIDR in
`proxy-trusted-addresses` (the demo overlay trusts the whole pod network).
Optional: set `controlPlane.portal.tls.enabled` with an existing TLS Secret to
terminate client TLS at the portal when there is no Gateway; publish only port
443 then. See
[Configuration](./configuration.md#portal-server) for the environment variables.

The published GHCR packages are public, so no image pull secret is required.
Visibility is per package and is not inherited from the repository; if you use
a private fork or private packages, create a pull Secret and reference it from
the deployments:

```bash
kubectl -n pingoway create secret docker-registry ghcr-pull \
  --docker-server=ghcr.io \
  --docker-username=<github-user> \
  --docker-password=<PAT-with-read:packages>
```

Use the CI tags with `kubectl set image` or `kustomize edit set image`, for
example:

```bash
kubectl -n pingoway set image deployment/control-plane \
  control-plane=ghcr.io/naingyeminn/pingoway-control-plane:main
```

CI images carry provenance and SBOM attestations. If `kind load docker-image`
fails with `content digest …: not found`, build a local image with
`--provenance=false --sbom=false` (the kind script already does).

## Troubleshooting

### The portal returns 401

It is not sending a token. Paste the value from

```bash
kubectl -n pingoway get secret control-plane -o jsonpath='{.data.portal-token}' | base64 -d
```

into the portal's **token** field (top right). The deploy script sets it to
`dev-token`. The control plane logs these rejections with the request path.

### Applied `deploy/base` by hand

Replace the placeholder `portal-token` in the `control-plane` Secret before
relying on the publisher API.
