#!/usr/bin/env bash
# Sign only Flock's final, assembled payloads. No build tools run with CI secrets.
set -euo pipefail

# Shared by the packaging scripts. A sourced file never opens a keychain.
cargo_target_dir() {
  case "${CARGO_TARGET_DIR:-}" in
    "") printf '%s/target\n' "$1" ;;
    /*) printf '%s\n' "$CARGO_TARGET_DIR" ;;
    *) printf '%s/%s\n' "$1" "$CARGO_TARGET_DIR" ;;
  esac
}

require_developer_identity() {
  local team="${APPLE_TEAM_ID:-}" identity="${MACOS_SIGNING_IDENTITY:-}"
  if [[ ! "$team" =~ ^[A-Z0-9]{10}$ || "$identity" != "Developer ID Application: "?*" ($team)" ]]; then
    echo "Expected a Developer ID Application identity matching APPLE_TEAM_ID" >&2
    return 1
  fi
}

check_macho() {
  local file="$1" arch="$2" slices
  if [[ -L "$file" || ! -f "$file" || ! -s "$file" || ! -x "$file" ]]; then
    echo "Expected a nonempty executable: $file" >&2
    return 1
  fi
  slices="$(lipo -archs "$file")" || return 1
  case "$arch:$slices" in
    any:arm64|any:x86_64|any:"arm64 x86_64"|any:"x86_64 arm64") ;;
    arm64:arm64|x86_64:x86_64|universal:"arm64 x86_64"|universal:"x86_64 arm64") ;;
    *) echo "Expected $arch, got '$slices' for $file" >&2; return 1 ;;
  esac
}

# Keep the public asset untouched until the staged copy passes every check.
stage_gateway() (
  local root="$1" target="$2" triple="$3" mode="$4" arch
  local name="flock-iroh-gateway-$triple"
  case "$triple" in
    aarch64-apple-darwin) arch=arm64 ;;
    x86_64-apple-darwin) arch=x86_64 ;;
    *) echo "Invalid gateway target: $triple" >&2; exit 1 ;;
  esac
  local src="$target/$triple/release/flock-iroh-gateway"
  check_macho "$src" "$arch"
  mkdir -p "$root/dist"
  publish_gateway "$src" "$root/dist/$name" "$mode"
)

publish_gateway() (
  local src="$1" destination="$2" mode="$3" stage file
  stage="$(mktemp -d "$(dirname "$destination")/.gateway.XXXXXXXX")"
  trap 'rm -rf "$stage"' EXIT
  file="$stage/${destination##*/}"
  cp "$src" "$file"
  chmod 755 "$file"
  case "$mode" in
    stage) ;;
    adhoc)
      local identity=- keychain=""
      sign "$file" ai.flock.gateway
      ;;
    developer)
      FLOCK_MODULE_SIGN_MODE=developer bash "$root/scripts/sign-macos.sh" gateway "$file" || exit 1
      ;;
    direct)
      sign "$file" ai.flock.gateway
      if [[ -n "$profile" ]]; then notarize "$file" gateway; fi
      ;;
    *) exit 1 ;;
  esac
  [[ ! -d "$destination" ]] || { echo "Invalid destination: $destination" >&2; exit 1; }
  mv -f "$file" "$destination"
  echo "Staged gateway: $destination"
)

stage_module() (
  local root="$1" target="$2" triple="$3" mode="$4" bin_name="$5" kind="$6" arch
  local name="${bin_name}-${triple}"
  case "$triple" in
    aarch64-apple-darwin) arch=arm64 ;;
    x86_64-apple-darwin) arch=x86_64 ;;
    *) echo "Invalid module target: $triple" >&2; exit 1 ;;
  esac
  case "$kind" in
    worktree|memory) ;;
    *) echo "Invalid module kind: $kind" >&2; exit 1 ;;
  esac
  local src="$target/$triple/release/$bin_name"
  check_macho "$src" "$arch"
  mkdir -p "$root/dist"
  publish_module "$src" "$root/dist/$name" "$mode" "$kind"
)

