#!/usr/bin/env bash
# Print the images affected by a commit range as the JSON matrix consumed by
# .github/workflows/images.yml.
#
#   ./scripts/changed-images.sh <base> [head]   # diff base...head (merge-base)
#   ./scripts/changed-images.sh all             # every component
#
# Anything under crates/ that is not mapped below is treated as workspace-wide,
# so a new crate cannot silently skip an image rebuild. When crates/portal-server
# lands, add "portal" to the workspace-wide set and switch its context/file to
# ".", "Dockerfile.portal".
set -euo pipefail

cd "$(dirname "$0")/.."

all=""
if [ "${1:-}" = "all" ] || [ $# -eq 0 ]; then
  all=1
else
  base="$1"
  head="${2:-HEAD}"
  if ! git cat-file -e "${base}^{commit}" 2>/dev/null; then
    echo "changed-images: base ${base} not found; building all images" >&2
    all=1
  fi
fi

control_plane=0
data_plane=0
pgwctl=0
portal=0
workspace=0

if [ -z "$all" ]; then
  # Three-dot semantics: use the merge-base so branch/merge history does not
  # pull unrelated commits into the diff.
  while IFS= read -r file; do
    [ -n "$file" ] || continue
    case "$file" in
      Cargo.toml|Cargo.lock|rust-toolchain*) workspace=1 ;;
      proto/*) workspace=1 ;;
      crates/gateway-config/*|crates/gateway-proto/*|crates/gateway-jwks/*) workspace=1 ;;
      crates/control-plane/*|Dockerfile.control-plane) control_plane=1 ;;
      crates/data-plane/*|Dockerfile.data-plane) data_plane=1 ;;
      crates/pgwctl/*|Dockerfile.pgwctl) pgwctl=1 ;;
      crates/portal-server/*|portal/*) portal=1 ;;
      .dockerignore|.github/workflows/*) all=1 ;;
      crates/*)
        echo "changed-images: unclassified ${file}; building all images" >&2
        all=1
        ;;
      *) : ;;
    esac
  done < <(git diff --name-only "${base}...${head}")
fi

if [ -n "$all" ]; then
  control_plane=1
  data_plane=1
  pgwctl=1
  portal=1
fi

# The shared parts of the Rust workspace affect every Rust image.
if [ "$workspace" = 1 ]; then
  control_plane=1
  data_plane=1
  pgwctl=1
fi

entries=()
[ "$control_plane" = 1 ] && entries+=('{"component":"control-plane","context":".","file":"Dockerfile.control-plane"}')
[ "$data_plane" = 1 ] && entries+=('{"component":"data-plane","context":".","file":"Dockerfile.data-plane"}')
[ "$pgwctl" = 1 ] && entries+=('{"component":"pgwctl","context":".","file":"Dockerfile.pgwctl"}')
[ "$portal" = 1 ] && entries+=('{"component":"portal","context":"portal","file":"portal/Dockerfile"}')

if [ "${#entries[@]}" -eq 0 ]; then
  printf '[]\n'
  exit 0
fi

printf '['
for i in "${!entries[@]}"; do
  [ "$i" -gt 0 ] && printf ','
  printf '%s' "${entries[$i]}"
done
printf ']\n'
