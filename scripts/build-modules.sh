#!/usr/bin/env bash
set -euo pipefail

# Builds standalone optional Flock module sidecar binaries for macOS
# (distributed as separate GitHub Release assets downloaded on demand).

unset CDPATH
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
source "$SCRIPT_DIR/sign-macos.sh"
export CARGO_TARGET_DIR
CARGO_TARGET_DIR="$(cargo_target_dir "$REPO_ROOT")"

usage() {
  echo "Usage: $0 [arm64|aarch64|x86_64|all] [worktree|memory|iroh|all]" >&2
  exit 1
}

[[ $# -le 2 ]] || usage
TARGET_ARCH="${1:-all}"
MODULE_FILTER="${2:-all}"
SIGN_MODE="${FLOCK_MODULE_SIGN_MODE:-adhoc}"

case "${SIGN_MODE}" in
  stage|adhoc) ;;
  developer) require_developer_identity ;;
  *)
    echo "Invalid FLOCK_MODULE_SIGN_MODE: ${SIGN_MODE} (expected stage, adhoc, or developer)" >&2
    exit 1
    ;;
esac

case "${MODULE_FILTER}" in
  worktree|memory|iroh|all) ;;
  *) usage ;;
esac

cargo_pkgs=()
case "${MODULE_FILTER}" in
  worktree)
    cargo_pkgs=(-p flock-worktree-cli)
    ;;
  memory)
    cargo_pkgs=(-p flock-memory-module)
    ;;
  iroh)
    cargo_pkgs=(-p flock-iroh-gateway)
    ;;
  all)
    cargo_pkgs=(-p flock-iroh-gateway -p flock-worktree-cli -p flock-memory-module)
    ;;
esac

build_one() {
  local rust_target="$1"
  echo "[build-modules] Building ${cargo_pkgs[*]} for ${rust_target}..."
  (cd "$REPO_ROOT" && cargo build --release --locked --target "$rust_target" "${cargo_pkgs[@]}")

  case "${MODULE_FILTER}" in
    iroh|all)
      stage_gateway "$REPO_ROOT" "$CARGO_TARGET_DIR" "$rust_target" "$SIGN_MODE"
      ;;
  esac
  case "${MODULE_FILTER}" in
    worktree|all)
      stage_module "$REPO_ROOT" "$CARGO_TARGET_DIR" "$rust_target" "$SIGN_MODE" flock-worktree worktree
      ;;
  esac
  case "${MODULE_FILTER}" in
    memory|all)
      stage_module "$REPO_ROOT" "$CARGO_TARGET_DIR" "$rust_target" "$SIGN_MODE" flock-memory memory
      ;;
  esac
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
