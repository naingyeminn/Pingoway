#!/usr/bin/env bash
# Install or upgrade the Pingoway Helm stack.
#
# The operators are a separate release so their CRDs exist before the
# application chart creates Cluster, Keycloak, Gateway, and HTTPRoute resources.
#
#   ./scripts/install-helm-stack.sh
#
# Env: OPERATORS_NS, APP_NS, VALUES, OPERATOR_VALUES.
set -euo pipefail
cd "$(dirname "$0")/.."

OPERATORS_NS="${OPERATORS_NS:-pingoway-operators}"
APP_NS="${APP_NS:-api-gateway}"
VALUES="${VALUES:-deploy/helm/pingoway-stack/values-kind.yaml}"
OPERATOR_VALUES="${OPERATOR_VALUES:-deploy/helm/pingoway-operators/values.yaml}"

command -v helm >/dev/null || { echo "missing required command: helm" >&2; exit 1; }

if [ ! -d deploy/helm/pingoway-operators/charts ] || [ ! -d deploy/helm/pingoway-stack/charts ]; then
  echo "==> chart dependencies"
  make helm-deps
fi

echo "==> operators"
helm upgrade --install pingoway-operators deploy/helm/pingoway-operators \
  -n "$OPERATORS_NS" --create-namespace \
  -f "$OPERATOR_VALUES" \
  --wait --timeout 10m

echo "==> pingoway"
helm upgrade --install pingoway deploy/helm/pingoway-stack \
  -n "$APP_NS" --create-namespace \
  -f "$VALUES" \
  --timeout 15m

echo
echo "Operators: helm -n ${OPERATORS_NS} status pingoway-operators"
echo "Pingoway:  helm -n ${APP_NS} status pingoway"
