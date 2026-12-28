#!/usr/bin/env sh
set -eu

REPO="CC19990113/flock"
INSTALL_DIR="${FLOCK_INSTALL_DIR:-$HOME/.local/bin}"
VERSION="${FLOCK_VERSION:-latest}"

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"
  case "$os" in
    Darwin) os_part="apple-darwin" ;;
    Linux) os_part="unknown-linux-gnu" ;;
    *)
      echo "error: unsupported OS: $os" >&2
      exit 1
      ;;
  esac
  case "$arch" in
    arm64|aarch64) arch_part="aarch64" ;;
    x86_64|amd64) arch_part="x86_64" ;;
    *)
      echo "error: unsupported architecture: $arch" >&2
      exit 1
      ;;
  esac
  echo "${arch_part}-${os_part}"
}

resolve_version() {
  loc="$(curl -fsSI -o /dev/null -w '%{redirect_url}' "https://github.com/${REPO}/releases/latest")" || return $?
  tag="$(printf '%s' "$loc" | sed -n 's|.*/releases/tag/\([^/?#]*\).*|\1|p')"
  if [ -z "$tag" ]; then
    echo "error: failed to resolve latest Flock release version from GitHub" >&2
    exit 1
  fi
  printf '%s\n' "${tag#v}"
}

sha256_file() {
  # A pipeline would discard the digest tool's exit status on POSIX sh.
  if command -v sha256sum >/dev/null 2>&1; then
    output="$(sha256sum < "$1")" || return $?
  elif command -v shasum >/dev/null 2>&1; then
    output="$(shasum -a 256 < "$1")" || return $?
  else
    echo "error: neither sha256sum nor shasum found" >&2
    return 1
  fi
  printf '%s\n' "$output" | LC_ALL=C awk '
    NR != 1 || length($1) != 64 || $1 !~ /^[[:xdigit:]]+$/ { exit 1 }
    { print tolower($1) }'
}

cleanup() {
  status=$?
  trap - 0
  trap '' HUP INT TERM
  if [ -n "$stage" ]; then rm -rf "$stage" || :; fi
  rm -rf "$tmpdir" || :
  exit "$status"
}

main() {
  target="$(detect_target)"
  if [ "$VERSION" = latest ]; then
    ver="$(resolve_version)"
  else
    ver="${VERSION#v}"
  fi
  case "$ver" in
    ""|[!0-9]*|*[!0-9A-Za-z.+-]*) echo "error: invalid release version" >&2; exit 1 ;;
  esac
  archive="flock-v${ver}-${target}.tar.gz"
  base_url="${FLOCK_DOWNLOAD_BASE_URL:-https://github.com/${REPO}/releases/download/v${ver}}"
  base_url="${base_url%/}"

  tmpdir="$(mktemp -d)"
  stage=
  trap cleanup 0
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM

  echo "Downloading Flock CLI v${ver} (${target})..."
  curl -gfsSL --url "${base_url}/${archive}" -o "${tmpdir}/${archive}"

  sums_file="${tmpdir}/SHA256SUMS.txt"
  if ! curl -gfsSL --url "${base_url}/SHA256SUMS.txt" -o "$sums_file" 2>/dev/null; then
    curl -gfsSL --url "${base_url}/SHA256SUMS-cli.txt" -o "$sums_file"
  fi

  # Match the complete filename literally, including the text/binary marker.
  if ! expected="$(LC_ALL=C awk -v name="$archive" '
    length($0) < 67 || substr($0, 65, 2) !~ /^ [ *]$/ ||
      substr($0, 1, 64) !~ /^[[:xdigit:]]+$/ || /[[:cntrl:]]/ { bad = 1; exit }
    substr($0, 67) == name { digest = substr($0, 1, 64); count++ }
    END { if (bad || count != 1) exit 1; print tolower(digest) }
  ' "$sums_file")"; then
    echo "error: expected one valid SHA256 entry for ${archive}" >&2
    exit 1
  fi
  actual="$(sha256_file "${tmpdir}/${archive}")"
  if [ "$actual" != "$expected" ]; then
    echo "error: SHA256 mismatch for ${archive} (expected ${expected}, got ${actual})" >&2
    exit 1
  fi

  tar -xzf "${tmpdir}/${archive}" -C "$tmpdir" flock
  if [ -L "$tmpdir/flock" ] || [ ! -f "$tmpdir/flock" ] || [ ! -s "$tmpdir/flock" ]; then
    echo "error: expected a nonempty regular flock executable" >&2
    exit 1
  fi
  case "$INSTALL_DIR" in -*) INSTALL_DIR="./$INSTALL_DIR" ;; esac
  mkdir -p "$INSTALL_DIR"
  if [ -d "$INSTALL_DIR/flock" ]; then
    echo "error: install destination is a directory" >&2
    exit 1
  fi
  stage="$(mktemp -d "$INSTALL_DIR/.flock-install.XXXXXXXX")"
  install -m 755 "$tmpdir/flock" "$stage/flock"
  mv -f "$stage/flock" "$INSTALL_DIR/flock"

  echo "Installed Flock CLI v${ver} to ${INSTALL_DIR}/flock"
  case ":$PATH:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
      echo ""
      echo "Add ${INSTALL_DIR} to your PATH:"
      echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
      ;;
  esac
  echo ""
  echo "Next steps:"
  echo "  flock init       # Detect installed AI CLIs, wire Flock, start daemon"
  echo "  flock web        # Open the local Web Console in your browser"
}

main "$@"
