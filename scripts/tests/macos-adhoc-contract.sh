#!/usr/bin/env bash
set -euo pipefail
unset CDPATH
src="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
root="$tmp/desktop [test]"
app="$root/Flock.app"
mac="$app/Contents/MacOS"
tauri="$root/apps/flock-desktop/src-tauri"
mkdir -p "$mac" "$tauri" "$root/scripts" "$tmp/bin" "$root/dist" "$tmp/work"
cp "$src/sign-macos.sh" "$root/scripts/"
cp "$src/../apps/flock-desktop/src-tauri/entitlements.plist" "$tauri/"
echo '{"version":"1.0.0"}' > "$tauri/tauri.conf.json"
echo '{}' > "$app/Contents/Info.plist"
for f in gui flock; do echo arm64 > "$mac/$f"; chmod 755 "$mac/$f"; done
cat > "$tmp/bin/plutil" <<'SH'
#!/bin/bash
case "$2" in
  CFBundleIdentifier) echo ai.flock.desktop ;;
  CFBundleExecutable) echo gui ;;
  version) echo 1.0.0 ;;
  *) exit 2 ;;
esac
SH
cat > "$tmp/bin/lipo" <<'SH'
#!/bin/bash
[[ $1 == -archs ]] && cat "$2"
SH
cat > "$tmp/bin/codesign" <<'SH'
#!/bin/bash
set -eu
path="${!#}"
case "$path" in */Contents/MacOS/flock) role=cli ;; *.app) role=desktop ;; *) exit 2 ;; esac
if [[ $1 == --verify ]]; then
  [[ " $* " == *" --strict "* ]]
  if [[ $role == desktop ]]; then [[ " $* " == *" --deep "* ]]; fi
  echo "verify $role" >> "$LOG"
  [[ "$FAIL" != "verify-$role" ]] || exit 21
else
  [[ " $* " == *" --sign - "* && " $* " == *" --identifier ai.flock.$role "* ]]
  [[ "$*" != *--deep* && "$*" != *--timestamp* && "$*" != *--options* ]]
  if [[ $role == desktop ]]; then
    [[ "$*" == *--entitlements* ]]
    while [[ "$1" != --entitlements ]]; do shift; done
    [[ -s "$2" ]]
  else
    [[ "$*" != *--entitlements* ]]
  fi
  echo "sign $role" >> "$LOG"
  [[ "$FAIL" != "sign-$role" ]] || exit 20
fi
SH
cat > "$tmp/bin/hdiutil" <<'SH'
#!/bin/bash
case "$1" in
  create) echo new > "${!#}" ;;
  verify) [[ -s "$2" ]] ;;
  *) exit 2 ;;
esac
[[ $FAIL != "$1" ]] || exit 22
SH
cat > "$tmp/bin/ditto" <<'SH'
#!/bin/bash
cp -R "$1" "$2"
SH
for tool in security xcrun spctl; do
  printf '#!/bin/sh\necho forbidden >> "$LOG"\nexit 99\n' > "$tmp/bin/$tool"
done
chmod +x "$tmp/bin/"*
cd "$root"
dmg="$root/dist/Flock_1.0.0_arm64.dmg"
count=0
run() {
  local fail=$1 status=0 ci=false arch=arm64
  if [[ $fail == ci ]]; then ci=true; fi
  if [[ $fail == arch ]]; then arch=x86_64; fi
  echo previous > "$dmg"
  : > "$tmp/log"
  env -i PATH="$tmp/bin:/usr/bin:/bin" TMPDIR="$tmp/work" CI="$ci" CDPATH=. \
    LOG="$tmp/log" FAIL="$fail" /bin/bash scripts/sign-macos.sh app "$app/" "$arch" \
    > "$tmp/out" 2>&1 || status=$?
  if [[ $fail == ok ]]; then
    if (( status != 0 )); then cat "$tmp/out"; exit 1; fi
    [[ $(cat "$dmg") == new ]]
    [[ $(cat "$tmp/log") == $'sign cli\nverify cli\nsign desktop\nverify desktop\nverify desktop' ]]
  else
    [[ $status != 0 && $(cat "$dmg") == previous ]]
    if [[ $fail == ci || $fail == arch ]]; then [[ ! -s "$tmp/log" ]]; fi
  fi
  if grep -q forbidden "$tmp/log"; then exit 1; fi
  [[ -z $(ls -A "$tmp/work") && $(ls -A dist) == "${dmg##*/}" ]]
  count=$((count+1))
}
for scenario in ok ci arch sign-cli verify-cli sign-desktop verify-desktop create verify; do
  run "$scenario"
done
echo "macos-adhoc-contract: $count passed"
