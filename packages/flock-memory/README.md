# @flock-hub/memory

Standalone Memory v2 Markdown Vault CLI and loopback-only HTTP sidecar for **Flock**.

Works completely standalone (no `flockd` required) or managed automatically by Flock Hub as an optional module.

## Install

```bash
npm install -g @flock-hub/memory
# or run without global install
npx @flock-hub/memory --help
```

The installer downloads one executable for Windows x64, macOS arm64 or x64, or Linux arm64 or x64 with glibc. It checks the file against the release SHA-256 manifest. The executable includes ONNX Runtime for local embeddings. Model files are separate.

On Windows, the executable also loads the system DirectML and DXCore libraries and the x64 Microsoft Visual C++ runtime. If startup fails with a missing `MSVCP140` or `VCRUNTIME140` DLL, install the x64 Microsoft Visual C++ Redistributable.

## Quick Start

```bash
flock-memory save --scope global --type project --id arch --title "Architecture" --content "Notes here"
flock-memory list
flock-memory context --max-tokens 1000
flock-memory consolidate --dry-run
flock-memory delete arch
```

## Sidecar Mode

```bash
flock-memory serve --port 0 --token <bearer-token> --flock-home ~/.config/flock
```

Binds strictly to `127.0.0.1:<port>`, emits a single readiness JSON line to stdout (`{"type":"ready","port":<port>,"version":"0.4.0-beta.7"}`), requires `Authorization: Bearer <token>` on every HTTP request, and exits cleanly when stdin closes (EOF) or on SIGTERM/SIGINT.

## Environment Variables

- `FLOCK_MEMORY_DOWNLOAD_BASE_URL` / `FLOCK_DOWNLOAD_BASE_URL` — Custom mirror URL for release assets and `SHA256SUMS.txt`.
- `FLOCK_ALLOW_LATEST_FALLBACK=1` — Explicitly allow a different GitHub release if the package tag is unavailable. Off by default; does not affect custom mirrors.
- `FLOCK_STRICT_POSTINSTALL=1` — Fail installation on download errors instead of retrying on first run.
- `FLOCK_MEMORY_SKIP_DOWNLOAD=1` / `FLOCK_SKIP_DOWNLOAD=1` — Skip binary download during `npm install`.
- `FLOCK_MEMORY_BINARY_PATH` — Run a specific local `flock-memory` binary instead of the downloaded one.
- `FLOCK_MODULE_TOKEN` — Bearer token for `flock-memory serve`.
