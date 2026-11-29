#!/usr/bin/env bash
# Migrate the demo route from inline API keys to a hashed consumer credential.
#
# Creates consumer `demo`, issues an API key, switches the `example-api` route
# to a consumer_auth policy, publishes, and verifies 401/200.
#
#   ./scripts/consumer-demo.sh
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
TOKEN="${TOKEN:-dev-token}"
CONSUMER="${CONSUMER:-demo}"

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

echo "==> consumer ${CONSUMER}"
code="$(curl -s -o /dev/null -w '%{http_code}' -X POST "${AUTH[@]}" \
  -d "{\"name\":\"${CONSUMER}\",\"displayName\":\"Demo consumer\",\"ownerEmail\":\"demo@example.com\"}" \
  "${API}/v1/namespaces/${NS}/consumers")"
echo "    create: ${code} (201 created, 409 already exists)"

key="$(curl -s -X POST "${AUTH[@]}" "${API}/v1/namespaces/${NS}/consumers/${CONSUMER}/keys" | jq -r '.key')"
if [ -z "$key" ] || [ "$key" = "null" ]; then
  echo "could not create a key" >&2
  exit 1
fi

echo "==> switching example-api to consumer_auth"
bundle="$(curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/edge" | jq '.bundle')"
updated="$(jq --arg consumer "$CONSUMER" '
  .policies = (
    ((.policies // []) | map(select(.id != "partner-keys" and .id != "demo-auth")))
    + [{ "id": "demo-auth", "kind": "consumer_auth",
         "config": { "consumers": [$consumer], "methods": ["api_key"] } }]
  )
  | .routes = (.routes | map(
      if .id == "example-api"
      then .policies = ((.policies // []) | map(select(. != "partner-keys" and . != "demo-auth")) + ["demo-auth"])
      else .
      end))
' <<<"$bundle")"

curl -s -o /dev/null -w '    save: %{http_code}\n' -X PUT "${AUTH[@]}" \
  --data-binary "$updated" "${API}/v1/namespaces/${NS}/gateways/edge/draft"
curl -s -o /dev/null -w '    publish: %{http_code}\n' -X POST "${AUTH[@]}" \
  -d '{"message":"hashed consumer credentials","pruneOldest":true}' \
  "${API}/v1/namespaces/${NS}/gateways/edge/publish"
kill "$PF" 2>/dev/null || true
trap - EXIT

sleep 3
kubectl -n "$NS" port-forward svc/data-plane 18000:80 >/dev/null 2>&1 & DP=$!
trap 'kill "$DP" 2>/dev/null || true' EXIT
sleep 1

no_key="$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: api.pingoway.test' http://127.0.0.1:18000/)"
with_key="$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: api.pingoway.test' -H "x-api-key: ${key}" http://127.0.0.1:18000/)"

echo "    without key: ${no_key} (expect 401)"
echo "    with key:    ${with_key} (expect 200)"
[ "$no_key" = "401" ] && [ "$with_key" = "200" ] || exit 1

cat <<EOF

Consumer credentials work.

  Consumer: ${CONSUMER}
  API key:  ${key}

The key is stored only as a SHA-256 hash in a Secret; rotate it from the
portal's Consumers tab (or POST .../consumers/${CONSUMER}/keys again).

EOF
