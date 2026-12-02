#!/usr/bin/env bash
# Configure Keycloak browser login (BFF) for publishers and point the control
# plane at it.
#
#   ./scripts/bff-demo.sh
#
# Env: CLUSTER, NS, REALM, PORTAL_URL, KEYCLOAK_PUBLIC, KEYCLOAK_INTERNAL
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER="${CLUSTER:-pingoway}"
NS="${NS:-pingoway}"
REALM="${REALM:-pingoway}"
CLIENT="${CLIENT:-pingoway-publishers}"
ADMIN_CLIENT="${ADMIN_CLIENT:-pingoway-control-plane}"
USER_ADMIN_CLIENT="${USER_ADMIN_CLIENT:-pingoway-user-admin}"
OAUTH_AUDIENCE="${OAUTH_AUDIENCE:-pingoway-api}"
OAUTH_CLIENT_SCOPE="${OAUTH_CLIENT_SCOPE:-$OAUTH_AUDIENCE}"
CONSUMER_CLIENT="${CONSUMER_CLIENT:-pingoway-consumers}"
CONSUMER_ROLE="${CONSUMER_ROLE:-pingoway-developer}"
CONSUMER_GROUP="${CONSUMER_GROUP:-developers}"
CONSUMER_USER="${CONSUMER_USER:-bob}"
CONSUMER_PASSWORD="${CONSUMER_PASSWORD:-bob}"
DEFAULT_GROUP="${DEFAULT_GROUP:-/pending}"
ADMIN_USER_NAME="${ADMIN_USER_NAME:-carol}"
ADMIN_USER_PASSWORD="${ADMIN_USER_PASSWORD:-carol}"
API_PUBLIC="${API_PUBLIC:-https://api.pingoway.test}"
PORTAL_URL="${PORTAL_URL:-http://127.0.0.1:15173}"
KEYCLOAK_PUBLIC="${KEYCLOAK_PUBLIC:-https://portal.pingoway.test/iam}"
KEYCLOAK_INTERNAL="${KEYCLOAK_INTERNAL:-http://keycloak-service.pingoway.svc.cluster.local:8080/iam}"

for bin in kubectl openssl curl; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl config use-context "kind-${CLUSTER}" >/dev/null

echo "==> ensuring realm, user and role"
if ! SSL_REQUIRED="${SSL_REQUIRED:-external}" ./scripts/keycloak-demo.sh >/tmp/pingoway-keycloak.log 2>&1; then
  echo "keycloak-demo failed:" >&2
  tail -30 /tmp/pingoway-keycloak.log >&2
  exit 1
fi

KC="/opt/keycloak/bin/kcadm.sh"
KC_POD="${KEYCLOAK_POD:-$(kubectl -n "$NS" get pods \
  -l app.kubernetes.io/managed-by=keycloak-operator,app.kubernetes.io/instance=keycloak \
  -o jsonpath='{.items[0].metadata.name}')}"
[ -n "$KC_POD" ] || { echo "no operator-managed Keycloak pod found" >&2; exit 1; }
kc() { kubectl -n "$NS" exec "$KC_POD" -- "$KC" "$@"; }
kc config credentials --server http://localhost:8080/iam --realm master   --user "${KEYCLOAK_ADMIN_USER:-admin}"   --password "${KEYCLOAK_ADMIN_PASSWORD:-admin}" >/dev/null

group_id() {
  local name="$1"
  kc get groups -r "$REALM" -q search="$name" --fields id,name --format csv --noquotes 2>/dev/null \
    | awk -F, -v name="$name" '$2 == name {print $1}' | tr -d '\r' | tail -1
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
    id="$(kc get users -r "$REALM" -q email="$email" \
      --fields id,email --format csv --noquotes 2>/dev/null \
      | awk -F, -v mail="$email" '$2 == mail {print $1}' | tr -d '\r' | tail -1)"
    if [ -n "$id" ]; then
      kc update "users/${id}" -r "$REALM" -s username="$username" >/dev/null
    fi
  fi
  printf '%s' "$id"
}

shared_secret() {
  kubectl -n "$NS" get secret keycloak-client-secrets \
    -o "jsonpath={.data.$1}" | base64 -d
}

