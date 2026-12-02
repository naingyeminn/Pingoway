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
ADMIN_USER_NAME="${ADMIN_USER_NAME:-carol}"
ADMIN_USER_PASSWORD="${ADMIN_USER_PASSWORD:-carol}"
PUBLISHER_GROUP="${PUBLISHER_GROUP:-publishers}"
DEVELOPER_GROUP="${DEVELOPER_GROUP:-developers}"
ADMIN_GROUP="${ADMIN_GROUP:-admins}"
PENDING_GROUP="${PENDING_GROUP:-pending}"
PUBLISHER_ROLE="${PUBLISHER_ROLE:-pingoway-publisher}"
DEVELOPER_ROLE="${DEVELOPER_ROLE:-pingoway-developer}"
ADMIN_ROLE="${ADMIN_ROLE:-pingoway-admin}"
DEFAULT_GROUP="${DEFAULT_GROUP:-/pending}"
# Public issuer (browser) and in-cluster addresses are different: the browser
# reaches Keycloak through a port-forward, the control plane fetches JWKS over
# the Service.
KEYCLOAK_PUBLIC="${KEYCLOAK_PUBLIC:-https://portal.pingoway.test/idp}"
KEYCLOAK_INTERNAL="${KEYCLOAK_INTERNAL:-http://keycloak-service.pingoway.svc.cluster.local:8080/idp}"
KEYCLOAK_ADMIN_USER="${KEYCLOAK_ADMIN_USER:-admin}"
KEYCLOAK_ADMIN_PASSWORD="${KEYCLOAK_ADMIN_PASSWORD:-admin}"
# external still permits HTTP from localhost/private addresses, so it works
# for the port-forward demo and behind the Envoy Gateway/TLS ingress. Set NONE
# explicitly only for a fully plain-HTTP browser-login demo.
SSL_REQUIRED="${SSL_REQUIRED:-external}"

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

ensure_role() {
  local role="$1"
  if ! kc get "roles/${role}" -r "$REALM" >/dev/null 2>&1; then
    kc create roles -r "$REALM" -s name="$role" >/dev/null
  fi
}

group_id() {
  local name="$1"
  kc get groups -r "$REALM" -q search="$name" --fields id,name --format csv --noquotes 2>/dev/null \
    | awk -F, -v name="$name" '$2 == name {print $1}' | tr -d '\r' | tail -1
}

ensure_group() {
  local name="$1" gid
  gid="$(group_id "$name")"
  if [ -z "$gid" ]; then
    kc create groups -r "$REALM" -s name="$name" >/dev/null
    gid="$(group_id "$name")"
  fi
  [ -n "$gid" ] || { echo "could not create group ${name}" >&2; exit 1; }
  printf '%s' "$gid"
}

ensure_group_role() {
  local group="$1" role="$2" gid
  gid="$(group_id "$group")"
  [ -n "$gid" ] || { echo "group /${group} not found" >&2; exit 1; }
  kc add-roles -r "$REALM" --gid "$gid" --rolename "$role" >/dev/null 2>&1 || true
  if ! kc get "groups/${gid}/role-mappings/realm" -r "$REALM" \
      --fields name --format csv --noquotes 2>/dev/null | grep -qx "$role"; then
    echo "could not map role ${role} to group /${group}" >&2
    exit 1
  fi
}

ensure_user_group() {
  local uid="$1" group="$2" gid
  gid="$(group_id "$group")"
  [ -n "$gid" ] || { echo "group /${group} not found" >&2; exit 1; }
  kc update "users/${uid}/groups/${gid}" -r "$REALM" -n >/dev/null
  if ! kc get "users/${uid}/groups" -r "$REALM" --fields name,path --format csv --noquotes 2>/dev/null \
      | grep -q "/${group}"; then
    echo "could not add user to /${group}" >&2
    exit 1
  fi
}

remove_user_group() {
  local uid="$1" group="$2" gid
  [ -n "$group" ] || return 0
  gid="$(group_id "$group")"
  [ -n "$gid" ] || return 0
  kc delete "users/${uid}/groups/${gid}" -r "$REALM" >/dev/null 2>&1 || true
}

find_user_id() {
  local username="$1" email="$2" id
  id="$(kc get users -r "$REALM" -q username="$username" \
    --fields id,username --format csv --noquotes 2>/dev/null \
    | awk -F, -v user="$username" '$2 == user {print $1}' | tr -d '\r' | tail -1)"
  if [ -z "$id" ] && [ -n "$email" ]; then
    # Older runs used registrationEmailAsUsername; migrate such a user back to
    # the stable demo username instead of creating a duplicate.
    id="$(kc get users -r "$REALM" -q email="$email" \
      --fields id,email --format csv --noquotes 2>/dev/null \
      | awk -F, -v mail="$email" '$2 == mail {print $1}' | tr -d '\r' | tail -1)"
    if [ -n "$id" ]; then
      kc update "users/${id}" -r "$REALM" -s username="$username" >/dev/null
    fi
  fi
  printf '%s' "$id"
}

