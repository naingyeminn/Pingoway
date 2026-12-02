#!/usr/bin/env bash
# Port-forward the portal, control plane and data plane for local use.
set -euo pipefail

NS="${NS:-pingoway}"
VIP="$(kubectl -n "$NS" get svc data-plane -o jsonpath='{.status.loadBalancer.ingress[0].ip}' 2>/dev/null || true)"

kubectl -n "$NS" port-forward svc/portal 15173:80 >/dev/null &
kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null &
kubectl -n "$NS" port-forward svc/data-plane 18000:80 >/dev/null &

trap 'kill $(jobs -p) 2>/dev/null || true' EXIT INT TERM

cat <<EOF
portal       http://127.0.0.1:15173
control API  http://127.0.0.1:18080
data plane   http://127.0.0.1:18000  (-H 'Host: api.pingoway.test' -H 'x-api-key: k_live_replace_me')
keycloak     https://portal.pingoway.test/iam  (login: alice / alice)
$([ -n "$VIP" ] && echo "MetalLB VIP  http://${VIP}")

Ctrl-C to stop.
EOF

wait
