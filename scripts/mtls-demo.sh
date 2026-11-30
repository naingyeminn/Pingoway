#!/usr/bin/env bash
# Enable mTLS on the control-plane distribution stream and switch the data
# plane to it. Verifies the server certificate, client-certificate enforcement,
# and a live snapshot.
#
#   ./scripts/mtls-demo.sh
#
# The change is persistent. Re-run `make kind-up` to return to plaintext.
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
DIR="${DIR:-.local/grpc-tls}"
REGENERATE="${REGENERATE:-0}"

for bin in kubectl openssl; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

mkdir -p "$DIR"

if [ "$REGENERATE" = "1" ] || [ ! -f "$DIR/ca.crt" ]; then
  echo "==> generate CA, server, and data-plane certificates"
  rm -f "$DIR"/*.crt "$DIR"/*.key "$DIR"/*.csr "$DIR"/*.srl "$DIR"/*.ext

  openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 3650 \
    -keyout "$DIR/ca.key" -out "$DIR/ca.crt" \
    -subj "/CN=pingoway-grpc-ca" >/dev/null 2>&1

  openssl req -newkey rsa:2048 -sha256 -nodes \
    -keyout "$DIR/server.key" -out "$DIR/server.csr" \
    -subj "/CN=control-plane" >/dev/null 2>&1
  cat >"$DIR/server.ext" <<'EOF'
subjectAltName=DNS:control-plane,DNS:localhost,IP:127.0.0.1
extendedKeyUsage=serverAuth
EOF
  openssl x509 -req -in "$DIR/server.csr" -CA "$DIR/ca.crt" -CAkey "$DIR/ca.key" \
    -CAcreateserial -out "$DIR/server.crt" -days 3650 -sha256 \
    -extfile "$DIR/server.ext" >/dev/null 2>&1

  openssl req -newkey rsa:2048 -sha256 -nodes \
    -keyout "$DIR/client.key" -out "$DIR/client.csr" \
    -subj "/CN=data-plane" >/dev/null 2>&1
  cat >"$DIR/client.ext" <<'EOF'
extendedKeyUsage=clientAuth
EOF
  openssl x509 -req -in "$DIR/client.csr" -CA "$DIR/ca.crt" -CAkey "$DIR/ca.key" \
    -CAcreateserial -out "$DIR/client.crt" -days 3650 -sha256 \
    -extfile "$DIR/client.ext" >/dev/null 2>&1

  chmod 600 "$DIR"/*.key
fi

echo "==> install TLS secrets"
kubectl -n "$NS" create secret generic control-plane-grpc-tls \
  --from-file=tls.crt="$DIR/server.crt" \
  --from-file=tls.key="$DIR/server.key" \
  --from-file=ca.crt="$DIR/ca.crt" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null

kubectl -n "$NS" create secret generic data-plane-grpc-tls \
  --from-file=ca.crt="$DIR/ca.crt" \
  --from-file=tls.crt="$DIR/client.crt" \
  --from-file=tls.key="$DIR/client.key" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null

echo "==> patch the control plane"
kubectl -n "$NS" patch deployment control-plane \
  --patch-file deploy/mtls/control-plane-patch.yaml >/dev/null

# Pin the demo client certificate in addition to the CA check.
fingerprint="$(openssl x509 -in "$DIR/client.crt" -outform der | sha256sum | awk '{print $1}')"
kubectl -n "$NS" set env deployment/control-plane \
  "PINGOWAY_GRPC_ALLOWED_CLIENT_FINGERPRINTS=${fingerprint}" >/dev/null
kubectl -n "$NS" rollout restart deployment/control-plane >/dev/null
kubectl -n "$NS" rollout status deployment/control-plane --timeout=180s

echo "==> patch the data plane"
kubectl -n "$NS" patch deployment data-plane \
  --patch-file deploy/mtls/data-plane-patch.yaml >/dev/null
kubectl -n "$NS" rollout restart deployment/data-plane >/dev/null
kubectl -n "$NS" rollout status deployment/data-plane --timeout=180s

echo "==> wait for the data plane to apply a snapshot over mTLS"
applied=0
for _ in $(seq 1 30); do
  logs="$(kubectl -n "$NS" logs -l app=data-plane --tail=200 --prefix 2>/dev/null || true)"
  if grep -q "applied snapshot" <<<"$logs"; then
    applied=1
    break
  fi
  sleep 2
done
if [ "$applied" != "1" ]; then
  echo "data plane did not apply a snapshot over mTLS" >&2
  kubectl -n "$NS" logs deployment/data-plane --tail=80 >&2 || true
  exit 1
fi
grep -E "watching gateway|applied snapshot" <<<"$logs" | tail -2

echo "==> verify the server certificate and client-certificate enforcement"
kubectl -n "$NS" port-forward svc/control-plane 15051:50051 >/dev/null 2>&1 & PF=$!
trap 'kill "$PF" 2>/dev/null || true' EXIT
for _ in $(seq 1 20); do
  if (exec 3<>/dev/tcp/127.0.0.1/15051) 2>/dev/null; then break; fi
  sleep 1
done

(sleep 2) | timeout 10 openssl s_client -connect 127.0.0.1:15051 \
  -servername control-plane -CAfile "$DIR/ca.crt" -state \
  >"$DIR/no-client.log" 2>&1 || true
if ! grep -qi 'certificate required' "$DIR/no-client.log"; then
  echo "a client without a certificate was not rejected" >&2
  cat "$DIR/no-client.log" >&2
  exit 1
fi
echo "    no client certificate: rejected"

(sleep 1) | timeout 10 openssl s_client -connect 127.0.0.1:15051 \
  -servername control-plane -CAfile "$DIR/ca.crt" \
  -cert "$DIR/client.crt" -key "$DIR/client.key" -verify_return_error \
  >"$DIR/client.log" 2>&1 || true
grep -q "Verify return code: 0 (ok)" "$DIR/client.log" \
  || { echo "client certificate verification failed" >&2; cat "$DIR/client.log" >&2; exit 1; }
echo "    client certificate: verified"

echo "mTLS is enabled. Re-run with REGENERATE=1 to rotate certificates."