echo "==> BFF client ${CLIENT}"
secret="$(shared_secret BFF_CLIENT_SECRET)"
redirects="[\"${PORTAL_URL}/auth/callback\",\"${PORTAL_URL}/\",\"http://localhost:15173/auth/callback\",\"http://localhost:15173/\",\"http://127.0.0.1:8080/auth/callback\",\"http://127.0.0.1:8080/\",\"http://localhost:8080/auth/callback\",\"http://localhost:8080/\",\"http://localhost:5173/auth/callback\",\"http://localhost:5173/\",\"http://127.0.0.1:5173/auth/callback\",\"http://127.0.0.1:5173/\"]"
client_id="$(kc get clients -r "$REALM" -q clientId="$CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
if [ -z "$client_id" ]; then
  kc create clients -r "$REALM" \
    -s clientId="$CLIENT" \
    -s enabled=true \
    -s publicClient=false \
    -s standardFlowEnabled=true \
    -s directAccessGrantsEnabled=false \
    -s "secret=${secret}" \
    -s "redirectUris=${redirects}" \
    -s 'webOrigins=["+"]' \
    -s 'attributes."pkce.code.challenge.method"=S256' \
    -s 'attributes."post.logout.redirect.uris"=+' >/dev/null
else
  kc update "clients/${client_id}" -r "$REALM" \
    -s enabled=true \
    -s publicClient=false \
    -s standardFlowEnabled=true \
    -s directAccessGrantsEnabled=false \
    -s "secret=${secret}" \
    -s "redirectUris=${redirects}" \
    -s 'attributes."pkce.code.challenge.method"=S256' \
    -s 'attributes."post.logout.redirect.uris"=+' >/dev/null
fi
client_id="$(kc get clients -r "$REALM" -q clientId="$CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"

mappers="$(kc get "clients/${client_id}/protocol-mappers/models" -r "$REALM" \
  --fields name --format csv --noquotes 2>/dev/null || true)"
if ! echo "$mappers" | grep -qx 'realm-roles-idtoken'; then
  kc create "clients/${client_id}/protocol-mappers/models" -r "$REALM" \
    -s name=realm-roles-idtoken \
    -s protocol=openid-connect \
    -s protocolMapper=oidc-usermodel-realm-role-mapper \
    -s 'config."claim.name"=realm_access.roles' \
    -s 'config."jsonType.label"=String' \
    -s 'config."multivalued"=true' \
    -s 'config."id.token.claim"=true' \
    -s 'config."access.token.claim"=true' \
    -s 'config."userinfo.token.claim"=true' >/dev/null
fi

echo "==> OAuth admin client ${ADMIN_CLIENT}"
admin_secret="$(shared_secret CONTROL_PLANE_CLIENT_SECRET)"
admin_id="$(kc get clients -r "$REALM" -q clientId="$ADMIN_CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
if [ -z "$admin_id" ]; then
  kc create clients -r "$REALM" \
    -s clientId="$ADMIN_CLIENT" \
    -s enabled=true \
    -s publicClient=false \
    -s serviceAccountsEnabled=true \
    -s standardFlowEnabled=false \
    -s directAccessGrantsEnabled=false \
    -s "secret=${admin_secret}" >/dev/null
else
  kc update "clients/${admin_id}" -r "$REALM" \
    -s enabled=true \
    -s publicClient=false \
    -s serviceAccountsEnabled=true \
    -s standardFlowEnabled=false \
    -s directAccessGrantsEnabled=false \
    -s "secret=${admin_secret}" >/dev/null
fi
admin_id="$(kc get clients -r "$REALM" -q clientId="$ADMIN_CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
admin_user="service-account-${ADMIN_CLIENT}"
for role in manage-clients view-clients view-users; do
  kc add-roles -r "$REALM" --uusername "$admin_user" --cclientid realm-management --rolename "$role" >/dev/null 2>&1 || true
done
# Keycloak 26.8+ requires the kc-admin-api scope for Admin API calls. Older
# releases do not have it, so only assign it when present.
admin_scope_id="$(kc get client-scopes -r "$REALM" --fields id,name --format csv --noquotes 2>/dev/null \
  | awk -F, '$2 == "kc-admin-api" {print $1}' | tr -d '\r' | head -1)"
if [ -n "$admin_scope_id" ]; then
  kc update "clients/${admin_id}/default-client-scopes/${admin_scope_id}" -r "$REALM" >/dev/null 2>&1 || true
fi

