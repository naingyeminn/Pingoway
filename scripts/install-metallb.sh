#!/usr/bin/env bash
# Install MetalLB in L2 mode and advertise a pool carved out of the kind
# Docker network, so `type: LoadBalancer` services get a reachable address.
#
#   ./scripts/install-metallb.sh
#
# Env: CLUSTER (default pingoway), METALLB_VERSION (default v0.16.2),
#      KIND_NETWORK (default kind)
set -euo pipefail

CLUSTER="${CLUSTER:-pingoway}"
VERSION="${METALLB_VERSION:-v0.16.2}"
NETWORK="${KIND_NETWORK:-kind}"

for bin in kubectl docker python3; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl config use-context "kind-${CLUSTER}" >/dev/null

# The kind bridge holds the node and is on the same L2 segment as the host, so
# a pool inside it is reachable from the host without extra routes.
subnet="$(docker network inspect "$NETWORK" --format '{{range .IPAM.Config}}{{.Subnet}}{{"\n"}}{{end}}' \
  | grep -E '^([0-9]{1,3}\.){3}[0-9]{1,3}/' | head -1 || true)"
subnet="${subnet:-172.18.0.0/16}"

# Pick a high range in the last /24 of the subnet: Docker IPAM allocates from
# the bottom up, so this stays clear of cluster containers.
pool="$(python3 - "$subnet" <<'PY'
import ipaddress
import sys

net = ipaddress.ip_network(sys.argv[1], strict=False)
if net.version != 4:
    raise SystemExit("need an IPv4 subnet")

if net.prefixlen <= 24:
    blocks = 1 << (24 - net.prefixlen)
    start = int(net.network_address) + (blocks - 1) * 256
    block = ipaddress.ip_network((start, 24))
else:
    block = net

hosts = list(block.hosts())
if len(hosts) < 12:
    raise SystemExit(f"subnet {net} is too small for a LoadBalancer pool")
take = min(50, max(4, len(hosts) // 4))
lo, hi = hosts[-take - 1], hosts[-2]
print(f"{lo}-{hi}")
PY
)"

echo "==> MetalLB ${VERSION} (pool ${pool} from ${subnet})"
kubectl apply -f "https://raw.githubusercontent.com/metallb/metallb/${VERSION}/config/manifests/metallb-native.yaml"

kubectl -n metallb-system rollout status deploy/controller --timeout=180s
kubectl -n metallb-system rollout status ds/speaker --timeout=180s
kubectl wait --for=condition=Established --timeout=60s \
  crd/ipaddresspools.metallb.io crd/l2advertisements.metallb.io

echo "==> address pool"
kubectl apply -f - <<EOF
apiVersion: metallb.io/v1beta1
kind: IPAddressPool
metadata:
  name: kind-pool
  namespace: metallb-system
spec:
  addresses:
    - ${pool}
  autoAssign: true
---
apiVersion: metallb.io/v1beta1
kind: L2Advertisement
metadata:
  name: kind-l2
  namespace: metallb-system
spec:
  ipAddressPools:
    - kind-pool
EOF

echo "==> waiting for the data-plane LoadBalancer address"
vip=""
for _ in $(seq 1 30); do
  vip="$(kubectl -n pingoway get svc data-plane \
    -o jsonpath='{.status.loadBalancer.ingress[0].ip}' 2>/dev/null || true)"
  [ -n "$vip" ] && break
  sleep 1
done

if [ -n "$vip" ]; then
  echo "data-plane external IP: ${vip}"
else
  echo "no external IP assigned yet; check: kubectl -n metallb-system get pods" >&2
fi

echo "pool: ${pool}"
echo "L2 advertisement: kind-l2 -> kind-pool"
