#!/usr/bin/env bash
# Import an OpenAPI 3 document, publish the generated draft routes/product, and
# verify the developer-facing spec endpoints.
#
#   ./scripts/openapi-demo.sh
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
TOKEN="${TOKEN:-dev-token}"
GW="${GW:-edge}"
PRODUCT="${PRODUCT:-openapi-demo}"
UPSTREAM="${UPSTREAM:-example-app}"
HOST="${HOST:-api.pingoway.test}"

for bin in kubectl curl jq; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 & PF=$!
trap 'kill "$PF" 2>/dev/null || true' EXIT
for _ in $(seq 1 30); do
  curl -sf -o /dev/null http://127.0.0.1:18080/healthz && break
  sleep 1
done

API=http://127.0.0.1:18080
AUTH=(-H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json')
SPEC_FILE="$(mktemp)"
cat >"$SPEC_FILE" <<'YAML'
openapi: 3.0.3
info:
  title: OpenAPI Demo
  version: "1.0"
  description: Imported from a YAML OpenAPI document
externalDocs:
  url: https://docs.pingoway.test/openapi-demo
servers:
  - url: https://api.pingoway.test
paths:
  /openapi-demo/health:
    get:
      operationId: openapiDemoHealth
      summary: Health check
      tags: [health]
  /openapi-demo/items/{id}:
    get:
      operationId: getOpenapiDemoItem
      summary: Get an item
      tags: [items]
    delete:
      operationId: deleteOpenapiDemoItem
      summary: Delete an item
YAML

echo "==> reset ${PRODUCT}"
curl -s -o /dev/null "${AUTH[@]}" -X DELETE \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}?force=true" || true
bundle="$(curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/${GW}" | jq '.bundle')"
updated="$(jq --arg prefix "import-${PRODUCT}-" \
  '.routes |= map(select((.id | startswith($prefix)) | not))' <<<"$bundle")"
curl -s -o /dev/null "${AUTH[@]}" -X PUT --data-binary "$updated" \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/draft"

echo "==> import"
body="$(jq -n --rawfile spec "$SPEC_FILE" \
  --arg gateway "$GW" --arg upstream "$UPSTREAM" --arg name "$PRODUCT" \
  --arg host "$HOST" \
  '{gateway:$gateway,upstream:$upstream,name:$name,host:$host,
    policies:["demo-auth"],listed:true,spec:$spec}')"
result="$(curl -s "${AUTH[@]}" -X POST --data-binary "$body" \
  "${API}/v1/namespaces/${NS}/catalog/import-openapi")"
echo "$result" | jq -c '{product:.product|{name,title,state,operations:.operationCount},routes,warnings}'
route_ids="$(echo "$result" | jq -r '.routes[]')"
[ -n "$route_ids" ] || { echo "import created no routes: $result" >&2; exit 1; }

echo "==> publish product and gateway draft"
curl -s -o /dev/null "${AUTH[@]}" -X PATCH -d '{"state":"published","listed":true}' \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}"
curl -s "${AUTH[@]}" -X POST \
  -d '{"message":"openapi demo","pruneOldest":true}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/publish" \
  | jq -c '{revision,pruned}'

echo "==> product detail"
curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}" \
  | jq -c '{name,state,listed,operationCount,operations:[.operations[]|{method,path,summary}]}'

echo "==> developer endpoints"
curl -s "${AUTH[@]}" "${API}/v1/me/catalog" \
  | jq -c --arg product "$PRODUCT" '.items[] | select(.name==$product) | {name,operationCount,openapi}'
curl -s -o /dev/null -w '    raw spec: %{http_code}\n' "${AUTH[@]}" \
  "${API}/v1/me/catalog/${PRODUCT}/openapi"

rm -f "$SPEC_FILE"
echo "OpenAPI import works."
