#!/usr/bin/env bash
# Exercise self-service consumer creation and the per-user Keycloak limit.
#
#   ./scripts/consumer-self-service-demo.sh
#
# Bob starts with the default limit (5). The script creates consumers, checks
# the quota, lowers the limit with the `pingowayConsumerLimit` Keycloak user
# attribute, disables self-service with 0, and verifies a static token cannot
# use the self-service endpoint.
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
CONSUMER_USER="${CONSUMER_USER:-bob}"
CONSUMER_PASSWORD="${CONSUMER_PASSWORD:-bob}"
REALM="${REALM:-pingoway}"
KEYCLOAK_CLIENT="${KEYCLOAK_CLIENT:-pingoway-portal}"
API_URL="${API_URL:-https://portal.pingoway.test}"
KEYCLOAK_URL="${KEYCLOAK_URL:-https://keycloak.pingoway.test}"
CA="${CA:-$PWD/.local/tls/ca.crt}"
VIP="${VIP:-}"

for bin in kubectl curl jq; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

if [ -z "$VIP" ]; then
  VIP="$(kubectl -n "$NS" get gateway pingoway -o jsonpath='{.status.addresses[0].value}' 2>/dev/null || true)"
fi
[ -n "$VIP" ] || { echo "no Gateway VIP; run ./scripts/gateway-ingress.sh" >&2; exit 1; }
CURL=(--cacert "$CA"
  --resolve "portal.pingoway.test:443:${VIP}"
  --resolve "keycloak.pingoway.test:443:${VIP}")

kc() { kubectl -n "$NS" exec keycloak-0 -- /opt/keycloak/bin/kcadm.sh "$@"; }
kc config credentials --server http://localhost:8080 --realm master \
  --user "${KEYCLOAK_ADMIN_USER:-admin}" --password "${KEYCLOAK_ADMIN_PASSWORD:-admin}" >/dev/null

user_id="$(kc get users -r "$REALM" -q username="$CONSUMER_USER" \
  --fields id,username --format csv --noquotes | tail -1 | tr -d '\r' | cut -d, -f1)"
[ -n "$user_id" ] || { echo "Keycloak user ${CONSUMER_USER} not found" >&2; exit 1; }

set_limit() {
  if [ -z "${1:-}" ]; then
    kc update "users/${user_id}" -r "$REALM" -s 'attributes.pingowayConsumerLimit=[]' >/dev/null
  else
    kc update "users/${user_id}" -r "$REALM" \
      -s "attributes.pingowayConsumerLimit=[\"${1}\"]" >/dev/null
  fi
}

echo "==> ${CONSUMER_USER} token"
token="$(curl -s "${CURL[@]}" -X POST \
  "${KEYCLOAK_URL}/realms/${REALM}/protocol/openid-connect/token" \
  -d grant_type=password -d client_id="$KEYCLOAK_CLIENT" \
  -d username="$CONSUMER_USER" -d password="$CONSUMER_PASSWORD" \
  -d scope=openid | jq -r '.access_token // empty')"
[ -n "$token" ] || { echo "could not mint a token; is Keycloak ready?" >&2; exit 1; }

api() {
  local method="$1" path="$2" body="${3:-}"
  if [ -n "$body" ]; then
    curl -s "${CURL[@]}" -X "$method" -H "authorization: Bearer ${token}" \
      -H 'content-type: application/json' -d "$body" "${API_URL}${path}"
  else
    curl -s "${CURL[@]}" -X "$method" -H "authorization: Bearer ${token}" \
      "${API_URL}${path}"
  fi
}

status() {
  local method="$1" path="$2" body="${3:-}"
  if [ -n "$body" ]; then
    curl -s -o /tmp/pingoway-self-service.json -w '%{http_code}' "${CURL[@]}" \
      -X "$method" -H "authorization: Bearer ${token}" \
      -H 'content-type: application/json' -d "$body" "${API_URL}${path}"
  else
    curl -s -o /tmp/pingoway-self-service.json -w '%{http_code}' "${CURL[@]}" \
      -X "$method" -H "authorization: Bearer ${token}" "${API_URL}${path}"
  fi
}

cleanup() {
  local names
  names="$(api GET /v1/me/consumers | jq -r '.items[].name' 2>/dev/null || true)"
  for name in $names; do
    case "$name" in
      bob-self-*) api DELETE "/v1/me/consumers/${name}" >/dev/null 2>&1 || true ;;
    esac
  done
}

trap 'cleanup; set_limit ""' EXIT

echo "==> reset ${CONSUMER_USER} to the default limit"
set_limit ""
cleanup

echo "==> default limit from GET /v1/me/consumers"
api GET /v1/me/consumers | jq -c '.quota'

echo "==> create five consumers"
for i in $(seq 1 5); do
  code="$(status POST /v1/me/consumers "{\"name\":\"bob-self-${i}\",\"displayName\":\"Bob self ${i}\"}")"
  [ "$code" = "201" ] || { echo "create ${i} returned ${code}: $(cat /tmp/pingoway-self-service.json)" >&2; exit 1; }
done
echo "    five created"

echo "==> sixth consumer"
code="$(status POST /v1/me/consumers '{"name":"bob-self-six","displayName":"Bob self six"}')"
echo "    status=${code} body=$(jq -c . /tmp/pingoway-self-service.json)"
[ "$code" = "409" ] || exit 1
[ "$(jq -r '.error.code' /tmp/pingoway-self-service.json)" = "consumer_quota_exceeded" ] || exit 1

echo "==> lower the per-user limit to 2"
set_limit 2
api GET /v1/me/consumers | jq -c '.quota'
code="$(status POST /v1/me/consumers '{"name":"bob-self-again","displayName":"Bob self again"}')"
echo "    next create status=${code} body=$(jq -c . /tmp/pingoway-self-service.json)"
[ "$code" = "409" ] || exit 1
[ "$(jq -r '.error.details.limit' /tmp/pingoway-self-service.json)" = "2" ] || exit 1

echo "==> disable self-service for ${CONSUMER_USER}"
set_limit 0
code="$(status POST /v1/me/consumers '{"name":"bob-self-disabled","displayName":"Bob disabled"}')"
echo "    status=${code} body=$(jq -c . /tmp/pingoway-self-service.json)"
[ "$code" = "403" ] || exit 1
[ "$(jq -r '.error.code' /tmp/pingoway-self-service.json)" = "self_service_disabled" ] || exit 1

echo "==> delete one and recreate at the default limit"
set_limit ""
cleanup
for i in 1 2 3 4; do
  status POST /v1/me/consumers "{\"name\":\"bob-self-${i}\"}" >/dev/null
done
status DELETE /v1/me/consumers/bob-self-1 >/dev/null
code="$(status POST /v1/me/consumers '{"name":"bob-self-replacement"}')"
echo "    replacement status=${code}"
[ "$code" = "201" ] || exit 1

echo "==> static publisher token cannot self-create"
code="$(curl -s -o /tmp/pingoway-self-service.json -w '%{http_code}' "${CURL[@]}" \
  -X POST -H 'authorization: Bearer dev-token' -H 'content-type: application/json' \
  -d '{"name":"static-self"}' "${API_URL}/v1/me/consumers")"
echo "    status=${code} body=$(jq -c . /tmp/pingoway-self-service.json)"
[ "$code" = "403" ] || exit 1
[ "$(jq -r '.error.code' /tmp/pingoway-self-service.json)" = "subject_required" ] || exit 1

cleanup
echo "Self-service consumer creation works."
