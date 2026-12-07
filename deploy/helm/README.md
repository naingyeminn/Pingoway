# Helm charts

| Chart | Contents |
| --- | --- |
| `pingoway-control-plane` | Pingoway CRDs, control plane, portal |
| `pingoway-data-plane` | One data plane for one gateway |
| `pingoway-keycloak` | Keycloak CR, optional CNPG, realm ConfigMap, keycloak-config-cli Job |
| `pingoway-ingress` | Gateway API Gateway, HTTPRoutes, TLS entry point |
| `pingoway-operators` | Cluster-scoped CloudNativePG, Keycloak Operator, Envoy Gateway |
| `pingoway-stack` | Application umbrella chart |

## Prerequisites

- Kubernetes 1.25+
- Helm 3
- Pingoway CRDs are included in `pingoway-control-plane/crds/` and in the
  umbrella chart's `crds/`
- CloudNativePG, the Keycloak Operator, and Envoy Gateway: install the
  `pingoway-operators` chart, or manage them externally
- A TLS Secret for the ingress chart
- Existing `keycloak-admin` and `keycloak-client-secrets` Secrets for production

The standalone app charts do not install cluster-scoped operators. The
`pingoway-operators` chart does, as a separate Helm release.

## Image registry

Pingoway images default to GHCR through one global value:

```yaml
global:
  imageRegistry: ghcr.io/naingyeminn
```

Each app subchart declares only its repository and optional tag/digest, so a
mirror is a single override:

```bash
helm upgrade --install pingoway ... \
  --set global.imageRegistry=registry.example.com/pingoway
```

The registry applies to Pingoway images only. Third-party images such as nginx,
Keycloak, and keycloak-config-cli remain explicit.

## Cluster-scoped operators

Install the operators as their own release before the application:

```bash
helm upgrade --install pingoway-operators deploy/helm/pingoway-operators \
  -n pingoway-operators --create-namespace \
  --wait --timeout 10m
```

| Dependency | Version | Values path |
| --- | --- | --- |
| CloudNativePG | chart `0.27.0`, operator `1.28.0` | `cloudnativepg.enabled` |
| Keycloak Operator | `26.8.2` | `keycloakoperator.enabled` |
| Envoy Gateway | `v1.10.0` | `envoygateway.enabled` |

Notes:

- The Keycloak Operator Helm chart is upstream’s experimental chart. It installs
  the operator cluster-wide, so one operator reconciles Keycloak resources in
  every namespace.
- CloudNativePG is installed cluster-wide by default
  (`cloudnativepg.config.clusterWide=true`).
- The operator release owns the operator CRDs. The application release then
  creates `Cluster`, `Keycloak`, `GatewayClass`, `Gateway`, and `HTTPRoute`
  resources without CRD-ordering conflicts.
- When the application chart creates the Envoy Gateway GatewayClass, set
  `ingress.gatewayClass.create=true`. Leave it false when the class already
  exists.
- Existing clusters that already run these operators can skip the
  `pingoway-operators` release.
- Review the upstream chart upgrade notes before changing CNPG, Keycloak
  Operator, or Envoy Gateway versions; `make helm-crds` only copies the
  Pingoway CRDs.

`make helm-deps` downloads the operator charts from
`cloudnative-pg.github.io`, `quay.io/keycloak`, and `docker.io/envoyproxy`, and
packages the local application charts. The lock files and chart tarballs are
committed so linting and templating do not require network access.

## Single-cluster stack

Build the chart dependencies once:

```bash
make helm-deps
```

Install the operators and then the application:

```bash
helm upgrade --install pingoway-operators deploy/helm/pingoway-operators \
  -n pingoway-operators --create-namespace \
  --wait --timeout 10m

helm upgrade --install pingoway deploy/helm/pingoway-stack \
  -n pingoway --create-namespace \
  -f deploy/helm/pingoway-stack/values-kind.yaml
```

The same flow is available as:

```bash
make helm-install
```

Kind/demo values create demo users, demo admin, demo client secrets, and a
development token Secret. The application chart creates the `eg` GatewayClass
because Envoy Gateway is already installed by the operator release.

Production values require pre-created Secrets. The `keycloak-client-secrets`
Secret must contain both client secrets and BFF session keys:

```bash
kubectl -n pingoway create secret generic keycloak-admin \
  --from-literal=username=admin \
  --from-literal=password='REPLACE_ME'

kubectl -n pingoway create secret generic keycloak-client-secrets \
  --from-literal=BFF_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=CONTROL_PLANE_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=USER_ADMIN_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=CONSUMER_BFF_CLIENT_SECRET='REPLACE_ME' \
  --from-literal=BFF_SESSION_KEY='REPLACE_ME' \
  --from-literal=CONSUMER_BFF_SESSION_KEY='REPLACE_ME'

helm upgrade --install pingoway deploy/helm/pingoway-stack \
  -n pingoway --create-namespace \
  -f deploy/helm/pingoway-stack/values-operator-prod.yaml \
  --set global.domain=example.com
```

The `global.domain` value drives portal/API hostnames, Keycloak issuer and
redirect URLs. Override `global.portalHost` / `global.apiHost` for arbitrary
hostnames.

The production values also enable mTLS on the distribution stream. Create the
two TLS Secrets first (`control-plane-grpc-tls` and `data-plane-grpc-tls`); the
server certificate must include `control-plane` in its SAN. The expected keys
are `tls.crt`, `tls.key`, and `ca.crt`; see the data-plane chart values for the
client certificate layout.

Production values expect CloudNativePG, the Keycloak Operator, and Envoy
Gateway to be installed by the `pingoway-operators` release or managed outside
both releases. The application chart no longer has operator toggles.

