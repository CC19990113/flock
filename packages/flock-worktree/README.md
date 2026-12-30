# @flock-hub/worktree

Standalone Git worktree CLI with copy-on-write build artifacts (`APFS clonefile`, `Linux reflink`) and loopback HTTP sidecar mode for **Flock**.

## Install

```bash
npm install -g @flock-hub/worktree
# or run without global install
npx @flock-hub/worktree --help
```

Exposes both `wt` and `flock-worktree` commands.

## Quick Start

```bash
wt create --repo . --name feat-a
wt list
wt status feat-a
wt merge feat-a --target main --strategy ff
wt rm feat-a
wt gc --dry-run
```

## Environment Variables

- `FLOCK_WORKTREE_HOME` — Registry directory (defaults to `~/.config/flock-worktree`).
- `FLOCK_WORKTREE_DOWNLOAD_BASE_URL` / `FLOCK_DOWNLOAD_BASE_URL` — Custom mirror URL for release assets and `SHA256SUMS*.txt`.
- `FLOCK_ALLOW_LATEST_FALLBACK=1` — Explicitly allow a different GitHub release if the package tag is unavailable. Off by default; does not affect custom mirrors.
- `FLOCK_STRICT_POSTINSTALL=1` — Fail installation on download errors instead of retrying on first run.
- `FLOCK_SKIP_DOWNLOAD=1` — Skip binary download during `npm install`.
- `FLOCK_WORKTREE_BINARY_PATH` — Run a specific local `flock-worktree` binary instead of downloading.
