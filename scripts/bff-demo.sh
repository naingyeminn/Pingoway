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
OAUTH_AUDIENCE="${OAUTH_AUDIENCE:-pingoway-api}"
OAUTH_CLIENT_SCOPE="${OAUTH_CLIENT_SCOPE:-$OAUTH_AUDIENCE}"
API_PUBLIC="${API_PUBLIC:-https://api.pingoway.test}"
PORTAL_URL="${PORTAL_URL:-http://127.0.0.1:15173}"
KEYCLOAK_PUBLIC="${KEYCLOAK_PUBLIC:-http://keycloak.127.0.0.1.nip.io:18081}"
KEYCLOAK_INTERNAL="${KEYCLOAK_INTERNAL:-http://keycloak.pingoway.svc.cluster.local:8080}"

for bin in kubectl openssl curl; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl config use-context "kind-${CLUSTER}" >/dev/null

echo "==> ensuring realm, user and role"
if ! ./scripts/keycloak-demo.sh >/tmp/pingoway-keycloak.log 2>&1; then
  echo "keycloak-demo failed:" >&2
  tail -30 /tmp/pingoway-keycloak.log >&2
  exit 1
fi

KC="/opt/keycloak/bin/kcadm.sh"
kc() { kubectl -n "$NS" exec deploy/keycloak -- "$KC" "$@"; }

echo "==> BFF client ${CLIENT}"
secret="$(openssl rand -hex 32)"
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
admin_secret="$(openssl rand -hex 32)"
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
for role in manage-clients view-clients; do
  kc add-roles -r "$REALM" --uusername "$admin_user" --cclientid realm-management --rolename "$role" >/dev/null 2>&1 || true
done
# Keycloak 26.8+ requires the kc-admin-api scope for Admin API calls. Older
# releases do not have it, so only assign it when present.
admin_scope_id="$(kc get client-scopes -r "$REALM" --fields id,name --format csv --noquotes 2>/dev/null \
  | awk -F, '$2 == "kc-admin-api" {print $1}' | tr -d '\r' | head -1)"
if [ -n "$admin_scope_id" ]; then
  kc update "clients/${admin_id}/default-client-scopes/${admin_scope_id}" -r "$REALM" >/dev/null 2>&1 || true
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
kubectl -n "$NS" exec -i deploy/keycloak -- "$KC" \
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

kubectl -n "$NS" patch deployment control-plane --type=strategic -p "$(cat <<JSON
{"spec":{"template":{"spec":{"containers":[{"name":"control-plane","env":[
  {"name":"PINGOWAY_BFF_ISSUER","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}"},
  {"name":"PINGOWAY_BFF_CLIENT_ID","value":"${CLIENT}"},
  {"name":"PINGOWAY_BFF_CLIENT_SECRET","valueFrom":{"secretKeyRef":{"name":"control-plane-bff","key":"client-secret"}}},
  {"name":"PINGOWAY_BFF_JWKS","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/certs"},
  {"name":"PINGOWAY_BFF_TOKEN_ENDPOINT","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/token"},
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
  {"name":"PINGOWAY_OAUTH_ISSUER","value":"${KEYCLOAK_PUBLIC}/realms/${REALM}"},
  {"name":"PINGOWAY_OAUTH_JWKS","value":"${KEYCLOAK_INTERNAL}/realms/${REALM}/protocol/openid-connect/certs"},
  {"name":"PINGOWAY_OAUTH_AUDIENCE","value":"${OAUTH_AUDIENCE}"},
  {"name":"PINGOWAY_OAUTH_CLIENT_SCOPE","value":"${OAUTH_CLIENT_SCOPE}"},
  {"name":"PINGOWAY_OAUTH_TOKEN_ENDPOINT","value":"${API_PUBLIC}/token"},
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
  Sign in with Keycloak as alice / alice.

The browser reaches Keycloak at ${KEYCLOAK_PUBLIC}; the control plane talks to
${KEYCLOAK_INTERNAL} for JWKS, the code exchange, and OAuth2 client provisioning.

Consumer OAuth2 clients request audience ${OAUTH_AUDIENCE}.

EOF