echo "==> user admin client ${USER_ADMIN_CLIENT}"
user_admin_secret="$(shared_secret USER_ADMIN_CLIENT_SECRET)"
user_admin_id="$(kc get clients -r "$REALM" -q clientId="$USER_ADMIN_CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
if [ -z "$user_admin_id" ]; then
  kc create clients -r "$REALM" \
    -s clientId="$USER_ADMIN_CLIENT" \
    -s enabled=true \
    -s publicClient=false \
    -s serviceAccountsEnabled=true \
    -s standardFlowEnabled=false \
    -s directAccessGrantsEnabled=false \
    -s "secret=${user_admin_secret}" >/dev/null
else
  kc update "clients/${user_admin_id}" -r "$REALM" \
    -s enabled=true \
    -s publicClient=false \
    -s serviceAccountsEnabled=true \
    -s standardFlowEnabled=false \
    -s directAccessGrantsEnabled=false \
    -s "secret=${user_admin_secret}" >/dev/null
fi
user_admin_id="$(kc get clients -r "$REALM" -q clientId="$USER_ADMIN_CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
user_admin_user="service-account-${USER_ADMIN_CLIENT}"
for role in manage-users view-users query-users view-realm query-groups; do
  kc add-roles -r "$REALM" --uusername "$user_admin_user" --cclientid realm-management --rolename "$role" >/dev/null 2>&1 || true
done
if [ -n "$admin_scope_id" ]; then
  kc update "clients/${user_admin_id}/default-client-scopes/${admin_scope_id}" -r "$REALM" >/dev/null 2>&1 || true
fi

echo "==> audience client scope ${OAUTH_CLIENT_SCOPE}"
scope_id="$(kc get client-scopes -r "$REALM" --fields id,name --format csv --noquotes 2>/dev/null \
  | awk -F, -v name="$OAUTH_CLIENT_SCOPE" '$2 == name {print $1}' | tr -d '\r' | head -1)"
if [ -z "$scope_id" ]; then
  kc create client-scopes -r "$REALM" \
    -s name="$OAUTH_CLIENT_SCOPE" \
    -s description="Audience for Pingoway consumer access tokens" \
    -s protocol=openid-connect \
    -s 'attributes."include.in.token.scope"=true' \
    -s 'attributes."display.on.consent.screen"=false' >/dev/null
  scope_id="$(kc get client-scopes -r "$REALM" --fields id,name --format csv --noquotes 2>/dev/null \
    | awk -F, -v name="$OAUTH_CLIENT_SCOPE" '$2 == name {print $1}' | tr -d '\r' | head -1)"
fi
mapper_id="$(kc get "client-scopes/${scope_id}/protocol-mappers/models" -r "$REALM" \
  --fields id,name --format csv --noquotes 2>/dev/null \
  | awk -F, '$2 == "pingoway-audience" {print $1}' | tr -d '\r' | head -1)"
if [ -n "$mapper_id" ]; then
  kc delete "client-scopes/${scope_id}/protocol-mappers/models/${mapper_id}" -r "$REALM" >/dev/null 2>&1 || true
fi
kubectl -n "$NS" exec -i "$KC_POD" -- "$KC" \
  create "client-scopes/${scope_id}/protocol-mappers/models" -r "$REALM" -f - >/dev/null <<JSON
{
  "name": "pingoway-audience",
  "protocol": "openid-connect",
  "protocolMapper": "oidc-audience-mapper",
  "consentRequired": false,
  "config": {
    "included.custom.audience": "${OAUTH_AUDIENCE}",
    "access.token.claim": "true",
    "id.token.claim": "false",
    "introspection.token.claim": "true"
  }
}
JSON

echo "==> developer group and user ${CONSUMER_USER}"
if ! kc get "roles/${CONSUMER_ROLE}" -r "$REALM" >/dev/null 2>&1; then
  kc create roles -r "$REALM" -s name="$CONSUMER_ROLE" >/dev/null
fi
consumer_gid="$(group_id "$CONSUMER_GROUP")"
if [ -z "$consumer_gid" ]; then
  kc create groups -r "$REALM" -s name="$CONSUMER_GROUP" >/dev/null
  consumer_gid="$(group_id "$CONSUMER_GROUP")"
fi
kc add-roles -r "$REALM" --gid "$consumer_gid" --rolename "$CONSUMER_ROLE" >/dev/null 2>&1 || true

