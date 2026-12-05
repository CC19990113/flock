# Flock

English | [简体中文](./README.zh-CN.md)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](./Cargo.toml)
[![Tauri v2](https://img.shields.io/badge/Desktop-Tauri%20v2-24C8DB.svg)](./apps/flock-desktop/src-tauri/tauri.conf.json)
[![Platforms](https://img.shields.io/badge/Platform-macOS%20Universal%20%7C%20Windows%20x64-lightgrey.svg)](https://github.com/CC19990113/flock/releases/latest)

**Flock** is a local-first, zero-interference **agent-to-agent communication bus and cross-harness SessionGraph**.

Instead of pulling agents into yet another chat aggregator shell, Flock lets **any coding agent** (Antigravity IDE, DeepSeek Harness Desktop, Claude Code, Codex CLI, OpenCode, or Gemini CLI) discover peer workspaces and past sessions through a unified index, then **autonomously invoke and collaborate with another agent** (`Existing` session resume or `New { cwd }` session) through a busy-aware delivery queue.

---

## Core Design Principles

### 1. Agent-Calls-Agent (Not Another Chat Wrapper)
- **Live Rooms are read-only observation consoles**: Watch multi-agent collaboration rooms, streaming deltas, hop guardrails, and delivery lifecycles in real time—with one-click **Open in App** (`open_in_harness`) to jump straight to a CLI terminal (`--resume` / `--session`) or activate a GUI harness app.
- **Autonomous Peer & Session Discovery**: Agents query `flock_roster`, `flock_list_sessions`, and the 9-operation `flock_sessiongraph` MCP tool to decide whether to continue an existing idle/busy session or spin up a fresh session in a target workspace (`cwd`).
- **Busy-Aware Idle Debounce Queue**: Rapid or concurrent messages to a busy session are queued, debounced (`debounce_ms`, default `2000ms`), and safely dispatched once the target session returns to `idle`—with exponential backoff retries and a global Kill Switch.

### 2. Zero-Interference Invariant
Flock manages **communication routing and read-only session indexing only**. It **never** reads, writes, or exposes APIs or flags to alter any harness's model, provider, proxy, API key, or preset:
- **Byte-for-byte safety guards** (`verify_json_zero_interference`, `verify_toml_zero_interference`, and fenced `# >>> flock-managed >>>` blocks in `cordis.patch.yml`) reject any unintended byte changes and support atomic rollback from `stash.json` + backups.
- Never modifies `~/.gemini/config/config.json` (Antigravity's own config) or signed third-party `.app` bundles.
- Never writes into `~/.dsh/sessiongraph/index.db`; Flock maintains its own isolated `~/.config/flock/sessiongraph.db`.

### 3. Local-First Security
- `flockd` binds exclusively to `127.0.0.1:47200` with strict `Host` & `Origin` validation (anti-CSRF / DNS-rebinding).
- Automatically generates a 64-char random Bearer token at `~/.config/flock/auth.token` (`0600` permissions on Unix), wired automatically across CLI, Desktop Console, and harness MCP configs.

---

## Supported Harnesses

| Harness | Integration Mode | Config / Target Path | CLI Resume / Open in App | SessionGraph Indexing |
| --- | --- | --- | --- | --- |
| **Antigravity IDE** | Plugin + MCP + Rules | `~/.gemini/config/plugins/flock/` | Activate app + copy `session_id` | Yes (`antigravity`) |
| **DeepSeek Harness (DSH)** | Cordis plugin + WebSocket | `~/.dsh/profiles/desktop/` (fenced `cordis.patch.yml`) | Activate app + copy `session_id` | Yes (`dsh`) |
| **Claude Code** | JSON MCP (`preserve_order`) | `~/.claude.json` + `~/.claude/settings.json` (`permissions.allow`) | Terminal `claude --resume <id>` | Yes (`claude`) |
| **Codex CLI** | TOML (`toml_edit`, preserves comments) | `~/.codex/config.toml` | Terminal `codex resume <id>` | Yes (`codex`) |
| **OpenCode** | JSON MCP (`preserve_order`) | `~/.config/opencode/opencode.json` | Terminal `opencode --session <id>` | — |
| **Gemini CLI** | JSON MCP (`preserve_order`) | `~/.gemini/settings.json` | Terminal `gemini --resume <id>` | — |

> **Pointer-only `flock_rooms` Graph**: Flock rooms index ONLY room titles and participating `(peer_id, session_id)` links (`session_link`) into `sessiongraph.db`—never duplicating message body content already stored by native harnesses. Full room messages stay in `flock.db` with FTS5 search.

---

## Downloads (macOS & Windows)

Prebuilt installers bundle both **Flock Desktop** and the **`flock` CLI + self-contained adapters**—no Rust or Node toolchain required.

Visit **[GitHub Releases](https://github.com/CC19990113/flock/releases/latest)** to download:

| Platform | Package | Notes |
| --- | --- | --- |
| **macOS Apple Silicon** (M-series, `arm64`) | `Flock_0.1.4_arm64.dmg` | Drag `Flock.app` to `/Applications`. Ad-hoc signed: on first launch, run `xattr -cr /Applications/Flock.app`. |
| **macOS Intel** (`x86_64`) | `Flock_0.1.4_x86_64.dmg` | Drag `Flock.app` to `/Applications`. Ad-hoc signed: on first launch, run `xattr -cr /Applications/Flock.app`. |
| **Windows x64** (NSIS Installer) | `Flock_0.1.4_x64-setup.exe` | Recommended Windows installer; resolves paths under `%USERPROFILE%` (`C:\Users\<user>\.config\flock`). |
| **Windows x64** (MSI Installer) | `Flock_0.1.4_x64_en-US.msi` | Enterprise MSI package. |
| **Windows x64** (Standalone CLI) | `flock.exe` | Standalone CLI & `flockd` daemon binary. |

Verify checksums with `SHA256SUMS.txt` attached to each release.

---

## Architecture

```mermaid
flowchart LR
  subgraph Harnesses["Local AI Harnesses"]
    AG["Antigravity IDE\n(MCP / Plugin)"]
    DSH["DSH Desktop\n(Cordis WS)"]
    CLI["Claude / Codex /\nOpenCode / Gemini CLI"]
  end

  subgraph Hub["flockd (127.0.0.1:47200)"]
    MCP["/mcp Streamable HTTP\n& REST / WS Bus"]
    Q["Busy-Aware Idle\nDebounce Queue"]
    Run["CliRunner\n(Zero-Interference)"]
    Store[("flock.db\nSQLite WAL + FTS5")]
    SG[("sessiongraph.db\nBigram + BM25")]
  end

  UI["Flock Desktop\n(Tauri v2 Read-Only Console)"]

  AG <--> MCP
  DSH <--> MCP
  MCP --> Q
  Q --> Run --> CLI
  Q <--> Store
  MCP <--> SG
  UI <--> MCP
```

### Workspace Layout

- [`crates/flock-core`](./crates/flock-core) — Domain DTOs, `PeerProfile`, `SessionStrategy`, error types, and cross-platform path helpers (`FLOCK_HOME`, `FLOCK_ADDR`, `DSH_HOME`, `GEMINI_HOME`, `USERPROFILE`).
- [`crates/flock-store`](./crates/flock-store) — SQLite WAL + FTS5 persistence (`flock.db`), `peers.toml` sync, and startup recovery.
- [`crates/flock-sessiongraph`](./crates/flock-sessiongraph) — Pure-Rust multi-source scanner (`dsh`, `codex`, `antigravity`, `claude`, `flock_rooms`), Chinese bigram + BM25 search, and 9-operation query engine (`search`, `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`).
- [`crates/flock-installer`](./crates/flock-installer) — Declarative 6-harness registry, `detect`, `apply` / `rollback` with JSON/TOML/YAML zero-interference guards, `stash.json`, and `doctor`.
- [`crates/flock-hub`](./crates/flock-hub) — Axum HTTP/WS server, Streamable HTTP `/mcp` server (`flock_roster`, `flock_list_sessions`, `flock_sessiongraph`, `flock_send`, `flock_room_history`, `flock_report_status`), Busy-Aware Queue, and headless `CliRunner`.
- [`crates/flock-cli`](./crates/flock-cli) — `flock` CLI & `flockd` daemon runner (`service` LaunchAgent management on macOS).
- [`adapters/`](./adapters) — `antigravity-flock` plugin & `dsh-plugin-flock` Cordis WebSocket adapter.
- [`apps/flock-desktop`](./apps/flock-desktop) — Tauri v2 + React + TypeScript desktop console (Live Rooms, Cross-Harness History, Roster, Harnesses, Activity, Settings; EN / 简体中文, Light / Dark / System).

---

## CLI Quick Start

```bash
# 1. Start the local daemon (127.0.0.1:47200)
flock daemon

# Or install/manage as a macOS LaunchAgent
flock service install
flock service status

# 2. Detect installed harnesses & preview Zero-Interference changes
flock detect
flock apply all --dry-run

# 3. Apply integrations & run diagnostics
flock apply all
flock doctor

# 4. Query cross-harness history or send a test message
flock sessiongraph search "auth token"
flock send --to claude --new --cwd /path/to/repo "Review the latest diff"

# 5. Emergency Kill Switch
flock pause
flock resume
```

---

## Building from Source

### Prerequisites
- Rust stable toolchain (`cargo` / `rustc`)
- Node.js 22+ & `pnpm` 10+

### Run Tests
```bash
cargo test --workspace
cd apps/flock-desktop/src-tauri && cargo test
cd ../../adapters/dsh-plugin-flock && pnpm install && pnpm build && pnpm test
cd ../../apps/flock-desktop && pnpm install && pnpm build
```

### Package macOS `.dmg` (Apple Silicon / Intel)
```bash
./scripts/package-macos-app.sh --target arm64
./scripts/package-macos-app.sh --target x86_64
# Outputs:
#   dist/Flock_0.1.4_arm64.dmg
#   dist/Flock_0.1.4_x86_64.dmg
```

### Package Windows `.exe` / `.msi`
Windows installers are built natively on `windows-latest` via [`.github/workflows/build-windows.yml`](./.github/workflows/build-windows.yml) (`tauri.windows.bundle.conf.json`), or locally on Windows:
```powershell
cd adapters/dsh-plugin-flock; pnpm install; pnpm build; cd ../..
cargo build --release -p flock-cli
# Stage target/release/flock.exe & adapters/ into apps/flock-desktop/src-tauri/win-resources/
cd apps/flock-desktop; pnpm install; pnpm tauri build --config src-tauri/tauri.windows.bundle.conf.json --bundles nsis,msi
```

---

## License

[MIT](./LICENSE)
