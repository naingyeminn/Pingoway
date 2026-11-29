#!/usr/bin/env bash
# Enable OAuth2 for the demo consumer, provision a Keycloak client, and call
# the published API with a client-credentials token.
#
#   ./scripts/oauth-demo.sh [VIP]
#
# Requires the HTTPS ingress and `scripts/gateway-ingress.sh` (which configures
# the Keycloak admin client and audience scope).
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
CA="${CA:-$PWD/.local/tls/ca.crt}"
VIP="${1:-${VIP:-}}"
TOKEN="${TOKEN:-dev-token}"
PORTAL_URL="${PORTAL_URL:-https://portal.pingoway.test}"
KEYCLOAK_URL="${KEYCLOAK_URL:-https://keycloak.pingoway.test}"
API_URL="${API_URL:-https://api.pingoway.test}"
CLIENT_ID="${CLIENT_ID:-pingoway-consumer-demo}"

if [ -z "$VIP" ]; then
  VIP="$(kubectl -n "$NS" get gateway pingoway -o jsonpath='{.status.addresses[0].value}')"
fi
[ -n "$VIP" ] || { echo "no VIP" >&2; exit 1; }

curl_opts=(--cacert "$CA"
  --resolve "portal.pingoway.test:443:${VIP}"
  --resolve "keycloak.pingoway.test:443:${VIP}"
  --resolve "api.pingoway.test:443:${VIP}")

auth=(-H "authorization: Bearer ${TOKEN}")

echo "==> enable oauth2 on consumer_auth policies that allow demo"
bundle="$(curl -s "${curl_opts[@]}" "${auth[@]}" \
  "${PORTAL_URL}/v1/namespaces/${NS}/gateways/edge" | jq '.bundle')"
updated="$(jq '
  .policies |= map(
    if .kind == "consumer_auth"
       and ((.config.consumers // []) | index("demo"))
    then .config.methods = (((.config.methods // ["api_key"]) + ["oauth2"]) | unique)
    else . end
  )
' <<<"$bundle")"

curl -s "${curl_opts[@]}" -X PUT "${auth[@]}" -H 'content-type: application/json' \
  --data-binary "$updated" \
  "${PORTAL_URL}/v1/namespaces/${NS}/gateways/edge/draft" >/dev/null
curl -s "${curl_opts[@]}" -X POST "${auth[@]}" -H 'content-type: application/json' \
  -d '{"message":"oauth demo","pruneOldest":true}' \
  "${PORTAL_URL}/v1/namespaces/${NS}/gateways/edge/publish" >/dev/null
sleep 3

echo "==> provision a fresh OAuth2 client for demo"
curl -s "${curl_opts[@]}" -X DELETE "${auth[@]}" \
  "${PORTAL_URL}/v1/namespaces/${NS}/consumers/demo/oauth-client" >/dev/null || true
client="$(curl -s "${curl_opts[@]}" -X POST "${auth[@]}" \
  "${PORTAL_URL}/v1/namespaces/${NS}/consumers/demo/oauth-client")"
client_secret="$(echo "$client" | jq -r '.clientSecret // empty')"
token_endpoint="$(echo "$client" | jq -r '.tokenEndpoint // empty')"
if [ -z "$client_secret" ] || [ -z "$token_endpoint" ]; then
  echo "could not provision an OAuth2 client: $client" >&2
  exit 1
fi
echo "    client: ${CLIENT_ID}"
echo "    secret: ${client_secret}   # rotated by this script"

echo "==> client-credentials token"
access_token="$(curl -s "${curl_opts[@]}" -X POST "$token_endpoint" \
  -d grant_type=client_credentials \
  -d client_id="$CLIENT_ID" \
  -d client_secret="$client_secret" | jq -r '.access_token // empty')"
if [ -z "$access_token" ]; then
  echo "token endpoint returned no access_token" >&2
  exit 1
fi
echo "    token: ${#access_token} chars"

code=""
for _ in $(seq 1 15); do
  code="$(curl -s "${curl_opts[@]}" -o /dev/null -w '%{http_code}' \
    -H "authorization: Bearer ${access_token}" "$API_URL/")"
  [ "$code" = "200" ] && break
  sleep 1
done
echo "    api (oauth2) -> ${code}"
[ "$code" = "200" ] || exit 1

echo "OAuth2 works."