publish_module() (
  local src="$1" destination="$2" mode="$3" kind="$4" stage file
  local identifier="ai.flock.$kind"
  stage="$(mktemp -d "$(dirname "$destination")/.${kind}.XXXXXXXX")"
  trap 'rm -rf "$stage"' EXIT
  file="$stage/${destination##*/}"
  cp "$src" "$file"
  chmod 755 "$file"
  case "$mode" in
    stage) ;;
    adhoc)
      local identity=- keychain=""
      sign "$file" "$identifier"
      ;;
    developer)
      FLOCK_MODULE_SIGN_MODE=developer bash "$root/scripts/sign-macos.sh" "$kind" "$file" || exit 1
      ;;
    direct)
      sign "$file" "$identifier"
      if [[ -n "$profile" ]]; then notarize "$file" "$kind"; fi
      ;;
    *) exit 1 ;;
  esac
  [[ ! -d "$destination" ]] || { echo "Invalid destination: $destination" >&2; exit 1; }
  mv -f "$file" "$destination"
  echo "Staged $kind: $destination"
)

check_bundle() {
  local app="$1" arch="$2" executable identifier dir
  local plist="$app/Contents/Info.plist" mac="$app/Contents/MacOS"
  for dir in "$app" "$app/Contents" "$mac" "$app/Contents/Resources"; do
    if [[ -L "$dir" ]]; then echo "Linked bundle directory: $dir" >&2; return 1; fi
  done
  if [[ ! -f "$plist" || -L "$plist" ]]; then echo "Invalid $plist" >&2; return 1; fi
  identifier="$(plutil -extract CFBundleIdentifier raw -o - "$plist")"
  executable="$(plutil -extract CFBundleExecutable raw -o - "$plist")"
  if [[ "$identifier" != ai.flock.desktop || -z "$executable" || "$executable" == */* ]]; then
    echo "Invalid Flock bundle metadata: $plist" >&2
    return 1
  fi
  check_macho "$mac/$executable" "$arch"
  if [[ -L "$mac/flock" || -d "$mac/flock" || "$mac/$executable" -ef "$mac/flock" ]]; then
    echo "Unsafe or conflicting embedded CLI path: $mac/flock" >&2
    return 1
  fi
  if [[ "${3:-}" != before-embed ]]; then check_macho "$mac/flock" "$arch"; fi
}

sign() {
  local file="$1" identifier="$2"
  local args=(--force --sign "$identity" --identifier "$identifier")
  if [[ -n "$keychain" ]]; then args+=(--keychain "$keychain"); fi
  if [[ "$identity" != - ]]; then
    args+=(--timestamp)
    if [[ "$identifier" != ai.flock.desktop.dmg ]]; then args+=(--options runtime); fi
  fi
  if [[ "$identifier" == ai.flock.desktop ]]; then
    args+=(--entitlements "$root/apps/flock-desktop/src-tauri/entitlements.plist")
  fi
  codesign "${args[@]}" "$file"
  local verify=(--verify --strict)
  if [[ "$identifier" != ai.flock.desktop.dmg ]]; then
    verify+=(--all-architectures)
  fi
  if [[ "$identity" != - ]]; then
    verify+=(-R="anchor apple generic and identifier \"$identifier\" and certificate leaf[subject.OU] = \"$team\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists")
  fi
  codesign "${verify[@]}" "$file"
}

notarize() {
  local file="$1" submission="$1" type="$2"
  local args=(--keychain-profile "$profile")
  if [[ -n "$keychain" ]]; then args+=(--keychain "$keychain"); fi
  if [[ "$type" != dmg ]]; then
    submission="$work/payload.zip"
    ditto -c -k --keepParent "$file" "$submission"
  fi
  # Check the JSON status even when the tool exits successfully on rejection.
  xcrun notarytool submit "$submission" "${args[@]}" --wait --timeout 45m --output-format json > "$work/result.json"
  cat "$work/result.json"
  if [[ "$(plutil -extract status raw -o - "$work/result.json")" != Accepted ]]; then
    echo "Notarization failed for $file. Inspect the submission ID above with notarytool log." >&2
    exit 1
  fi
  # Bare Mach-O executables have online tickets and cannot be stapled.
  if [[ "$type" == app || "$type" == dmg ]]; then
    xcrun stapler staple "$file"
    xcrun stapler validate "$file"
  fi
}

# Sign nested code explicitly. Only the GUI needs Apple Events.
sign_app() {
  local app="$1"
  sign "$app/Contents/MacOS/flock" ai.flock.cli
  sign "$app" ai.flock.desktop
  codesign --verify --strict --deep "$app"
  if [[ -n "$profile" ]]; then
    notarize "$app" app
    spctl --assess --type execute --verbose=2 "$app"
  fi
}

run_hdiutil_with_retry() {
  local cleanup_path="" max_attempts base_delay attempt=1 err_file status
  if [[ "${1:-}" == --cleanup ]]; then
    cleanup_path="${2:?missing cleanup path}"
    shift 2
  fi
  max_attempts="${FLOCK_HDIUTIL_RETRIES:-5}"
  base_delay="${FLOCK_HDIUTIL_RETRY_DELAY:-2}"
  [[ "$max_attempts" =~ ^[1-9][0-9]*$ ]] || { echo "Invalid FLOCK_HDIUTIL_RETRIES: $max_attempts" >&2; return 1; }
  [[ "$base_delay" =~ ^[0-9]+$ ]] || { echo "Invalid FLOCK_HDIUTIL_RETRY_DELAY: $base_delay" >&2; return 1; }
  err_file="$(mktemp)"
  while true; do
    status=0
    : > "$err_file"
    hdiutil "$@" 2>"$err_file" || status=$?
    cat "$err_file" >&2
    if [[ "$status" -eq 0 ]]; then
      rm -f "$err_file"
      return 0
    fi
    if (( attempt < max_attempts )) && grep -qiE 'Resource temporarily unavailable|temporarily unavailable|Device busy' "$err_file"; then
      if [[ -n "$cleanup_path" ]]; then rm -f "$cleanup_path"; fi
      echo "[sign-macos] Transient hdiutil failure on attempt ${attempt}/${max_attempts}; retrying in $((base_delay * attempt))s..." >&2
      sleep $((base_delay * attempt))
      attempt=$((attempt + 1))
      continue
    fi
    rm -f "$err_file"
    return "$status"
  done
}

create_dmg() (
  local app="$1" arch="$2" version stage dmg destination
  version="$(plutil -extract version raw -o - "$root/apps/flock-desktop/src-tauri/tauri.conf.json")"
  [[ "$version" =~ ^[0-9][a-zA-Z0-9.+-]*$ ]] || { echo "Invalid release version" >&2; exit 1; }
  mkdir -p "$root/dist"
  stage="$(mktemp -d "$root/dist/.flock-dmg.XXXXXXXX")"
  trap 'rm -rf "$stage"' EXIT
  dmg="$stage/Flock_${version}_${arch}.dmg"
  destination="$root/dist/${dmg##*/}"
  mkdir "$stage/volume"
  ditto "$app" "$stage/volume/Flock.app"
  ln -s /Applications "$stage/volume/Applications"
  run_hdiutil_with_retry --cleanup "$dmg" create -volname Flock -srcfolder "$stage/volume" -format UDZO "$dmg"
  [[ -s "$dmg" && -f "$dmg" && ! -L "$dmg" ]] || { echo "Missing DMG" >&2; exit 1; }
  run_hdiutil_with_retry verify "$dmg"
  if [[ "$identity" != - ]]; then sign "$dmg" ai.flock.desktop.dmg; fi
  if [[ -n "$profile" ]]; then
    notarize "$dmg" dmg
    spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
  fi
  [[ ! -d "$destination" ]] || { echo "Invalid destination: $destination" >&2; exit 1; }
  mv -f "$dmg" "$destination"
  echo "Packaged $destination"
)

if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then return 0; fi
unset CDPATH
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
kind="${1:?expected app, cli, gateway, worktree or memory}"
payload="${2:?missing signing target}"
identity="${MACOS_SIGNING_IDENTITY:--}"
team="${APPLE_TEAM_ID:-}"
profile="${MACOS_NOTARY_PROFILE:-}"
case "$kind" in
  app)
    while [[ "$payload" == */ && "$payload" != / ]]; do payload="${payload%/}"; done
    [[ -d "$payload" && -f "$payload/Contents/MacOS/flock" ]] || { echo "Missing app or embedded CLI" >&2; exit 1; }
    case "${3:-}" in arm64|x86_64|universal) arch="$3" ;; *) echo "Invalid architecture" >&2; exit 1 ;; esac
    ;;
  cli|gateway|worktree|memory) [[ -f "$payload" ]] || { echo "Missing $payload" >&2; exit 1; } ;;
  *) echo "Unknown signing target: $kind" >&2; exit 1 ;;
