#!/usr/bin/env bash
set -euo pipefail
unset CDPATH
src="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
tmp="$(cd "$tmp" && pwd -P)"
trap 'rm -rf "$tmp"' EXIT
root="$tmp/repo [packaging] *"
desktop="$root/apps/flock-desktop"
tauri="$desktop/src-tauri"
ag="$root/adapters/antigravity-flock"
dsh="$root/adapters/dsh-plugin-flock"
mkdir -p "$root/scripts" "$tmp/bin" "$desktop/dist" "$tauri" "$root/dist" \
  "$ag"/{assets,rules,scripts,skills,sidecars/flock-wake} "$dsh"/{lib,node_modules/ws}
cp "$src"/{package-macos-app.sh,sign-macos.sh,release_checksums.py} "$root/scripts/"
cp "$src/../apps/flock-desktop/src-tauri/entitlements.plist" "$tauri/"
touch "$desktop/dist/index.html" "$ag"/{plugin,mcp_config,hooks}.json \
  "$ag/scripts"/{flock-hook,flock-mcp-bridge}.mjs "$dsh"/{package.json,cordis.patch.yml,node_modules/ws/package.json}
echo '{"command":"node","args":["flock-sidecar.mjs"]}' > "$ag/sidecars/flock-wake/sidecar.json"
echo 'export {}' > "$ag/sidecars/flock-wake/flock-sidecar.mjs"
echo '{"version":"1.0.0"}' > "$tauri/tauri.conf.json"
ln -s "$(command -v python3)" "$tmp/bin/python3"
cat > "$tmp/bin/cargo" <<'SH'
#!/bin/bash
set -eu
[[ " $* " == *" --locked "* ]]
args="$*"
while [[ $1 != --target ]]; do shift; done
case "$2" in aarch64-*) arch=arm64 ;; x86_64-*) arch=x86_64 ;; *) exit 2 ;; esac
out="${CARGO_TARGET_DIR:-target}/$2/release"
mkdir -p "$out"
if [[ "$args" == *flock-iroh-gateway* ]]; then
  echo "$arch" > "$out/flock-iroh-gateway"
  chmod 755 "$out/flock-iroh-gateway"
fi
if [[ $FAIL == cli ]]; then arch=wrong; fi
echo "$arch" > "$out/flock"
chmod 755 "$out/flock"
SH
cat > "$tmp/bin/pnpm" <<'SH'
#!/bin/bash
set -eu
[[ "$1 $2 $3" == 'tauri build --target' ]]
case "$4" in
  aarch64-*) arch=arm64 ;;
  x86_64-*) arch=x86_64 ;;
  universal-*) arch='x86_64 arm64' ;;
  *) exit 3 ;;
esac
app="${CARGO_TARGET_DIR:-src-tauri/target}/$4/release/bundle/macos/Flock.app"
mkdir -p "$app/Contents/MacOS"
if [[ $FAIL != plist ]]; then echo '{}' > "$app/Contents/Info.plist"; fi
if [[ $FAIL == gui ]]; then arch=wrong; fi
echo "$arch" > "$app/Contents/MacOS/gui"
chmod 755 "$app/Contents/MacOS/gui"
if [[ $FAIL == conflict ]]; then ln "$app/Contents/MacOS/gui" "$app/Contents/MacOS/flock"; fi
SH
cat > "$tmp/bin/lipo" <<'SH'
#!/bin/bash
set -eu
case "$1" in
  -create)
    [[ "$4" == -output && $(cat "$2") == arm64 && $(cat "$3") == x86_64 ]]
    echo 'arm64 x86_64' > "$5"; chmod 755 "$5" ;;
  -archs) cat "$2" ;;
  *) exit 4 ;;
esac
SH
cat > "$tmp/bin/plutil" <<'SH'
#!/bin/bash
case "$2" in
  CFBundleIdentifier) if [[ $FAIL == id ]]; then echo wrong; else echo ai.flock.desktop; fi ;;
  CFBundleExecutable) echo gui ;;
  version) echo 1.0.0 ;;
  *) exit 5 ;;
esac
SH
cat > "$tmp/bin/codesign" <<'SH'
#!/bin/bash
set -eu
target="${!#}"
if [[ $1 == --verify ]]; then
  if [[ $target == *.app && "$*" == *--deep* ]]; then echo verified >> "$LOG"; fi
else
  [[ "$*" != *--deep* && "$*" == *"--sign -"* ]]
  case "$target" in
    *.app/Contents/MacOS/flock) echo embedded >> "$LOG" ;;
    *.app) [[ "$*" == *--entitlements* ]]; echo outer >> "$LOG" ;;
    *) echo standalone >> "$LOG" ;;
  esac
