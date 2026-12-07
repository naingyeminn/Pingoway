#!/usr/bin/env bash
# One-command verification gate. See AGENTS.md for when to run each mode.
#
#   ./scripts/verify.sh              # everything (slow)
#   ./scripts/verify.sh fast         # fmt, clippy, Rust tests
#   ./scripts/verify.sh portal       # portal lint, tests, build
#   ./scripts/verify.sh manifests    # kustomize, Helm, actionlint
#   ./scripts/verify.sh audit        # cargo audit
#
# Each step logs to a temp file; only the failing tail is printed.
set -euo pipefail
cd "$(dirname "$0")/.."

MODE="${1:-full}"
LOG_DIR="${TMPDIR:-/tmp}/pingoway-verify"
mkdir -p "$LOG_DIR"
FAILURES=()
SKIPS=()

# cargo install places subcommands in ~/.cargo/bin, which is not always on PATH.
if [ -d "${HOME}/.cargo/bin" ]; then
  PATH="${HOME}/.cargo/bin:${PATH}"
  export PATH
fi

# target/ can be owned by another user (for example after a container build).
# Respect an explicit CARGO_TARGET_DIR; otherwise fall back to a writable one.
if [ -z "${CARGO_TARGET_DIR:-}" ] && ! { [ -d target ] && [ -w target ]; }; then
  if [ -e target ]; then
    echo "note: target/ is not writable; using a temporary CARGO_TARGET_DIR" >&2
    echo "      (first build will be slow; fix with: sudo chown -R \"$USER\" target)" >&2
  fi
  CARGO_TARGET_DIR="$(mktemp -d)/target"
  export CARGO_TARGET_DIR
fi

run() {
  local label="$1"
  shift
  local log="$LOG_DIR/${label//[^A-Za-z0-9_.-]/_}.log"
  printf '==> %s\n' "$label"
  if "$@" >"$log" 2>&1; then
    printf '    PASS\n'
  else
    printf '    FAIL (log: %s)\n' "$log"
    tail -n 40 "$log" | sed 's/^/    /'
    FAILURES+=("$label")
  fi
}

skip() {
  printf '==> %s\n    SKIP %s\n' "$1" "$2"
  SKIPS+=("$1")
}

rust_fast() {
  run "cargo fmt --check" cargo fmt --all -- --check
  run "cargo clippy" cargo clippy --workspace --all-targets --locked -- -D warnings
  run "cargo test" cargo test --workspace --locked
}

portal() {
  if [ ! -d portal/node_modules ]; then
    run "portal npm ci" npm --prefix portal ci
  fi
  run "portal lint" npm --prefix portal run lint
  run "portal tests" npm --prefix portal test
  run "portal build" npm --prefix portal run build
}

manifests() {
  local overlays=(
    deploy/overlays/poc
    deploy/overlays/prod
    deploy/keycloak/overlays/demo
    deploy/keycloak/overlays/operator-prod
  )
  local overlay
  for overlay in "${overlays[@]}"; do
    run "kustomize ${overlay}" kubectl kustomize "${overlay}"
  done

  local chart
  for chart in control-plane data-plane keycloak ingress; do
    run "helm lint ${chart}" helm lint "deploy/helm/pingoway-${chart}"
  done

  # The umbrella chart vendors released chart tarballs. Repackage from the
  # current sources so the template exercises this checkout, then restore the
  # committed tarballs.
  local backup
  backup="$(mktemp -d)"
  cp -a deploy/helm/pingoway-stack/charts "${backup}/charts"
  if run "helm dependency build" helm dependency build deploy/helm/pingoway-stack; then
    local values
    for values in values.yaml values-kind.yaml values-operator-prod.yaml; do
      run "helm template ${values}" helm template pingoway deploy/helm/pingoway-stack \
        -n pingoway -f "deploy/helm/pingoway-stack/${values}" \
        --set global.domain=example.test
    done
  fi
  rm -rf deploy/helm/pingoway-stack/charts
  cp -a "${backup}/charts" deploy/helm/pingoway-stack/charts
  rm -rf "${backup}"

  if command -v docker >/dev/null 2>&1; then
    run "actionlint" docker run --rm -v "${PWD}:/repo" -w /repo rhysd/actionlint:1.7.12
  else
    skip "actionlint" "docker not available"
  fi
}

audit() {
  if command -v cargo-audit >/dev/null 2>&1; then
    run "cargo audit" cargo audit
  else
    skip "cargo audit" "install with: cargo install cargo-audit --locked"
  fi
}

case "${MODE}" in
  fast) rust_fast ;;
  portal) portal ;;
  manifests) manifests ;;
  audit) audit ;;
  full)
    rust_fast
    portal
    manifests
    audit
    ;;
  *)
    echo "unknown mode: ${MODE} (fast|portal|manifests|audit|full)" >&2
    exit 2
    ;;
esac

echo
if [ ${#FAILURES[@]} -eq 0 ]; then
  printf 'verify: PASS'
else
  printf 'verify: FAIL (%d step(s))\n' "${#FAILURES[@]}"
  printf '  - %s\n' "${FAILURES[@]}"
  exit 1
fi
if [ ${#SKIPS[@]} -gt 0 ]; then
  printf ' (%d skipped)\n' "${#SKIPS[@]}"
else
  printf '\n'
fi
