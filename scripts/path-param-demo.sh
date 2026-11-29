#!/usr/bin/env bash
# Exercise path-template matching: literal beats parameter, parameter beats
# prefix, and the selected route is visible through a response header.
#
#   ./scripts/path-param-demo.sh
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
TOKEN="${TOKEN:-dev-token}"
GW="${GW:-edge}"
CONSUMER="${CONSUMER:-demo}"
HOST="${HOST:-api.pingoway.test}"
ROUTE_PREFIX="path-demo-prefix"
ROUTE_PARAM="path-demo-param"
ROUTE_LITERAL="path-demo-literal"
POLICY_PREFIX="path-mark-prefix"
POLICY_PARAM="path-mark-param"
POLICY_LITERAL="path-mark-literal"

kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 & CP=$!
kubectl -n "$NS" port-forward svc/data-plane 18000:80 >/dev/null 2>&1 & DP=$!
cleanup() {
  bundle="$(curl -s -H "authorization: Bearer ${TOKEN}" \
    "http://127.0.0.1:18080/v1/namespaces/${NS}/gateways/${GW}" | jq '.bundle' 2>/dev/null || true)"
  if [ -n "$bundle" ]; then
    updated="$(jq --arg p1 "$ROUTE_PREFIX" --arg p2 "$ROUTE_PARAM" \
      --arg p3 "$ROUTE_LITERAL" --arg k1 "$POLICY_PREFIX" \
      --arg k2 "$POLICY_PARAM" --arg k3 "$POLICY_LITERAL" '
      .routes = ((.routes // []) | map(select(.id != $p1 and .id != $p2 and .id != $p3)))
      | .policies = ((.policies // []) | map(select(.id != $k1 and .id != $k2 and .id != $k3)))
    ' <<<"$bundle")"
    curl -s -o /dev/null -X PUT \
      -H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json' \
      --data-binary "$updated" \
      "http://127.0.0.1:18080/v1/namespaces/${NS}/gateways/${GW}/draft" || true
    curl -s -o /dev/null -X POST \
      -H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json' \
      -d '{"message":"path parameter demo cleanup","pruneOldest":true}' \
      "http://127.0.0.1:18080/v1/namespaces/${NS}/gateways/${GW}/publish" || true
  fi
  kill "$CP" "$DP" 2>/dev/null || true
}
trap cleanup EXIT
for _ in $(seq 1 30); do
  curl -sf -o /dev/null http://127.0.0.1:18080/healthz && break
  sleep 1
done

API=http://127.0.0.1:18080
AUTH=(-H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json')

echo "==> add path-template routes"
bundle="$(curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/${GW}" | jq '.bundle')"
updated="$(jq --arg p1 "$ROUTE_PREFIX" --arg p2 "$ROUTE_PARAM" \
  --arg p3 "$ROUTE_LITERAL" --arg k1 "$POLICY_PREFIX" \
  --arg k2 "$POLICY_PARAM" --arg k3 "$POLICY_LITERAL" '
  .routes = ((.routes // []) | map(select(.id != $p1 and .id != $p2 and .id != $p3)))
  | .policies = ((.policies // []) | map(select(.id != $k1 and .id != $k2 and .id != $k3)))
  | .policies += [
      { "id": $k1, "kind": "header_transform",
        "config": { "responseSet": { "x-path-route": "prefix" } } },
      { "id": $k2, "kind": "header_transform",
        "config": { "responseSet": { "x-path-route": "param" } } },
      { "id": $k3, "kind": "header_transform",
        "config": { "responseSet": { "x-path-route": "literal" } } }
    ]
  | .routes += [
      { "id": $p1, "host": "api.pingoway.test", "pathPrefix": "/path-demo/users",
        "methods": ["GET"], "upstream": "example-app",
        "policies": ["demo-auth", $k1] },
      { "id": $p2, "host": "api.pingoway.test", "pathPrefix": "/path-demo/users/{id}",
        "methods": ["GET"], "upstream": "example-app",
        "policies": ["demo-auth", $k2] },
      { "id": $p3, "host": "api.pingoway.test", "pathPrefix": "/path-demo/users/me",
        "exact": true, "methods": ["GET"], "upstream": "example-app",
        "policies": ["demo-auth", $k3] }
    ]
' <<<"$bundle")"
curl -s -o /dev/null "${AUTH[@]}" -X PUT --data-binary "$updated" \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/draft"
curl -s "${AUTH[@]}" -X POST \
  -d '{"message":"path parameter demo","pruneOldest":true}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/publish" | jq -c '{revision,pruned}'

echo "==> consumer key and propagation"
key="$(curl -s "${AUTH[@]}" -X POST \
  "${API}/v1/namespaces/${NS}/consumers/${CONSUMER}/keys" | jq -r '.key // empty')"
[ -n "$key" ] || { echo "could not create a demo key" >&2; exit 1; }
sleep 2

check() {
  local path="$1" expected="$2"
  local headers code actual
  headers="$(curl -s -D - -o /dev/null \
    -H "Host: ${HOST}" -H "x-api-key: ${key}" "http://127.0.0.1:18000${path}")"
  code="$(awk 'NR==1 {print $2}' <<<"$headers")"
  actual="$(awk 'tolower($1)=="x-path-route:" {print $2}' <<<"$headers" | tr -d '\r' | tail -1)"
  echo "    ${path} -> ${code} route=${actual:-none}"
  [ "$actual" = "$expected" ] || { echo "expected route ${expected}" >&2; exit 1; }
}

check "/path-demo/users" prefix
check "/path-demo/users/42" param
check "/path-demo/users/me" literal

echo "Path parameters work."
