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
redirects="[\"${PORTAL_URL}/auth/callback\",\"http://localhost:15173/auth/callback\",\"http://127.0.0.1:8080/auth/callback\",\"http://localhost:8080/auth/callback\",\"http://localhost:5173/auth/callback\",\"http://127.0.0.1:5173/auth/callback\"]"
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
    -s 'attributes."pkce.code.challenge.method"=S256' >/dev/null
else
  kc update "clients/${client_id}" -r "$REALM" \
    -s enabled=true \
    -s publicClient=false \
    -s standardFlowEnabled=true \
    -s directAccessGrantsEnabled=false \
    -s "secret=${secret}" \
    -s "redirectUris=${redirects}" \
    -s 'attributes."pkce.code.challenge.method"=S256' >/dev/null
fi
client_id="$(kc get clients -r "$REALM" -q clientId="$CLIENT" --fields id --format csv --noquotes | tail -1 | tr -d '\r')"

if ! kc get "clients/${client_id}/protocol-mappers/models" -r "$REALM" 2>/dev/null \
    | grep -q '"name" : "realm-roles-idtoken"'; then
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

echo "==> session secret and control-plane configuration"
session_key="$(openssl rand -hex 64)"
secure_cookie=false
case "$PORTAL_URL" in https://*) secure_cookie=true ;; esac
allowed_origins="${PORTAL_URL},http://127.0.0.1:15173,http://localhost:15173,http://127.0.0.1:8080,http://localhost:8080,http://127.0.0.1:5173,http://localhost:5173"
kubectl -n "$NS" create secret generic control-plane-bff \
  --from-literal=client-secret="$secret" \
  --from-literal=session-key="$session_key" \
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
${KEYCLOAK_INTERNAL} for JWKS and the code exchange.

EOF
