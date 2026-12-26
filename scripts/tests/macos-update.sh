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
  swap-failed:*/Flock.app|restore-restart-*:*/Flock.app) exit 1 ;;
  restore-failed*:*/Flock.app|restore-failed*:*/previous.app) exit 1 ;;
esac
case "$2" in
  */.cargo/bin/flock)
    # Check the intended destination, but keep the original fixture intact.
    [ "$2" = "$TEST_CLI" ] || exit 1
    exec /bin/mv -n "$1" "$TEST_CLI.updated" ;;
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
version="$(cat "$(dirname "$0")/../../version")"
echo "$version $*" >> "$EVENTS"
case "$SCENARIO:$version:$1" in
  restart-failed:new:service|restore-restart-*:old:service)
    echo "restart diagnostic for $version" >&2
    exit 23 ;;
esac
if [ "$SCENARIO" = apply-failed ] && [ "$1" = apply ]; then exit 1; fi
SH
  chmod +x "$1/Contents/MacOS/flock"
}
for scenario in success apply-failed swap-failed launch-failed restore-failed timeout \
    restart-failed restore-restart-failed restore-restart-bad-file \
    restore-failed-bad-dir restore-failed-bad-file success-bad-file; do
  work="$tmp/$scenario with spaces"
  export SCENARIO="$scenario" TARGET_APP="$work/My Flock.app"
  fixture_home="$(mktemp -d "$tmp/cli-home.XXXXXXXX")"
  export TEST_CLI="$fixture_home/.cargo/bin/flock"
  export SWAP_DIR="$work/flock-update-swap" TEMP_DIR="$work/flock-update-download"
  export EVENTS="$work/events" FLOCK_LOG_DIR="$work/logs" OLD_PID=2000000000
  if [[ "$scenario" == timeout ]]; then OLD_PID=$$; fi
  mkdir -p "$SWAP_DIR" "$TEMP_DIR" "$fixture_home/.cargo/bin"
  make_app "$TARGET_APP" old
  make_app "$SWAP_DIR/Flock.app" new
  : > "$EVENTS"
  (set -C; printf '#!/bin/sh\nexit 0\n' > "$TEST_CLI")
  chmod +x "$TEST_CLI"
  log="$FLOCK_LOG_DIR/update-sync.log"
  diagnostics="$work/helper.log"
  case "$scenario" in
    *-bad-dir) echo blocked > "$FLOCK_LOG_DIR" ;;
    *-bad-file) mkdir -p "$log" ;;
  esac
  result=0
  env HOME="$fixture_home" sh "$helper" >"$diagnostics" 2>&1 || result=$?
  [[ ! -e "$TEMP_DIR" ]]
  case "$scenario" in
    *-bad-dir)
      grep -Fq "Cannot create update log directory: $FLOCK_LOG_DIR" "$diagnostics"
      log="$diagnostics" ;;
    *-bad-file)
      grep -Fq "Cannot append to $log" "$diagnostics"
      log="$diagnostics" ;;
  esac
  case "$scenario" in
    success|apply-failed|restart-failed|success-bad-file)
      [[ "$(cat "$TARGET_APP/version")" == new ]]
      case "$scenario" in
        restart-failed)
          [[ "$result" != 0 ]]
          grep -Fq 'restart diagnostic for new' "$log"
          grep -Fq 'Service restart failed (exit 23)' "$log" ;;
        success-bad-file)
          [[ "$result" != 0 ]]
          grep -Fq 'Restarting the Flock service' "$log" ;;
        *) [[ "$result" == 0 ]] ;;
      esac
      grep -Fxq 'new service restart' "$EVENTS"
      grep -Fxq 'new apply all' "$EVENTS"
      grep -Fxq 'opened new' "$EVENTS"
      cmp "$TARGET_APP/Contents/MacOS/flock" "$TEST_CLI.updated"
      if [[ "$scenario" == apply-failed ]]; then grep -q 'Post-update apply failed' "$log"; fi ;;
    swap-failed|launch-failed|restore-restart-*)
      [[ "$result" != 0 && "$(cat "$TARGET_APP/version")" == old ]]
      grep -Fxq 'old service restart' "$EVENTS"
      grep -Fxq 'opened old' "$EVENTS"
      grep -q 'Restored previous application' "$log"
      if [[ "$scenario" == restore-restart-* ]]; then
        grep -Fq 'restart diagnostic for old' "$log"
        grep -Fq 'Service restart failed after rollback (exit 23)' "$log"
      fi ;;
    restore-failed*)
      [[ "$result" != 0 && "$(cat "$SWAP_DIR/previous.app/version")" == old ]]
      grep -Fq 'Failed to put the verified application in place' "$log"
      grep -Fq 'Rollback failed' "$log"
      grep -Fq "Previous installation retained at $SWAP_DIR/previous.app" "$log"
      continue ;;
    timeout)
      [[ "$result" != 0 && "$(cat "$TARGET_APP/version")" == old && ! -s "$EVENTS" ]]
      grep -q 'Timed out' "$log" ;;
  esac
  [[ ! -e "$SWAP_DIR" ]]
done
echo 'macOS update swap and rollback tests passed'
