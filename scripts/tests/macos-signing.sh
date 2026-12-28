#!/usr/bin/env bash
# Exercise the release script without accessing the keychain or Apple's service.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/scripts" "$tmp/bin" "$tmp/Flock.app/Contents/MacOS"
cp "$root/scripts/sign-macos.sh" "$tmp/scripts/"
cd "$tmp"
cat > Flock.app/Contents/Info.plist <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>ai.flock.desktop</string>
  <key>CFBundleExecutable</key><string>flock-desktop</string>
</dict>
</plist>
for executable in flock-desktop flock; do
  echo arm64 > "Flock.app/Contents/MacOS/$executable"
  chmod +x "Flock.app/Contents/MacOS/$executable"
done
cat > "$tmp/bin/lipo" <<'LIPO'
#!/usr/bin/env bash
[[ "$1" == -archs ]] || exit 1
cat "$2"
LIPO
chmod +x "$tmp/bin/lipo"
export LOG="$tmp/actions" PATH="$tmp/bin:$PATH"
unset APPLE_TEAM_ID MACOS_NOTARY_PROFILE APPLE_DEVELOPER_CERTIFICATE_BASE64 MACOS_SIGNING_IDENTITY
cat > "$tmp/mock" <<'MOCK'
#!/usr/bin/env bash
printf '%s %s\n' "${0##*/}" "$*" >> "$LOG"
case "${0##*/}" in
  plutil)
    case "$2" in
      CFBundleIdentifier) echo ai.flock.desktop ;;
      CFBundleExecutable) echo flock-desktop ;;
      version) echo 1.2.3 ;;
      status) echo "${RESULT:-Accepted}" ;;
    esac ;;
  hdiutil)
    case "$1" in
      create) echo dmg > "${!#}" ;;
      verify) [[ -s "$2" ]] ;;
      *) exit 1 ;;
    esac ;;
  xcrun) echo '{}';;
  security)
    if [[ "${1:-}" == "list-keychains" && "${2:-}" == "-d" && "${3:-}" == "user" && "${4:-}" != "-s" ]]; then
      if [[ "${LIST_FAIL:-}" == 1 ]]; then exit 1; fi
      if [[ "${LIST_EMPTY:-}" == 1 ]]; then exit 0; fi
      echo '    "/Users/runner/Library/Keychains/login.keychain-db"'
      echo '    "/Users/runner/Library/Keychains/Build Identities.keychain-db"'
    elif [[ "${1:-}" == "list-keychains" && "${4:-}" == "-s" && "${LIST_EMPTY:-}" != 1 ]]; then
      [[ "${!#}" == "/Users/runner/Library/Keychains/Build Identities.keychain-db" ]] || exit 2
    elif [[ "${1:-}" == import && "${IMPORT_FAIL:-}" == 1 ]]; then
      exit 3
    fi ;;
esac
MOCK
for tool in codesign spctl ditto xcrun hdiutil ln plutil security; do
  cp mock "bin/$tool"
  chmod +x "bin/$tool"
