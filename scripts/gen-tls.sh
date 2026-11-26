#!/usr/bin/env bash
# Generate a local CA + server certificate for portal/keycloak/api
# .pingoway.test and store it as the `pingoway-tls` Secret.
#
#   ./scripts/gen-tls.sh
#   FORCE=1 ./scripts/gen-tls.sh   # re-issue (new CA too)
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
DIR="${TLS_DIR:-$PWD/.local/tls}"

mkdir -p "$DIR"

if [ "${FORCE:-0}" = "1" ] || [ ! -f "$DIR/ca.crt" ] || [ ! -f "$DIR/server.crt" ]; then
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
    -keyout "$DIR/ca.key" -out "$DIR/ca.crt" \
    -subj "/CN=Pingoway Local CA" >/dev/null 2>&1
  openssl req -newkey rsa:2048 -nodes \
    -keyout "$DIR/server.key" -out "$DIR/server.csr" \
    -subj "/CN=portal.pingoway.test" >/dev/null 2>&1
  cat > "$DIR/san.cnf" <<'EOF'
subjectAltName=DNS:portal.pingoway.test,DNS:keycloak.pingoway.test,DNS:api.pingoway.test,DNS:*.pingoway.test
extendedKeyUsage=serverAuth
EOF
  openssl x509 -req -in "$DIR/server.csr" -CA "$DIR/ca.crt" -CAkey "$DIR/ca.key" \
    -CAcreateserial -out "$DIR/server.crt" -days 825 -extfile "$DIR/san.cnf" >/dev/null 2>&1
fi

kubectl -n "$NS" create secret tls pingoway-tls \
  --cert="$DIR/server.crt" --key="$DIR/server.key" \
  --dry-run=client -o yaml | kubectl apply -f - >/dev/null

echo "TLS secret pingoway-tls ready"
echo "CA to trust: $DIR/ca.crt"
