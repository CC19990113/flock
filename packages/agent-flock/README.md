# agent-flock

Standalone CLI & loopback-only Web Console for **Flock** — the autonomous multi-agent collaboration bus for coding agents.

## Install

```bash
npm install -g agent-flock
# or run without global install
npx agent-flock --help
```

This exposes both `flock` and `agent-flock` commands (handy on Linux where `/usr/bin/flock` already exists).

## Quick Start

```bash
flock init                          # Detect local AI CLIs, wire Flock, start daemon
flock web                           # Open the local Web Console in your browser
flock web --no-open                 # Headless/SSH server: print one-time login link
flock federation invite create      # Generate a 10-min one-time flock-invite:// code
flock federation connect <code>     # Pair bidirectionally with another machine
flock self-update                   # Update standalone CLI binary from GitHub Releases
```

## Environment Variables

- `FLOCK_DOWNLOAD_BASE_URL` — Custom mirror URL for downloading release archives and `SHA256SUMS.txt`.
- `FLOCK_SKIP_DOWNLOAD=1` — Skip binary download during `npm install`.
- `FLOCK_BINARY_PATH` — Run a specific local `flock` binary instead of the downloaded one.
