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
case "$1" in
  "$TARGET_APP") echo backup >> "$EVENTS" ;;
  "$SWAP_DIR/previous.app") echo restore >> "$EVENTS" ;;
  "$SWAP_DIR/Flock.app") echo install >> "$EVENTS" ;;
esac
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
if [ "$SCENARIO" = late-change ] && [ "$1" = "$SWAP_DIR/Flock.app" ]; then
  echo changed >> "$1/Contents/MacOS/flock"
fi
exec /bin/mv "$@"
SH
printf '#!/bin/sh\nexit 0\n' > "$tmp/bin/sleep"
cat > "$tmp/bin/codesign" <<'SH'
#!/bin/sh
for path do :; done
case "$(cat "${path%/Contents/MacOS/flock}/version")" in
  old) state="$FIXTURE_TARGET" ;;
  team) state=team:ABCDEFGHIJ ;;
  new) state="$FIXTURE_NEW" ;;
  *) exit 1 ;;
esac
case "$path" in
  */Contents/MacOS/flock) id=ai.flock.cli
    if [ "$state" = adhoc ]; then id=flock-55554944294ab80e438e3dbeba2672458bc41e8e; fi ;;
  *.app) id=ai.flock.desktop ;;
  *) exit 1 ;;
esac
case "$1" in
  --display)
    echo "Executable=$path/Contents/MacOS/flock-desktop" >&2
    case "$SCENARIO:$path" in
      unsigned:*flock-update-swap*) exit 1 ;;
      wrong-id:*flock-update-swap*/Flock.app) id=unknown ;;
      wrong-adhoc-cli:*flock-update-swap*/flock) id=evil-cli ;;
      short-adhoc-cli:*flock-update-swap*/flock) id=flock-0123456789abcde ;;
      mixed-adhoc-cli:*flock-update-swap*/flock) id=flock-0123456789abcdeF ;;
      explicit-adhoc-cli:*/flock) id=ai.flock.cli ;;
      wrong-team-cli:*flock-update-swap*/flock) state=team:KLMNOPQRST ;;
      duplicate:*flock-update-swap*) echo 'TeamIdentifier=not set' >&2 ;;
      fake-adhoc:*flock-update-swap*) echo 'Signature=adhoc' >&2 ;;
    esac
    echo "Identifier=$id" >&2
    if [ "$state" = adhoc ]; then
      printf 'Signature=adhoc\nTeamIdentifier=not set\n' >&2
    else
      printf 'Signature size=1234\nTeamIdentifier=%s\n' "${state#team:}" >&2
    fi ;;
  --verify)
    echo "verify $*" >> "$EVENTS"
    case "$*" in *"--strict --deep --all-architectures "*) ;; *) exit 1 ;; esac
    case "$SCENARIO:$path" in
      bad-cli:*flock-update-swap*/flock|bad-app:*flock-update-swap*/Flock.app|bad-target:*"My Flock.app") exit 1 ;;
    esac
    if [ "$state" != adhoc ]; then
      [ "$5" = "-R=anchor apple generic and identifier \"$id\" and certificate leaf[subject.OU] = \"${state#team:}\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists" ] || exit 1
    fi ;;
  *) exit 1 ;;
esac
SH
cat > "$tmp/bin/xattr" <<'SH'
#!/bin/sh
for path do :; done
echo "xattr $*" >> "$EVENTS"
[ ! -L "$path" ] || exit 1
case "$path" in "$SWAP_DIR/Flock.app"|"$SWAP_DIR/Flock.app/"*) ;; *) exit 1 ;; esac
case "$1" in
  -s) [ "$SCENARIO" != list-failed ] || exit 1
      echo unrelated
      if [ "$SCENARIO" != no-quarantine ]; then echo com.apple.quarantine; fi ;;
  -d) [ "$2" = -s ] && [ "$3" = com.apple.quarantine ] || exit 1
      [ "$SCENARIO" != clear-failed ] || exit 1
      if [ "$path" = "$SWAP_DIR/Flock.app" ]; then
        case "$SCENARIO" in
          late-team) echo team > "$TARGET_APP/version" || exit 1 ;;
          late-appeared) /bin/mv "$SWAP_DIR/arriving.app" "$TARGET_APP" || exit 1 ;;
        esac
      fi
      echo "clear $path" >> "$EVENTS" ;;
  *) exit 1 ;;
