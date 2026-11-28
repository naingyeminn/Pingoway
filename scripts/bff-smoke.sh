#!/usr/bin/env bash
# Compatibility alias: browser login now runs against the HTTPS ingress, so the
# full smoke (including Keycloak form login and session publish) lives in
# ingress-smoke.sh.
set -euo pipefail
exec "$(dirname "$0")/ingress-smoke.sh" "$@"