consumer_user_id="$(find_user_id "$CONSUMER_USER" "${CONSUMER_USER}@example.com")"
if [ -z "$consumer_user_id" ]; then
  kc create users -r "$REALM" -s username="$CONSUMER_USER" -s enabled=true \
    -s firstName=Bob -s lastName=Developer \
    -s email="${CONSUMER_USER}@example.com" -s emailVerified=true >/dev/null
  consumer_user_id="$(find_user_id "$CONSUMER_USER" "${CONSUMER_USER}@example.com")"
fi
[ -n "$consumer_user_id" ] || { echo "could not create user ${CONSUMER_USER}" >&2; exit 1; }
kc update "users/${consumer_user_id}" -r "$REALM" -s username="$CONSUMER_USER" \
  -s 'requiredActions=[]' -s firstName=Bob -s lastName=Developer -s emailVerified=true >/dev/null
kc set-password -r "$REALM" --username "$CONSUMER_USER" --new-password "$CONSUMER_PASSWORD" >/dev/null
ensure_user_group "$consumer_user_id" "$CONSUMER_GROUP"
if [ "/${CONSUMER_GROUP}" != "$DEFAULT_GROUP" ]; then
  remove_user_group "$consumer_user_id" "${DEFAULT_GROUP#/}"
fi
# Group membership is the source of truth; remove old direct grants.
kc remove-roles -r "$REALM" --uid "$consumer_user_id" --rolename "$CONSUMER_ROLE" >/dev/null 2>&1 || true
kc remove-roles -r "$REALM" --uid "$consumer_user_id" --rolename pingoway-consumer >/dev/null 2>&1 || true

echo "==> consumer BFF client ${CONSUMER_CLIENT}"
consumer_secret="$(shared_secret CONSUMER_BFF_CLIENT_SECRET)"
consumer_redirects="[\"${PORTAL_URL}/auth/consumer/callback\",\"${PORTAL_URL}/\",\"http://localhost:15173/auth/consumer/callback\",\"http://localhost:15173/\",\"http://127.0.0.1:8080/auth/consumer/callback\",\"http://127.0.0.1:8080/\",\"http://localhost:8080/auth/consumer/callback\",\"http://localhost:8080/\",\"http://localhost:5173/auth/consumer/callback\",\"http://localhost:5173/\",\"http://127.0.0.1:5173/auth/consumer/callback\",\"http://127.0.0.1:5173/\"]"
consumer_client_id="$(kc get clients -r "$REALM" -q clientId="$CONSUMER_CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
if [ -z "$consumer_client_id" ]; then
  kc create clients -r "$REALM" \
    -s clientId="$CONSUMER_CLIENT" \
    -s enabled=true \
    -s publicClient=false \
    -s standardFlowEnabled=true \
    -s directAccessGrantsEnabled=false \
    -s "secret=${consumer_secret}" \
    -s "redirectUris=${consumer_redirects}" \
    -s 'webOrigins=["+"]' \
    -s 'attributes."pkce.code.challenge.method"=S256' \
    -s 'attributes."post.logout.redirect.uris"=+' >/dev/null
else
  kc update "clients/${consumer_client_id}" -r "$REALM" \
    -s enabled=true \
    -s publicClient=false \
    -s standardFlowEnabled=true \
    -s directAccessGrantsEnabled=false \
    -s "secret=${consumer_secret}" \
    -s "redirectUris=${consumer_redirects}" \
    -s 'attributes."pkce.code.challenge.method"=S256' \
    -s 'attributes."post.logout.redirect.uris"=+' >/dev/null
fi
consumer_client_id="$(kc get clients -r "$REALM" -q clientId="$CONSUMER_CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"
mappers="$(kc get "clients/${consumer_client_id}/protocol-mappers/models" -r "$REALM" \
  --fields name --format csv --noquotes 2>/dev/null || true)"
if ! echo "$mappers" | grep -qx 'realm-roles-idtoken'; then
  kc create "clients/${consumer_client_id}/protocol-mappers/models" -r "$REALM" \
    -s name=realm-roles-idtoken \
    -s protocol=openid-connect \
    -s protocolMapper=oidc-usermodel-realm-role-mapper \
    -s 'config."claim.name"=realm_access.roles' \
    -s 'config."jsonType.label"=String' \
    -s 'config."multivalued"=true' \
    -s 'config."id.token.claim"=true' \
    -s 'config."access.token.claim"=true' \
    -s 'config."userinfo.token.claim"=true' >/dev/null
fi

