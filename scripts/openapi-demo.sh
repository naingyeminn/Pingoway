#!/usr/bin/env bash
# Import an OpenAPI 3 document, publish the generated draft routes/product,
# reimport a changed document with a diff, and verify the developer endpoints.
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
SPEC_V1="$(mktemp)"
SPEC_V2="$(mktemp)"

cat >"$SPEC_V1" <<'YAML'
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

cat >"$SPEC_V2" <<'YAML'
openapi: 3.0.3
info:
  title: OpenAPI Demo
  version: "1.1"
  description: Reimported after the items collection was added
externalDocs:
  url: https://docs.pingoway.test/openapi-demo
servers:
  - url: https://api.pingoway.test
paths:
  /openapi-demo/items:
    get:
      operationId: listOpenapiDemoItems
      summary: List items
      tags: [items]
  /openapi-demo/items/{id}:
    get:
      operationId: getOpenapiDemoItem
      summary: Get an item
      tags: [items]
    put:
      operationId: replaceOpenapiDemoItem
      summary: Replace an item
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
body="$(jq -n --rawfile spec "$SPEC_V1" \
  --arg gateway "$GW" --arg upstream "$UPSTREAM" --arg name "$PRODUCT" \
  --arg host "$HOST" \
  '{gateway:$gateway,upstream:$upstream,name:$name,host:$host,
    policies:["demo-auth"],listed:true,spec:$spec}')"
result="$(curl -s "${AUTH[@]}" -X POST --data-binary "$body" \
  "${API}/v1/namespaces/${NS}/catalog/import-openapi")"
echo "$result" | jq -c '{product:.product|{name,title,state,operations:.operationCount},routes,warnings}'
route_ids="$(echo "$result" | jq -r '.routes[]')"
[ -n "$route_ids" ] || { echo "import created no routes: $result" >&2; exit 1; }
echo "$route_ids" | grep -q "^import-${PRODUCT}-" \
  || { echo "unexpected route ids: $route_ids" >&2; exit 1; }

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

echo "==> diff v2 (keep removed routes)"
diff_body="$(jq -n --rawfile spec "$SPEC_V2" '{spec:$spec,prune:false}')"
diff="$(curl -s "${AUTH[@]}" -X POST --data-binary "$diff_body" \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}/openapi/diff")"
echo "$diff" | jq -c '{unchanged,
  added:[.routes.added[]|.path],
  updated:[.routes.updated[]|.path],
  orphaned:[.routes.orphaned[]|.path],
  breaking}'
echo "$diff" | jq -e '
  .unchanged == false
  and ([.routes.added[].path] | index("/openapi-demo/items")) != null
  and ([.routes.orphaned[].path] | index("/openapi-demo/health")) != null
  and (.routes.removed | length) == 0
' >/dev/null || { echo "unexpected keep diff: $diff" >&2; exit 1; }

echo "==> diff v2 (prune removed routes)"
diff_body="$(jq -n --rawfile spec "$SPEC_V2" '{spec:$spec,prune:true}')"
diff="$(curl -s "${AUTH[@]}" -X POST --data-binary "$diff_body" \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}/openapi/diff")"
echo "$diff" | jq -c '{removed:[.routes.removed[]|.path],breaking}'
echo "$diff" | jq -e '
  ([.routes.removed[].path] | index("/openapi-demo/health")) != null
  and (.routes.orphaned | length) == 0
  and (.breaking | length) > 0
' >/dev/null || { echo "unexpected prune diff: $diff" >&2; exit 1; }

echo "==> reimport v2 and publish"
apply_body="$(jq -n --rawfile spec "$SPEC_V2" \
  '{spec:$spec,mode:"publish",prune:true,pruneOldest:true,message:"openapi reimport demo"}')"
reimported="$(curl -s "${AUTH[@]}" -X PUT --data-binary "$apply_body" \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}/openapi")"
echo "$reimported" | jq -c '{unchanged,revision,pendingPublish,
  routes:.product.routes,operations:.product.operationCount}'
echo "$reimported" | jq -e '
  .unchanged == false
  and .revision != null
  and (.product.routes | length) == 2
  and .product.operationCount == 3
' >/dev/null || { echo "unexpected reimport result: $reimported" >&2; exit 1; }

echo "==> routes after reimport"
curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/${GW}" \
  | jq -c '[.bundle.routes[] | select(.id | startswith("import-'"${PRODUCT}"'-"))
            | {id,pathPrefix,exact,methods}]'
curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/${GW}" \
  | jq -e '[.bundle.routes[] | select(.id | startswith("import-'"${PRODUCT}"'-"))] | length == 2' \
  >/dev/null || { echo "health route was not pruned" >&2; exit 1; }

echo "==> unchanged reimport is a no-op"
noop_body="$(jq -n --rawfile spec "$SPEC_V2" '{spec:$spec}')"
noop="$(curl -s "${AUTH[@]}" -X PUT --data-binary "$noop_body" \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}/openapi")"
echo "$noop" | jq -c '{unchanged,pendingPublish,revision}'
echo "$noop" | jq -e '.unchanged == true and .revision == null' >/dev/null \
  || { echo "reimport was not idempotent: $noop" >&2; exit 1; }

echo "==> developer endpoints"
curl -s "${AUTH[@]}" "${API}/v1/me/catalog" \
  | jq -c --arg product "$PRODUCT" '.items[] | select(.name==$product) | {name,version,operationCount,openapi}'
curl -s -o /dev/null -w '    raw spec: %{http_code}\n' "${AUTH[@]}" \
  "${API}/v1/me/catalog/${PRODUCT}/openapi"

rm -f "$SPEC_V1" "$SPEC_V2"
echo "OpenAPI import and reimport work."
