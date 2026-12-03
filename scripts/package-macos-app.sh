#!/usr/bin/env bash
set -euo pipefail

# Zero-Interference: This script ONLY builds Flock's own CLI and Tauri desktop app
# (`apps/flock-desktop`) and bundles the `flock` binary into the newly built `Flock.app`.
# It NEVER touches or modifies any signed third-party `.app` bundles.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

echo "[package-macos-app] Building flock-cli (release)..."
(cd "${REPO_ROOT}" && cargo build --release -p flock-cli)

CLI_BIN="${REPO_ROOT}/target/release/flock"
if [[ ! -f "${CLI_BIN}" ]]; then
  echo "error: expected release binary not found at ${CLI_BIN}" >&2
  exit 1
fi

echo "[package-macos-app] Building apps/flock-desktop via pnpm tauri build..."
(cd "${REPO_ROOT}/apps/flock-desktop" && pnpm tauri build)

APP_BUNDLE="${REPO_ROOT}/apps/flock-desktop/src-tauri/target/release/bundle/macos/Flock.app"
if [[ ! -d "${APP_BUNDLE}" ]]; then
  echo "error: expected Flock.app bundle not found at ${APP_BUNDLE}" >&2
  exit 1
fi

MACOS_DIR="${APP_BUNDLE}/Contents/MacOS"
mkdir -p "${MACOS_DIR}"
cp "${CLI_BIN}" "${MACOS_DIR}/flock"
chmod +x "${MACOS_DIR}/flock"

echo "[package-macos-app] Packaged Flock.app with embedded flock CLI:"
echo "${APP_BUNDLE}"