fi
SH
cat > "$tmp/bin/ditto" <<'SH'
#!/bin/bash
cp -R "$1" "$2"
SH
cat > "$tmp/bin/hdiutil" <<'SH'
#!/bin/bash
set -eu
echo "$1" >> "$HDIUTIL_COUNT_FILE"
n="$(grep -cx "$1" "$HDIUTIL_COUNT_FILE")"
case "$1" in
  create)
    if [[ $FAIL == create_transient && $n -eq 1 ]]; then
      echo partial > "${!#}"
      echo "hdiutil: create failed - Resource temporarily unavailable" >&2
      exit 1
    fi
    if [[ $FAIL == create_transient && $n -eq 2 && -e "${!#}" ]]; then
      echo "stale partial dmg not cleaned before retry" >&2
      exit 9
    fi
    echo new > "${!#}"
    [[ $FAIL != dmg ]] ;;
  verify)
    if [[ $FAIL == verify_transient && $n -lt 3 ]]; then
      echo "hdiutil: verify failed - Resource temporarily unavailable" >&2
      exit 1
    fi
    if [[ $FAIL == verify_corrupt ]]; then
      echo "hdiutil: verify failed - image corrupt" >&2
      exit 1
    fi
    [[ -s $2 ]] ;;
  *) exit 6 ;;
esac
SH
chmod +x "$tmp/bin/"{cargo,pnpm,lipo,plutil,codesign,ditto,hdiutil}
cd "$root"
count=0
run() {
  local arch=$1 target=$2 mode=$3 fail=$4 gateway=$5 status=0 build
  local args=(--target "$arch")
  if [[ $mode == stage ]]; then args+=(--stage-only); fi
  local dmg="$root/dist/Flock_1.0.0_${arch}.dmg"
  rm -rf "$root/dist" "$root/target" "$tauri/target" "$root/relative build" "$tmp/absolute build"
  mkdir "$root/dist"
  echo old > "$dmg"
  : > "$tmp/output"; : > "$tmp/log"; : > "$tmp/hdiutil.count"
  env -i PATH="$tmp/bin:/usr/bin:/bin" HOME="$tmp" CI=true ALLOW_UNSIGNED=true \
    CDPATH=. LOG="$tmp/log" FAIL="$fail" FLOCK_SKIP_WEB_BUILD=1 FLOCK_BUILD_IROH="$gateway" \
    FLOCK_HDIUTIL_RETRY_DELAY=0 HDIUTIL_COUNT_FILE="$tmp/hdiutil.count" \
    GITHUB_OUTPUT="$tmp/output" CARGO_TARGET_DIR="$target" \
    /bin/bash scripts/package-macos-app.sh "${args[@]}" > "$tmp/out" 2>&1 || status=$?
  if [[ -n "$fail" && "$fail" != *_transient ]]; then
    if [[ $status == 0 ]]; then echo "Unexpected success: $fail"; exit 1; fi
    [[ $(cat "$dmg") == old && ! -s "$tmp/output" ]]
  else
    if [[ $status != 0 ]]; then cat "$tmp/out"; exit 1; fi
    case "$target" in /*) build=$target ;; "") build="$tauri/target" ;; *) build="$root/$target" ;; esac
    local triple="$arch-apple-darwin"
    if [[ $arch == arm64 ]]; then triple=aarch64-apple-darwin; fi
    local app="$build/$triple/release/bundle/macos/Flock.app"
    [[ -x "$app/Contents/MacOS/flock" && ! -e "$app/Contents/MacOS/flock-iroh-gateway" ]]
    [[ -x "$app/Contents/Resources/adapters/antigravity-flock/sidecars/flock-wake/flock-sidecar.mjs" ]]
    if [[ $mode == stage ]]; then
      [[ $(cat "$tmp/output") == "$arch=$app" && ! -s "$tmp/log" && $(cat "$dmg") == old ]]
    else
      [[ $(cat "$dmg") == new && $(tail -n 3 "$tmp/log") == $'embedded\nouter\nverified' ]]
    fi
    if [[ $gateway == 1 ]]; then
      if [[ $arch != x86_64 ]]; then [[ -x dist/flock-iroh-gateway-aarch64-apple-darwin ]]; fi
      if [[ $arch != arm64 ]]; then [[ -x dist/flock-iroh-gateway-x86_64-apple-darwin ]]; fi
    else
      [[ ! -e dist/flock-iroh-gateway-aarch64-apple-darwin && ! -e dist/flock-iroh-gateway-x86_64-apple-darwin ]]
    fi
  fi
  if ls -A dist | grep -q '^\.'; then exit 1; fi
  count=$((count+1))
}
run arm64 '' stage '' 0
run x86_64 'relative build' stage '' 1
run universal "$tmp/absolute build" adhoc '' 1
run arm64 'relative build' adhoc '' 0
for fail in cli gui plist id conflict; do run arm64 '' stage "$fail" 0; done
run arm64 '' adhoc dmg 0
run arm64 '' adhoc verify_transient 0
[[ "$(grep -cx verify "$tmp/hdiutil.count")" -eq 3 ]]
run arm64 '' adhoc create_transient 0
[[ "$(grep -cx create "$tmp/hdiutil.count")" -eq 2 ]]
run arm64 '' adhoc verify_corrupt 0
[[ "$(grep -cx verify "$tmp/hdiutil.count")" -eq 1 ]]
echo "macos-packaging-contract: $count passed"
