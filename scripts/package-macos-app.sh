#!/usr/bin/env bash
set -euo pipefail

# Zero-Interference: This script ONLY builds Flock's own CLI, adapters, and Tauri
# desktop app (`apps/flock-desktop`), embedding `flock` and self-contained `adapters/`
# into the newly built `Flock.app` before signing and creating the `.dmg`.
# It NEVER touches or modifies any signed third-party `.app` bundles.

unset CDPATH
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

source "$SCRIPT_DIR/sign-macos.sh"
TARGET_DIR="$(cargo_target_dir "$REPO_ROOT")"
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  TAURI_TARGET_DIR="$TARGET_DIR"
else
  TAURI_TARGET_DIR="$REPO_ROOT/apps/flock-desktop/src-tauri/target"
fi
export CARGO_TARGET_DIR="$TARGET_DIR"

TARGET_ARCH="${FLOCK_BUILD_TARGET:-universal}"
STAGE_ONLY=false
while [[ $# -gt 0 ]]; do
  case "$1" in
    --stage-only)
      STAGE_ONLY=true
      shift
      ;;
    --target)
      [[ $# -ge 2 ]] || { echo "error: --target requires an architecture" >&2; exit 1; }
      TARGET_ARCH="$2"
      shift 2
      ;;
    --target=*)
      TARGET_ARCH="${1#*=}"
      shift
      ;;
    -h|--help)
      echo "Usage: $0 [--target universal|arm64|x86_64] [--stage-only]"
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

case "${TARGET_ARCH}" in
  universal|arm64|x86_64) ;;
  *)
    echo "error: unsupported target '${TARGET_ARCH}' (expected universal, arm64, or x86_64)" >&2
    exit 1
    ;;
esac

# CI stages Developer ID builds before the separate signing job step.
# Local builds without an identity retain the documented ad-hoc default.
case "${ALLOW_UNSIGNED:-}" in
  true|false|"") ;;
  *) echo "error: ALLOW_UNSIGNED must be true or false" >&2; exit 1 ;;
esac
if [[ "${STAGE_ONLY}" == true ]]; then
  SIGN_MODE=stage
elif [[ "${ALLOW_UNSIGNED:-}" == true ]]; then
  SIGN_MODE=adhoc
elif [[ "${CI:-}" == true ]]; then
  echo "error: signed CI builds require --stage-only before Developer ID signing" >&2
  exit 1
elif [[ "${ALLOW_UNSIGNED:-}" == false || -n "${MACOS_SIGNING_IDENTITY:-}${APPLE_TEAM_ID:-}${MACOS_NOTARY_PROFILE:-}" ]]; then
  if [[ "${MACOS_SIGNING_IDENTITY:--}" == - ]]; then
    echo "error: signed builds require MACOS_SIGNING_IDENTITY" >&2
    exit 1
  fi
  SIGN_MODE=developer
else
  SIGN_MODE=adhoc
fi
echo "[package-macos-app] Signing mode: ${SIGN_MODE}"

SKIP_WEB_BUILD="${FLOCK_SKIP_WEB_BUILD:-0}"
BUILD_IROH="${FLOCK_BUILD_IROH:-0}"

if [[ "${SKIP_WEB_BUILD}" == "1" ]]; then
  echo "[package-macos-app] Step 1/6: Skipping JS/Web builds (FLOCK_SKIP_WEB_BUILD=1)..."
  if [[ ! -f "${REPO_ROOT}/apps/flock-desktop/dist/index.html" ]]; then
    echo "error: expected prebuilt Web Console dist at apps/flock-desktop/dist/index.html" >&2
    exit 1
  fi
else
  echo "[package-macos-app] Step 1/6: Building adapters/dsh-plugin-flock and Web Console dist..."
  (cd "${REPO_ROOT}/adapters/dsh-plugin-flock" && pnpm build)
  (cd "${REPO_ROOT}/apps/flock-desktop" && pnpm build)
fi

CARGO_PKGS=(-p flock-cli)
if [[ "${BUILD_IROH}" == "1" ]]; then
  CARGO_PKGS+=(-p flock-iroh-gateway)
fi

echo "[package-macos-app] Step 2/6: Building ${CARGO_PKGS[*]} (release, target=${TARGET_ARCH})..."
export FLOCK_WEB_DIST_DIR="${REPO_ROOT}/apps/flock-desktop/dist"
case "${TARGET_ARCH}" in
  universal)
    (cd "${REPO_ROOT}" && cargo build --release --locked --target aarch64-apple-darwin "${CARGO_PKGS[@]}")
    (cd "${REPO_ROOT}" && cargo build --release --locked --target x86_64-apple-darwin "${CARGO_PKGS[@]}")
    mkdir -p "${TARGET_DIR}/universal"
    CLI_BIN="${TARGET_DIR}/universal/flock"
    lipo -create \
      "${TARGET_DIR}/aarch64-apple-darwin/release/flock" \
      "${TARGET_DIR}/x86_64-apple-darwin/release/flock" \
      -output "${CLI_BIN}"
    IROH_TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
    TAURI_TARGET="universal-apple-darwin"
    ;;
  arm64)
    (cd "${REPO_ROOT}" && cargo build --release --locked --target aarch64-apple-darwin "${CARGO_PKGS[@]}")
    CLI_BIN="${TARGET_DIR}/aarch64-apple-darwin/release/flock"
    IROH_TARGETS=(aarch64-apple-darwin)
    TAURI_TARGET="aarch64-apple-darwin"
    ;;
  x86_64)
    (cd "${REPO_ROOT}" && cargo build --release --locked --target x86_64-apple-darwin "${CARGO_PKGS[@]}")
    CLI_BIN="${TARGET_DIR}/x86_64-apple-darwin/release/flock"
    IROH_TARGETS=(x86_64-apple-darwin)
    TAURI_TARGET="x86_64-apple-darwin"
    ;;
