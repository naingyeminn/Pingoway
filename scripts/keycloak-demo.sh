#!/usr/bin/env bash
# Point the control plane at a real Keycloak realm and log in with a password
# grant. Configures realm, public client, realm role, user and audience mapper
# idempotently.
#
#   ./scripts/keycloak-demo.sh
#   PUBLISH=1 ./scripts/keycloak-demo.sh
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER="${CLUSTER:-pingoway}"
NS="${NS:-pingoway}"
REALM="${REALM:-pingoway}"
CLIENT="${CLIENT:-pingoway-portal}"
USER_NAME="${USER_NAME:-alice}"
USER_PASSWORD="${USER_PASSWORD:-alice}"
ROLE="${ROLE:-pingoway-publisher}"
# Public issuer (browser) and in-cluster addresses are different: the browser
# reaches Keycloak through a port-forward, the control plane fetches JWKS over
# the Service.
KEYCLOAK_PUBLIC="${KEYCLOAK_PUBLIC:-https://keycloak.pingoway.test}"
KEYCLOAK_INTERNAL="${KEYCLOAK_INTERNAL:-http://keycloak-service.pingoway.svc.cluster.local:8080}"
KEYCLOAK_ADMIN_USER="${KEYCLOAK_ADMIN_USER:-admin}"
KEYCLOAK_ADMIN_PASSWORD="${KEYCLOAK_ADMIN_PASSWORD:-admin}"

for bin in kubectl curl jq python3; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl config use-context "kind-${CLUSTER}" >/dev/null

KC="/opt/keycloak/bin/kcadm.sh"

if ! kubectl get crd keycloaks.k8s.keycloak.org >/dev/null 2>&1; then
  ./scripts/install-keycloak-operators.sh
fi

echo "==> keycloak operator resources"
kubectl apply -f deploy/optional/keycloak.yaml >/dev/null
for _ in $(seq 1 120); do
  ready="$(kubectl -n "$NS" get keycloak keycloak -o jsonpath='{.status.conditions[?(@.type=="Ready")].status}' 2>/dev/null || true)"
  [ "$ready" = "True" ] && break
  sleep 5
done
if [ "${ready:-}" != "True" ]; then
  echo "Keycloak did not become Ready" >&2
  kubectl -n "$NS" get keycloak keycloak -o yaml >&2 || true
  exit 1
fi

KC_POD="${KEYCLOAK_POD:-$(kubectl -n "$NS" get pods \
  -l app.kubernetes.io/managed-by=keycloak-operator,app.kubernetes.io/instance=keycloak \
  -o jsonpath='{.items[0].metadata.name}')}"
[ -n "$KC_POD" ] || { echo "no operator-managed Keycloak pod found" >&2; exit 1; }
kc() { kubectl -n "$NS" exec "$KC_POD" -- "$KC" "$@"; }

echo "==> waiting for the admin API"
for _ in $(seq 1 120); do
  if kc config credentials --server http://localhost:8080 --realm master \
      --user "$KEYCLOAK_ADMIN_USER" --password "$KEYCLOAK_ADMIN_PASSWORD" >/dev/null 2>&1; then
    break
  fi
  sleep 2
done

echo "==> realm ${REALM}"
if ! kc get "realms/${REALM}" >/dev/null 2>&1; then
  kc create realms -s realm="$REALM" -s enabled=true >/dev/null
fi

# Demo only: this realm is served over http through a port-forward, so
# Keycloak must not mark its login cookies Secure.
kc update "realms/${REALM}" -s sslRequired=NONE >/dev/null

client_id="$(kc get clients -r "$REALM" -q clientId="$CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
if [ -z "$client_id" ]; then
  kc create clients -r "$REALM" \
    -s clientId="$CLIENT" -s enabled=true -s publicClient=true \
    -s directAccessGrantsEnabled=true -s 'redirectUris=["*"]' >/dev/null
  client_id="$(kc get clients -r "$REALM" -q clientId="$CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
fi

if ! kc get "roles/${ROLE}" -r "$REALM" >/dev/null 2>&1; then
  kc create roles -r "$REALM" -s name="$ROLE" >/dev/null
fi

user_id="$(kc get users -r "$REALM" -q username="$USER_NAME" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
if [ -z "$user_id" ]; then
  kc create users -r "$REALM" -s username="$USER_NAME" -s enabled=true \
    -s firstName=Alice -s lastName=Doe \
    -s email="${USER_NAME}@example.com" -s emailVerified=true >/dev/null
  user_id="$(kc get users -r "$REALM" -q username="$USER_NAME" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
fi

# Keycloak 26 rejects the password grant until the profile is complete.
kc update "users/${user_id}" -r "$REALM" -s firstName=Alice -s lastName=Doe >/dev/null
kc set-password -r "$REALM" --username "$USER_NAME" --new-password "$USER_PASSWORD" >/dev/null
kc add-roles -r "$REALM" --uusername "$USER_NAME" --rolename "$ROLE" >/dev/null 2>&1 || true

mappers="$(kc get "clients/${client_id}/protocol-mappers/models" -r "$REALM" \
  --fields name --format csv --noquotes 2>/dev/null || true)"
if ! echo "$mappers" | grep -qx 'pingoway-audience'; then
  kc create "clients/${client_id}/protocol-mappers/models" -r "$REALM" \
    -s name=pingoway-audience -s protocol=openid-connect \
    -s protocolMapper=oidc-audience-mapper \
    -s 'config."included.client.audience"='"$CLIENT" \
    -s 'config."access.token.claim"=true' \
    -s 'config."id.token.claim"=false' >/dev/null
fi

echo "==> pointing the control plane at ${KEYCLOAK_PUBLIC}/realms/${REALM}"
kubectl -n "$NS" patch deployment control-plane --type=strategic -p "$(cat <<JSON
{"spec":{"template":{"spec":{"containers":[{"name":"control-plane","env":[
  {"name":"PINGOWAY_OIDC_ISSUER","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}"},
  {"name":"PINGOWAY_OIDC_AUDIENCE","value":"${CLIENT}"},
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
  curl -sf -o /dev/null http://127.0.0.1:18081/realms/master \
    && curl -sf -o /dev/null http://127.0.0.1:18080/healthz \
    && break
  sleep 1
done

response="$(curl -s -X POST \
  "http://127.0.0.1:18081/realms/${REALM}/protocol/openid-connect/token" \
  -d grant_type=password -d client_id="$CLIENT" \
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

if [ "${PUBLISH:-0}" = "1" ]; then
  echo -n 'publish: '
  curl -s -o /dev/null -w '%{http_code}\n' -X POST \
    -H "authorization: Bearer ${token}" \
    -H 'content-type: application/json' \
    -d '{"message":"published via keycloak"}' \
    "http://127.0.0.1:18080/v1/namespaces/${NS}/gateways/edge/publish"
fi

echo
echo "Token (paste it into the portal's token field):"
echo "$token"
