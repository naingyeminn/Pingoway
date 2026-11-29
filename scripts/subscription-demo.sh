#!/usr/bin/env bash
# End-to-end catalog demo: publish a product, request it as a developer,
# approve it, call the API, unlist/relist it, then revoke and reject.
#
#   ./scripts/subscription-demo.sh
#
# Uses the demo gateway (`edge`) and creates a dedicated `subscriber` consumer
# and `catalog-api` route so it does not disturb the other demos.
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
TOKEN="${TOKEN:-dev-token}"
CONSUMER="${CONSUMER:-subscriber}"
PRODUCT="${PRODUCT:-weather-api}"
ROUTE="${ROUTE:-catalog-api}"

for bin in kubectl curl jq; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 & CP=$!
kubectl -n "$NS" port-forward svc/data-plane 18000:80 >/dev/null 2>&1 & DP=$!
trap 'kill "$CP" "$DP" 2>/dev/null || true' EXIT
for _ in $(seq 1 30); do
  curl -sf -o /dev/null http://127.0.0.1:18080/healthz && break
  sleep 1
done

API=http://127.0.0.1:18080
AUTH=(-H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json')

api_call() {
  local key="$1"
  curl -s -o /dev/null -w '%{http_code}' \
    -H 'Host: api.pingoway.test' -H "x-api-key: ${key}" \
    http://127.0.0.1:18000/catalog
}

wait_for() {
  local want="$1" key="$2" code=""
  for _ in $(seq 1 30); do
    code="$(api_call "$key")"
    [ "$code" = "$want" ] && { echo "$code"; return 0; }
    sleep 1
  done
  echo "$code"
  return 1
}

echo "==> gateway route ${ROUTE} gated by catalog subscriptions"
bundle="$(curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/edge" | jq '.bundle')"
updated="$(jq --arg route "$ROUTE" '
  .policies = (
    ((.policies // []) | map(select(.id != "catalog-auth")))
    + [{ "id": "catalog-auth", "kind": "consumer_auth",
         "config": { "methods": ["api_key"], "subscriptions": true } }]
  )
  | .routes = (
      ((.routes // []) | map(select(.id != $route)))
      + [{ "id": $route, "host": "api.pingoway.test", "pathPrefix": "/catalog",
           "methods": ["GET", "HEAD"], "priority": 10,
           "upstream": "example-app", "stripPrefix": true,
           "policies": ["catalog-auth", "branding"] }]
    )
' <<<"$bundle")"
curl -s "${AUTH[@]}" -X PUT --data-binary "$updated" \
  "${API}/v1/namespaces/${NS}/gateways/edge/draft" >/dev/null
curl -s "${AUTH[@]}" -X POST -d '{"message":"catalog demo route","pruneOldest":true}' \
  "${API}/v1/namespaces/${NS}/gateways/edge/publish" >/dev/null

echo "==> consumer ${CONSUMER} and API key"
code="$(curl -s -o /dev/null -w '%{http_code}' -X POST "${AUTH[@]}" \
  -d "{\"name\":\"${CONSUMER}\",\"displayName\":\"Catalog subscriber\",\"ownerEmail\":\"subscriber@example.com\"}" \
  "${API}/v1/namespaces/${NS}/consumers")"
echo "    create: ${code} (201 created, 409 already exists)"
key="$(curl -s -X POST "${AUTH[@]}" \
  "${API}/v1/namespaces/${NS}/consumers/${CONSUMER}/keys" | jq -r '.key')"
[ -n "$key" ] && [ "$key" != "null" ] || { echo "could not create a key" >&2; exit 1; }

echo "==> publish ${PRODUCT}"
curl -s "${AUTH[@]}" -X DELETE \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}?force=true" >/dev/null || true
curl -s "${AUTH[@]}" -X POST -d "{
  \"name\":\"${PRODUCT}\",
  \"title\":\"Weather API\",
  \"description\":\"Current conditions and forecasts\",
  \"version\":\"v1\",
  \"gateway\":\"edge\",
  \"routes\":[\"${ROUTE}\"],
  \"docsUrl\":\"https://docs.pingoway.test/weather\",
  \"listed\":true
}" "${API}/v1/namespaces/${NS}/catalog" >/dev/null
curl -s "${AUTH[@]}" -X PATCH -d '{"state":"published"}' \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}" | jq -c '{name,state,listed,routes}'

echo "==> unsubscribed consumer"
sleep 2
echo "    api -> $(api_call "$key") (expect 401)"

echo "==> developer requests access"
curl -s "${AUTH[@]}" -X POST -d "{
  \"product\":\"${PRODUCT}\",
  \"consumer\":\"${CONSUMER}\",
  \"message\":\"We need this for our dashboard\"
}" "${API}/v1/me/subscriptions" | jq -c '{name,phase,consumer,product}'
echo "    api while pending -> $(wait_for 401 "$key" || true) (expect 401)"

