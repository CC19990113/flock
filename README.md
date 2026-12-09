# Flock

English | [简体中文](./README.zh-CN.md)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](./Cargo.toml)
[![Tauri v2](https://img.shields.io/badge/Desktop-Tauri%20v2-24C8DB.svg)](./apps/flock-desktop/src-tauri/tauri.conf.json)
[![Platforms](https://img.shields.io/badge/Platform-macOS%20arm64%2Fx64%20%7C%20Windows%20x64-lightgrey.svg)](https://github.com/CC19990113/flock/releases/latest)

**Flock** is a local-first, zero-interference **agent-to-agent communication bus, unified MCP/Skills hub, and cross-harness SessionGraph**.

Instead of pulling agents into yet another chat aggregator shell, Flock lets coding agents discover peer workspaces and past sessions through a unified index, then **autonomously invoke and collaborate with another agent** (`Existing` session resume or `New { cwd }` session) through a busy-aware delivery queue.

**`v0.2.0`** introduces Flock's **decoupled standalone adapter architecture**: core crates are completely harness-agnostic, while each harness lives in an isolated `crates/flock-adapter-*` crate (`flock-adapter-antigravity`, `flock-adapter-dsh`, `flock-adapter-codex` for ChatGPT / Codex CLI, `flock-adapter-claude` for Claude.app + Claude Code CLI, and `flock-adapter-grok` for Grok Build / formerly Cursor, with additional harnesses added cleanly one by one).

---

## Core Design Principles

### 1. Agent-Calls-Agent (Not Another Chat Wrapper)
- **Live Rooms are read-only observation consoles**: Watch multi-agent collaboration rooms, real-time streaming deltas (`text`, `thinking`, `tool_call`, `tool_result`, `status`), collapsible work-record timelines, hop guardrails, and delivery lifecycles—with one-click **Open in App** (`open_in_harness`) across macOS and Windows.
- **Autonomous Peer & Session Discovery**: Agents query `flock_roster`, `flock_list_sessions`, and the 9-operation `flock_sessiongraph` MCP tool to decide whether to continue an existing session or spin up a fresh session in a target workspace (`cwd`).
- **Busy-Aware Idle Debounce Queue**: Rapid or concurrent messages to a busy session are queued, debounced (`debounce_ms`, default `2000ms`), and safely dispatched once the target session returns to `idle`—with exponential backoff retries and a global Kill Switch.

### 2. Decoupled Standalone Adapter Architecture (`v0.2.0`)
Flock's core hub, installer, SessionGraph, and asset engine depend only on five clean trait boundaries—zero harness-specific branching in core:
- **`HarnessRuntimeAdapter`** (`flock-core`) — session discovery, message dispatch, liveness tracking, and adapter-scoped HTTP/hook routes.
- **`WsAdapterTransport`** (`flock-core`, backed by generic `WsAdapterBus` in `flock-hub`) — WebSocket session tracking, fail-fast RPC routing, and ping/pong keepalive.
- **`HarnessInstallerAdapter`** (`flock-installer`) — harness detection, zero-interference installation, atomic rollback, and `doctor` diagnostics.
- **`SessionSourceScanner`** (`flock-sessiongraph`) — incremental read-only history indexing and on-demand work-record extraction.
- **`HarnessAssetProvider`** (`flock-assets`) — harness MCP/Skill discovery, adoption, syncing, and rollback.

### 3. Strict Zero-Interference Invariant
Flock manages **communication routing, read-only session indexing, and opt-in MCP/Skill sync only**. It **never** reads, writes, or exposes APIs or flags to alter any harness's model, provider, proxy, API key, or preset:
- Never modifies `~/.gemini/config/config.json` (Antigravity's own config) or signed third-party `.app` bundles.
- Never writes into `~/.dsh/sessiongraph/index.db` (Flock maintains its own isolated `~/.config/flock/sessiongraph.db`) or `cordis.yml`.
- Never touches Grok Build / Cursor `auth.json`, `cli-config.json`, `acp-sessions/`, `chats/`, `state.vscdb`, or model/provider settings.
- Never writes Flock symlinks into `~/.agents/skills/`.
- Enforces byte-for-byte safety guards, fenced `# >>> flock-managed >>>` blocks in `cordis.patch.yml`, and atomic rollback via backups and `stash.json` / `assets-stash.json`.

### 4. Local-First Security
- `flockd` binds exclusively to `127.0.0.1:47200` with strict `Host` & `Origin` validation (anti-CSRF / DNS-rebinding).
- Automatically generates a 64-char random Bearer token at `~/.config/flock/auth.token` (`0600` permissions on Unix), wired automatically across CLI, Desktop Console, and harness configs.
- Sensitive asset files (`mcp-library.json`, `assets-stash.json`) are atomically written with `0600` permissions on Unix, and secret values/query tokens are masked in scan and API outputs.

---

## What's New in `v0.2.0`

- **Unified MCP Gateway & Cross-Harness Skills Management**:
  - Three flat MCP gateway tools (`flock_mcp_list`, `flock_mcp_schema`, `flock_mcp_call`) proxy `stdio`, Streamable HTTP, and SSE downstream servers with on-demand startup, schema caching, and per-peer access control.
  - **Per-Server `keep_alive` Policy**: Defaults to `false` (reaps idle connections after `idle_timeout_secs`, default `600s`). Primarily useful for `stdio` servers to avoid cold-start subprocess spawns and preserve in-process state (e.g., browser debugging sessions); `HTTP`/`SSE` upstreams run externally, so reconnecting after idle is near-instant.
  - **Reversible External Asset Takeover**: Discover and adopt MCP servers and Skills from external tools (Windsurf, Claude Desktop, VS Code, Magpie, `~/.agents/skills`, linked skill libraries, and custom `asset-sources.json`, plus Cursor fallback when `grok` is not registered—suppressed automatically when `GrokAssetProvider` manages `~/.cursor/mcp.json` and `~/.cursor/skills/` natively) with dry-run diffs, conflict comparison, and exact one-click rollback.
  - **Host-Bound Non-Portable Filtering**: Automatically filters host-locked OAuth MCP entries, host-internal binaries/relative paths, hidden `.system` entries, and directories without `SKILL.md` so only portable assets are synced across harnesses.
- **6-Source SessionGraph & On-Demand Work Records**:
  - Pure-Rust incremental indexing across `dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, and pointer-only `flock_rooms` with Chinese bigram + BM25 search and the 9-operation `flock_sessiongraph` tool (`search`, `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`).
  - On-demand work-record inspection (`GET /api/v1/rooms/{id}/messages/{message_id}/work-record`) reads thinking traces and tool calls directly from source session logs without bloating `flock.db`.
- **Flock Desktop Overhaul**:
  - **3 UI Styles × Light/Dark (6 full themes)** + System mode: `Instrument`, `Graphite` (default), and `Ledger`.
  - **Unified `48px` Topbar** with collapsible navigation (`⌘B` / `Ctrl+B`), animated tab transitions, and first-run 6-source SessionGraph constellation wizard (`dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, `flock_rooms`).
  - **Real-Time Streaming & Collapsible Work-Record Timelines**, dedicated `MCP` and `Skills` views (including `grok` native asset management & `~/.cursor/mcp.json` restart notice), cross-platform macOS/Windows `open_in_harness` (covering `Grok Build.app` / `Cursor.app` and `agent --resume`), and full English / 简体中文 i18n.

---

## Supported Harnesses

| Harness | Adapter Crate | Integration Mode | Capabilities & Open in App | SessionGraph Indexing |
| --- | --- | --- | --- | --- |
| **Antigravity** | [`flock-adapter-antigravity`](./crates/flock-adapter-antigravity) | Official plugin (`~/.gemini/config/plugins/flock/`), `hooks.json` (`SessionStart` / `PreInvocation` / `Stop`) lifecycle sync, native MCP background tool `flock_wait_inbox` | **Dual-mode**: Desktop App + `agy` CLI (`app_first` / `app_only` / `cli_only`); activates App or resumes via `agy --resume` | Yes (`antigravity`), read-only `conversation_summaries.db` & transcripts across all 3 data dirs (`antigravity`, `antigravity-cli`, `antigravity-ide`) |
| **DeepSeek Harness Desktop (DSH)** | [`flock-adapter-dsh`](./crates/flock-adapter-dsh) | Hardened Cordis plugin (`~/.dsh/profiles/desktop/`, fenced `cordis.patch.yml`) + generic `WsAdapterBus` | **GUI App**: activates DeepSeek Harness (`dsh://open` / App focus) + copies `session_id` | Yes (`dsh`), read-only multi-frame zstd (`session.v<N>.jsonl.zstd` & legacy `session.jsonl.zstd`) |
| **ChatGPT (Codex CLI)** | [`flock-adapter-codex`](./crates/flock-adapter-codex) | `toml_edit` zero-interference `[mcp_servers.flock]` + `default_tools_approval_mode = "approve"` in `~/.codex/config.toml` (auto-discovers `ChatGPT.app`'s bundled `codex-cli`, `Codex.app`, `$PATH`, & Windows MSIX) | **Dual-mode detection (`ChatGPT.app` + `codex` CLI)**: outbound calls work inside `ChatGPT.app`; **Open in App** opens `codex://threads/<id>` or `codex resume` in Terminal; inbound calls dispatch via `codex exec` / `resume` sharing `~/.codex/sessions/` | Yes (`chatgpt`), read-only incremental rollout logs (`sessions/` & `archived_sessions/` `.jsonl`/`.jsonl.zst`, plus WSL on Windows), `session_index.jsonl`, and work-record extraction |
| **Claude (App + Code CLI)** | [`flock-adapter-claude`](./crates/flock-adapter-claude) | Zero-interference JSON patching across `~/.claude.json` (HTTP), `claude_desktop_config.json` (stdio bridge `<flock_home>/bin/flock-mcp-bridge.mjs --peer claude`), and `~/.claude/settings.json` (`permissions.allow` for the 9 `mcp__flock__*` tools; leaves `env`/model/provider/keys untouched) | **Dual-mode (`Claude.app` + `claude` CLI, `app_first`)**: outbound calls work via MCP in both `Claude.app` & `claude` CLI; **Open in App** opens `claude://resume?session=<id>` / `open -a Claude.app` or `claude --resume` in Terminal; inbound calls dispatch via headless `claude -p --output-format stream-json --verbose --include-partial-messages` sharing `~/.claude/projects/` | Yes (`claude`), read-only incremental `~/.claude/projects/**/*.jsonl` (plus WSL `.claude/projects` on Windows) and on-demand work-record extraction |
| **Grok Build (formerly Cursor)** | [`flock-adapter-grok`](./crates/flock-adapter-grok) | Zero-interference JSON patching of `mcpServers.flock` (`{"type": "http", "url": "..."}`) in shared `~/.cursor/mcp.json` + native `~/.cursor/skills/` management (suppressing `external:cursor` duplicate probe); auto-discovers `Grok Build.app` / `Cursor.app` (`com.todesktop.230313mzl4w4u92`), `agent` / `cursor-agent` / `grok-build agent` CLI, & Windows `.exe`/`.cmd` shims | **Dual-mode (`Grok Build.app` / `Cursor.app` + `agent` CLI, `app_first`)**: outbound calls work via shared `~/.cursor/mcp.json` in both App and CLI; **Open in App** launches `Grok Build.app` / `Cursor.app` or `agent --resume` in Terminal; inbound calls dispatch via headless `agent -p --output-format stream-json --stream-partial-output --approve-mcps --trust` (`app_only` inbound defers cleanly because `cursor://` deeplinks only prefill) | Yes (`grok`), primary CLI JSONL `~/.cursor/projects/*/agent-transcripts/` + secondary strictly read-only GUI `state.vscdb` (`workspaceStorage`/`globalStorage`), deduplicated against JSONL, plus on-demand work-record extraction |

> **Note on ChatGPT (Codex CLI) Capabilities**:
> - **Naming & Paths**: OpenAI rebranded the desktop app to `ChatGPT.app` (`CFBundleIdentifier = com.openai.codex`), while its bundled CLI (`codex`), config (`~/.codex/config.toml`), sessions (`~/.codex/sessions/`), and skills (`~/.codex/skills/`) remain under `codex` paths. Flock aligns user-facing names, `peer_id` (`chatgpt`), and SessionGraph source (`chatgpt`) to **ChatGPT** while retaining `codex` aliases.
> - **Outbound vs. Inbound Boundary**: `ChatGPT.app` communicates with its internal `app-server` over a private anonymous stdio pipe and does not expose an external GUI prompt-injection socket. Therefore:
>   - **Outbound (ChatGPT.app → Others)**: works directly inside `ChatGPT.app` without approval prompts (`default_tools_approval_mode = "approve"`).
>   - **Open in App**: jumps into `ChatGPT.app` via `codex://threads/<session_id>` (in `app_first` / `app_only`) or launches `codex resume` in Terminal (`cli_only`).
>   - **Inbound (Others → ChatGPT)**: dispatches via the bundled `codex` CLI (`codex exec` / `resume`), sharing `~/.codex/sessions/` and `config.toml` (`app_only` returns a clear unsupported notice rather than hijacking the GUI).

> **Note on Claude (Claude.app + Claude Code CLI) Capabilities**:
> - **Dual-Config & Zero-Interference**: `Claude.app` reads `mcpServers.flock` from `claude_desktop_config.json` (backed by a self-provisioned stdio bridge `<flock_home>/bin/flock-mcp-bridge.mjs --peer claude`), while `claude` CLI uses `~/.claude.json` (Streamable HTTP) and `~/.claude/settings.json` (`permissions.allow` pre-authorizing the 9 `mcp__flock__*` tools). User `env` (custom providers/API keys), `model`, `theme`, `enabledPlugins`, and credentials (`~/.claude/security`, `.credentials.json`, Claude Desktop storage) are never read or altered.
> - **Outbound vs. Inbound Boundary**: `Claude.app` has no external window prompt-injection protocol (`AppOnly` reports unsupported rather than hijacking the GUI). Therefore:
>   - **Outbound (`Claude.app` / `claude` CLI → Others)**: works directly via MCP without approval prompts.
>   - **Open in App**: jumps into `Claude.app` via `claude://resume?session=<id>` or `open -a Claude.app` (in `app_first` / `app_only`) or launches `claude --resume` in Terminal (`cli_only` / fallback).
>   - **Inbound (Others → Claude)**: dispatches via headless `claude -p --allowedTools <9 mcp__flock__* + Read,Glob,Grep> --output-format stream-json --verbose --include-partial-messages` (passing zero model/provider/key flags), sharing `~/.claude/projects/` sessions with `Claude.app`.

> **Note on Grok Build (formerly Cursor) Capabilities**:
> - **App, CLI, & Shared Config**: Cursor's desktop bundle is rebranding to `Grok Build.app` (formerly `Cursor.app`, bundle ID `com.todesktop.230313mzl4w4u92`), while both App and CLI (`agent` / `cursor-agent` / `grok-build agent`) continue sharing `~/.cursor/mcp.json` and `~/.cursor/skills/`. Flock assigns canonical peer & SessionGraph ID `grok` (retaining `grok_build`, `cursor`, `cursor_agent`, and `agent` aliases) and registers `GrokAssetProvider` so the `external:cursor` duplicate probe is automatically suppressed.
> - **Zero-Interference Boundary**: Flock manages ONLY `mcpServers.flock` (`{"type": "http", "url": "..."}`) in `~/.cursor/mcp.json` and portable user skills in `~/.cursor/skills/` (skipping built-in `skills-cursor/`, hidden entries, and non-`SKILL.md` directories). It **never** touches `auth.json`, `cli-config.json`, `acp-sessions/`, `chats/`, `state.vscdb`, `~/.grok/{managed_config.toml,requirements.toml,trace-credentials.json}`, signed `.app` bundles, or model/provider settings.
> - **Sessions & WorkRecord**: Scans two tiers — primary CLI JSONL under `~/.cursor/projects/*/agent-transcripts/` (resolving `cwd` via `repo.json`, `acp-sessions/*/meta.json`, or project slug) and secondary strictly read-only (`SQLITE_OPEN_READ_ONLY`) GUI `state.vscdb` under `Cursor/User/workspaceStorage` and `Cursor/User/globalStorage`, deduplicated against JSONL with on-demand work-record extraction.
> - **Outbound vs. Inbound Boundary**:
>   - **Outbound (`Grok Build.app` / `Cursor.app` / `agent` CLI → Others)**: works directly via the shared `~/.cursor/mcp.json` in both App and CLI.
>   - **Open in App**: `app_first` / `app_only` launches `Grok Build.app` (falling back to `Cursor.app`), while `cli_only` (or missing-app fallback in `app_first`) opens Terminal with `agent --resume` (or `grok-build agent --resume`).
>   - **Inbound (Others → Grok Build)**: dispatches via headless `agent -p --output-format stream-json --stream-partial-output --approve-mcps --trust` (passing zero model/provider/key flags); `app_only` inbound defers cleanly with an explicit explanation because `cursor://` deeplinks only prefill prompts without auto-submit or output streaming.

> **Roadmap for Additional Harnesses**: Legacy tightly coupled CLI integrations were intentionally removed from core in `v0.2.0`. Additional harnesses (such as OpenCode, Gemini CLI, etc.) are added cleanly one by one as standalone `crates/flock-adapter-*` crates implementing the decoupled trait boundaries.

> **Pointer-only `flock_rooms` Graph**: Flock rooms index ONLY room titles and participating `(peer_id, session_id)` links (`session_link`) into `sessiongraph.db`—never duplicating message body content already stored by native harnesses. Full room messages stay in `flock.db` with FTS5 search.

---

## Downloads (macOS & Windows)

Prebuilt installers for **`v0.2.0`** bundle both **Flock Desktop** and the **`flock` CLI + self-contained adapters**—no Rust or Node toolchain required.

Visit **[GitHub Releases](https://github.com/CC19990113/flock/releases/latest)** to download:

| Platform | Package | Notes |
| --- | --- | --- |
| **macOS Apple Silicon** (M-series, `arm64`) | `Flock_0.2.0_arm64.dmg` | Drag `Flock.app` to `/Applications`. Ad-hoc signed: on first launch, run `xattr -cr /Applications/Flock.app`. |
| **macOS Intel** (`x86_64`) | `Flock_0.2.0_x86_64.dmg` | Drag `Flock.app` to `/Applications`. Ad-hoc signed: on first launch, run `xattr -cr /Applications/Flock.app`. |
| **Windows x64** (NSIS Installer) | `Flock_0.2.0_x64-setup.exe` | Recommended Windows installer; resolves paths under `%USERPROFILE%` (`C:\Users\<user>\.config\flock`). |
| **Windows x64** (MSI Installer) | `Flock_0.2.0_x64_en-US.msi` | Enterprise MSI package. |
| **Windows x64** (Standalone CLI) | `flock.exe` | Standalone CLI & `flockd` daemon binary. |

Verify checksums with `SHA256SUMS.txt` attached to each release.

---

## Architecture

```mermaid
flowchart LR
  subgraph Harnesses["Local AI Harnesses"]
    AG["Antigravity\n(App + agy CLI / hooks.json)"]
    DSH["DSH Desktop\n(Hardened Cordis WS Plugin)"]
    GPT["ChatGPT\n(ChatGPT.app + codex CLI)"]
    CL["Claude\n(Claude.app + claude CLI)"]
    GR["Grok Build\n(Grok Build.app / Cursor + agent CLI)"]
  end

  subgraph Adapters["Standalone Adapter Crates"]
    AGA["flock-adapter-antigravity"]
    DSHA["flock-adapter-dsh"]
    GPTA["flock-adapter-codex"]
    CLA["flock-adapter-claude"]
    GRA["flock-adapter-grok"]
    NEXT["Future flock-adapter-*"]
  end

  subgraph Hub["flockd Core (127.0.0.1:47200)"]
    MCP["/mcp Streamable HTTP\n& REST / WsAdapterBus"]
    Q["Busy-Aware Idle\nDebounce Queue"]
    GW["Unified MCP Gateway\n& Skills Engine"]
    Store[("flock.db\nSQLite WAL + FTS5")]
    SG[("sessiongraph.db\n6-Source Bigram + BM25")]
  end

  UI["Flock Desktop\n(Tauri v2 · 3 Styles × 6 Themes)"]

  AG <--> AGA
  DSH <--> DSHA
  GPT <--> GPTA
  CL <--> CLA
  GR <--> GRA
  AGA <--> MCP
  DSHA <--> MCP
  GPTA <--> MCP
  CLA <--> MCP
  GRA <--> MCP
  NEXT -.-> MCP
  MCP --> Q
  Q <--> Store
  MCP <--> GW
  MCP <--> SG
  UI <--> MCP
```

### Workspace Layout

- [`crates/flock-core`](./crates/flock-core) — Harness-agnostic domain DTOs, `HarnessRuntimeAdapter` & `WsAdapterTransport` traits, atomic filesystem utilities, Zero-Interference path guards, and cross-platform path helpers (`FLOCK_HOME`, `FLOCK_ADDR`, `DSH_HOME`, `GEMINI_HOME`, `CODEX_HOME`, `CURSOR_CONFIG_DIR`, `GROK_HOME`, `USERPROFILE`).
- [`crates/flock-store`](./crates/flock-store) — SQLite WAL + FTS5 persistence (`flock.db`), `peers.toml` sync, startup migrations, and recovery.
- [`crates/flock-sessiongraph`](./crates/flock-sessiongraph) — Pure-Rust pluggable `SessionSourceScanner` engine (`dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, `flock_rooms`), Chinese bigram + BM25 search, 9-operation query engine, and on-demand source-log work-record extraction.
- [`crates/flock-installer`](./crates/flock-installer) — Pluggable `HarnessInstallerAdapter` registry, `detect`, `apply` / `rollback` with Zero-Interference guards, `stash.json`, and `doctor`.
- [`crates/flock-assets`](./crates/flock-assets) — Pluggable `HarnessAssetProvider` registry, unified MCP library & cross-harness Skills manager, reversible external asset takeover, host-bound non-portable filtering, and `assets-stash.json` rollback.
- [`crates/flock-hub`](./crates/flock-hub) — Axum HTTP/WS server, generic `WsAdapterBus`, Streamable HTTP `/mcp` server (`flock_roster`, `flock_list_sessions`, `flock_sessiongraph`, `flock_send`, `flock_room_history`, `flock_report_status`, `flock_wait_inbox`, `flock_mcp_list`, `flock_mcp_schema`, `flock_mcp_call`), `McpHubRuntime` proxy gateway, and Busy-Aware Queue.
- [`crates/flock-adapter-antigravity`](./crates/flock-adapter-antigravity) — Standalone Antigravity adapter (Desktop App + `agy` CLI dual-mode, `hooks.json` lifecycle sync, `flock_wait_inbox`, read-only `conversation_summaries.db` across all 3 data dirs, transcripts, installer, and asset provider).
- [`crates/flock-adapter-dsh`](./crates/flock-adapter-dsh) — Standalone DeepSeek Harness Desktop adapter (generic `WsAdapterBus` runtime, multi-frame zstd session log scanner, fenced `cordis.patch.yml` installer, and asset provider).
- [`crates/flock-adapter-codex`](./crates/flock-adapter-codex) — Standalone ChatGPT / Codex CLI adapter (`ChatGPT.app` bundled `codex-cli` & Windows MSIX discovery, `toml_edit` zero-interference `[mcp_servers.flock]` + `default_tools_approval_mode = "approve"`, rollout/WSL SessionGraph scanner, `TomlMcpServers` & `~/.codex/skills/` asset provider, and NDJSON streaming CLI runtime with mid-flight busy guard).
- [`crates/flock-adapter-claude`](./crates/flock-adapter-claude) — Standalone Claude (Claude.app + Claude Code CLI) adapter (`Claude.app`, CLI, VS Code native binary & Windows MSIX discovery, dual-config `~/.claude.json` HTTP + `claude_desktop_config.json` stdio bridge + 9-tool `permissions.allow` zero-interference installer, `~/.claude/projects/**/*.jsonl` + WSL SessionGraph scanner, `ClaudeAssetProvider`, and headless `claude -p --output-format stream-json` runtime with early `init` busy guard and `AppOnly` boundary).
- [`crates/flock-adapter-grok`](./crates/flock-adapter-grok) — Standalone Grok Build (formerly Cursor) adapter (`Grok Build.app` / `Cursor.app` & `agent` / `cursor-agent` / `grok-build` CLI + Windows `.cmd` shim discovery, zero-interference `~/.cursor/mcp.json` `mcpServers.flock` installer, two-tier CLI JSONL `~/.cursor/projects/*/agent-transcripts/` + strictly read-only GUI `state.vscdb` SessionGraph scanner, `GrokAssetProvider` suppressing `external:cursor`, and headless `agent -p --output-format stream-json` runtime with `AppOnly` deferral).
- [`crates/flock-cli`](./crates/flock-cli) — `flock` CLI & `flockd` daemon runner (`service` LaunchAgent management on macOS, `mcp` / `skill` / `sessiongraph` / `agy` subcommands, supporting `antigravity`, `dsh`, `chatgpt`, `claude`, `grok`, and `all` targets).
- [`adapters/`](./adapters) — Native runtime plugins: `antigravity-flock` (`hooks.json`, `mcp_config.json`, `SKILL.md`) & `dsh-plugin-flock` (hardened Cordis WebSocket plugin).
- [`apps/flock-desktop`](./apps/flock-desktop) — Tauri v2 + React + TypeScript desktop console (Live Rooms, 6-Source Cross-Harness SessionGraph & Constellation Wizard, MCP Gateway, Skills, Roster, Harnesses, Activity, Settings; `grok` peer & `Grok Build.app` / `Cursor.app` / `agent` launcher; 3 UI styles × Light/Dark 6 themes; EN / 简体中文).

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
# Or target a specific harness (e.g. grok / cursor, antigravity, dsh, chatgpt, claude)
flock apply grok --dry-run

# 3. Apply integrations & run diagnostics
flock apply all
flock doctor

# 4. Query cross-harness history, inspect MCP/Skills, or send a message
flock sessiongraph search "auth token"
flock mcp scan
flock skill scan
flock send --to dsh --new --cwd /path/to/repo "Review the latest diff"
flock send --to grok --new --cwd /path/to/repo "Summarize recent changes"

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
cd ../../adapters/dsh-plugin-flock && pnpm install && pnpm typecheck && pnpm build && pnpm test
cd ../../apps/flock-desktop && pnpm install && npx tsc --noEmit && pnpm build
```

### Package macOS `.dmg` (Apple Silicon / Intel)
```bash
./scripts/package-macos-app.sh --target arm64
./scripts/package-macos-app.sh --target x86_64
# Outputs:
#   dist/Flock_0.2.0_arm64.dmg
#   dist/Flock_0.2.0_x86_64.dmg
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
