#!/usr/bin/env bash
set -euo pipefail

# Builds standalone optional `flock-iroh-gateway` sidecar binaries for macOS
# (distributed as separate GitHub Release assets downloaded on demand).

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
DIST_DIR="${REPO_ROOT}/dist"
mkdir -p "${DIST_DIR}"

TARGET_ARCH="${1:-all}"

build_one() {
  local rust_target="$1"
  echo "[build-iroh-gateway] Building flock-iroh-gateway for ${rust_target}..."
  (cd "${REPO_ROOT}" && cargo build --release --target "${rust_target}" -p flock-iroh-gateway)
  local src="${REPO_ROOT}/target/${rust_target}/release/flock-iroh-gateway"
  local dst="${DIST_DIR}/flock-iroh-gateway-${rust_target}"
  cp "${src}" "${dst}"
  chmod +x "${dst}"
  codesign --force --sign - "${dst}" 2>/dev/null || true
  echo "[build-iroh-gateway] Built ${dst} ($(du -h "${dst}" | awk '{print $1}'))"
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
  *)
    echo "Usage: $0 [arm64|x86_64|all]" >&2
    exit 1
    ;;
esac