done
reject() {
  if "$@" > /dev/null 2>&1; then echo "Unexpected success: $*" >&2; exit 1; fi
}
reject env CI=true bash scripts/sign-macos.sh cli Flock.app/Contents/MacOS/flock
export CI=false APPLE_TEAM_ID=ABCDEFGHIJ MACOS_SIGNING_IDENTITY="Developer ID Application: Flock (ABCDEFGHIJ)"
reject env APPLE_TEAM_ID=WRONG00000 bash scripts/sign-macos.sh app Flock.app arm64
export MACOS_NOTARY_PROFILE=fixture
reject env RESULT=Invalid bash scripts/sign-macos.sh app Flock.app arm64
if grep -Eq 'stapler staple|hdiutil create' "$LOG"; then exit 1; fi
: > "$LOG"
bash scripts/sign-macos.sh app Flock.app arm64
[[ "$(grep -c 'codesign --force' "$LOG")" == 3 ]]
[[ "$(grep -c -- '--entitlements' "$LOG")" == 1 ]]
[[ "$(grep -c -- '--options runtime' "$LOG")" == 2 ]]
[[ "$(grep -c 'stapler validate' "$LOG")" == 2 ]]
[[ "$(grep -c 'spctl --assess' "$LOG")" == 2 ]]
grep -q 'codesign --force .*--identifier ai.flock.cli --timestamp --options runtime Flock.app/Contents/MacOS/flock' "$LOG"
grep -q 'codesign --force .*--identifier ai.flock.desktop.dmg --timestamp .*Flock_1.2.3_arm64.dmg' "$LOG"
[[ "$(grep -c 'codesign --verify --strict --all-architectures' "$LOG")" == 2 ]]
if grep -E 'codesign --verify .*--all-architectures.*\.dmg' "$LOG"; then exit 1; fi
grep -Eq 'codesign --verify --strict -R=.*\.dmg' "$LOG"
# A signed release must satisfy the updater's Developer ID requirements.
for identifier in ai.flock.desktop ai.flock.cli ai.flock.desktop.dmg; do
  grep -F 'codesign --verify --strict' "$LOG" |
    grep -F "identifier \"$identifier\"" |
    grep -Fq 'certificate leaf[field.1.2.840.113635.100.6.1.13] exists'
done
grep -Fq 'spctl --assess --type open' "$LOG"
grep -Fq 'spctl --assess --type execute' "$LOG"
: > "$LOG"
bash scripts/sign-macos.sh cli Flock.app/Contents/MacOS/flock
grep -q 'codesign --verify --strict --all-architectures' "$LOG"
grep -q 'notarytool submit' "$LOG"
if grep -q 'stapler' "$LOG"; then exit 1; fi
# A credential-free run can stop here. By default also run the CI cases below.
if [[ "${FLOCK_TEST_SKIP_CREDENTIAL_CASES:-}" == 1 ]]; then
  echo 'macOS signing checks passed (skipped CI credential cases)'
  exit 0
fi
: > "$LOG"
export CI=true APPLE_DEVELOPER_CERTIFICATE_BASE64=dGVzdA== \
  APPLE_DEVELOPER_CERTIFICATE_PASSWORD=mock-pass APPLE_ID=dev@example.com \
  APPLE_APP_SPECIFIC_PASSWORD=mock-app-pass
ci_cli=(bash scripts/sign-macos.sh cli Flock.app/Contents/MacOS/flock)
"${ci_cli[@]}"
restored='security list-keychains -d user -s /Users/runner/Library/Keychains/login.keychain-db /Users/runner/Library/Keychains/Build Identities.keychain-db'
[[ "$(head -n 1 "$LOG")" == 'security list-keychains -d user' ]]
grep -q 'security create-keychain' "$LOG"
grep -q 'security list-keychains -d user -s .*signing.keychain-db /Users/runner' "$LOG"
grep -Fxq "$restored" "$LOG"
grep -q 'security import' "$LOG"
grep -q 'security set-key-partition-list' "$LOG"
grep -q 'xcrun notarytool store-credentials flock-notary' "$LOG"
grep -q 'security delete-keychain' "$LOG"
: > "$LOG"
reject env IMPORT_FAIL=1 "${ci_cli[@]}"
grep -Fxq "$restored" "$LOG"
grep -q 'security delete-keychain' "$LOG"
if grep -q 'codesign --force' "$LOG"; then exit 1; fi
: > "$LOG"
reject env LIST_FAIL=1 "${ci_cli[@]}"
if grep -Eq 'create-keychain|list-keychains -d user -s' "$LOG"; then exit 1; fi
: > "$LOG"
env LIST_EMPTY=1 "${ci_cli[@]}"
grep -Fxq 'security list-keychains -d user -s' "$LOG"
grep -q 'security delete-keychain' "$LOG"
echo 'macOS signing flow tests passed'
