#!/usr/bin/env bash
# Create three versions of a sample greetings API, publish them, deprecate v1,
# and verify URI routing plus deprecated-version subscription gating.
#
#   ./scripts/versioning-demo.sh
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
TOKEN="${TOKEN:-dev-token}"
GW="${GW:-edge}"
UPSTREAM="${UPSTREAM:-example-app}"
HOST="${HOST:-api.pingoway.test}"
CONSUMER="${CONSUMER:-demo}"
FAMILY="${FAMILY:-greetings}"
SAMPLES="deploy/samples/versioning"

for bin in kubectl curl jq; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 & CP=$!
kubectl -n "$NS" port-forward svc/data-plane 18000:80 >/dev/null 2>&1 & DP=$!
cleanup() {
  kill "$CP" "$DP" 2>/dev/null || true
  rm -f "${DEPRECATED_BODY:-}" "${CURRENT_BODY:-}"
}
trap cleanup EXIT

for _ in $(seq 1 30); do
  curl -sf -o /dev/null http://127.0.0.1:18080/healthz && break
  sleep 1
done

API=http://127.0.0.1:18080
AUTH=(-H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json')

echo "==> reset ${FAMILY} products"
for product in greetings-v1 greetings-v2beta1 greetings-v2; do
  curl -s -o /dev/null "${AUTH[@]}" -X DELETE \
    "${API}/v1/namespaces/${NS}/catalog/${product}?force=true" || true
done

echo "==> reset sample routes and add version markers"
bundle="$(curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/${GW}" | jq '.bundle')"
updated="$(jq '
  .routes |= map(select((.id | startswith("import-greetings-")) | not))
  | .policies |= map(select((.id | startswith("greetings-")) | not))
  | .policies += [
      { "id": "greetings-v1-mark", "kind": "header_transform",
        "config": { "responseSet": { "x-greetings-version": "v1" } } },
      { "id": "greetings-v2beta1-mark", "kind": "header_transform",
        "config": { "responseSet": { "x-greetings-version": "v2beta1" } } },
      { "id": "greetings-v2-mark", "kind": "header_transform",
        "config": { "responseSet": { "x-greetings-version": "v2" } } }
    ]
' <<<"$bundle")"
curl -s -o /dev/null "${AUTH[@]}" -X PUT --data-binary "$updated" \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/draft"

import_version() {
  local name="$1" file="$2" policy="$3"
  local body
  body="$(jq -n --rawfile spec "$file" \
    --arg gateway "$GW" --arg upstream "$UPSTREAM" --arg name "$name" \
    --arg host "$HOST" --arg family "$FAMILY" --arg policy "$policy" '
    {gateway:$gateway,upstream:$upstream,name:$name,host:$host,
     family:$family,policies:[$policy],listed:true,spec:$spec}')"
  curl -s "${AUTH[@]}" -X POST -d "$body" \
    "${API}/v1/namespaces/${NS}/catalog/import-openapi" \
    | jq -c '{product:.product|{name,version,family,stability,prerelease},routes,warnings}'
}

echo "==> import v1, v2beta1, and v2"
import_version greetings-v1 "${SAMPLES}/greetings-v1.yaml" greetings-v1-mark
import_version greetings-v2beta1 "${SAMPLES}/greetings-v2beta1.yaml" greetings-v2beta1-mark
import_version greetings-v2 "${SAMPLES}/greetings-v2.yaml" greetings-v2-mark

echo "==> publish products and gateway"
for product in greetings-v1 greetings-v2beta1 greetings-v2; do
  curl -s -o /dev/null "${AUTH[@]}" -X PATCH \
    -d '{"state":"published","listed":true}' \
    "${API}/v1/namespaces/${NS}/catalog/${product}"
done
curl -s "${AUTH[@]}" -X POST \
  -d '{"message":"versioning samples","pruneOldest":true}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/publish" \
  | jq -c '{revision,pruned}'

echo "==> deprecate v1"
curl -s "${AUTH[@]}" -X PATCH \
  -d '{"deprecated":true,"sunsetAt":"2027-06-01","replacement":"greetings-v2"}' \
  "${API}/v1/namespaces/${NS}/catalog/greetings-v1" \
  | jq -c '{name,version,deprecated,sunsetAt,replacement}'

echo "==> route checks (the demo upstream returns 404; the marker header proves the route)"
check_version() {
  local path="$1" expected="$2" actual=""
  for _ in $(seq 1 10); do
    actual="$(curl -s -D - -o /dev/null -H "Host: ${HOST}" \
      "http://127.0.0.1:18000${path}" \
      | awk 'tolower($1)=="x-greetings-version:" {print $2}' \
      | tr -d '\r' | tail -1)"
    [ "$actual" = "$expected" ] && break
    sleep 1
  done
  printf '    %-24s %s\n' "$path" "${actual:-none}"
  [ "$actual" = "$expected" ] || { echo "expected ${expected} for ${path}" >&2; exit 1; }
}
check_version /v1/greetings v1
check_version /v2beta1/greetings v2beta1
check_version /v2/greetings v2

echo "==> subscription gating"
DEPRECATED_BODY="$(mktemp)"
CURRENT_BODY="$(mktemp)"
consumer_state="$(curl -s -o /dev/null -w '%{http_code}' \
  "${AUTH[@]}" "${API}/v1/namespaces/${NS}/consumers/${CONSUMER}")"
if [ "$consumer_state" = "200" ]; then
  code="$(curl -s -o "$DEPRECATED_BODY" -w '%{http_code}' "${AUTH[@]}" -X POST \
    -d "{\"consumer\":\"${CONSUMER}\",\"product\":\"greetings-v1\",\"message\":\"versioning demo\"}" \
    "${API}/v1/me/subscriptions")"
  echo "    v1 subscription: ${code}"
  jq -c '.error | {code,message,details}' "$DEPRECATED_BODY"
  [ "$code" = "409" ] || { echo "expected 409 for deprecated v1" >&2; exit 1; }

  code="$(curl -s -o "$CURRENT_BODY" -w '%{http_code}' "${AUTH[@]}" -X POST \
    -d "{\"consumer\":\"${CONSUMER}\",\"product\":\"greetings-v2\",\"message\":\"versioning demo\"}" \
    "${API}/v1/me/subscriptions")"
  echo "    v2 subscription: ${code}"
  [ "$code" = "201" ] || { echo "expected 201 for v2" >&2; exit 1; }
else
  echo "    consumer ${CONSUMER} not found; skipping subscription checks"
fi

echo "==> catalog"
curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/catalog?limit=100" \
  | jq -c '[.items[] | select(.family=="'"${FAMILY}"'")
            | {name,version,stability,prerelease,deprecated,replacement}]'

echo "Versioning samples are live."
