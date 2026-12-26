#!/usr/bin/env bash
# Sign only Flock's final, assembled payloads. No build tools run with CI secrets.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
kind="${1:?expected app, cli or gateway}"
payload="${2:?missing signing target}"
identity="${MACOS_SIGNING_IDENTITY:--}"
team="${APPLE_TEAM_ID:-}"
profile="${MACOS_NOTARY_PROFILE:-}"
case "$kind" in
  app)
    [[ -d "$payload" && -f "$payload/Contents/MacOS/flock" ]] || { echo "Missing app or embedded CLI" >&2; exit 1; }
    case "${3:-}" in arm64|x86_64|universal) arch="$3" ;; *) echo "Invalid architecture" >&2; exit 1 ;; esac
    ;;
  cli|gateway) [[ -f "$payload" ]] || { echo "Missing $payload" >&2; exit 1; } ;;
  *) echo "Unknown signing target: $kind" >&2; exit 1 ;;
esac

if [[ "$identity" == - ]]; then
  if [[ "${CI:-}" == true || -n "$team$profile${APPLE_DEVELOPER_CERTIFICATE_BASE64:-}" ]]; then
    echo "Refusing ad-hoc release. Set MACOS_SIGNING_IDENTITY." >&2
    exit 1
  fi
  echo "Local ad-hoc build only. Do not distribute." >&2
elif [[ ! "$team" =~ ^[A-Z0-9]{10}$ || "$identity" != "Developer ID Application: "*" ($team)" ]]; then
  echo "Expected a Developer ID Application identity matching APPLE_TEAM_ID" >&2
  exit 1
fi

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

sign() {
  local file="$1" identifier="$2"
  local args=(--force --sign "$identity" --identifier "$identifier")
  if [[ -n "$keychain" ]]; then args+=(--keychain "$keychain"); fi
  if [[ "$identity" != - ]]; then
    args+=(--timestamp)
    if [[ "$file" != *.dmg ]]; then args+=(--options runtime); fi
  fi
  if [[ "$file" == *.app ]]; then
    args+=(--entitlements "$root/apps/flock-desktop/src-tauri/entitlements.plist")
  fi
  codesign "${args[@]}" "$file"
  local verify=(--verify --strict)
  if [[ "$file" != *.dmg ]]; then
    verify+=(--all-architectures)
  fi
  if [[ "$identity" != - ]]; then
    verify+=(-R="anchor apple generic and identifier \"$identifier\" and certificate leaf[subject.OU] = \"$team\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists")
  fi
  codesign "${verify[@]}" "$file"
}

notarize() {
  local file="$1" submission="$1"
  local args=(--keychain-profile "$profile")
  if [[ -n "$keychain" ]]; then args+=(--keychain "$keychain"); fi
  if [[ "$file" != *.dmg ]]; then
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
  if [[ "$file" == *.app || "$file" == *.dmg ]]; then
    xcrun stapler staple "$file"
    xcrun stapler validate "$file"
  fi
}

if [[ "$kind" != app ]]; then
  sign "$payload" "ai.flock.$kind"
  if [[ -n "$profile" ]]; then notarize "$payload"; fi
  exit 0
fi

# The only nested executable is the CLI. The outer signature covers the main
# executable and seals the JS resources. Only the GUI sends Apple Events.
if [[ "$(plutil -extract CFBundleIdentifier raw -o - "$payload/Contents/Info.plist")" != ai.flock.desktop ]]; then
  echo "Unexpected Flock bundle identifier" >&2
  exit 1
fi
sign "$payload/Contents/MacOS/flock" ai.flock.cli
sign "$payload" ai.flock.desktop
codesign --verify --deep --strict "$payload"
if [[ -n "$profile" ]]; then
  notarize "$payload"
  spctl --assess --type execute --verbose=2 "$payload"
fi

version="$(plutil -extract version raw -o - "$root/apps/flock-desktop/src-tauri/tauri.conf.json")"
mkdir -p "$root/dist" "$work/volume"
dmg="$root/dist/Flock_${version}_${arch}.dmg"
ditto "$payload" "$work/volume/Flock.app"
ln -s /Applications "$work/volume/Applications"
hdiutil create -volname Flock -srcfolder "$work/volume" -ov -format UDZO "$dmg"
if [[ "$identity" != - ]]; then sign "$dmg" ai.flock.desktop.dmg; fi
if [[ -n "$profile" ]]; then
  notarize "$dmg"
  spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
fi
echo "Packaged $dmg"
