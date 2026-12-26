#!/bin/sh
# Embedded by the desktop updater. Both directories are unique to this update.
set -u
case "${SWAP_DIR##*/}" in flock-update-?*) ;; *) exit 1 ;; esac
case "${TEMP_DIR##*/}" in flock-update-?*) ;; *) exit 1 ;; esac
NEW_APP="$SWAP_DIR/Flock.app"
OLD_APP="$SWAP_DIR/previous.app"
LOG_FILE=/dev/null
if [ -n "${FLOCK_LOG_DIR:-}" ] && mkdir -p "$FLOCK_LOG_DIR"; then
  LOG_FILE="$FLOCK_LOG_DIR/update-sync.log"
fi
log() {
  printf '[%s] [post-update-swap] %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$1" >>"$LOG_FILE" 2>/dev/null || :
}
cleanup() {
  rm -rf "$TEMP_DIR"
  if [ -e "$OLD_APP" ] || [ -L "$OLD_APP" ]; then
    log "Previous installation retained at $OLD_APP"
  else
    rm -rf "$SWAP_DIR"
  fi
}
trap cleanup EXIT

i=0
while kill -0 "$OLD_PID" 2>/dev/null; do
  if [ "$i" -ge 60 ]; then
    log "Timed out waiting for Flock to quit. Installation unchanged."
    exit 1
  fi
  sleep 0.25
  i=$((i + 1))
done

if [ ! -d "$NEW_APP" ] || [ -L "$NEW_APP" ] || [ -L "$TARGET_APP" ] || [ -e "$OLD_APP" ]; then
  log "Invalid application paths. Installation unchanged."
  exit 1
fi
if [ -e "$TARGET_APP" ]; then
  if [ ! -d "$TARGET_APP" ] || ! mv "$TARGET_APP" "$OLD_APP"; then
    log "Unable to back up the current application."
    exit 1
  fi
fi
restore() {
  if [ -d "$OLD_APP" ] && [ ! -e "$TARGET_APP" ] && mv "$OLD_APP" "$TARGET_APP"; then
    log "Restored previous application."
    "$TARGET_APP/Contents/MacOS/flock" service restart >>"$LOG_FILE" 2>&1 || :
    open "$TARGET_APP" || log "Could not reopen the restored application."
  fi
  exit 1
}
if [ -e "$TARGET_APP" ] || ! mv "$NEW_APP" "$TARGET_APP"; then
  log "Failed to put the verified application in place."
  restore
fi

cli="$TARGET_APP/Contents/MacOS/flock"
log "Restarting the Flock service."
"$cli" service restart >>"$LOG_FILE" 2>&1 || log "Service restart failed."
sleep 1
"$cli" apply all >>"$LOG_FILE" 2>&1 || log "Post-update apply failed."
if ! open "$TARGET_APP"; then
  log "Launch failed. Attempting rollback."
  if [ -d "$OLD_APP" ] && mv "$TARGET_APP" "$NEW_APP"; then restore; fi
  exit 1
fi
rm -rf "$OLD_APP"
if [ -w "$HOME/.cargo/bin" ] && [ -x "$HOME/.cargo/bin/flock" ] && [ ! -L "$HOME/.cargo/bin/flock" ]; then
  tmp_cli="$(mktemp "$HOME/.cargo/bin/flock.update.XXXXXXXX")" || exit 0
  if ! install -m 755 "$cli" "$tmp_cli" || ! mv "$tmp_cli" "$HOME/.cargo/bin/flock"; then
    rm -f "$tmp_cli"
    log "Unable to refresh the existing Cargo CLI."
  fi
fi
