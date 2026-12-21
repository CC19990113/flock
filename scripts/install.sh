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
  if [ "$VERSION" != "latest" ]; then
    echo "${VERSION#v}"
    return
  fi
  loc="$(curl -fsSI -o /dev/null -w '%{redirect_url}' "https://github.com/${REPO}/releases/latest" || true)"
  tag="$(printf '%s' "$loc" | sed -n 's|.*/releases/tag/\([^/?#]*\).*|\1|p')"
  if [ -z "$tag" ]; then
    echo "error: failed to resolve latest Flock release version from GitHub" >&2
    exit 1
  fi
  echo "${tag#v}"
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    echo "error: neither sha256sum nor shasum found" >&2
    exit 1
  fi
}

main() {
  target="$(detect_target)"
  ver="$(resolve_version)"
  archive="flock-v${ver}-${target}.tar.gz"
  base_url="${FLOCK_DOWNLOAD_BASE_URL:-https://github.com/${REPO}/releases/download/v${ver}}"
  base_url="${base_url%/}"

  tmpdir="$(mktemp -d)"
  trap 'rm -rf "$tmpdir"' EXIT

  echo "Downloading Flock CLI v${ver} (${target})..."
  curl -fsSL "${base_url}/${archive}" -o "${tmpdir}/${archive}"

  sums_file="${tmpdir}/SHA256SUMS.txt"
  if ! curl -fsSL "${base_url}/SHA256SUMS.txt" -o "$sums_file" 2>/dev/null; then
    curl -fsSL "${base_url}/SHA256SUMS-cli.txt" -o "$sums_file"
  fi

  expected="$(awk -v name="$archive" '$2 == name || $2 == "*" name { print tolower($1); exit }' "$sums_file")"
  if [ -z "$expected" ]; then
    echo "error: SHA256 entry for ${archive} not found in checksum file" >&2
    exit 1
  fi
  actual="$(sha256_file "${tmpdir}/${archive}" | tr '[:upper:]' '[:lower:]')"
  if [ "$actual" != "$expected" ]; then
    echo "error: SHA256 mismatch for ${archive} (expected ${expected}, got ${actual})" >&2
    exit 1
  fi

  tar -xzf "${tmpdir}/${archive}" -C "$tmpdir" flock
  mkdir -p "$INSTALL_DIR"
  install -m 755 "${tmpdir}/flock" "${INSTALL_DIR}/flock.new"
  mv "${INSTALL_DIR}/flock.new" "${INSTALL_DIR}/flock"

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