The portal derives its nginx upstream from the control-plane Service name. Override
it only when proxying to a control plane outside this release:

```yaml
controlPlane:
  portal:
    controlPlaneUpstream: http://control-plane.other-namespace.svc.cluster.local:8080
```

The portal also gets its API namespace at runtime from a generated `config.js`.
It defaults to the Helm release namespace, so an install in `api-gateway` sends
requests to `/v1/namespaces/api-gateway/...` without rebuilding the image.
Override `controlPlane.portal.namespace` only when the portal and control plane
are in different namespaces.

The portal header, browser tab, and Keycloak login share `global.portalTitle`.
It defaults to `Pingoway`:

```yaml
global:
  portalTitle: Acme API Platform
```

`controlPlane.portal.title` overrides only the portal; leave it empty to use the
shared value. Neither setting requires rebuilding the image.

The Keycloak chart ships a `pingoway` login theme that matches the portal
palette and reads the portal's saved light/dark preference. It extends the
built-in Keycloak theme, so no custom Keycloak image is needed.

## mTLS and the control-plane Service

The control-plane chart creates a stable `control-plane` Service alias with both
`8080` and `50051`. The portal and data planes can use that alias regardless of
the Helm release name:

```text
portal upstream:      http://control-plane:8080
data-plane endpoint:  https://control-plane:50051
```

The data-plane address is derived automatically:

```yaml
dataPlane:
  tls:
    enabled: true
    existingSecret: data-plane-grpc-tls
  controlPlane:
    address: ""        # derives https://control-plane:50051
    domain: control-plane
```

If your certificate SAN differs from the alias, set
`dataPlane.controlPlane.address` and `dataPlane.controlPlane.domain` explicitly.
The server certificate must contain `control-plane` or the configured domain in
its SAN.

## Separate data planes

The data-plane chart has no dependency on the control-plane chart. Install one
release per gateway and use `fullnameOverride` when multiple releases share a
namespace:

```bash
helm install edge pingoway-data-plane \
  -n pingoway \
  --set fullnameOverride=edge-data-plane \
  --set gateway=edge \
  --set controlPlane.address=pingoway-control-plane.pingoway.svc.cluster.local:50051
```

Remote data planes can use an external control-plane address and mTLS Secret.

## Upstream failover tuning

Connect failures are retried on another endpoint before the request is sent, so
retries cannot duplicate a non-idempotent request. Repeated failures eject an
endpoint from rotation until its cooldown expires. The defaults match the
built-in behaviour:

```yaml
dataPlane:
  upstream:
    connectTimeoutMs: 5000   # 0 leaves it unset (OS default), otherwise 100-60000
    failureThreshold: 3      # 0 disables passive ejection
    ejectionSeconds: 30      # 0-3600
    maxRetries: 2            # 0 disables failover, 0-10
```

Out-of-range values fail data-plane startup instead of being clamped.

## Disconnected data planes

Set `snapshot.enabled=true` to serve a signed `pgwctl` artifact instead of
streaming from a control plane. The control-plane address and TLS settings are
ignored in this mode.

```yaml
dataPlane:
  gateway: edge
  snapshot:
    enabled: true
    existingConfigMap: pingoway-snapshot   # or existingClaim for >1 MiB
    existingPublicKeySecret: pingoway-snapshot-key
    publicKeyKey: pgwctl.pub
    pollSeconds: 5
  oidcCa:
    existingSecret: keycloak-ca
  # tokenCa:
  #   existingSecret: keycloak-token-ca
  token:
    corsOrigins: ["https://portal.example.com"]
    rps: 10
```

```bash
kubectl -n pingoway create configmap pingoway-snapshot \
  --from-file=snapshot.json=artifact/snapshot.json \
  --from-file=snapshot.json.sig=artifact/snapshot.json.sig
kubectl -n pingoway create secret generic pingoway-snapshot-key \
  --from-file=pgwctl.pub=keys/pgwctl.pub
```

When the data plane serves `/token`, disable the ingress Keycloak shortcut so
the exact `/token` route does not shadow it:

```yaml
ingress:
  routes:
    apiToken:
      enabled: false
```

The data plane can also terminate client TLS with `listenerTls.enabled=true`;
set `service.exposeHttp=false` to publish only the HTTPS port. See
[Disconnected data planes](../../docs/disconnected.md) for the full workflow.

## CRD upgrades

Helm does not upgrade `crds/` on `helm upgrade`. Before upgrading Pingoway:

```bash
make helm-crds
kubectl apply -f deploy/crds/
```

or apply the CRDs as a separate release-management step.

## Validation

```bash
make helm-lint
make helm-template
```

The control-plane and data-plane charts default to the same pod and container
security contexts as the hardened Kustomize production overlay (non-root uid
65532, `RuntimeDefault` seccomp, no privilege escalation, read-only root
filesystem, all capabilities dropped), default resource requests/limits,
`ScheduleAnyway` topology spread, and a data-plane PodDisruptionBudget. Enable
the optional per-workload ingress policies with
`controlPlane.networkPolicy.enabled=true`, `dataPlane.networkPolicy.enabled=true`
and `keycloak.networkPolicy.enabled=true`; their selectors for scrape and gRPC
peers are values you should review for your cluster. To reproduce the kustomize
prod overlay's namespace-wide posture, additionally set
`networkPolicy.defaultDeny=true` on the umbrella chart — only enable the
default-deny together with those per-workload policies, or pods become
unreachable.

The current charts remain first-pass templates; the Kustomize overlays stay the
reference deployment while the Helm path is validated.