esac

if [[ "${BUILD_IROH}" == "1" ]]; then
  for rust_target in "${IROH_TARGETS[@]}"; do
    stage_gateway "$REPO_ROOT" "$TARGET_DIR" "$rust_target" "$SIGN_MODE"
  done
fi

check_macho "$CLI_BIN" "$TARGET_ARCH"
case "$SIGN_MODE" in
  adhoc)
    root="$REPO_ROOT"
    identity=-
    keychain=""
    profile=""
    sign "$CLI_BIN" ai.flock.cli
    ;;
  developer) bash "$SCRIPT_DIR/sign-macos.sh" cli "$CLI_BIN" ;;
esac

echo "[package-macos-app] Step 3/6: Building apps/flock-desktop (.app bundle, target=${TAURI_TARGET})..."
TAURI_ARGS=(--target "${TAURI_TARGET}" --bundles app)
if [[ "${SKIP_WEB_BUILD}" == "1" ]]; then
  TAURI_ARGS+=(--config '{"build":{"beforeBuildCommand":""}}')
fi
(cd "${REPO_ROOT}/apps/flock-desktop" && CARGO_TARGET_DIR="$TAURI_TARGET_DIR" pnpm tauri build "${TAURI_ARGS[@]}")

APP_BUNDLE="${TAURI_TARGET_DIR}/${TAURI_TARGET}/release/bundle/macos/Flock.app"
check_bundle "$APP_BUNDLE" "$TARGET_ARCH" before-embed

echo "[package-macos-app] Step 4/6: Embedding flock binary and self-contained adapters..."
MACOS_DIR="${APP_BUNDLE}/Contents/MacOS"
install -m 755 "$CLI_BIN" "$MACOS_DIR/flock"
check_macho "$MACOS_DIR/flock" "$TARGET_ARCH"

RESOURCES_ADAPTERS="${APP_BUNDLE}/Contents/Resources/adapters"
rm -rf "${RESOURCES_ADAPTERS}"
mkdir -p "${RESOURCES_ADAPTERS}/antigravity-flock" "${RESOURCES_ADAPTERS}/dsh-plugin-flock/node_modules"

cp "${REPO_ROOT}/adapters/antigravity-flock/plugin.json" "${RESOURCES_ADAPTERS}/antigravity-flock/"
cp "${REPO_ROOT}/adapters/antigravity-flock/mcp_config.json" "${RESOURCES_ADAPTERS}/antigravity-flock/"
cp "${REPO_ROOT}/adapters/antigravity-flock/hooks.json" "${RESOURCES_ADAPTERS}/antigravity-flock/"
cp -R "${REPO_ROOT}/adapters/antigravity-flock/assets" "${RESOURCES_ADAPTERS}/antigravity-flock/"
cp -R "${REPO_ROOT}/adapters/antigravity-flock/rules" "${RESOURCES_ADAPTERS}/antigravity-flock/"
cp -R "${REPO_ROOT}/adapters/antigravity-flock/scripts" "${RESOURCES_ADAPTERS}/antigravity-flock/"
chmod +x "${RESOURCES_ADAPTERS}/antigravity-flock/scripts/flock-hook.mjs"
chmod +x "${RESOURCES_ADAPTERS}/antigravity-flock/scripts/flock-mcp-bridge.mjs"
cp -R "${REPO_ROOT}/adapters/antigravity-flock/skills" "${RESOURCES_ADAPTERS}/antigravity-flock/"

# The app signature seals the executable Node script and its JSON manifest.
python3 -B "${SCRIPT_DIR}/release_checksums.py" --stage-wake "${RESOURCES_ADAPTERS}"

cp "${REPO_ROOT}/adapters/dsh-plugin-flock/package.json" "${RESOURCES_ADAPTERS}/dsh-plugin-flock/"
cp "${REPO_ROOT}/adapters/dsh-plugin-flock/cordis.patch.yml" "${RESOURCES_ADAPTERS}/dsh-plugin-flock/"
cp -R "${REPO_ROOT}/adapters/dsh-plugin-flock/lib" "${RESOURCES_ADAPTERS}/dsh-plugin-flock/"

WS_SRC="${REPO_ROOT}/adapters/dsh-plugin-flock/node_modules/ws"
if [[ ! -e "${WS_SRC}/package.json" ]]; then
  echo "error: runtime dependency 'ws' not found at ${WS_SRC}" >&2
  exit 1
fi
cp -RL "${WS_SRC}" "${RESOURCES_ADAPTERS}/dsh-plugin-flock/node_modules/ws"

if [[ "${STAGE_ONLY}" == true ]]; then
  echo "Staged ${APP_BUNDLE}"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    echo "${TARGET_ARCH}=${APP_BUNDLE}" >> "${GITHUB_OUTPUT}"
  fi
  exit 0
fi

if [[ "${SIGN_MODE}" == developer ]]; then
  exec bash "${SCRIPT_DIR}/sign-macos.sh" app "${APP_BUNDLE}" "${TARGET_ARCH}"
fi

echo "[package-macos-app] Step 5/6: Ad-hoc signing complete Flock.app..."
sign_app "$APP_BUNDLE"

echo "[package-macos-app] Step 6/6: Creating distributable DMG..."
create_dmg "$APP_BUNDLE" "$TARGET_ARCH"
