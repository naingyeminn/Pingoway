#!/usr/bin/env bash
# Apply a Keycloak profile and run keycloak-config-cli against it.
#
#   ./scripts/keycloak-config.sh demo
#   ./scripts/keycloak-config.sh operator-prod
#
# The profile must exist under deploy/keycloak/overlays/<profile>. The
# keycloak-admin and keycloak-client-secrets Secrets must already exist for
# profiles other than demo.
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
PROFILE="${1:-${KEYCLOAK_PROFILE:-operator-prod}}"
OVERLAY="deploy/keycloak/overlays/${PROFILE}"

if [ ! -f "${OVERLAY}/kustomization.yaml" ]; then
  echo "unknown Keycloak profile: ${PROFILE}" >&2
  exit 1
fi
for bin in kubectl; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl get namespace "$NS" >/dev/null 2>&1 || {
  echo "namespace ${NS} does not exist" >&2
  exit 1
}

if [ "$PROFILE" != "demo" ]; then
  for secret in keycloak-admin keycloak-client-secrets; do
    kubectl -n "$NS" get secret "$secret" >/dev/null 2>&1 || {
      echo "missing required Secret ${NS}/${secret} for profile ${PROFILE}" >&2
      exit 1
    }
  done
fi

echo "==> applying Keycloak profile ${PROFILE}"
# Jobs are immutable and config changes are mounted from a ConfigMap, so
# replace the old Job before the new render is applied.
kubectl -n "$NS" delete job keycloak-config --ignore-not-found >/dev/null
kubectl apply -k "$OVERLAY"

echo "==> waiting for keycloak-config"
if ! kubectl -n "$NS" wait --for=condition=complete job/keycloak-config --timeout=420s; then
  echo "keycloak-config did not complete; logs:" >&2
  kubectl -n "$NS" logs job/keycloak-config --tail=100 >&2 || true
  exit 1
fi

kubectl -n "$NS" logs job/keycloak-config --tail=80
echo "Keycloak profile ${PROFILE} configured."
