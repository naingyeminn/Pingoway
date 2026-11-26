#!/usr/bin/env bash
# End-to-end check of the BFF login: drives Keycloak's login form with curl,
# completes the code exchange, and publishes with the resulting session cookie.
#
#   ./scripts/bff-smoke.sh
set -euo pipefail

PORTAL="${PORTAL:-http://127.0.0.1:15173}"
KC_HOST="${KC_HOST:-keycloak.127.0.0.1.nip.io}"
KC_PORT="${KC_PORT:-18081}"
USER_NAME="${USER_NAME:-alice}"
USER_PASSWORD="${USER_PASSWORD:-alice}"

tmp="$(mktemp -d)"
portal_pid=""
keycloak_pid=""
cleanup() {
  [ -n "$portal_pid" ] && kill "$portal_pid" 2>/dev/null || true
  [ -n "$keycloak_pid" ] && kill "$keycloak_pid" 2>/dev/null || true
  rm -rf "$tmp"
}
trap cleanup EXIT

kubectl -n pingoway port-forward svc/portal 15173:80 >/dev/null 2>&1 & portal_pid=$!
kubectl -n pingoway port-forward svc/keycloak "${KC_PORT}":8080 >/dev/null 2>&1 & keycloak_pid=$!
for _ in $(seq 1 30); do
  curl -sf -o /dev/null "$PORTAL" && curl -sf -o /dev/null "http://127.0.0.1:${KC_PORT}/realms/master" && break
  sleep 1
done

resolve=(--resolve "${KC_HOST}:${KC_PORT}:127.0.0.1")

echo "==> start login"
curl -s -c "$tmp/portal.jar" -b "$tmp/portal.jar" -D "$tmp/login.hdr" -o /dev/null \
  "$PORTAL/auth/publisher/login"
location="$(awk 'tolower($1) == "location:" {print $2}' "$tmp/login.hdr" | tr -d '\r')"
case "$location" in
  *"/protocol/openid-connect/auth"*) echo "    redirect ok" ;;
  *) echo "unexpected login redirect: ${location:-<none>}" >&2; exit 1 ;;
esac

echo "==> Keycloak login page"
curl -s "${resolve[@]}" -c "$tmp/kc.jar" -b "$tmp/kc.jar" "$location" -o "$tmp/login.html"
action="$(python3 - "$tmp/login.html" <<'PY'
import html
import re
import sys

page = open(sys.argv[1], encoding="utf-8").read()
match = re.search(r'<form[^>]+action="([^"]+)"[^>]*id="kc-form-login"', page)
if not match:
    match = re.search(r'id="kc-form-login"[^>]*action="([^"]+)"', page)
if not match:
    raise SystemExit("login form not found")
print(html.unescape(match.group(1)))
PY
)"
echo "    form ok"

echo "==> submit credentials"
curl -s "${resolve[@]}" -c "$tmp/kc.jar" -b "$tmp/kc.jar" -D "$tmp/post.hdr" -o /dev/null \
  -X POST "$action" \
  --data-urlencode "username=${USER_NAME}" \
  --data-urlencode "password=${USER_PASSWORD}" \
  --data-urlencode "credentialId="
callback="$(awk 'tolower($1) == "location:" {print $2}' "$tmp/post.hdr" | tr -d '\r')"
case "$callback" in
  */auth/callback*) echo "    code received" ;;
  *) echo "login failed (no callback): ${callback:-<none>}" >&2; exit 1 ;;
esac

echo "==> complete callback"
curl -s -c "$tmp/portal.jar" -b "$tmp/portal.jar" -D "$tmp/cb.hdr" -o /dev/null "$callback"
session="$(curl -s -b "$tmp/portal.jar" "$PORTAL/auth/session")"
echo "    session: ${session}"
echo "$session" | grep -q '"roles":\["publisher"\]' \
  || { echo "expected publisher role" >&2; exit 1; }
csrf="$(echo "$session" | python3 -c 'import json,sys; print(json.load(sys.stdin)["csrf"])')"

echo "==> publish with the session"
code="$(curl -s -o /dev/null -w '%{http_code}' -b "$tmp/portal.jar" \
  -H "X-CSRF-Token: ${csrf}" -H 'content-type: application/json' \
  -d '{"message":"bff smoke"}' \
  "$PORTAL/v1/namespaces/pingoway/gateways/edge/publish")"
echo "    publish: ${code}"
[ "$code" = "200" ] || exit 1

echo "BFF login works."
