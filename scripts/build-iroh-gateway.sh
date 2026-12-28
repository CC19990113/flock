#!/usr/bin/env bash
set -euo pipefail

# Builds standalone optional `flock-iroh-gateway` sidecar binaries for macOS
# (distributed as separate GitHub Release assets downloaded on demand).

unset CDPATH
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
source "$SCRIPT_DIR/sign-macos.sh"
export CARGO_TARGET_DIR
CARGO_TARGET_DIR="$(cargo_target_dir "$REPO_ROOT")"

usage() {
  echo "Usage: $0 [arm64|aarch64|x86_64|all]" >&2
  exit 1
}
[[ $# -le 1 ]] || usage
TARGET_ARCH="${1:-all}"

build_one() {
  local rust_target="$1"
  echo "[build-iroh-gateway] Building flock-iroh-gateway for ${rust_target}..."
  (cd "$REPO_ROOT" && cargo build --release --locked --target "$rust_target" -p flock-iroh-gateway)
  stage_gateway "$REPO_ROOT" "$CARGO_TARGET_DIR" "$rust_target" adhoc
}

case "${TARGET_ARCH}" in
  arm64|aarch64)
    build_one "aarch64-apple-darwin"
    ;;
  x86_64)
    build_one "x86_64-apple-darwin"
    ;;
  all)
    build_one "aarch64-apple-darwin"
    build_one "x86_64-apple-darwin"
    ;;
  *) usage ;;
esac
