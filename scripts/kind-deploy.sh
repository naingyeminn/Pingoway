#!/usr/bin/env bash
# Deploy the whole stack on a local kind cluster and verify it serves traffic.
#
#   ./scripts/kind-deploy.sh
#
# Env: CLUSTER (default pingoway), NS (default pingoway), TOKEN (default dev-token)
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER="${CLUSTER:-pingoway}"
NS="${NS:-pingoway}"
TOKEN="${TOKEN:-dev-token}"
TAG="1.0.5"

for bin in docker kubectl kind curl jq; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

echo "==> cluster ${CLUSTER}"
if ! kind get clusters 2>/dev/null | grep -qx "$CLUSTER"; then
  kind create cluster --name "$CLUSTER" --wait 90s
fi
kubectl config use-context "kind-${CLUSTER}" >/dev/null

echo "==> MetalLB (L2)"
CLUSTER="$CLUSTER" ./scripts/install-metallb.sh

echo "==> images"
# Docker 29 attaches provenance/SBOM attestation manifests by default; kind's
# `ctr images import --all-platforms` then fails on missing blobs. Build plain
# single-platform images.
docker build --provenance=false --sbom=false \
  -f Dockerfile.control-plane -t "ghcr.io/naingyeminn/pingoway-control-plane:${TAG}" .
docker build --provenance=false --sbom=false \
  -f Dockerfile.data-plane -t "ghcr.io/naingyeminn/pingoway-data-plane:${TAG}" .
docker build --provenance=false --sbom=false \
  -f portal/Dockerfile --build-arg "VITE_NAMESPACE=${NS}" -t "ghcr.io/naingyeminn/pingoway-portal:${TAG}" portal/

kind load docker-image --name "$CLUSTER" \
  "ghcr.io/naingyeminn/pingoway-control-plane:${TAG}" "ghcr.io/naingyeminn/pingoway-data-plane:${TAG}" "ghcr.io/naingyeminn/pingoway-portal:${TAG}"

echo "==> CRDs"
kubectl apply -f deploy/crds/
kubectl wait --for=condition=Established --timeout=60s \
  crd/gateways.gateway.pingoway.dev crd/configrevisions.gateway.pingoway.dev

echo "==> workloads"
kubectl apply -k deploy/base/
kubectl apply -f deploy/samples/gateway-edge.yaml

echo "==> portal tokens"
# The base manifest deliberately ships no publisher token; create it here so
# the control-plane Deployment (which mounts it) can start.
TOKENS_JSON="$(cat <<JSON
{"tokens":[
  {"token":"${TOKEN}","name":"publisher","roles":["publisher"]},
  {"token":"editor-token","name":"editor","roles":["editor"]},
  {"token":"viewer-token","name":"viewer","roles":["viewer"]}
]}
JSON
)"
kubectl -n "$NS" create secret generic control-plane \
  --from-literal=tokens.json="$TOKENS_JSON" \
  --dry-run=client -o yaml | kubectl apply -f -
kubectl -n "$NS" rollout restart deployment/control-plane deployment/data-plane deployment/portal >/dev/null
kubectl -n "$NS" rollout status deployment/control-plane --timeout=180s
kubectl -n "$NS" rollout status deployment/data-plane --timeout=180s
kubectl -n "$NS" rollout status deployment/portal --timeout=180s
kubectl -n "$NS" rollout status deployment/demo-app --timeout=180s

echo "==> publish the sample gateway"
kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 &
CP_PF=$!
trap 'kill "$CP_PF" 2>/dev/null || true' EXIT
for _ in $(seq 1 30); do
  curl -sf http://127.0.0.1:18080/healthz >/dev/null && break
  sleep 1
done

echo "==> consumer credential"
curl -s -o /dev/null -X POST \
  -H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json' \
  -d '{"name":"demo","displayName":"Demo consumer","ownerEmail":"demo@example.com"}' \
  "http://127.0.0.1:18080/v1/namespaces/${NS}/consumers" || true
key_json="$(curl -s -X POST \
  -H "authorization: Bearer ${TOKEN}" \
  "http://127.0.0.1:18080/v1/namespaces/${NS}/consumers/demo/keys")"
API_KEY="$(echo "$key_json" | jq -r '.key // empty')"
if [ -z "$API_KEY" ]; then
  echo "could not create the demo consumer key: $key_json" >&2
  exit 1
fi

