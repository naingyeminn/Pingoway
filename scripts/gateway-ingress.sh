#!/usr/bin/env bash
# Install Envoy Gateway, terminate TLS at one Gateway VIP, and route
# portal/keycloak/api hostnames through it.
#
#   ./scripts/gateway-ingress.sh
#
# Env: CLUSTER, NS, and optional PORTAL_URL/KEYCLOAK_PUBLIC overrides.
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER="${CLUSTER:-pingoway}"
NS="${NS:-pingoway}"
PORTAL_URL="${PORTAL_URL:-https://portal.pingoway.test}"
KEYCLOAK_PUBLIC="${KEYCLOAK_PUBLIC:-https://portal.pingoway.test/idp}"
ENVOY_VERSION="${ENVOY_VERSION:-v1.10.0}"

for bin in kubectl helm curl openssl; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done
kubectl config use-context "kind-${CLUSTER}" >/dev/null

if ! kubectl get gatewayclass eg >/dev/null 2>&1; then
  echo "==> installing Envoy Gateway ${ENVOY_VERSION}"
  helm upgrade --install eg oci://docker.io/envoyproxy/gateway-helm \
    --version "${ENVOY_VERSION}" -n envoy-gateway-system --create-namespace \
    --wait --timeout 10m >/dev/null
fi
kubectl -n envoy-gateway-system rollout status deploy/envoy-gateway --timeout=180s

echo "==> TLS certificate"
./scripts/gen-tls.sh >/dev/null
CA="$PWD/.local/tls/ca.crt"

echo "==> Gateway and HTTPRoutes"
kubectl apply -f deploy/optional/gateway.yaml
kubectl -n "$NS" wait --for=condition=Programmed gateway/pingoway --timeout=240s >/dev/null

VIP="$(kubectl -n "$NS" get gateway pingoway -o jsonpath='{.status.addresses[0].value}')"
if [ -z "$VIP" ]; then
  echo "Gateway has no address yet" >&2
  exit 1
fi

echo "==> configuring Keycloak and the BFF for HTTPS"
KEYCLOAK_PUBLIC="$KEYCLOAK_PUBLIC" PORTAL_URL="$PORTAL_URL" \
  SSL_REQUIRED=external SKIP_VERIFY=1 \
  ./scripts/bff-demo.sh >/tmp/pingoway-bff-https.log 2>&1 || {
    echo "BFF/Keycloak configuration failed:" >&2
    tail -30 /tmp/pingoway-bff-https.log >&2
    exit 1
  }

echo "==> publishing the api.pingoway.test route"
kubectl apply -f deploy/samples/gateway-edge.yaml >/dev/null
kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 & PF=$!
trap 'kill "$PF" 2>/dev/null || true' EXIT
for _ in $(seq 1 30); do
  curl -sf -o /dev/null http://127.0.0.1:18080/healthz && break
  sleep 1
done
curl -s -o /dev/null -X POST \
  -H 'authorization: Bearer dev-token' -H 'content-type: application/json' \
  -d '{"message":"gateway api ingress","pruneOldest":true}' \
  "http://127.0.0.1:18080/v1/namespaces/${NS}/gateways/edge/publish"
kill "$PF" 2>/dev/null || true
trap - EXIT

cat <<EOF

Gateway ingress ready.

  VIP: ${VIP}
  CA:  ${CA}

Add these to /etc/hosts:

  ${VIP}  portal.pingoway.test
  ${VIP}  api.pingoway.test

Keycloak is served under ${PORTAL_URL}/idp.

Trust the CA in your browser (${CA}), then open:
  ${PORTAL_URL}
  ${KEYCLOAK_PUBLIC}/admin/pingoway/console   (carol / carol)

Developer console: ${PORTAL_URL}/developer      (bob / bob)

Verify without a browser:
  ./scripts/ingress-smoke.sh ${VIP}

EOF
