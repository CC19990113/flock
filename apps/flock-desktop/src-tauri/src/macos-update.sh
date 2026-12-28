#!/bin/sh
# Embedded by the desktop updater. Both directories are unique to this update.
set -u
case "${SWAP_DIR##*/}" in flock-update-?*) ;; *) exit 1 ;; esac
case "${TEMP_DIR##*/}" in flock-update-?*) ;; *) exit 1 ;; esac
NEW_APP="$SWAP_DIR/Flock.app"
OLD_APP="$SWAP_DIR/previous.app"
# Rust directs stderr to a separate file that survives staging cleanup.
# Finish recovery even if logging fails, then return a failure status.
result=0
LOG_FILE=
if [ -n "${FLOCK_LOG_DIR:-}" ] && [ ! -L "$FLOCK_LOG_DIR" ] && mkdir -p "$FLOCK_LOG_DIR"; then
  candidate_log="$FLOCK_LOG_DIR/update-sync.log"
  if [ ! -L "$candidate_log" ] && { [ ! -e "$candidate_log" ] || [ -f "$candidate_log" ]; }; then
    LOG_FILE="$candidate_log"
  else
    printf 'Cannot append to %s\n' "$candidate_log" >&2
    result=1
  fi
else
  printf 'Cannot create update log directory: %s\n' "${FLOCK_LOG_DIR:-<unset>}" >&2
  result=1
fi
log() {
  line="[$(date -u +%Y-%m-%dT%H:%M:%SZ)] [post-update-swap] $1"
  if [ -n "$LOG_FILE" ]; then
    if printf '%s\n' "$line" >>"$LOG_FILE"; then return; fi
    printf 'Cannot append to %s\n' "$LOG_FILE" >&2
    LOG_FILE=
    result=1
  fi
  printf '%s\n' "$line" >&2
}
run_cli() {
  # Redirecting directly to the primary log could prevent the CLI from running.
  cli_output=$("$@" 2>&1)
  cli_status=$?
  if [ -n "$cli_output" ]; then log "$cli_output"; fi
  return "$cli_status"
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
    run_cli "$TARGET_APP/Contents/MacOS/flock" service restart ||
      log "Service restart failed after rollback (exit $?)."
    open "$TARGET_APP" || log "Could not reopen the restored application."
  else
    log "Rollback failed. Could not restore $OLD_APP to $TARGET_APP."
  fi
  exit 1
}
if [ -e "$TARGET_APP" ] || ! mv "$NEW_APP" "$TARGET_APP"; then
  log "Failed to put the verified application in place."
  restore
fi

cli="$TARGET_APP/Contents/MacOS/flock"
log "Restarting the Flock service."
run_cli "$cli" service restart || {
  log "Service restart failed (exit $?)."
  result=1
}
sleep 1
run_cli "$cli" apply all || log "Post-update apply failed (exit $?)."
if ! open "$TARGET_APP"; then
  log "Launch failed. Attempting rollback."
  if [ -d "$OLD_APP" ] && mv "$TARGET_APP" "$NEW_APP"; then restore; fi
  log "Rollback failed. Could not replace $TARGET_APP with $OLD_APP."
  exit 1
fi
rm -rf "$OLD_APP"
if [ ! -L "$HOME/.cargo" ] && [ ! -L "$HOME/.cargo/bin" ] && [ -w "$HOME/.cargo/bin" ] &&
   [ -f "$HOME/.cargo/bin/flock" ] && [ -x "$HOME/.cargo/bin/flock" ] && [ ! -L "$HOME/.cargo/bin/flock" ]; then
  tmp_cli="$(mktemp "$HOME/.cargo/bin/flock.update.XXXXXXXX")" || exit "$result"
  if ! install -m 755 "$cli" "$tmp_cli" || ! mv "$tmp_cli" "$HOME/.cargo/bin/flock"; then
    rm -f "$tmp_cli"
    log "Unable to refresh the existing Cargo CLI."
  fi
fi
exit "$result"
