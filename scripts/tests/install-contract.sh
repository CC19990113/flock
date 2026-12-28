#!/usr/bin/env bash
set -euo pipefail
unset CDPATH
script="$(cd "$(dirname "$0")/.." && pwd)/install.sh"
root="$(mktemp -d)"
trap 'rm -rf "$root"' EXIT
bin="$root/bin"
dest="$root/installed [cli] *"
mkdir -p "$bin" "$root/tmp dir" "$dest"
for tool in awk sed tr rm mkdir mktemp install tar gzip cat cp; do
  ln -s "$(command -v "$tool")" "$bin/$tool"
done
cat > "$bin/uname" <<'SH'
#!/bin/sh
case "$1" in -s) echo "$OS" ;; -m) echo "$ARCH" ;; esac
SH
cat > "$bin/curl" <<'SH'
#!/bin/sh
set -eu
for arg in "$@"; do
  case "$arg" in
    */releases/latest)
      printf '/releases/tag/v1.0.0-beta.1+test'
      if [ "$CASE" = latest-error ]; then exit 22; fi
      exit 0 ;;
    local/*) url=$arg ;;
  esac
done
while [ "$1" != -o ]; do shift; done
case "$url" in
  "local/$NAME")
    case "$CASE" in
      download-error) exit 22 ;;
      signal-*) kill -"${CASE#signal-}" "$PPID"; exit 0 ;;
    esac
    cp "$ROOT/archive" "$2" ;;
  local/SHA256SUMS.txt)
    if [ "$CASE" = fallback ]; then exit 22; fi
    cp "$ROOT/list" "$2" ;;
  local/SHA256SUMS-cli.txt)
    [ "$CASE" = fallback ] && cp "$ROOT/list" "$2" ;;
  *) exit 9 ;;
esac
SH
cat > "$bin/mv" <<'SH'
#!/bin/sh
if [ "$CASE" = move-error ]; then exit 27; fi
exec /bin/mv "$@"
SH
chmod +x "$bin/curl" "$bin/uname" "$bin/mv"
count=0
run_case() {
  local scenario=$1 expected=$2 os=${3:-Darwin} arch=${4:-arm64} target=${5:-aarch64-apple-darwin}
  local version=1.0.0-beta.1+test tool=sha256sum status=0
  local name="flock-v${version}-${target}.tar.gz"
  rm -rf "$dest/flock" "$root/flock" "$bin/sha256sum" "$bin/shasum"
  echo previous > "$dest/flock"
  echo payload > "$root/flock"
  case "$scenario" in
    empty) : > "$root/flock" ;;
    linked) rm "$root/flock"; ln -s "$dest/flock" "$root/flock" ;;
    directory) rm "$dest/flock"; mkdir "$dest/flock" ;;
    latest-error|fallback) version=latest ;;
    bad-version) version='1.0[0]' ;;
    shasum|shasum-error) tool=shasum ;;
  esac
  COPYFILE_DISABLE=1 tar -czf "$root/archive" -C "$root" flock
  local sum
  sum="$(python3 -B -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$root/archive")"
  printf '%s  %s\n' "$sum" "$name" > "$root/list"
  case "$scenario" in
    duplicate) printf '%s *%s\n' "$sum" "$name" >> "$root/list" ;;
    suffix) printf '%s  %s copy\n' "$sum" "$name" > "$root/list" ;;
    malformed) printf 'short  %s\n' "$name" > "$root/list" ;;
    mismatch) sum="$(python3 -B -c 'import hashlib; print(hashlib.sha256(b"changed").hexdigest())')" ;;
    crlf) printf '%s  %s\r\n' "$sum" "$name" > "$root/list" ;;
    invalid-duplicate) printf 'short  %s\n' "$name" >> "$root/list" ;;
    shasum) printf '%s *%s\n' "$sum" "$name" > "$root/list" ;;
  esac
  if [[ "$scenario" != missing ]]; then
    cat > "$bin/$tool" <<'SH'
#!/bin/sh
if [ "${0##*/}" = shasum ]; then [ "$*" = "-a 256" ] || exit 9; fi
printf '%s  -\n' "$SUM"
case "$CASE" in hash-error|shasum-error) exit 7 ;; esac
SH
    chmod +x "$bin/$tool"
  fi
  env -i PATH="$bin" HOME="$root" TMPDIR="$root/tmp dir" ROOT="$root" CASE="$scenario" \
    OS="$os" ARCH="$arch" NAME="$name" SUM="$sum" FLOCK_INSTALL_DIR="$dest" \
    FLOCK_VERSION="$version" FLOCK_DOWNLOAD_BASE_URL=local/ \
    "$shell" "$script" > "$root/log" 2>&1 || status=$?
  if [[ "$status" != "$expected" ]]; then
    echo "$shell $scenario returned $status, expected $expected" >&2
    cat "$root/log" >&2
    exit 1
  fi
  if (( status == 0 )); then
    [[ -x "$dest/flock" && $(cat "$dest/flock") == payload ]]
  elif [[ "$scenario" == directory ]]; then
    [[ -d "$dest/flock" && ! -e "$dest/flock/flock.new" ]]
  else
    [[ $(cat "$dest/flock") == previous ]]
  fi
  [[ -z $(ls -A "$root/tmp dir") && $(ls -A "$dest") == flock ]]
  count=$((count + 1))
}
shells=(/bin/sh)
if command -v dash >/dev/null; then shells+=("$(command -v dash)"); fi
for shell in "${shells[@]}"; do
  run_case normal 0
  run_case hash-error 7
  run_case shasum-error 7
  run_case shasum 0 Linux amd64 x86_64-unknown-linux-gnu
  run_case fallback 0 Linux aarch64 aarch64-unknown-linux-gnu
  run_case normal 0 Darwin x86_64 x86_64-apple-darwin
  run_case latest-error 22
  run_case download-error 22
  run_case signal-TERM 143
  run_case signal-HUP 129
  run_case signal-INT 130
  run_case move-error 27
  run_case unsupported 1 Other
  run_case unsupported 1 Darwin i386
  for scenario in missing duplicate invalid-duplicate crlf suffix malformed mismatch bad-version empty linked directory; do
    run_case "$scenario" 1
  done
done
echo "install-contract: $count passed (${shells[*]})"