echo "==> publish the sample gateway"
curl -sS -X POST "http://127.0.0.1:18080/v1/namespaces/${NS}/gateways/edge/publish" \
  -H "authorization: Bearer ${TOKEN}" \
  -H 'content-type: application/json' \
  -d '{"message":"kind deploy","pruneOldest":true}' >/dev/null
kill "$CP_PF" 2>/dev/null || true
trap - EXIT
sleep 3

echo "==> verify"
kubectl -n "$NS" port-forward svc/data-plane 18000:80 >/dev/null 2>&1 &
DP_PF=$!
trap 'kill "$DP_PF" 2>/dev/null || true' EXIT
for _ in $(seq 1 30); do
  curl -s -o /dev/null http://127.0.0.1:18000/ && break
  sleep 1
done

no_key="$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: api.pingoway.test' http://127.0.0.1:18000/)"
with_key="$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: api.pingoway.test' -H "x-api-key: ${API_KEY}" http://127.0.0.1:18000/)"
echo "    without api key: ${no_key} (expect 401)"
echo "    with api key:    ${with_key} (expect 200)"
if [ "$with_key" != "200" ]; then
  echo "verification failed; recent data plane logs:" >&2
  kubectl -n "$NS" logs deploy/data-plane --tail=30 >&2 || true
  exit 1
fi
curl -sI -H 'Host: api.pingoway.test' -H "x-api-key: ${API_KEY}" http://127.0.0.1:18000/ \
  | grep -iE '^(server|x-served-by|x-pingoway-snapshot):'
kill "$DP_PF" 2>/dev/null || true
trap - EXIT

echo "==> verify LoadBalancer"
vip="$(kubectl -n "$NS" get svc data-plane \
  -o jsonpath='{.status.loadBalancer.ingress[0].ip}' 2>/dev/null || true)"
if [ -n "$vip" ]; then
  vip_code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 \
    -H 'Host: api.pingoway.test' -H "x-api-key: ${API_KEY}" "http://${vip}/")"
  echo "    http://${vip}/ -> ${vip_code} (expect 200)"
  if [ "$vip_code" != "200" ]; then
    echo "LoadBalancer VIP is not reachable from this host; is MetalLB healthy?" >&2
    kubectl -n metallb-system get pods >&2 || true
    exit 1
  fi
else
  echo "    no external IP assigned; check ./scripts/install-metallb.sh" >&2
  exit 1
fi

echo "==> verify portal"
PF_LOG="$(mktemp)"
PORTAL_HTML="$(mktemp)"
kubectl -n "$NS" port-forward svc/portal 15173:80 >"$PF_LOG" 2>&1 &
PORTAL_PF=$!
trap 'kill "$PORTAL_PF" 2>/dev/null || true; rm -f "$PF_LOG" "$PORTAL_HTML"' EXIT
for _ in $(seq 1 30); do
  curl -sf http://127.0.0.1:15173/ -o "$PORTAL_HTML" && break
  sleep 1
done
# Compare a file rather than piping into `grep -q`: with `pipefail`, grep
# exiting early can SIGPIPE curl and make the pipeline look failed.
if grep -q 'id="root"' "$PORTAL_HTML"; then
  echo "    portal shell: served"
else
  echo "portal shell check failed" >&2
  cat "$PF_LOG" >&2 || true
  exit 1
fi
portal_api="$(curl -s -o /dev/null -w '%{http_code}' \
  -H "authorization: Bearer ${TOKEN}" \
  "http://127.0.0.1:15173/v1/namespaces/${NS}/gateways")"
echo "    portal -> control plane: ${portal_api} (expect 200)"
kill "$PORTAL_PF" 2>/dev/null || true
rm -f "$PF_LOG" "$PORTAL_HTML"
trap - EXIT

kubectl -n "$NS" get gw,configrevision,deploy,pods

cat <<EOF

Deployed.

  Interactive port-forwards:  ./scripts/kind-forward.sh
    portal         http://127.0.0.1:15173
    control API    http://127.0.0.1:18080
    data plane     http://127.0.0.1:18000   Host: api.pingoway.test  x-api-key: ${API_KEY}

  Tokens: ${TOKEN} (publisher), editor-token (editor), viewer-token (viewer)

  LoadBalancer (MetalLB L2):  http://${vip}
    curl -H 'Host: api.pingoway.test' -H "x-api-key: ${API_KEY}" http://${vip}/

  Logs:    kubectl -n ${NS} logs deploy/data-plane -f
  Tear down: kind delete cluster --name ${CLUSTER}
EOF
