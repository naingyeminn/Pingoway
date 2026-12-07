#!/usr/bin/env bash
# Install the demo Keycloak profile and point the control plane at it.
#
#   ./scripts/keycloak-demo.sh
#   PUBLISH=1 ./scripts/keycloak-demo.sh
#
# The demo profile is non-HA: one CNPG instance and two Keycloak replicas.
# Realm, clients, groups, and demo users are imported by keycloak-config-cli.
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER="${CLUSTER:-pingoway}"
NS="${NS:-pingoway}"
REALM="${REALM:-pingoway}"
USER_NAME="${USER_NAME:-alice}"
USER_PASSWORD="${USER_PASSWORD:-alice}"
PUBLISH="${PUBLISH:-0}"
KEYCLOAK_PUBLIC="${KEYCLOAK_PUBLIC:-https://portal.pingoway.test/iam}"
KEYCLOAK_INTERNAL="${KEYCLOAK_INTERNAL:-http://keycloak-service.pingoway.svc.cluster.local:8080/iam}"

for bin in kubectl curl jq; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done
if [ "$REALM" != "pingoway" ]; then
  echo "the declarative demo realm is named 'pingoway'; REALM overrides are not supported" >&2
  exit 1
fi

kubectl config use-context "kind-${CLUSTER}" >/dev/null

if ! kubectl get crd keycloaks.k8s.keycloak.org >/dev/null 2>&1; then
  ./scripts/install-keycloak-operators.sh
fi

echo "==> installing the demo Keycloak profile"
./scripts/keycloak-config.sh demo

# Keep the existing BFF Secrets aligned with the declarative client secrets.
# bff-demo.sh also does this, but keycloak-demo.sh is useful on its own.
sync_bff_secret() {
  local name="$1" key="$2" value
  kubectl -n "$NS" get secret "$name" >/dev/null 2>&1 || return 0
  value="$(kubectl -n "$NS" get secret keycloak-client-secrets \
    -o "jsonpath={.data.$key}" | base64 -d)"
  kubectl -n "$NS" patch secret "$name" --type merge \
    -p "$(jq -n --arg value "$value" '{stringData:{"client-secret":$value}}')" >/dev/null
}
sync_bff_secret control-plane-bff BFF_CLIENT_SECRET
sync_bff_secret control-plane-oauth CONTROL_PLANE_CLIENT_SECRET
sync_bff_secret control-plane-user-admin USER_ADMIN_CLIENT_SECRET
sync_bff_secret control-plane-consumer-bff CONSUMER_BFF_CLIENT_SECRET

echo "==> pointing the control plane at ${KEYCLOAK_PUBLIC}/realms/${REALM}"
kubectl -n "$NS" patch deployment control-plane --type=strategic -p "$(cat <<JSON
{"spec":{"template":{"spec":{"containers":[{"name":"control-plane","env":[
  {"name":"PINGOWAY_OIDC_ISSUER","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}"},
  {"name":"PINGOWAY_OIDC_AUDIENCE","value":"pingoway-portal"},
  {"name":"PINGOWAY_OIDC_JWKS","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/certs"},
  {"name":"PINGOWAY_OIDC_ROLES_CLAIM","value":"realm_access.roles"},
  {"name":"PINGOWAY_OIDC_NAME_CLAIM","value":"preferred_username"},
  {"name":"PINGOWAY_OIDC_ROLE_PREFIX","value":"pingoway-"}
]}]}}}}
JSON
)" >/dev/null

kubectl -n "$NS" rollout restart deployment/control-plane >/dev/null
kubectl -n "$NS" rollout status deployment/control-plane --timeout=180s

echo "==> minting a token via password grant"
kubectl -n "$NS" port-forward svc/keycloak-service 18081:8080 >/dev/null 2>&1 & KPF=$!
kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 & CPF=$!
cleanup() { kill "$KPF" "$CPF" 2>/dev/null || true; }
trap cleanup EXIT
for _ in $(seq 1 30); do
  curl -sf -o /dev/null "http://127.0.0.1:18081/iam/realms/master" \
    && curl -sf -o /dev/null http://127.0.0.1:18080/healthz \
    && break
  sleep 1
done

response="$(curl -s -X POST \
  "http://127.0.0.1:18081/iam/realms/${REALM}/protocol/openid-connect/token" \
  -d grant_type=password -d client_id=pingoway-demo-tokens \
  -d username="$USER_NAME" -d password="$USER_PASSWORD" -d scope=openid)"
token="$(jq -r '.access_token // empty' <<<"$response")"
if [ -z "$token" ]; then
  echo "token request failed: $response" >&2
  exit 1
fi

echo -n 'whoami: '
whoami_body="$(curl -sS --max-time 10 -H "authorization: Bearer ${token}" http://127.0.0.1:18080/v1/whoami)"
echo "$whoami_body"
case "$whoami_body" in
  *'"name"'*) ;;
  *) echo "whoami failed; Keycloak or the control plane is not ready" >&2; exit 1 ;;
esac

if [ "$PUBLISH" = "1" ]; then
  echo "==> publishing edge"
  curl -sS -X POST \
    -H "authorization: Bearer ${token}" -H 'content-type: application/json' \
    -d '{"message":"keycloak demo"}' \
    "http://127.0.0.1:18080/v1/namespaces/${NS}/gateways/edge/publish" | jq -c '{revision, sequence, hash}'
fi