echo "==> session secret and control-plane configuration"
session_key="$(openssl rand -hex 64)"
secure_cookie=false
case "$PORTAL_URL" in https://*) secure_cookie=true ;; esac
allowed_origins="${PORTAL_URL},http://127.0.0.1:15173,http://localhost:15173,http://127.0.0.1:8080,http://localhost:8080,http://127.0.0.1:5173,http://localhost:5173"
kubectl -n "$NS" create secret generic control-plane-bff \
  --from-literal=client-secret="$secret" \
  --from-literal=session-key="$session_key" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl -n "$NS" create secret generic control-plane-oauth \
  --from-literal=client-secret="$admin_secret" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null
kubectl -n "$NS" create secret generic control-plane-user-admin \
  --from-literal=client-secret="$user_admin_secret" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null
consumer_session_key="$(openssl rand -hex 64)"
kubectl -n "$NS" create secret generic control-plane-consumer-bff \
  --from-literal=client-secret="$consumer_secret" \
  --from-literal=session-key="$consumer_session_key" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null

kubectl -n "$NS" patch deployment control-plane --type=strategic -p "$(cat <<JSON
{"spec":{"template":{"spec":{"containers":[{"name":"control-plane","env":[
  {"name":"PINGOWAY_BFF_ISSUER","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}"},
  {"name":"PINGOWAY_BFF_CLIENT_ID","value":"${CLIENT}"},
  {"name":"PINGOWAY_BFF_CLIENT_SECRET","valueFrom":{"secretKeyRef":{"name":"control-plane-bff","key":"client-secret"}}},
  {"name":"PINGOWAY_BFF_JWKS","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/certs"},
  {"name":"PINGOWAY_BFF_TOKEN_ENDPOINT","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/token"},
  {"name":"PINGOWAY_BFF_END_SESSION_ENDPOINT","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}/protocol/openid-connect/logout"},
  {"name":"PINGOWAY_BFF_REDIRECT_URL","value":"${PORTAL_URL}/auth/callback"},
  {"name":"PINGOWAY_BFF_ALLOWED_ORIGINS","value":"${allowed_origins}"},
  {"name":"PINGOWAY_BFF_POST_LOGIN","value":"/"},
  {"name":"PINGOWAY_BFF_SESSION_KEY","valueFrom":{"secretKeyRef":{"name":"control-plane-bff","key":"session-key"}}},
  {"name":"PINGOWAY_BFF_COOKIE_NAME","value":"pingoway_session"},
  {"name":"PINGOWAY_BFF_TTL_SECS","value":"28800"},
  {"name":"PINGOWAY_BFF_SECURE","value":"${secure_cookie}"},
  {"name":"PINGOWAY_KEYCLOAK_URL","value":"${KEYCLOAK_INTERNAL}"},
  {"name":"PINGOWAY_KEYCLOAK_REALM","value":"${REALM}"},
  {"name":"PINGOWAY_KEYCLOAK_CLIENT_ID","value":"${ADMIN_CLIENT}"},
  {"name":"PINGOWAY_KEYCLOAK_CLIENT_SECRET","valueFrom":{"secretKeyRef":{"name":"control-plane-oauth","key":"client-secret"}}},
  {"name":"PINGOWAY_KEYCLOAK_USER_ADMIN_URL","value":"${KEYCLOAK_INTERNAL}"},
  {"name":"PINGOWAY_KEYCLOAK_USER_ADMIN_REALM","value":"${REALM}"},
  {"name":"PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_ID","value":"${USER_ADMIN_CLIENT}"},
  {"name":"PINGOWAY_KEYCLOAK_USER_ADMIN_CLIENT_SECRET","valueFrom":{"secretKeyRef":{"name":"control-plane-user-admin","key":"client-secret"}}},
  {"name":"PINGOWAY_OAUTH_ISSUER","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}"},
  {"name":"PINGOWAY_OAUTH_JWKS","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/certs"},
  {"name":"PINGOWAY_OAUTH_AUDIENCE","value":"${OAUTH_AUDIENCE}"},
  {"name":"PINGOWAY_OAUTH_CLIENT_SCOPE","value":"${OAUTH_CLIENT_SCOPE}"},
  {"name":"PINGOWAY_OAUTH_TOKEN_ENDPOINT","value":"${API_PUBLIC}/token"},
  {"name":"PINGOWAY_CONSUMER_BFF_ISSUER","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}"},
  {"name":"PINGOWAY_CONSUMER_BFF_CLIENT_ID","value":"${CONSUMER_CLIENT}"},
  {"name":"PINGOWAY_CONSUMER_BFF_CLIENT_SECRET","valueFrom":{"secretKeyRef":{"name":"control-plane-consumer-bff","key":"client-secret"}}},
  {"name":"PINGOWAY_CONSUMER_BFF_JWKS","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/certs"},
  {"name":"PINGOWAY_CONSUMER_BFF_TOKEN_ENDPOINT","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/token"},
  {"name":"PINGOWAY_CONSUMER_BFF_END_SESSION_ENDPOINT","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}/protocol/openid-connect/logout"},
  {"name":"PINGOWAY_CONSUMER_BFF_REDIRECT_URL","value":"${PORTAL_URL}/auth/consumer/callback"},
  {"name":"PINGOWAY_CONSUMER_BFF_ALLOWED_ORIGINS","value":"${allowed_origins}"},
  {"name":"PINGOWAY_CONSUMER_BFF_POST_LOGIN","value":"/developer"},
  {"name":"PINGOWAY_CONSUMER_BFF_SESSION_KEY","valueFrom":{"secretKeyRef":{"name":"control-plane-consumer-bff","key":"session-key"}}},
  {"name":"PINGOWAY_CONSUMER_BFF_COOKIE_NAME","value":"pingoway_consumer_session"},
  {"name":"PINGOWAY_CONSUMER_BFF_TTL_SECS","value":"28800"},
  {"name":"PINGOWAY_CONSUMER_BFF_SECURE","value":"${secure_cookie}"},
  {"name":"PINGOWAY_OIDC_ROLES_CLAIM","value":"realm_access.roles"},
  {"name":"PINGOWAY_OIDC_NAME_CLAIM","value":"preferred_username"},
  {"name":"PINGOWAY_OIDC_ROLE_PREFIX","value":"pingoway-"}
]}]}}}}
JSON
)" >/dev/null

