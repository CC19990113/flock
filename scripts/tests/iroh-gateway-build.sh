#!/usr/bin/env bash
set -euo pipefail
unset CDPATH
src="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
root="$tmp/repo [gateway] *"
mkdir -p "$root/scripts" "$root/dist" "$tmp/bin"
cp "$src/build-iroh-gateway.sh" "$src/sign-macos.sh" "$root/scripts/"
cat > "$tmp/bin/cargo" <<'SH'
#!/bin/bash
set -eu
case "$FAIL" in cargo) exit 33 ;; esac
echo "$*" >> "$LOG"
while [[ $1 != --target ]]; do shift; done
out="${CARGO_TARGET_DIR:-target}/$2/release"
mkdir -p "$out"
case "$2" in aarch64-*) arch=arm64 ;; *) arch=x86_64 ;; esac
case "$FAIL" in wrong) arch=other ;; empty) arch= ;; esac
printf '%s' "$arch" > "$out/flock-iroh-gateway"
chmod 755 "$out/flock-iroh-gateway"
SH
cat > "$tmp/bin/codesign" <<'SH'
#!/bin/bash
echo "$*" >> "$LOG"
if [[ $1 == --verify ]]; then
  [[ $FAIL != verify ]] || exit 37
else
  if [[ $FAIL == sign ]]; then echo partial > "${!#}"; exit 36; fi
fi
SH
cat > "$tmp/bin/lipo" <<'SH'
#!/bin/bash
[[ $1 == -archs ]] && cat "$2"
SH
chmod +x "$tmp/bin/"*
cd "$root"
arm=dist/flock-iroh-gateway-aarch64-apple-darwin
intel=dist/flock-iroh-gateway-x86_64-apple-darwin
count=0
run() {
  local fail=$1 target_dir=$2 status=0
  shift 2
  echo previous > "$arm"
  : > "$tmp/log"
  env -i PATH="$tmp/bin:/usr/bin:/bin" CDPATH=. LOG="$tmp/log" FAIL="$fail" \
    CARGO_TARGET_DIR="$target_dir" /bin/bash scripts/build-iroh-gateway.sh "$@" > "$tmp/output" 2>&1 || status=$?
  if [[ -n "$fail" ]]; then
    if [[ "$status" == 0 || $(cat "$arm") != previous ]]; then
      cat "$tmp/output"; echo "Failed isolation: $fail" >&2; exit 1
    fi
  else
    if [[ "$status" != 0 ]]; then cat "$tmp/output"; exit 1; fi
    grep -q -- '--locked' "$tmp/log"
    grep -q -- '--verify' "$tmp/log"
    [[ -x $arm && $(cat "$arm") == arm64 ]]
  fi
  [[ -z $(ls -A dist | grep -v '^flock-iroh-gateway-' || :) ]]
  count=$((count+1))
}
run '' 'relative target' all
[[ -x $intel && $(cat "$intel") == x86_64 ]]
run '' "$tmp/absolute build" aarch64
run '' '' arm64
for failure in cargo wrong empty sign verify; do run "$failure" 'relative target' arm64; done
run invalid '' invalid
run extra '' arm64 extra
# CI can also sign an already-staged gateway directly.
echo arm64 > "$arm"
chmod 755 "$arm"
for failure in sign verify; do
  if env -i PATH="$tmp/bin:/usr/bin:/bin" TMPDIR="$tmp" LOG="$tmp/log" FAIL="$failure" \
      /bin/bash scripts/sign-macos.sh gateway "$arm" > "$tmp/output" 2>&1; then
    echo "Unexpected direct signing success: $failure" >&2
    exit 1
  fi
  [[ $(cat "$arm") == arm64 ]] || { echo "Changed gateway after $failure failure" >&2; exit 1; }
  count=$((count+1))
done
echo "iroh-gateway-build: $count passed"
