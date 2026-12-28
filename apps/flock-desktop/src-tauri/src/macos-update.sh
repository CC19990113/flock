#!/bin/sh
# Embedded by the desktop updater. Both directories are unique to this update.
set -u
case "${SWAP_DIR##*/}" in flock-update-?*) ;; *) exit 1 ;; esac
case "${TEMP_DIR##*/}" in flock-update-?*) ;; *) exit 1 ;; esac
[ -d "$SWAP_DIR" ] && [ ! -L "$SWAP_DIR" ] && [ -d "$TEMP_DIR" ] && [ ! -L "$TEMP_DIR" ] || exit 1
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
same_bundle() {
  [ -d "$1" ] && [ ! -L "$1" ] && [ "$(/usr/bin/stat -f '%d:%i' "$1")" = "$2" ]
}
retained_app=
cleanup() {
  rm -rf "$TEMP_DIR"
  if [ -n "$retained_app" ]; then
    log "Could not return application to its original path. Retained at $retained_app."
  elif [ -e "$OLD_APP" ] || [ -L "$OLD_APP" ]; then
    log "Previous installation retained at $OLD_APP"
  elif [ -n "${staged_id:-}" ] && { [ -e "$NEW_APP" ] || [ -L "$NEW_APP" ]; } && ! same_bundle "$NEW_APP" "$staged_id"; then
    log "Unexpected replacement retained at $NEW_APP."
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

if [ ! -d "$NEW_APP" ] || [ -L "$NEW_APP" ] || [ -L "$TARGET_APP" ] || [ -e "$OLD_APP" ] || [ -L "$OLD_APP" ]; then
  log "Invalid application paths. Installation unchanged."
  exit 1
fi
# The app may have waited for the old process for 15 seconds. Check the
# installation and the exact staged executables again before moving either.
export LC_ALL=C
valid_signing() {
  case "$1" in
    adhoc) return 0 ;;
    team:*) team_id=${1#team:}
      case "$team_id" in *[!A-Z0-9]*) return 1 ;; esac
      [ "${#team_id}" -eq 10 ] ;;
    *) return 1 ;;
  esac
}
matches_digest() {
  case "$2" in *[!a-f0-9]*) return 1 ;; esac
  [ "${#2}" -eq 64 ] || return 1
  digest=$(shasum -a 256 < "$1") || return 1
  [ "${digest%% *}" = "$2" ]
}
verify_code() {
  details=$(codesign --display --verbose=4 "$1" 2>&1) || return 1
  printf '%s\n' "$details" | iconv -f UTF-8 -t UTF-8 >/dev/null || return 1
  printf '%s\n' "$details" | awk -v mode="$2" -v id="$3" '
    /^Identifier=/     { ids++; ident=substr($0, 12) }
    /^TeamIdentifier=/ { teams++; team=substr($0, 16) }
    /^Signature=/      { sigs++; sig=substr($0, 11) }
    /^Signature size=/ { sizes++; if ($0 !~ /^Signature size=[1-9][0-9]*$/) exit 1 }
    /^[[:space:]]+(Identifier|TeamIdentifier|Signature)/ { exit 1 }
    /^Authority=/      { authorities++ }
    /^Executable=/     { executables++; executable=$0 }
    END {
      if (ids!=1 || teams!=1 || ident !~ /[^[:space:]]/ || ident ~ /[[:cntrl:]]/) exit 1
      if (id=="ai.flock.desktop" && (executables!=1 || executable !~ /\/Contents\/MacOS\/flock-desktop$/)) exit 1
      if (mode=="adhoc") {
        if (sigs!=1 || sig!="adhoc" || sizes || authorities || team!="not set") exit 1
        if (ident!=id) {
          suffix=ident
          if (id!="ai.flock.cli" || !sub(/^flock-/, "", suffix) ||
              length(suffix)<16 || length(suffix)>64 || suffix ~ /[^0-9a-f]/) exit 1
        }
      } else if (sigs || sizes>1 || ("team:" team)!=mode || ident!=id) exit 1
    }' || return 1
  if [ "$2" = adhoc ]; then
    codesign --verify --strict --deep --all-architectures "$1"
  else
    codesign --verify --strict --deep --all-architectures \
      "-R=anchor apple generic and identifier \"$3\" and certificate leaf[subject.OU] = \"${2#team:}\" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists" "$1"
  fi
}
verify_app() {
  for dir in "$1" "$1/Contents" "$1/Contents/MacOS"; do
    [ -d "$dir" ] && [ ! -L "$dir" ] || return 1
  done
  for exe in "$1/Contents/MacOS/flock-desktop" "$1/Contents/MacOS/flock"; do
    [ -f "$exe" ] && [ ! -L "$exe" ] && [ -x "$exe" ] || return 1
  done
  verify_code "$1" "$2" ai.flock.desktop &&
    verify_code "$1/Contents/MacOS/flock" "$2" ai.flock.cli
}
verify_new() {
  verify_app "$1" "$FLOCK_UPDATE_SIGNING" &&
    matches_digest "$1/Contents/MacOS/flock-desktop" "$FLOCK_UPDATE_APP_SHA256" &&
    matches_digest "$1/Contents/MacOS/flock" "$FLOCK_UPDATE_CLI_SHA256"
}
verify_swap() {
  valid_signing "$FLOCK_CURRENT_SIGNING" && valid_signing "$FLOCK_UPDATE_SIGNING" || return 1
  [ "$FLOCK_CURRENT_SIGNING" = adhoc ] || [ "$FLOCK_CURRENT_SIGNING" = "$FLOCK_UPDATE_SIGNING" ] || return 1
  if [ "$FLOCK_TARGET_SIGNING" = absent ]; then
    [ ! -e "$TARGET_APP" ] && [ ! -L "$TARGET_APP" ] || return 1
  else
    valid_signing "$FLOCK_TARGET_SIGNING" || return 1
    [ "$FLOCK_TARGET_SIGNING" = adhoc ] || [ "$FLOCK_TARGET_SIGNING" = "$FLOCK_UPDATE_SIGNING" ] || return 1
    verify_app "$TARGET_APP" "$FLOCK_TARGET_SIGNING" || return 1
  fi
  verify_new "$NEW_APP" || return 1
  if [ "$FLOCK_UPDATE_SIGNING" != adhoc ]; then
    spctl --assess --type execute "$NEW_APP"
    return $?
  fi
  # Do not follow links or strip unrelated attributes. Listing first
  # distinguishes an absent quarantine flag from an actual deletion error.
  find -P "$NEW_APP" ! -type l -exec sh -c '
    for item do
      attrs=$(xattr -s "$item") || exit 1
      if printf "%s\n" "$attrs" | grep -Fxq com.apple.quarantine; then
        xattr -d -s com.apple.quarantine "$item" || exit 1
      fi
    done
  ' sh {} +
}
staged_id=$(/usr/bin/stat -f '%d:%i' "$NEW_APP") || exit 1
if ! verify_swap; then
  log "Update verification failed. Installation unchanged."
  exit 1