echo "==> waiting for the admin API"
for _ in $(seq 1 120); do
  if kc config credentials --server http://localhost:8080/idp --realm master \
      --user "$KEYCLOAK_ADMIN_USER" --password "$KEYCLOAK_ADMIN_PASSWORD" >/dev/null 2>&1; then
    break
  fi
  sleep 2
done

echo "==> realm ${REALM}"
if ! kc get "realms/${REALM}" >/dev/null 2>&1; then
  kc create realms -s realm="$REALM" -s enabled=true >/dev/null
fi

# NONE for the plain-HTTP port-forward demo; external when Envoy terminates
# TLS and forwards X-Forwarded-Proto=https.
kc update "realms/${REALM}" -s sslRequired="${SSL_REQUIRED}" >/dev/null

echo "==> roles and groups"
ensure_role "$PUBLISHER_ROLE"
ensure_role "$DEVELOPER_ROLE"
ensure_role "$ADMIN_ROLE"
# Legacy alias: tokens issued before the developer rename still map.
ensure_role pingoway-consumer

ADMINS_GID="$(ensure_group "$ADMIN_GROUP")"
ensure_group "$PUBLISHER_GROUP" >/dev/null
ensure_group "$DEVELOPER_GROUP" >/dev/null
ensure_group "$PENDING_GROUP" >/dev/null
ensure_group_role "$ADMIN_GROUP" "$ADMIN_ROLE"
ensure_group_role "$PUBLISHER_GROUP" "$PUBLISHER_ROLE"
ensure_group_role "$DEVELOPER_GROUP" "$DEVELOPER_ROLE"

echo "==> self-registration (default group ${DEFAULT_GROUP})"
# editUsernameAllowed stays true so an email-as-username user from an earlier
# realm layout can be migrated back to `alice`. Production can disable it after
# provisioning users.
kubectl -n "$NS" exec -i "$KC_POD" -- "$KC" update "realms/${REALM}" -f - >/dev/null <<JSON
{
  "registrationAllowed": true,
  "registrationEmailAsUsername": false,
  "loginWithEmailAllowed": true,
  "duplicateEmailsAllowed": false,
  "editUsernameAllowed": true,
  "verifyEmail": false,
  "defaultGroups": ["${DEFAULT_GROUP}"]
}
JSON

echo "==> admin-managed user attributes"
# Updating the user profile replaces the whole representation, so fetch the
# current profile and change only the policy. Sending a partial body wipes the
# default username/email/name attributes and breaks registration.
profile="$(kc get users/profile -r "$REALM")"
jq '.unmanagedAttributePolicy = "ADMIN_EDIT"' <<<"$profile" \
  | kubectl -n "$NS" exec -i "$KC_POD" -- "$KC" update users/profile -r "$REALM" -f - >/dev/null

# Admins get just enough of the Keycloak console to approve users and move
# them between groups. They are not realm superusers.
realm_mgmt_id="$(kc get clients -r "$REALM" -q clientId=realm-management \
  --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
for role in view-users query-users manage-users view-realm query-groups; do
  kc add-roles -r "$REALM" --gid "$ADMINS_GID" --cclientid realm-management \
    --rolename "$role" >/dev/null 2>&1 || true
  if ! kc get "groups/${ADMINS_GID}/role-mappings/clients/${realm_mgmt_id}" -r "$REALM" \
      --fields name --format csv --noquotes 2>/dev/null | grep -qx "$role"; then
    echo "could not grant realm-management role ${role} to /${ADMIN_GROUP}" >&2
    exit 1
  fi
done

client_id="$(kc get clients -r "$REALM" -q clientId="$CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
if [ -z "$client_id" ]; then
  kc create clients -r "$REALM" \
    -s clientId="$CLIENT" -s enabled=true -s publicClient=true \
    -s directAccessGrantsEnabled=true -s 'redirectUris=["*"]' >/dev/null
  client_id="$(kc get clients -r "$REALM" -q clientId="$CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
fi