esac
SH
cat > "$tmp/bin/spctl" <<'SH'
#!/bin/sh
echo "spctl $*" >> "$EVENTS"
[ "$*" = "--assess --type execute $SWAP_DIR/Flock.app" ] && [ "$SCENARIO" != gatekeeper ]
SH
chmod +x "$tmp/bin/"*
digest() {
  shasum -a 256 < "$1" | awk '{print $1}'
}
make_app() {
  mkdir -p "$1/Contents/MacOS"
  echo "$2" > "$1/version"
  echo "$2" > "$1/Contents/MacOS/flock-desktop"
  chmod +x "$1/Contents/MacOS/flock-desktop"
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
for scenario in wrong-adhoc-cli short-adhoc-cli mixed-adhoc-cli explicit-adhoc-cli \
    late-team late-appeared success apply-failed swap-failed launch-failed restore-failed timeout \
    restart-failed restore-restart-failed restore-restart-bad-file \
    restore-failed-bad-dir restore-failed-bad-file success-bad-file \
    signed promote fresh no-quarantine clear-failed list-failed downgrade other-team \
    signed-target changed-target bad-target appeared unsigned duplicate fake-adhoc \
    wrong-id wrong-team-cli bad-app bad-cli missing-cli linked-cli linked-dir nonexec \
    altered-app altered-cli gatekeeper missing-mode bad-mode bad-digest late-change; do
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
  export FLOCK_CURRENT_SIGNING=adhoc FLOCK_TARGET_SIGNING=adhoc FLOCK_UPDATE_SIGNING=adhoc
  export FLOCK_UPDATE_APP_SHA256 FLOCK_UPDATE_CLI_SHA256
  FLOCK_UPDATE_APP_SHA256=$(digest "$SWAP_DIR/Flock.app/Contents/MacOS/flock-desktop")
  FLOCK_UPDATE_CLI_SHA256=$(digest "$SWAP_DIR/Flock.app/Contents/MacOS/flock")
  new="$SWAP_DIR/Flock.app"
  bin="$new/Contents/MacOS"
  ln -s "$fixture_home" "$new/external-link"
  team=team:ABCDEFGHIJ
  case "$scenario" in
    signed|other-team|downgrade) FLOCK_CURRENT_SIGNING=$team; FLOCK_TARGET_SIGNING=$team ;;
    signed-target) FLOCK_TARGET_SIGNING=$team ;;
    fresh) rm -rf "$TARGET_APP"; FLOCK_TARGET_SIGNING=absent ;;
    late-appeared)
      mv "$TARGET_APP" "$SWAP_DIR/arriving.app"
      echo team > "$SWAP_DIR/arriving.app/version"
      FLOCK_TARGET_SIGNING=absent ;;
    appeared) FLOCK_TARGET_SIGNING=absent ;;
  esac
  case "$scenario" in
    signed|promote|wrong-team-cli|gatekeeper|fake-adhoc) FLOCK_UPDATE_SIGNING=$team ;;
    other-team) FLOCK_UPDATE_SIGNING=team:KLMNOPQRST ;;
    missing-cli) rm "$bin/flock" ;;
    linked-cli) rm "$bin/flock"; ln -s "$TARGET_APP/Contents/MacOS/flock" "$bin/flock" ;;
    linked-dir) mv "$bin" "$work/bin"; ln -s "$work/bin" "$bin" ;;
    nonexec) chmod -x "$bin/flock" ;;
    altered-app) echo changed >> "$bin/flock-desktop" ;;
    altered-cli) echo changed >> "$bin/flock" ;;
    bad-digest) FLOCK_UPDATE_CLI_SHA256=invalid ;;
    bad-mode) FLOCK_CURRENT_SIGNING=team:abcdefghij ;;
    missing-mode) unset FLOCK_UPDATE_SIGNING ;;
  esac
  export FIXTURE_TARGET="$FLOCK_TARGET_SIGNING" FIXTURE_NEW="${FLOCK_UPDATE_SIGNING:-}"
  if [[ "$scenario" == changed-target ]]; then FIXTURE_TARGET=$team; fi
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
    late-team|late-appeared)
      grep -Fxq "clear $new" "$EVENTS"
      [[ "$result" != 0 && "$(cat "$TARGET_APP/version")" == team ]] || {
        echo "$scenario: failed to preserve the signed installation" >&2
        exit 1
      }
      if [[ "$scenario" == late-team ]]; then
        grep -Fxq backup "$EVENTS"
        grep -Fxq restore "$EVENTS"
      else
        ! grep -Fxq backup "$EVENTS" || exit 1
      fi
      ! grep -Eq '^(install$|old |team |new |opened )' "$EVENTS" || exit 1
      [[ ! -e "$TEST_CLI.updated" ]] ;;
    signed|promote)
      [[ "$result" == 0 && "$(cat "$TARGET_APP/version")" == new ]]
      grep -Fxq "spctl --assess --type execute $new" "$EVENTS"
      ! grep -q '^xattr ' "$EVENTS" || exit 1
      grep -Fxq 'opened new' "$EVENTS" ;;
    no-quarantine)
      [[ "$result" == 0 ]]
      ! grep -q '^clear ' "$EVENTS" || exit 1
      grep -Fxq 'opened new' "$EVENTS" ;;
    success|apply-failed|restart-failed|success-bad-file|fresh|explicit-adhoc-cli)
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
      grep -Fq "verify --verify --strict --deep --all-architectures $SWAP_DIR/Flock.app/Contents/MacOS/flock" "$EVENTS"
      grep -Fxq "clear $SWAP_DIR/Flock.app" "$EVENTS"
      grep -Fxq "clear $SWAP_DIR/Flock.app/Contents/MacOS/flock" "$EVENTS"
      awk '/^clear / { if (ran) exit 1 } /^new |^opened / { ran=1 }' "$EVENTS"
      cmp "$TARGET_APP/Contents/MacOS/flock" "$TEST_CLI.updated"
      if [[ "$scenario" == apply-failed ]]; then grep -q 'Post-update apply failed' "$log"; fi ;;
    swap-failed|launch-failed|restore-restart-*|late-change)
      [[ "$result" != 0 && "$(cat "$TARGET_APP/version")" == old ]]
      if [[ "$scenario" == late-change ]]; then
        ! grep -Eq '^(new |opened new)' "$EVENTS" || exit 1
      fi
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
    *)
      [[ "$result" != 0 && "$(cat "$TARGET_APP/version")" == old ]]
      ! grep -Eq '^(old |new |opened )' "$EVENTS" || exit 1
      if [[ "$scenario" != clear-failed && "$scenario" != list-failed ]]; then
        ! grep -q '^xattr ' "$EVENTS" || exit 1
      fi
      [[ ! -e "$TEST_CLI.updated" ]] ;;
  esac
  [[ ! -e "$SWAP_DIR" ]]
done
echo 'macOS update swap and rollback tests passed'