fi

# mv can nest the source inside a directory that appeared after preflight.
# RENAME_EXCL (sys/stdio.h) checks for any existing entry in the rename itself.
rename_exclusive() {
  /usr/bin/osascript -l JavaScript -e '
    ObjC.bindFunction("renamex_np", ["int", ["char *", "char *", "int"]]);
    function run(paths) {
      if ($.renamex_np(paths[0], paths[1], 0x00000004) !== 0) {
        throw new Error("Exclusive application rename failed");
      }
    }' "$1" "$2"
}
move_exclusive() {
  [ ! -e "$2" ] && [ ! -L "$2" ] || return 1
  # Take the bundle out of its mutable source path and check its identity
  # before publishing it. Only mv into a fresh private directory.
  slot=$(mktemp -d "$SWAP_DIR/move.XXXXXXXX") || return 1
  held="$slot/bundle.app"
  mv "$1" "$held" || return 1
  if same_bundle "$held" "$3" && rename_exclusive "$held" "$2"; then
    return 0
  fi
  rename_exclusive "$held" "$1" || retained_app="$held"
  return 1
}
restore_files() {
  if move_exclusive "$OLD_APP" "$TARGET_APP" "$backup_id"; then
    log "Restored previous application."
    return 0
  fi
  log "Rollback failed. Could not restore $OLD_APP to $TARGET_APP."
  return 1
}
restore() {
  if [ "$FLOCK_TARGET_SIGNING" != absent ] && [ -d "$OLD_APP" ] && [ ! -L "$OLD_APP" ] && restore_files; then
    run_cli "$TARGET_APP/Contents/MacOS/flock" service restart ||
      log "Service restart failed after rollback (exit $?)."
    open "$TARGET_APP" || log "Could not reopen the restored application."
  fi
  exit 1
}
rollback_install() {
  if same_bundle "$TARGET_APP" "$staged_id" && move_exclusive "$TARGET_APP" "$NEW_APP" "$staged_id"; then
    restore
  fi
  log "Could not safely restore the previous installation."
  exit 1
}

# The destination may have changed during verification or quarantine cleanup.
# Verify the bundle actually moved aside before installing or running anything.
if [ "$FLOCK_TARGET_SIGNING" != absent ]; then
  backup_id=$(/usr/bin/stat -f '%d:%i' "$TARGET_APP") || exit 1
  if [ ! -d "$TARGET_APP" ] || [ -L "$TARGET_APP" ] || ! move_exclusive "$TARGET_APP" "$OLD_APP" "$backup_id"; then
    log "Unable to back up the current application."
    exit 1
  fi
  if ! verify_app "$OLD_APP" "$FLOCK_TARGET_SIGNING"; then
    log "Backup identity changed. Restoring without launching."
    restore_files
    exit 1
  fi
fi
if ! move_exclusive "$NEW_APP" "$TARGET_APP" "$staged_id"; then
  log "Failed to put the verified application in place."
  restore
fi

# The recursive quarantine pass and the renames can take time. Never run
# executables that changed since preflight, including after the rename.
if ! same_bundle "$TARGET_APP" "$staged_id" || ! verify_new "$TARGET_APP"; then
  log "Installed application verification failed. Attempting rollback."
  rollback_install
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
  if [ "$FLOCK_TARGET_SIGNING" = absent ]; then
    log "Launch failed. No previous installation to restore."
    exit 1
  fi
  log "Launch failed. Attempting rollback."
  rollback_install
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
