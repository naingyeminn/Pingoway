# Manual deployment

This guide deploys Pingoway with `kubectl` and kustomize instead of the kind
script. Helm charts are available under `deploy/helm/`; see
[Helm](../deploy/helm/README.md) for the chart-based path. Two kustomize overlays
are provided:

| Overlay | Use when | Includes |
| --- | --- | --- |
| [`deploy/overlays/poc`](../deploy/overlays/poc) | A demo, lab, or single-node cluster | GHCR `latest` images, demo upstream, base defaults |
| [`deploy/overlays/prod`](../deploy/overlays/prod) | A multi-node cluster with real traffic | Pinned images, 2–3 replicas, PDBs, topology spread, resources, pod hardening, NetworkPolicies, mTLS |

Both overlays build on [`deploy/base`](../deploy/base) and target the `pingoway`
namespace. The portal bakes the namespace into the image at build time, so
changing it means rebuilding the portal (see [Customizing](#customizing)).

## Prerequisites

- Kubernetes 1.25+ and a `kubectl` with kustomize v5 (`kubectl kustomize -h`).
- CRDs applied from `deploy/crds/` (step 1).
- Network access to the GHCR images. The published packages are public, so no
  pull Secret is required. Step 3 covers private forks and packages.
- PoC: one node and a LoadBalancer implementation (MetalLB, cloud LB, or
  `kubectl port-forward`) are enough.
- Prod: at least two nodes, a CNI that enforces NetworkPolicy, and a
  LoadBalancer or ingress path. Monitoring is optional.
- `jq` for the PoC smoke test.

The images published by CI are:

```text
ghcr.io/naingyeminn/pingoway-control-plane
ghcr.io/naingyeminn/pingoway-data-plane
ghcr.io/naingyeminn/pingoway-portal
```

Tags: `latest` and `main` follow the default branch; `v*` tags produce
`X.Y.Z`, `X.Y`, `X`, and `sha-…`. Pin a release tag or digest in production.

## 1. Install the CRDs

```bash
kubectl apply -f deploy/crds/
kubectl wait --for=condition=Established --timeout=60s \
  crd/gateways.gateway.pingoway.dev \
  crd/configrevisions.gateway.pingoway.dev \
  crd/consumers.gateway.pingoway.dev \
  crd/apiproducts.gateway.pingoway.dev \
  crd/subscriptions.gateway.pingoway.dev
```

The overlays do not include the CRDs so this step stays explicit and works on
clusters where CRDs are managed separately.

## 2. Create the namespace and token Secret

The base manifest deliberately ships no publisher token (so applying it can
never expose a default credential); the real `control-plane` Secret must exist
before the control plane starts. Create the namespace and a tokens file:

```bash
kubectl create namespace pingoway --dry-run=client -o yaml | kubectl apply -f -
```

Generate tokens (one per person or automation identity):

```bash
# A URL-safe random token; repeat for each entry.
python3 -c 'import secrets; print(secrets.token_urlsafe(32))'
```

```bash
cat > tokens.json <<'JSON'
{
  "tokens": [
    { "token": "REPLACE_WITH_A_RANDOM_TOKEN", "name": "publisher", "roles": ["publisher"] },
    { "token": "REPLACE_WITH_ANOTHER_TOKEN",  "name": "viewer",    "roles": ["viewer"] }
  ]
}
JSON

kubectl -n pingoway create secret generic control-plane \
  --from-file=tokens.json=tokens.json \
  --dry-run=client -o yaml | kubectl apply -f -
rm tokens.json
```

Roles are `viewer`, `editor`, `publisher`, `admin`, and `consumer`. Keep this
file out of Git. For OIDC or browser login instead of static tokens, see
[Identity](./identity.md); the Secret still has to exist because the base
mounts it.

## 3. Optional: private registry pull Secret

The published packages are public, so the overlays do not reference an image
pull Secret and you can skip this step. Visibility is per package and is not
inherited from the repository.

If you fork the project and keep the packages private, create a
`docker-registry` Secret with a PAT that has `read:packages`:

```bash
kubectl -n pingoway create secret docker-registry ghcr-pull \
  --docker-server=ghcr.io \
  --docker-username=YOUR_GITHUB_USER \
  --docker-password=YOUR_PAT_WITH_READ_PACKAGES \
  --dry-run=client -o yaml | kubectl apply -f -
```

Then add it to the three Deployments, for example with a small overlay patch:

```yaml
spec:
  template:
    spec:
      imagePullSecrets:
        - name: ghcr-pull
```

Public packages also have anonymous pull rate limits. Keeping the Secret is
optional and can avoid those limits, but it is not required for access.

## 4. PoC deployment

```bash
kubectl apply -k deploy/overlays/poc
kubectl -n pingoway rollout status deploy/control-plane --timeout=180s
kubectl -n pingoway rollout status deploy/data-plane --timeout=180s
kubectl -n pingoway rollout status deploy/portal --timeout=180s
kubectl -n pingoway rollout status deploy/demo-app --timeout=180s
```

Check the state:

```bash
kubectl -n pingoway get pods,svc
kubectl -n pingoway get gateways,configrevisions
```

### Publish the sample gateway

The PoC overlay includes the nginx demo upstream, which is what the sample
gateway routes to:

```bash
kubectl apply -f deploy/samples/gateway-edge.yaml
```

Create the `demo` consumer and its key, then publish. The sample policy only
allows that consumer:

```bash
kubectl -n pingoway port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 &
PF=$!
sleep 2

TOKEN=REPLACE_WITH_A_RANDOM_TOKEN

curl -sS -X POST http://127.0.0.1:18080/v1/namespaces/pingoway/consumers \
  -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"name":"demo","displayName":"Demo consumer"}'

KEY="$(curl -sS -X POST \
  -H "authorization: Bearer $TOKEN" \
  http://127.0.0.1:18080/v1/namespaces/pingoway/consumers/demo/keys | jq -r .key)"

curl -sS -X POST http://127.0.0.1:18080/v1/namespaces/pingoway/gateways/edge/publish \
  -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' \
  -d '{"message":"poc"}'

kill "$PF"
```

Send a request through the data plane:

```bash
VIP="$(kubectl -n pingoway get svc data-plane -o jsonpath='{.status.loadBalancer.ingress[0].ip}')"
curl -i -H 'Host: api.pingoway.test' -H "x-api-key: ${KEY}" "http://${VIP}/"
```

Expect `200`, `server: pingoway`, `x-served-by: pingoway`, and
`x-pingoway-snapshot: <hash>`. A request without the key returns `401`.

If the Service has no external IP, port-forward instead:

```bash
kubectl -n pingoway port-forward svc/data-plane 18000:80
curl -i -H 'Host: api.pingoway.test' -H "x-api-key: ${KEY}" http://127.0.0.1:18000/
```

The portal is at the `portal` Service:

```bash
kubectl -n pingoway port-forward svc/portal 15173:80
# http://127.0.0.1:15173 — paste one of the tokens you generated
```

## 5. Production deployment

The prod overlay assumes the CRDs and `control-plane` Secret from above, plus
gRPC TLS Secrets. The images are public, so no pull Secret is needed. It removes
the demo app, so create a gateway for your own upstream after the rollout.

### Generate the gRPC TLS Secrets

The distribution stream uses mTLS: the control plane presents a server
certificate and requires a client certificate from each data plane. Generate a
local CA and the two certificates:

```bash
DIR=.local/grpc-tls
mkdir -p "$DIR"

openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 3650 \
  -keyout "$DIR/ca.key" -out "$DIR/ca.crt" \
  -subj "/CN=pingoway-grpc-ca"

# Server certificate (control plane)
openssl req -newkey rsa:2048 -sha256 -nodes \
  -keyout "$DIR/server.key" -out "$DIR/server.csr" \
  -subj "/CN=control-plane"
cat >"$DIR/server.ext" <<'EOF'
subjectAltName=DNS:control-plane,DNS:control-plane.pingoway.svc,DNS:control-plane.pingoway.svc.cluster.local
extendedKeyUsage=serverAuth
EOF
openssl x509 -req -in "$DIR/server.csr" -CA "$DIR/ca.crt" -CAkey "$DIR/ca.key" \
  -CAcreateserial -out "$DIR/server.crt" -days 3650 -sha256 \
  -extfile "$DIR/server.ext"

# Client certificate (data planes)
openssl req -newkey rsa:2048 -sha256 -nodes \
  -keyout "$DIR/client.key" -out "$DIR/client.csr" \
  -subj "/CN=data-plane"
cat >"$DIR/client.ext" <<'EOF'
extendedKeyUsage=clientAuth
EOF
openssl x509 -req -in "$DIR/client.csr" -CA "$DIR/ca.crt" -CAkey "$DIR/ca.key" \
  -CAcreateserial -out "$DIR/client.crt" -days 3650 -sha256 \
  -extfile "$DIR/client.ext"

chmod 600 "$DIR"/*.key

kubectl -n pingoway create secret generic control-plane-grpc-tls \
  --from-file=tls.crt="$DIR/server.crt" \
  --from-file=tls.key="$DIR/server.key" \
  --from-file=ca.crt="$DIR/ca.crt" \
  --dry-run=client -o yaml | kubectl apply -f -

kubectl -n pingoway create secret generic data-plane-grpc-tls \
  --from-file=ca.crt="$DIR/ca.crt" \
  --from-file=tls.crt="$DIR/client.crt" \
  --from-file=tls.key="$DIR/client.key" \
  --dry-run=client -o yaml | kubectl apply -f -
```

For production, use cert-manager or your existing PKI. Issue a separate client
certificate per data-plane cluster if you run more than one. To additionally pin
client certificates, set `PINGOWAY_GRPC_ALLOWED_CLIENT_FINGERPRINTS` on the
control plane.

### Apply the overlay

```bash
kubectl diff -k deploy/overlays/prod   # review
kubectl apply -k deploy/overlays/prod
```

The overlay pins `1.0.5`, which exists only after a `v1.0.5` tag has been built.
Set `newTag` to a tag that is actually in GHCR (or use `main`) before applying,
otherwise the pods stay in `ImagePullBackOff`.

Wait for the rollouts:

```bash
kubectl -n pingoway rollout status deploy/control-plane --timeout=300s
kubectl -n pingoway rollout status deploy/data-plane --timeout=300s
kubectl -n pingoway rollout status deploy/portal --timeout=180s
```

### Verify the hardened state

```bash
kubectl -n pingoway get pods -o wide
kubectl -n pingoway get pdb
kubectl -n pingoway get networkpolicy
kubectl -n pingoway get deploy -o jsonpath='{range .items[*]}{.metadata.name}{"\t"}{.spec.replicas}{"\n"}{end}'
```

Check that the control plane and data plane connected over mTLS:

```bash
kubectl -n pingoway logs deploy/data-plane --tail=50 | grep -E 'watching gateway|applied snapshot'
```

Optionally verify that the stream rejects a client without a certificate:

```bash
kubectl -n pingoway port-forward svc/control-plane 15051:50051 >/dev/null 2>&1 &
PF=$!
sleep 2
openssl s_client -connect 127.0.0.1:15051 -servername control-plane \
  -CAfile .local/grpc-tls/ca.crt </dev/null 2>&1 | grep -i 'certificate required'
kill "$PF"
```

### Create a gateway

The prod overlay removes the demo upstream. Point the manifest at a Service in
your cluster, save it as `edge.yaml`, or author a gateway in the portal. For
example:

```yaml
apiVersion: gateway.pingoway.dev/v1alpha1
kind: Gateway
metadata:
  name: edge
  namespace: pingoway
spec:
  bundle:
    upstreams:
      - id: app
        endpoints:
          - host: my-app.default.svc.cluster.local
            port: 80
            weight: 1
    policies:
      - id: branding
        kind: header_transform
        config:
          responseSet:
            x-served-by: pingoway
    routes:
      - id: root
        host: api.example.com
        pathPrefix: /
        upstream: app
        policies: ["branding"]
```

```bash
kubectl apply -f edge.yaml
```

Add a `consumer_auth` policy before exposing real traffic; see
[Consumers](./consumers.md). The example above is routing-only.

Publish it (the portal is the usual path; this is the API equivalent):

```bash
kubectl -n pingoway port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 &
PF=$!
sleep 2
TOKEN=REPLACE_WITH_A_RANDOM_TOKEN
curl -sS -X POST http://127.0.0.1:18080/v1/namespaces/pingoway/gateways/edge/publish \
  -H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json' \
  -d '{"message":"initial publish"}'
kill "$PF"
```

Expose the data plane through the `data-plane` LoadBalancer Service, or patch it
to `ClusterIP` and put an ingress/Gateway in front. See
[Gateway API ingress](./deploying.md#gateway-api-ingress-tls).

## Upgrades and rollback

1. Change `newTag` in [`deploy/overlays/prod/kustomization.yaml`](../deploy/overlays/prod/kustomization.yaml)
   to the release you want (or use a digest).
2. Review the diff and apply:

   ```bash
   kubectl diff -k deploy/overlays/prod
   kubectl apply -k deploy/overlays/prod
   kubectl -n pingoway rollout status deploy/control-plane
   kubectl -n pingoway rollout status deploy/data-plane
   kubectl -n pingoway rollout status deploy/portal
   ```

Rolling updates use `maxUnavailable: 0` for the data plane and portal, and the
base control plane uses `maxUnavailable: 0, maxSurge: 1`. The active snapshot is
served from memory throughout; data planes reject an older snapshot sequence.

To roll back, re-pin the previous tag and apply. For an individual Deployment,
`kubectl rollout undo deploy/<name>` also works, but the next kustomize apply
reverts it.

If you move an existing PoC cluster to the prod overlay, the `demo-app` upstream
is removed. `kubectl apply` does not prune live objects, so delete it and repoint
any `Gateway` that referenced it:

```bash
kubectl -n pingoway delete deployment/demo-app service/demo-app --ignore-not-found
```

For immutable deployments, pin by digest:

```yaml
images:
  - name: ghcr.io/naingyeminn/pingoway-data-plane
    digest: sha256:…
```

## Customizing

### Namespace

The base and overlays target `pingoway`, and the control plane reads
`PINGOWAY_NAMESPACE=pingoway`. A different namespace requires patching that
variable, the Lease name if desired, and rebuilding the portal with
`VITE_NAMESPACE=<namespace>`. The CI workflow uses the repository variable
`PINGOWAY_NAMESPACE`; set it before building a portal image for another
namespace.

### OIDC, Keycloak, and browser login

Keycloak profiles are separate from the application overlays:

```bash
./scripts/keycloak-config.sh demo
./scripts/keycloak-config.sh operator-prod
```

`demo` uses one CNPG instance, two Keycloak replicas, demo users, and
self-registration. `operator-prod` uses one CNPG instance, one Keycloak replica,
no demo users, and registration disabled. Both are currently non-HA and have no
automated database backup.

Production requires the `keycloak-admin` and `keycloak-client-secrets` Secrets
before applying the profile. See [Identity](./identity.md) for the Secret
contract, realm files, and the `keycloak-config-cli` Job. Add the
`PINGOWAY_OIDC_*` or BFF variables to the control-plane Deployment as usual.

### Monitoring

The prod overlay does not install Prometheus. Apply the ServiceMonitor once the
operator exists:

```bash
kubectl apply -f deploy/optional/servicemonitor.yaml
```

The NetworkPolicy allows scrapes from a namespace labelled
`kubernetes.io/metadata.name: monitoring`; adjust the selector for your stack.

### Replicas and autoscaling

Edit `patches/availability-*.yaml` or add an HPA. The sample sets data-plane to
3 replicas with a PDB of 2; keep the PDB at or below `replicas - 1` so drains can
make progress. No HPA is included because it needs metrics-server.

### Ingress and TLS

The prod overlay leaves the data-plane Service as a `LoadBalancer` and the portal
as a `ClusterIP`. For a single TLS entry point, patch the data-plane Service to
`ClusterIP` and add your Ingress or Gateway API resources. The repository's
Envoy Gateway example is in [Deploying](./deploying.md#gateway-api-ingress-tls).

Cross-cluster data planes need an `ipBlock` rule for port 50051 in the
`control-plane` NetworkPolicy; the sample only allows in-cluster pods. See
[Cross-cluster distribution](./operations.md#cross-cluster-distribution).

## Troubleshooting

| Symptom | Check |
| --- | --- |
| `ImagePullBackOff` | The tag exists and the package is public; for a private fork, create `ghcr-pull` and add it to the Deployment's `imagePullSecrets` |
| `CreateContainerConfigError` | The `control-plane` Secret exists and contains `tokens.json` |
| Pods `Pending` | Node capacity, or a `DoNotSchedule` topology spread on a single node |
| Portal loads but API calls fail | The NetworkPolicy allows control-plane:8080 in-cluster; check the `control-plane` Service endpoints |
| Data-plane logs show a TLS error | Server SAN covers `control-plane`, the CA matches, and the client Secret is mounted |
| Data-plane has no snapshot | Control plane is ready (`/readyz`), the gRPC port is reachable, and `PINGOWAY_GATEWAY` matches the `Gateway` name |
| Portal returns 401 | Paste a token from `tokens.json`, or complete the OIDC/BFF login |

Logs:

```bash
kubectl -n pingoway logs deploy/control-plane -f
kubectl -n pingoway logs deploy/data-plane -f
kubectl -n pingoway describe pod -l app=data-plane
```

## Remaining production gaps

The overlay hardens the workload, not the whole platform. Static tokens remain a
supported but weaker auth mode, upstream DNS is resolved per request, and the
Keycloak profiles are non-HA with no automated database backup. See
[Security and status](./security.md) for the full list.
