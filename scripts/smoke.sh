#!/usr/bin/env bash
# End-to-end smoke test against a locally running control plane.
#
#   ./scripts/smoke.sh
#
# Requires: curl, jq, and a data plane pointed at the same control plane.
set -euo pipefail

API="${API:-http://127.0.0.1:8080}"
NS="${NS:-default}"
TOKEN="${TOKEN:-dev}"
GW="${GW:-edge}"
PROXY="${PROXY:-http://127.0.0.1:8000}"

auth=(-H "authorization: Bearer ${TOKEN}" -H "content-type: application/json")

echo "==> creating gateway ${GW}"
curl -sS -o /dev/null -w '%{http_code}\n' -X POST "${API}/v1/namespaces/${NS}/gateways" \
  "${auth[@]}" \
  -d "{\"name\":\"${GW}\",\"bundle\":{\"routes\":[],\"upstreams\":[],\"policies\":[]}}"

echo "==> saving a draft"
curl -sS -X PUT "${API}/v1/namespaces/${NS}/gateways/${GW}/draft" \
  "${auth[@]}" \
  -d '{
    "upstreams": [
      { "id": "demo", "endpoints": [{ "host": "127.0.0.1", "port": 9000, "weight": 1 }] }
    ],
    "policies": [
      { "id": "branding", "kind": "header_transform",
        "config": { "responseSet": { "x-served-by": "pingoway" } } }
    ],
    "routes": [
      { "id": "root", "pathPrefix": "/", "upstream": "demo", "policies": ["branding"] }
    ]
  }' | jq -r '.summary | "routes=\(.routes) upstreams=\(.upstreams)"'

echo "==> publishing"
revision="$(curl -sS -X POST "${API}/v1/namespaces/${NS}/gateways/${GW}/publish" \
  "${auth[@]}" -H "x-publisher: smoke" \
  -d '{"message":"smoke test","pruneOldest":true}' | jq -r '.revision')"
echo "published ${revision}"

echo "==> waiting for the data plane to serve it"
for _ in $(seq 1 20); do
  if curl -fsS -o /dev/null "${PROXY}/" 2>/dev/null; then
    break
  fi
  sleep 0.5
done

echo "==> headers"
curl -sSI "${PROXY}/" | grep -iE '^(server|x-served-by|x-pingoway-snapshot):'

echo "==> rolling back"
curl -sS -X POST "${API}/v1/namespaces/${NS}/gateways/${GW}/rollback/${revision}" \
  "${auth[@]}" | jq -c .

echo "==> status"
curl -sS "${API}/v1/namespaces/${NS}/gateways/${GW}" "${auth[@]}" \
  | jq -c '.gateway.status'
