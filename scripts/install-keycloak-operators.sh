#!/usr/bin/env bash
# Install CloudNativePG and the Keycloak Operator.
#
#   ./scripts/install-keycloak-operators.sh
#
# Idempotent. The Keycloak Operator is installed into the control-plane
# namespace and watches that namespace; its ClusterRoleBinding subject is
# patched from the upstream hard-coded `keycloak` namespace.
set -euo pipefail
cd "$(dirname "$0")/.."

NS="${NS:-pingoway}"
CNPG_VERSION="${CNPG_VERSION:-1.28.0}"
KEYCLOAK_VERSION="${KEYCLOAK_VERSION:-26.8.2}"
KEYCLOAK_RESOURCES="https://raw.githubusercontent.com/keycloak/keycloak-k8s-resources/${KEYCLOAK_VERSION}/kubernetes"

for bin in kubectl curl; do
  command -v "$bin" >/dev/null || { echo "missing required command: $bin" >&2; exit 1; }
done

kubectl get namespace "$NS" >/dev/null 2>&1 || kubectl create namespace "$NS" >/dev/null

echo "==> CloudNativePG ${CNPG_VERSION}"
kubectl apply --server-side -f \
  "https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/release-1.28/releases/cnpg-${CNPG_VERSION}.yaml" >/dev/null
kubectl -n cnpg-system rollout status deploy/cnpg-controller-manager --timeout=300s

echo "==> Keycloak Operator ${KEYCLOAK_VERSION}"
for crd in \
  keycloaks.k8s.keycloak.org-v1.yml \
  keycloakrealmimports.k8s.keycloak.org-v1.yml \
  keycloakoidcclients.k8s.keycloak.org-v1.yml \
  keycloaksamlclients.k8s.keycloak.org-v1.yml; do
  kubectl apply -f "${KEYCLOAK_RESOURCES}/${crd}" >/dev/null
done
kubectl -n "$NS" apply -f "${KEYCLOAK_RESOURCES}/kubernetes.yml" >/dev/null

# Upstream hard-codes the ClusterRoleBinding subject namespace to `keycloak`.
kubectl patch clusterrolebinding keycloak-operator-clusterrole-binding --type=json \
  -p "[{\"op\":\"replace\",\"path\":\"/subjects/0/namespace\",\"value\":\"${NS}\"}]" >/dev/null 2>&1 || true

kubectl -n "$NS" rollout status deploy/keycloak-operator --timeout=300s
echo "Operators ready."
