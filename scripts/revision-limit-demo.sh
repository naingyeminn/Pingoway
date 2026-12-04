#!/usr/bin/env bash
# Exercise ConfigRevision retention: the per-gateway limit, explicit
# confirmation via pruneOldest, manual deletion, and active-revision safety.
#
#   ./scripts/revision-limit-demo.sh
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
TOKEN="${TOKEN:-dev-token}"
GW="${GW:-revision-demo}"
case "$GW" in
  revision-demo*) ;;
  *)
    echo "GW must start with revision-demo (this script deletes its gateway)" >&2
    exit 1
    ;;
esac

for bin in kubectl curl jq; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

cleanup() {
  kubectl -n "$NS" delete gateways.gateway.pingoway.dev "$GW" --ignore-not-found >/dev/null 2>&1 || true
  kubectl -n "$NS" delete configrevision -l "pingoway.dev/gateway=${GW}" --ignore-not-found >/dev/null 2>&1 || true
}
trap cleanup EXIT

cleanup

kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null 2>&1 & PF=$!
trap 'kill "$PF" 2>/dev/null || true; cleanup' EXIT
for _ in $(seq 1 30); do
  curl -sf -o /dev/null http://127.0.0.1:18080/healthz && break
  sleep 1
done

API=http://127.0.0.1:18080
AUTH=(-H "authorization: Bearer ${TOKEN}" -H 'content-type: application/json')

echo "==> create ${GW} and set history limit to 3"
curl -s "${AUTH[@]}" -X POST -d "{
  \"name\":\"${GW}\",
  \"bundle\":{\"routes\":[],\"upstreams\":[],\"policies\":[]}
}" "${API}/v1/namespaces/${NS}/gateways" >/dev/null
curl -s "${AUTH[@]}" -X PATCH -d '{"revisionLimit":3}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}" \
  | jq -c '{name,revisionLimit,revisionLimitEffective}'

for n in 1 2 3; do
  curl -s "${AUTH[@]}" -X POST -d "{\"message\":\"revision ${n}\"}" \
    "${API}/v1/namespaces/${NS}/gateways/${GW}/publish" \
    | jq -c '{revision,sequence,pruned}'
done

echo "==> fourth publish must ask first"
code="$(curl -s -o /tmp/pingoway-revision-limit.json -w '%{http_code}' \
  "${AUTH[@]}" -X POST -d '{"message":"revision 4"}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/publish")"
echo "    status=${code} body=$(jq -c '{code:.error.code,limit:.error.details.limit,prune:.error.details.pruneCount,oldest:.error.details.oldest.name}' /tmp/pingoway-revision-limit.json)"
[ "$code" = "409" ] || exit 1
[ "$(jq -r '.error.code' /tmp/pingoway-revision-limit.json)" = "revision_limit_reached" ] || exit 1

echo "==> confirm pruning"
curl -s "${AUTH[@]}" -X POST \
  -d '{"message":"revision 4","pruneOldest":true}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/publish" \
  | jq -c '{revision,sequence,pruned,warnings}'

state="$(curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/${GW}")"
echo "$state" | jq -c '{count:(.revisions|length),active:.gateway.activeRevision,names:[.revisions[].name]}'
[ "$(jq -r '.revisions|length' <<<"$state")" = "3" ] || exit 1
if jq -e '.revisions[] | select(.name=="revision-demo-000001")' <<<"$state" >/dev/null; then
  echo "oldest revision was not pruned" >&2
  exit 1
fi

echo "==> manual delete of a non-active revision"
old="$(jq -r '.revisions[1].name' <<<"$state")"
code="$(curl -s -o /dev/null -w '%{http_code}' "${AUTH[@]}" -X DELETE \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/revisions/${old}")"
echo "    delete ${old}: ${code}"
[ "$code" = "204" ] || exit 1

echo "==> active revision cannot be deleted"
active="$(jq -r '.gateway.activeRevision' <<<"$state")"
code="$(curl -s -o /tmp/pingoway-revision-limit.json -w '%{http_code}' "${AUTH[@]}" \
  -X DELETE "${API}/v1/namespaces/${NS}/gateways/${GW}/revisions/${active}")"
echo "    delete ${active}: ${code} $(jq -c '{code:.error.code}' /tmp/pingoway-revision-limit.json)"
[ "$code" = "409" ] || exit 1
[ "$(jq -r '.error.code' /tmp/pingoway-revision-limit.json)" = "revision_active" ] || exit 1

echo "==> publish after manual cleanup"
curl -s "${AUTH[@]}" -X POST -d '{"message":"revision 5"}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/publish" | jq -c '{revision,sequence}'

echo "==> rollback then prune on the next publish"
older="$(curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/${GW}" | jq -r '.revisions[1].name')"
curl -s "${AUTH[@]}" -X POST -d '{"pruneOldest":true}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/rollback/${older}" \
  | jq -c '{revision,rolledBackTo,pruned}'
curl -s "${AUTH[@]}" -X POST -d '{"message":"revision 7","pruneOldest":true}' \
  "${API}/v1/namespaces/${NS}/gateways/${GW}/publish" | jq -c '{revision,pruned}'

state="$(curl -s "${AUTH[@]}" "${API}/v1/namespaces/${NS}/gateways/${GW}")"
echo "$state" | jq -c '{count:(.revisions|length),active:.gateway.activeRevision,limit:.gateway.revisionLimitEffective}'

echo "Revision retention works."