kubectl -n "$NS" rollout restart deployment/control-plane >/dev/null
kubectl -n "$NS" rollout status deployment/control-plane --timeout=180s

if [ "${SKIP_VERIFY:-0}" != "1" ]; then
  echo "==> verifying endpoints"
  kubectl -n "$NS" port-forward svc/portal 15173:80 >/dev/null 2>&1 & PF=$!
  trap 'kill "$PF" 2>/dev/null || true' EXIT
  for _ in $(seq 1 30); do
    curl -sf -o /dev/null http://127.0.0.1:15173/ && break
    sleep 1
  done

  echo -n 'session (anonymous): '
  curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:15173/auth/session

  location="$(curl -s -D - -o /dev/null http://127.0.0.1:15173/auth/publisher/login \
    | tr -d '\r' | awk 'tolower($1) == "location:" {print $2}')"
  if [[ "$location" != *"/protocol/openid-connect/auth"* ]]; then
    echo "unexpected login redirect: ${location:-<none>}" >&2
    exit 1
  fi
  echo "login redirect: ${location%%\?*}?…"
fi

cat <<EOF

Browser login configured.

  Start the port-forwards (portal + Keycloak): ./scripts/kind-forward.sh
  Open: ${PORTAL_URL}
  Publisher: alice / alice
  Developer: ${PORTAL_URL}/developer · ${CONSUMER_USER} / ${CONSUMER_PASSWORD}
  Admin:     ${PORTAL_URL}/admin · ${ADMIN_USER_NAME} / ${ADMIN_USER_PASSWORD}
  Keycloak:  ${KEYCLOAK_PUBLIC}/admin/pingoway/console · ${ADMIN_USER_NAME} / ${ADMIN_USER_PASSWORD}

New users can self-register from the Keycloak login page and land in the
"${DEFAULT_GROUP}" group. Admins can move users between /developers,
/publishers, and /admins in the Keycloak console. After a role change the user
clicks "Refresh permissions" or signs out and back in.

Developers can create up to 5 consumers by default. Override a user's limit in
Keycloak with the admin-managed attribute pingowayConsumerLimit (0 disables
self-service creation).

Assign a consumer to the developer by setting its owner subject to:

  ${consumer_user_id}

The browser reaches Keycloak at ${KEYCLOAK_PUBLIC}; the control plane talks to
${KEYCLOAK_INTERNAL} for JWKS, the code exchange, and OAuth2 client provisioning.

Consumer OAuth2 clients request audience ${OAUTH_AUDIENCE}.

EOF