echo "==> publisher approves"
curl -s "${AUTH[@]}" -X POST -d '{"reason":"approved for demo"}' \
  "${API}/v1/namespaces/${NS}/subscriptions/sub-${CONSUMER}-${PRODUCT}/approve" \
  | jq -c '{name,phase,decidedBy}'
echo "    api after approval -> $(wait_for 200 "$key") (expect 200)"

echo "==> unlisted products stay usable by direct link"
curl -s "${AUTH[@]}" -X PATCH -d '{"listed":false}' \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}" >/dev/null
listed="$(curl -s "${AUTH[@]}" "${API}/v1/me/catalog" | jq --arg product "$PRODUCT" '[.items[].name] | index($product)')"
detail="$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" \
  "${API}/v1/me/catalog/${PRODUCT}")"
echo "    browse contains product: ${listed} (expect null)"
echo "    direct link:              ${detail} (expect 200)"
echo "    api still works:          $(api_call "$key") (expect 200)"
curl -s "${AUTH[@]}" -X PATCH -d '{"listed":true}' \
  "${API}/v1/namespaces/${NS}/catalog/${PRODUCT}" >/dev/null

echo "==> publisher revokes"
curl -s "${AUTH[@]}" -X POST -d '{"reason":"demo revocation"}' \
  "${API}/v1/namespaces/${NS}/subscriptions/sub-${CONSUMER}-${PRODUCT}/revoke" \
  | jq -c '{name,phase,reason}'
echo "    api after revoke -> $(wait_for 401 "$key") (expect 401)"

echo "==> developer resubmits, publisher rejects"
curl -s "${AUTH[@]}" -X POST -d "{
  \"product\":\"${PRODUCT}\",\"consumer\":\"${CONSUMER}\",\"message\":\"please reconsider\"
}" "${API}/v1/me/subscriptions" >/dev/null
curl -s "${AUTH[@]}" -X POST -d '{"reason":"not a fit yet"}' \
  "${API}/v1/namespaces/${NS}/subscriptions/sub-${CONSUMER}-${PRODUCT}/reject" \
  | jq -c '{name,phase,reason}'

echo "==> developer requests once more and is approved"
curl -s "${AUTH[@]}" -X POST -d "{
  \"product\":\"${PRODUCT}\",\"consumer\":\"${CONSUMER}\",\"message\":\"updated use case\"
}" "${API}/v1/me/subscriptions" >/dev/null
curl -s "${AUTH[@]}" -X POST -d '{"reason":"approved after review"}' \
  "${API}/v1/namespaces/${NS}/subscriptions/sub-${CONSUMER}-${PRODUCT}/approve" >/dev/null
echo "    api -> $(wait_for 200 "$key") (expect 200)"

echo "==> developer subscription list"
curl -s "${AUTH[@]}" \
  "${API}/v1/me/subscriptions?consumer=${CONSUMER}" \
  | jq -c '.items[] | {product,phase,gateway,routes}'

cat <<EOF

Catalog subscriptions work.

  Product:    ${PRODUCT} (edge/${ROUTE})
  Consumer:   ${CONSUMER}
  API key:    ${key}
  Portal:     https://portal.pingoway.test/developer/catalog/${PRODUCT}

EOF
