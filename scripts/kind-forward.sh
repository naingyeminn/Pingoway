#!/usr/bin/env bash
# Port-forward the portal, control plane and data plane for local use.
set -euo pipefail

NS="${NS:-pingoway}"
VIP="$(kubectl -n "$NS" get svc data-plane -o jsonpath='{.status.loadBalancer.ingress[0].ip}' 2>/dev/null || true)"

kubectl -n "$NS" port-forward svc/portal 15173:80 >/dev/null &
kubectl -n "$NS" port-forward svc/control-plane 18080:8080 >/dev/null &
kubectl -n "$NS" port-forward svc/data-plane 18000:80 >/dev/null &
# Needed for browser login (Keycloak issuer is keycloak.127.0.0.1.nip.io:18081).
kubectl -n "$NS" port-forward svc/keycloak 18081:8080 >/dev/null 2>&1 &

trap 'kill $(jobs -p) 2>/dev/null || true' EXIT INT TERM

cat <<EOF
portal       http://127.0.0.1:15173
control API  http://127.0.0.1:18080
data plane   http://127.0.0.1:18000  (-H 'Host: api.pingoway.test' -H 'x-api-key: k_live_replace_me')
keycloak     http://keycloak.127.0.0.1.nip.io:18081  (login: alice / alice)
$([ -n "$VIP" ] && echo "MetalLB VIP  http://${VIP}")

Ctrl-C to stop.
EOF

wait
