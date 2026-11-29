#!/usr/bin/env bash
# Exercise the HTTPS ingress: portal, Keycloak login, API, and a session publish.
#
#   ./scripts/ingress-smoke.sh [VIP]
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
CA="${CA:-$PWD/.local/tls/ca.crt}"
VIP="${1:-${VIP:-}}"
if [ -z "$VIP" ]; then
  VIP="$(kubectl -n "$NS" get gateway pingoway -o jsonpath='{.status.addresses[0].value}')"
fi
[ -n "$VIP" ] || { echo "no VIP" >&2; exit 1; }

curl_opts=(--cacert "$CA"
  --resolve "portal.pingoway.test:443:${VIP}"
  --resolve "keycloak.pingoway.test:443:${VIP}"
  --resolve "api.pingoway.test:443:${VIP}")

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

echo "==> endpoints"
for url in https://portal.pingoway.test/ https://keycloak.pingoway.test/realms/pingoway; do
  code="$(curl -s "${curl_opts[@]}" -o /dev/null -w '%{http_code}' "$url")"
  echo "    ${url} -> ${code}"
  [ "$code" = "200" ] || exit 1
done

echo "==> consumer credential"
curl -s "${curl_opts[@]}" -o /dev/null \
  -H 'authorization: Bearer dev-token' -H 'content-type: application/json' \
  -d '{"name":"demo","displayName":"Demo consumer"}' \
  https://portal.pingoway.test/v1/namespaces/pingoway/consumers || true
key_json="$(curl -s "${curl_opts[@]}" -X POST \
  -H 'authorization: Bearer dev-token' \
  https://portal.pingoway.test/v1/namespaces/pingoway/consumers/demo/keys)"
api_key="$(echo "$key_json" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("key",""))')"
if [ -z "$api_key" ]; then
  echo "could not create a consumer key: ${key_json}" >&2
  exit 1
fi
sleep 2

code="$(curl -s "${curl_opts[@]}" -H "x-api-key: ${api_key}" -o /dev/null -w '%{http_code}' https://api.pingoway.test/)"
echo "    api (with key) -> ${code}"
[ "$code" = "200" ] || exit 1
no_key="$(curl -s "${curl_opts[@]}" -o /dev/null -w '%{http_code}' https://api.pingoway.test/)"
echo "    api (no key)   -> ${no_key}"
[ "$no_key" = "401" ] || exit 1

echo "==> BFF login over HTTPS"
curl -s "${curl_opts[@]}" -c "$tmp/portal.jar" -b "$tmp/portal.jar" \
  -D "$tmp/login.hdr" -o /dev/null https://portal.pingoway.test/auth/publisher/login
location="$(awk 'tolower($1) == "location:" {print $2}' "$tmp/login.hdr" | tr -d '\r')"
case "$location" in
  https://keycloak.pingoway.test/*) ;;
  *) echo "unexpected login redirect: ${location:-<none>}" >&2; exit 1 ;;
esac

curl -s "${curl_opts[@]}" -c "$tmp/kc.jar" -b "$tmp/kc.jar" "$location" -o "$tmp/login.html"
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

curl -s "${curl_opts[@]}" -c "$tmp/kc.jar" -b "$tmp/kc.jar" \
  -D "$tmp/post.hdr" -o /dev/null -X POST "$action" \
  --data-urlencode "username=alice" \
  --data-urlencode "password=alice" \
  --data-urlencode "credentialId="
callback="$(awk 'tolower($1) == "location:" {print $2}' "$tmp/post.hdr" | tr -d '\r')"
case "$callback" in
  https://portal.pingoway.test/auth/callback*) ;;
  *) echo "login failed (no callback): ${callback:-<none>}" >&2; exit 1 ;;
esac

curl -s "${curl_opts[@]}" -c "$tmp/portal.jar" -b "$tmp/portal.jar" -o /dev/null "$callback"
session="$(curl -s "${curl_opts[@]}" -b "$tmp/portal.jar" https://portal.pingoway.test/auth/session)"
echo "    session: ${session}"
echo "$session" | grep -q '"roles":\["publisher"\]' \
  || { echo "expected publisher role" >&2; exit 1; }
csrf="$(echo "$session" | python3 -c 'import json,sys; print(json.load(sys.stdin)["csrf"])')"

code="$(curl -s "${curl_opts[@]}" -b "$tmp/portal.jar" \
  -H "X-CSRF-Token: ${csrf}" -H 'content-type: application/json' \
  -d '{"message":"https ingress smoke","pruneOldest":true}' -o /dev/null -w '%{http_code}' \
  https://portal.pingoway.test/v1/namespaces/pingoway/gateways/edge/publish)"
echo "    publish -> ${code}"
[ "$code" = "200" ] || exit 1

echo "HTTPS ingress works."
