#!/usr/bin/env bash
# Run the embedded helper against disposable app bundles. No GUI or daemon.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
helper="$root/apps/flock-desktop/src-tauri/src/macos-update.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin"
export PATH="$tmp/bin:$PATH"
cat > "$tmp/bin/open" <<'SH'
#!/bin/sh
version="$(cat "$1/version")"
echo "opened $version" >> "$EVENTS"
if [ "$SCENARIO" = launch-failed ] && [ "$version" = new ]; then exit 1; fi
SH
cat > "$tmp/bin/mv" <<'SH'
#!/bin/sh
case "$SCENARIO:$1" in
  swap-failed:*/Flock.app|restore-failed:*/Flock.app|restore-failed:*/previous.app) exit 1 ;;
esac
exec /bin/mv "$@"
SH
printf '#!/bin/sh\nexit 0\n' > "$tmp/bin/sleep"
chmod +x "$tmp/bin/"*
make_app() {
  mkdir -p "$1/Contents/MacOS"
  echo "$2" > "$1/version"
  cat > "$1/Contents/MacOS/flock" <<'SH'
#!/bin/sh
echo "$(cat "$(dirname "$0")/../../version") $*" >> "$EVENTS"
if [ "$SCENARIO" = apply-failed ] && [ "$1" = apply ]; then exit 1; fi
SH
  chmod +x "$1/Contents/MacOS/flock"
}
for scenario in success apply-failed swap-failed launch-failed restore-failed timeout; do
  work="$tmp/$scenario with spaces"
  export SCENARIO="$scenario" TARGET_APP="$work/My Flock.app" HOME="$work/home"
  export SWAP_DIR="$work/flock-update-swap" TEMP_DIR="$work/flock-update-download"
  export EVENTS="$work/events" FLOCK_LOG_DIR="$work/logs" OLD_PID=2000000000
  if [[ "$scenario" == timeout ]]; then OLD_PID=$$; fi
  mkdir -p "$SWAP_DIR" "$TEMP_DIR" "$HOME/.cargo/bin"
  make_app "$TARGET_APP" old
  make_app "$SWAP_DIR/Flock.app" new
  : > "$EVENTS"
  printf '#!/bin/sh\nexit 0\n' > "$HOME/.cargo/bin/flock"
  chmod +x "$HOME/.cargo/bin/flock"
  result=0
  sh "$helper" || result=$?
  [[ ! -e "$TEMP_DIR" ]]
  log="$FLOCK_LOG_DIR/update-sync.log"
  case "$scenario" in
    success|apply-failed)
      [[ "$result" == 0 && "$(cat "$TARGET_APP/version")" == new ]]
      grep -Fxq 'new service restart' "$EVENTS"
      grep -Fxq 'new apply all' "$EVENTS"
      grep -Fxq 'opened new' "$EVENTS"
      cmp "$TARGET_APP/Contents/MacOS/flock" "$HOME/.cargo/bin/flock"
      if [[ "$scenario" == apply-failed ]]; then grep -q 'Post-update apply failed' "$log"; fi ;;
    swap-failed|launch-failed)
      [[ "$result" != 0 && "$(cat "$TARGET_APP/version")" == old ]]
      grep -Fxq 'opened old' "$EVENTS"
      grep -q 'Restored previous application' "$log" ;;
    restore-failed)
      [[ "$result" != 0 && "$(cat "$SWAP_DIR/previous.app/version")" == old ]]
      grep -q 'Previous installation retained' "$log"
      continue ;;
    timeout)
      [[ "$result" != 0 && "$(cat "$TARGET_APP/version")" == old && ! -s "$EVENTS" ]]
      grep -q 'Timed out' "$log" ;;
  esac
  [[ ! -e "$SWAP_DIR" ]]
done
echo 'macOS update swap and rollback tests passed'