user_id="$(find_user_id "$USER_NAME" "${USER_NAME}@example.com")"
if [ -z "$user_id" ]; then
  kc create users -r "$REALM" -s username="$USER_NAME" -s enabled=true \
    -s firstName=Alice -s lastName=Doe \
    -s email="${USER_NAME}@example.com" -s emailVerified=true >/dev/null
  user_id="$(find_user_id "$USER_NAME" "${USER_NAME}@example.com")"
fi
[ -n "$user_id" ] || { echo "could not create user ${USER_NAME}" >&2; exit 1; }

# Keycloak 26 rejects the password grant until the profile is complete.
kc update "users/${user_id}" -r "$REALM" -s username="$USER_NAME" \
  -s firstName=Alice -s lastName=Doe >/dev/null
kc set-password -r "$REALM" --username "$USER_NAME" --new-password "$USER_PASSWORD" >/dev/null
ensure_user_group "$user_id" "$PUBLISHER_GROUP"
if [ "$PUBLISHER_GROUP" != "$DEVELOPER_GROUP" ]; then
  remove_user_group "$user_id" "$DEVELOPER_GROUP"
fi
if [ "$PUBLISHER_GROUP" != "$PENDING_GROUP" ]; then
  remove_user_group "$user_id" "$PENDING_GROUP"
fi
# Migrate away from direct role grants so group membership is the source of
# truth. Removing the role makes admin demotions effective on the next login.
kc remove-roles -r "$REALM" --uid "$user_id" --rolename "$PUBLISHER_ROLE" >/dev/null 2>&1 || true
kc remove-roles -r "$REALM" --uid "$user_id" --rolename pingoway-consumer >/dev/null 2>&1 || true

echo "==> admin user ${ADMIN_USER_NAME} in /${ADMIN_GROUP}"
admin_user_id="$(find_user_id "$ADMIN_USER_NAME" "${ADMIN_USER_NAME}@example.com")"
if [ -z "$admin_user_id" ]; then
  kc create users -r "$REALM" -s username="$ADMIN_USER_NAME" -s enabled=true \
    -s firstName=Carol -s lastName=Admin \
    -s email="${ADMIN_USER_NAME}@example.com" -s emailVerified=true >/dev/null
  admin_user_id="$(find_user_id "$ADMIN_USER_NAME" "${ADMIN_USER_NAME}@example.com")"
fi
[ -n "$admin_user_id" ] || { echo "could not create user ${ADMIN_USER_NAME}" >&2; exit 1; }
kc update "users/${admin_user_id}" -r "$REALM" -s username="$ADMIN_USER_NAME" \
  -s firstName=Carol -s lastName=Admin -s 'requiredActions=[]' -s emailVerified=true >/dev/null
kc set-password -r "$REALM" --username "$ADMIN_USER_NAME" --new-password "$ADMIN_USER_PASSWORD" >/dev/null
ensure_user_group "$admin_user_id" "$ADMIN_GROUP"
remove_user_group "$admin_user_id" "$DEVELOPER_GROUP"
remove_user_group "$admin_user_id" "$PENDING_GROUP"
kc remove-roles -r "$REALM" --uid "$admin_user_id" --rolename "$ADMIN_ROLE" >/dev/null 2>&1 || true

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
  curl -sf -o /dev/null http://127.0.0.1:18081/idp/realms/master \
    && curl -sf -o /dev/null http://127.0.0.1:18080/healthz \
    && break
  sleep 1
done

response="$(curl -s -X POST \
  "http://127.0.0.1:18081/idp/realms/${REALM}/protocol/openid-connect/token" \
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
case "$whoami_body" in
  *'"publisher"'*) ;;
  *) echo "publisher role missing; check group /${PUBLISHER_GROUP} -> ${PUBLISHER_ROLE}" >&2; exit 1 ;;
esac

if [ "${PUBLISH:-0}" = "1" ]; then
  echo -n 'publish: '
  curl -s -o /dev/null -w '%{http_code}\n' -X POST \
    -H "authorization: Bearer ${token}" \
    -H 'content-type: application/json' \
    -d '{"message":"published via keycloak","pruneOldest":true}' \
    "http://127.0.0.1:18080/v1/namespaces/${NS}/gateways/edge/publish"
fi

echo
echo "Groups: /${ADMIN_GROUP}=${ADMIN_ROLE}, /${PUBLISHER_GROUP}=${PUBLISHER_ROLE}, /${DEVELOPER_GROUP}=${DEVELOPER_ROLE}, /${PENDING_GROUP}=no role"
echo "Admin user: ${ADMIN_USER_NAME} / ${ADMIN_USER_PASSWORD} (Keycloak console, realm ${REALM})"
echo
echo "Token (paste it into the portal's token field):"
echo "$token"