esac

if [[ "${FLOCK_MODULE_SIGN_MODE:-}" == developer || "$identity" != - ]]; then
  require_developer_identity
else
  if [[ "${CI:-}" == true || -n "$team$profile${APPLE_DEVELOPER_CERTIFICATE_BASE64:-}" ]]; then
    echo "Refusing ad-hoc release. Set MACOS_SIGNING_IDENTITY." >&2
    exit 1
  fi
  echo "Local ad-hoc build only. Do not distribute." >&2
fi

case "$kind" in
  app) check_bundle "$payload" "$arch" ;;
  cli|gateway|worktree|memory)
    case "$payload" in
      */aarch64-apple-darwin/release/flock|*flock-iroh-gateway-aarch64-apple-darwin|*flock-worktree-aarch64-apple-darwin|*flock-memory-aarch64-apple-darwin) arch=arm64 ;;
      */x86_64-apple-darwin/release/flock|*flock-iroh-gateway-x86_64-apple-darwin|*flock-worktree-x86_64-apple-darwin|*flock-memory-x86_64-apple-darwin) arch=x86_64 ;;
      *) arch=any ;;
    esac
    check_macho "$payload" "$arch"
    ;;
esac

umask 077
work="$(mktemp -d "${TMPDIR:-/tmp}/flock-sign.XXXXXXXX")"
keychain=""
existing_keychains=()
set_search_list() {
  # macOS ships Bash 3.2, where expanding an empty array with nounset fails.
  if (( ${#existing_keychains[@]} )); then
    security list-keychains -d user -s "$@" "${existing_keychains[@]}"
  else
    security list-keychains -d user -s "$@"
  fi
}
cleanup() {
  local result=$?
  if [[ -n "$keychain" ]]; then
    set_search_list || result=1
    security delete-keychain "$keychain" || result=1
  fi
  rm -rf "$work"
  exit "$result"
}
trap cleanup EXIT

if [[ "${CI:-}" == true ]]; then
  : "${APPLE_DEVELOPER_CERTIFICATE_BASE64:?missing Developer ID certificate}"
  : "${APPLE_DEVELOPER_CERTIFICATE_PASSWORD:?missing certificate password}"
  : "${APPLE_ID:?missing Apple ID}" "${APPLE_APP_SPECIFIC_PASSWORD:?missing app-specific password}"
  # Snapshot before create-keychain, which can modify the search list itself.
  # A failed lookup must not be mistaken for an empty list.
  security list-keychains -d user > "$work/search-list"
  while IFS= read -r kc; do
    kc="${kc#"${kc%%[![:space:]]*}"}"
    kc="${kc%\"}"
    kc="${kc#\"}"
    if [[ -n "$kc" ]]; then existing_keychains+=("$kc"); fi
  done < "$work/search-list"
  password="$(openssl rand -hex 32)"
  security create-keychain -p "$password" "$work/signing.keychain-db"
  keychain="$work/signing.keychain-db"
  security set-keychain-settings -lut 7200 "$keychain"
  security unlock-keychain -p "$password" "$keychain"
  set_search_list "$keychain"
  if base64 --help 2>&1 | grep -q -- '--decode'; then
    printf '%s' "$APPLE_DEVELOPER_CERTIFICATE_BASE64" | base64 --decode > "$work/cert.p12"
  else
    printf '%s' "$APPLE_DEVELOPER_CERTIFICATE_BASE64" | base64 -D > "$work/cert.p12"
  fi
  security import "$work/cert.p12" -k "$keychain" -P "$APPLE_DEVELOPER_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
  rm -f "$work/cert.p12"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
  profile=flock-notary
  xcrun notarytool store-credentials "$profile" --keychain "$keychain" \
    --apple-id "$APPLE_ID" --team-id "$team" --password "$APPLE_APP_SPECIFIC_PASSWORD"
  unset APPLE_DEVELOPER_CERTIFICATE_BASE64 APPLE_DEVELOPER_CERTIFICATE_PASSWORD APPLE_APP_SPECIFIC_PASSWORD password
fi

case "$kind" in
  gateway) publish_gateway "$payload" "$payload" direct ;;
  worktree|memory) publish_module "$payload" "$payload" direct "$kind" ;;
  cli)
    sign "$payload" ai.flock.cli
    if [[ -n "$profile" ]]; then notarize "$payload" cli; fi
    ;;
  app)
    sign_app "$payload"
    create_dmg "$payload" "$arch"
    ;;
esac
