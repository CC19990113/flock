#!/usr/bin/env bash
set -euo pipefail

# Zero-Interference: This script ONLY builds Flock's own CLI, adapters, and Tauri
# desktop app (`apps/flock-desktop`), embedding `flock` and self-contained `adapters/`
# into the newly built `Flock.app` before signing and creating the `.dmg`.
# It NEVER touches or modifies any signed third-party `.app` bundles.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

TARGET_ARCH="${FLOCK_BUILD_TARGET:-universal}"
STAGE_ONLY=false
while [[ $# -gt 0 ]]; do
  case "$1" in
    --stage-only)
      STAGE_ONLY=true
      shift
      ;;
    --target)
      TARGET_ARCH="${2:-}"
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

sign_binary() {
  local kind="$1" path="$2"
  case "${SIGN_MODE}" in
    adhoc)
      codesign --force --sign - "${path}"
      codesign --verify --strict --all-architectures "${path}"
      ;;
    developer) bash "${SCRIPT_DIR}/sign-macos.sh" "${kind}" "${path}" ;;
  esac
}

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
    mkdir -p "${REPO_ROOT}/target/universal"
    CLI_BIN="${REPO_ROOT}/target/universal/flock"
    lipo -create \
      "${REPO_ROOT}/target/aarch64-apple-darwin/release/flock" \
      "${REPO_ROOT}/target/x86_64-apple-darwin/release/flock" \
      -output "${CLI_BIN}"
    IROH_TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
    TAURI_TARGET="universal-apple-darwin"
    ;;
  arm64)
    (cd "${REPO_ROOT}" && cargo build --release --locked --target aarch64-apple-darwin "${CARGO_PKGS[@]}")
    CLI_BIN="${REPO_ROOT}/target/aarch64-apple-darwin/release/flock"
    IROH_TARGETS=(aarch64-apple-darwin)
    TAURI_TARGET="aarch64-apple-darwin"
    ;;
  x86_64)
    (cd "${REPO_ROOT}" && cargo build --release --locked --target x86_64-apple-darwin "${CARGO_PKGS[@]}")
    CLI_BIN="${REPO_ROOT}/target/x86_64-apple-darwin/release/flock"
    IROH_TARGETS=(x86_64-apple-darwin)
    TAURI_TARGET="x86_64-apple-darwin"
    ;;
esac

if [[ "${BUILD_IROH}" == "1" ]]; then
  mkdir -p "${REPO_ROOT}/dist"
  for rust_target in "${IROH_TARGETS[@]}"; do
    src="${REPO_ROOT}/target/${rust_target}/release/flock-iroh-gateway"
    dst="${REPO_ROOT}/dist/flock-iroh-gateway-${rust_target}"
    cp "${src}" "${dst}"
    chmod +x "${dst}"
    sign_binary gateway "${dst}"
    echo "[package-macos-app] Staged iroh gateway: ${dst}"
  done
fi

if [[ ! -f "${CLI_BIN}" || ! -s "${CLI_BIN}" || ! -x "${CLI_BIN}" ]]; then
  echo "error: expected release binary not found at ${CLI_BIN}" >&2
  exit 1
fi

sign_binary cli "${CLI_BIN}"

echo "[package-macos-app] Step 3/6: Building apps/flock-desktop (.app bundle, target=${TAURI_TARGET})..."
TAURI_ARGS=(--target "${TAURI_TARGET}" --bundles app)
if [[ "${SKIP_WEB_BUILD}" == "1" ]]; then
  TAURI_ARGS+=(--config '{"build":{"beforeBuildCommand":""}}')
fi
(cd "${REPO_ROOT}/apps/flock-desktop" && pnpm tauri build "${TAURI_ARGS[@]}")

APP_BUNDLE="${REPO_ROOT}/apps/flock-desktop/src-tauri/target/${TAURI_TARGET}/release/bundle/macos/Flock.app"
if [[ ! -d "${APP_BUNDLE}" ]]; then
  echo "error: expected Flock.app bundle not found at ${APP_BUNDLE}" >&2
  exit 1
fi

echo "[package-macos-app] Step 4/6: Embedding flock binary and self-contained adapters..."
MACOS_DIR="${APP_BUNDLE}/Contents/MacOS"
mkdir -p "${MACOS_DIR}"
cp "${CLI_BIN}" "${MACOS_DIR}/flock"
chmod +x "${MACOS_DIR}/flock"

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
codesign --force --deep --sign - "${APP_BUNDLE}"
codesign --verify --deep --strict "${APP_BUNDLE}"

echo "[package-macos-app] Step 6/6: Creating distributable DMG..."
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "${REPO_ROOT}/apps/flock-desktop/src-tauri/tauri.conf.json")"
mkdir -p "${REPO_ROOT}/dist"
DMG_PATH="${REPO_ROOT}/dist/Flock_${VERSION}_${TARGET_ARCH}.dmg"

STAGING_DIR="$(mktemp -d /tmp/flock-dmg-staging.XXXXXX)"
trap 'rm -rf "${STAGING_DIR}"' EXIT
cp -R "${APP_BUNDLE}" "${STAGING_DIR}/Flock.app"
ln -s /Applications "${STAGING_DIR}/Applications"

rm -f "${DMG_PATH}"
hdiutil create -volname "Flock" -srcfolder "${STAGING_DIR}" -ov -format UDZO "${DMG_PATH}"

echo "[package-macos-app] Packaged Flock.app:"
echo "  ${APP_BUNDLE}"
echo "[package-macos-app] Packaged distributable DMG:"
echo "  ${DMG_PATH} ($(du -h "${DMG_PATH}" | awk '{print $1}'))"
