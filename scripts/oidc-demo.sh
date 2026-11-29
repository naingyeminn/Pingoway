#!/usr/bin/env bash
# Demonstrate OIDC-style JWT authentication against the kind deployment.
#
# Generates a throwaway RSA key and JWKS, mounts the JWKS into the control
# plane, mints an RS256 token for a publisher, and verifies /v1/whoami.
#
#   ./scripts/oidc-demo.sh
#   PUBLISH=1 ./scripts/oidc-demo.sh   # also publish with the JWT
#
# This is a local key, not a live IdP: it exercises the exact validation path
# you point at a real issuer by setting the same env vars.
set -euo pipefail
cd "$(dirname "$0")/.."

CLUSTER="${CLUSTER:-pingoway}"
NS="${NS:-pingoway}"
ISSUER="${ISSUER:-https://issuer.pingoway.local}"
AUDIENCE="${AUDIENCE:-pingoway-portal}"
ROLES_CLAIM="${ROLES_CLAIM:-groups}"
NAME_CLAIM="${NAME_CLAIM:-preferred_username}"
ROLE_PREFIX="${ROLE_PREFIX:-pingoway-}"
USER_NAME="${USER_NAME:-alice}"
GROUP="${GROUP:-pingoway-publisher}"

for bin in kubectl openssl base64 python3; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl config use-context "kind-${CLUSTER}" >/dev/null

tmp="$(mktemp -d)"
pf_pid=""
cleanup() {
  [ -n "$pf_pid" ] && kill "$pf_pid" 2>/dev/null || true
  rm -rf "$tmp"
}
trap cleanup EXIT

openssl genrsa -out "$tmp/key.pem" 2048 2>/dev/null
modulus="$(openssl rsa -in "$tmp/key.pem" -noout -modulus | cut -d= -f2)"
n="$(python3 -c 'import base64,sys; print(base64.urlsafe_b64encode(bytes.fromhex(sys.argv[1])).decode().rstrip("="))' "$modulus")"
cat > "$tmp/jwks.json" <<JSON
{"keys":[{"kty":"RSA","kid":"demo","use":"sig","alg":"RS256","n":"${n}","e":"AQAB"}]}
JSON

echo "==> mounting JWKS"
kubectl -n "$NS" create secret generic control-plane-oidc \
  --from-file=jwks.json="$tmp/jwks.json" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null

echo "==> configuring OIDC on the control plane"
kubectl -n "$NS" patch deployment control-plane --type=strategic -p "$(cat <<JSON
{"spec":{"template":{"spec":{
  "containers":[{"name":"control-plane",
    "env":[
      {"name":"PINGOWAY_OIDC_ISSUER","value":"${ISSUER}"},
      {"name":"PINGOWAY_OIDC_AUDIENCE","value":"${AUDIENCE}"},
      {"name":"PINGOWAY_OIDC_JWKS_FILE","value":"/etc/pingoway-oidc/jwks.json"},
      {"name":"PINGOWAY_OIDC_ROLES_CLAIM","value":"${ROLES_CLAIM}"},
      {"name":"PINGOWAY_OIDC_NAME_CLAIM","value":"${NAME_CLAIM}"},
      {"name":"PINGOWAY_OIDC_ROLE_PREFIX","value":"${ROLE_PREFIX}"}
    ],
    "volumeMounts":[{"name":"oidc","mountPath":"/etc/pingoway-oidc","readOnly":true}]}],
  "volumes":[{"name":"oidc","secret":{"secretName":"control-plane-oidc"}}]
}}}}
JSON
)" >/dev/null

# Restart to pick up the new env and mount. The JWKS itself is refreshed in
# the background, so rotating it later does not require another restart.
kubectl -n "$NS" rollout restart deployment/control-plane >/dev/null
kubectl -n "$NS" rollout status deployment/control-plane --timeout=180s

echo "==> minting an RS256 token for ${USER_NAME} (${GROUP})"
b64url() { base64 -w0 | tr '+/' '-_' | tr -d '='; }
now="$(date +%s)"
exp="$((now + 3600))"
python3 - "$ISSUER" "$AUDIENCE" "$USER_NAME" "$GROUP" "$ROLES_CLAIM" "$now" "$exp" > "$tmp/claims.json" <<'PY'
import json
import sys

issuer, audience, name, group, claim, iat, exp = sys.argv[1:8]
body = {
    "iss": issuer,
    "aud": audience,
    "sub": name,
    "preferred_username": name,
    "iat": int(iat),
    "exp": int(exp),
}
# Support dot paths such as realm_access.roles.
path = claim.split(".")
cursor = body
for segment in path[:-1]:
    cursor = cursor.setdefault(segment, {})
cursor[path[-1]] = [group]
print(json.dumps(body, separators=(",", ":")))
PY

header="$(printf '%s' '{"alg":"RS256","typ":"JWT","kid":"demo"}' | b64url)"
payload="$(b64url < "$tmp/claims.json")"
signature="$(printf '%s.%s' "$header" "$payload" | openssl dgst -sha256 -sign "$tmp/key.pem" -binary | b64url)"
token="$header.$payload.$signature"

echo "==> verifying"
kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 &
pf_pid=$!
for _ in $(seq 1 20); do
  curl -sf http://127.0.0.1:18080/healthz >/dev/null && break
  sleep 1
done

echo -n 'whoami: '
curl -s -H "authorization: Bearer ${token}" http://127.0.0.1:18080/v1/whoami
echo

if [ "${PUBLISH:-0}" = "1" ]; then
  echo -n 'publish: '
  curl -s -o /dev/null -w '%{http_code}\n' -X POST \
    -H "authorization: Bearer ${token}" \
    -H 'content-type: application/json' \
    -d '{"message":"published via oidc","pruneOldest":true}' \
    http://127.0.0.1:18080/v1/namespaces/"${NS}"/gateways/edge/publish
fi

echo
echo "Token (paste it into the portal's token field):"
echo "${token}"
