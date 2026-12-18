# Flock

English | [简体中文](./README.zh-CN.md)

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](./Cargo.toml)
[![Tauri v2](https://img.shields.io/badge/Desktop-Tauri%20v2-24C8DB.svg)](./apps/flock-desktop/src-tauri/tauri.conf.json)
[![Platforms](https://img.shields.io/badge/Platform-macOS%20arm64%2Fx64%20%7C%20Windows%20x64-lightgrey.svg)](https://github.com/CC19990113/flock/releases/latest)

**Flock** is a local-first, zero-interference **agent-to-agent communication bus, unified MCP/Skills hub, and cross-harness SessionGraph**.

Instead of pulling agents into yet another chat aggregator shell, Flock lets coding agents discover peer workspaces and past sessions through a unified index, then **autonomously invoke and collaborate with another agent** (`Existing` session resume or `New { cwd }` session) through a busy-aware delivery queue.

**`v0.2.6`** builds on Flock's **decoupled standalone adapter architecture** with **Long-Running Goal DAG orchestration (`flock_goal`)** and **SHA-256 verified In-App Updates**: core crates remain completely harness-agnostic, while each harness lives in an isolated `crates/flock-adapter-*` crate (`flock-adapter-antigravity`, `flock-adapter-dsh`, `flock-adapter-codex` for ChatGPT / Codex CLI, `flock-adapter-claude` for Claude.app + Claude Code CLI, `flock-adapter-grok` for Grok Build / formerly Cursor, `flock-adapter-codebuddy` for CodeBuddy CN, `flock-adapter-zcode` for ZCode, `flock-adapter-qoder` for Qoder, and `flock-adapter-kimi` for Kimi Code — totaling **9 bidirectional, on-demand peers** and **10 SessionGraph sources**).

---

## Core Design Principles

### 1. Agent-Calls-Agent (Not Another Chat Wrapper)
- **Live Rooms are read-only observation consoles**: Watch multi-agent collaboration rooms, real-time streaming deltas (`text`, `thinking`, `tool_call`, `tool_result`, `status`), collapsible work-record timelines (with per-step collapsible thinking blocks and sticky-to-bottom scrolling), inline delivery cancel/retry pills, a header queue popover, hop guardrails, and **Open in App** (`open_in_harness`) across macOS and Windows.
- **Autonomous Peer, Alias & Session Discovery**: Agents query `flock_roster` (including `inbound_mode`: `push_gui` | `push_cli` | `pull_inbox` and peer `aliases` like `cc` for `claude`), `flock_list_sessions`, and the 9-operation `flock_sessiongraph` MCP tool using canonical peer IDs or configured aliases to continue an existing session or spin up a fresh session in a target workspace (`cwd`).
- **Busy-Aware Idle Debounce Queue & Universal `flock_wait_inbox`**: Push-capable peers receive queued, debounced (`debounce_ms`, default `2000ms`) dispatches once `idle`; any peer can also long-poll room replies via `flock_wait_inbox(room_id=..., after_message_id=...)` (`GET /api/v1/rooms/{id}/wait`). Includes exponential backoff retries and a global Kill Switch.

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
- Never touches ZCode `~/.zcode/v2/{credentials.json,provider_config.json,setting.json}`, `cli/db/`, or `tasks-index.sqlite`.
- Never touches Qoder `~/.qoder[-cn]/{credentials/,shared_client/bin/,shared_client/cache/machine_token.json,shared_client/cache/db/local.db,.auth.json.lock,.shared-login.json.lock}` or `settings.json` `model`/`general`/`permissions`/`hooks` blocks.
- Never touches Kimi Code `~/.kimi-code/{config.toml,tui.toml,credentials/}` or legacy `~/.kimi/{config.toml,mcp-oauth/}`.
- Never writes Flock symlinks into `~/.agents/skills/`.
- Enforces byte-for-byte safety guards, fenced `# >>> flock-managed >>>` blocks in `cordis.patch.yml`, and atomic rollback via backups and `stash.json` / `assets-stash.json`.

### 4. Local-First Security
- `flockd` binds exclusively to `127.0.0.1:47200` with strict `Host` & `Origin` validation (anti-CSRF / DNS-rebinding).
- Automatically generates a 64-char random Bearer token at `~/.config/flock/auth.token` (`0600` permissions on Unix), wired automatically across CLI, Desktop Console, and harness configs.
- Sensitive asset files (`mcp-library.json`, `assets-stash.json`) are atomically written with `0600` permissions on Unix, and secret values/query tokens are masked in scan and API outputs.

---

## What's New in `v0.2.6` (and the `v0.2.x` Series)

- **Long-Running Goal DAG Orchestration (`flock_goal`)**:
  - **Pure Deterministic Scheduler (`crates/flock-store` & `crates/flock-hub`)**: No extra leader role or built-in planner LLM — whichever peer app you chat in becomes `origin_peer` and submits a flat DAG of `blocked_by` tasks via `flock_goal(operation="create")`. Cross-goal transactional `goal_locks` serialize conflicting workspace mutations while dispatching independent branches in parallel, strictly using dedicated `SessionStrategy::New` sessions (`answer` resumes the exact `worker_session_id` via an inflight-exit `watch::channel` sync guard).
  - **Command-vs-Task Security Gate & Fallbacks**: Peer-submitted goals containing shell `verify_cmd` commands stop in `pending_approval` with **human-only** approval (anti-spoof header checks reject peer self-approval). In the **Goals** desktop tab and `flock goal approve`, choose **Approve Cmds & Start**, **Reject Cmds, Run Tasks (`--skip-verify` / `skip_verify`)**, or **Cancel Goal** (with inline two-step confirmation). Turns that finish without calling `flock_goal(report)` transition safely to `needs_review` (releasing locks while blocking downstream tasks), and `push_cli` origins strictly enforce `notify` callbacks without auto-resuming interactive user sessions.
  - **Goals Console, CLI & Deletion**: Added the **Goals** tab with top attention action cards (`⌘/Ctrl+Enter` + IME-safe answer submission), `flock goal list|get|approve|answer|pause|resume|cancel|delete`, `DELETE /api/v1/goals/{id}` for terminal records, and native Tauri notifications.
- **In-App Updates (`SHA256SUMS.txt` Verified) & Desktop Polish**:
  - Added **Software Update** inside **Settings** querying GitHub Releases (`check_app_update`), streaming the platform DMG / NSIS installer with live progress, verifying against `SHA256SUMS.txt`, atomically swapping `/Applications/Flock.app` + running `flock service restart && flock apply all` on macOS (or launching the NSIS installer on Windows).
  - Fixed long workspace pill text overflowing source cards in `SessionGraphWizard`, and shipped `v0.2.5`'s instant-save Roster permission toggles, 10s poll draft protection, and `<label>` Switch fixes.

- **Opt-In Per-CLI Auto-Approve Toggle (`skip_permissions`)**:
  - Added `PeerPermissions::skip_permissions` (default `false` to strictly preserve Zero-Interference) with inline toggles in both **Harnesses** and **Roster** views across all 7 toggleable CLI-capable peers: Antigravity (`--mode auto --dangerously-skip-permissions`), Claude (`--dangerously-skip-permissions`), ChatGPT (`approvalPolicy=never` + `sandbox=danger-full-access` + auto-approval in `app-server` / `--dangerously-bypass-approvals-and-sandbox`), Grok Build (`--force`), CodeBuddy CN (`--dangerously-skip-permissions`), ZCode (`--mode yolo`, explicitly `--mode guarded` when disabled), and Qoder (`--dangerously-skip-permissions`). Kimi Code (`kimi -p`) natively auto-approves tools in non-interactive mode and rejects `--yolo`/`--auto`, so `skip_permissions` is intentionally not exposed for Kimi.
- **Antigravity Desktop & CLI Routing Hardening**:
  - Parses `gitFolder.folderUri` from `~/.gemini/config/projects/*.json` and passes `--project <id>` on new `agy` runs so headless sessions bind cleanly to their workspace project.
  - Guards Desktop App-only sessions (`antigravity` / `antigravity-ide`) against futile `agy --resume` fallbacks (`trajectory not found`), parking unread deliveries cleanly in `WaitingIdle` until `flock_wait_inbox` or the next `Stop` hook.
  - Sanitizes cross-peer `from_session` contamination in the hub queue and falls back cleanly when Codex `Auto` dispatch hits `no rollout found`.
- **9 Bidirectional, On-Demand Peers & 10-Source SessionGraph**:
  - Focuses strictly on true two-way callable harnesses (`antigravity`, `dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode` [`zc`], `qoder` [`qodercli`], `kimi` [`kimi-code`]), with [`flock-adapter-qoder`](./crates/flock-adapter-qoder), [`flock-adapter-kimi`](./crates/flock-adapter-kimi), [`flock-adapter-zcode`](./crates/flock-adapter-zcode), and [`flock-adapter-codebuddy`](./crates/flock-adapter-codebuddy). Pull-Inbox-only GUI harnesses (`workbuddy`, `workbuddy_ai`, international `codebuddy`, `trae`, `trae_cn`) are auto-pruned cleanly on boot.
- **Universal Pull-Inbox & `flock_wait_inbox` Room Long-Polling**:
  - Added `InboundMode` (`push_gui` / `push_cli` / `pull_inbox`) and `HubInbox` (`GET /api/v1/rooms/{id}/wait`, default `55s` for non-Antigravity MCP clients while preserving Antigravity's `300s` native background wakeup); pull-inbox targets deliver cleanly without futile CLI retries.
- **Bidirectional `codex app-server` & Configurable `ElicitationPolicy` (Chrome CUA)**:
  - `flock-adapter-codex` now speaks bidirectional stdio JSON-RPC `codex app-server` by default (`AppServerFirst`, preserving `codex exec` & `codex queue --resume` fallbacks) and routes `mcpServer/elicitation/request` through per-peer `elicitation_policy` (`approve_computer_use` default, `approve_all`, or `deny_all`), unblocking `cua_repl` (`computer-use`) flows while upholding strict Zero-Interference.
- **Peer Aliases & Streamlined Desktop Console**:
  - Peers support configurable `aliases` (e.g., `claude` → `cc`, persisted in `peers.toml` & SQLite with conflict validation) across `flock_roster`, `flock_send`, `flock_list_sessions`, `flock_wait_inbox`, `flock_report_status`, and REST routes.
  - Removed the redundant Activity tab (`ActivityView`), moving delivery cancel/retry inline onto room delivery pills and into a clickable topbar Queue popover; made `WorkRecordPanel` thinking blocks collapsible and upgraded room timeline scrolling to sticky-to-bottom.
- **Unified MCP Gateway & Cross-Harness Skills Management**:
  - Three flat MCP gateway tools (`flock_mcp_list`, `flock_mcp_schema`, `flock_mcp_call`) proxy `stdio`, Streamable HTTP, and SSE downstream servers with on-demand startup, schema caching, per-server `keep_alive`, reversible external asset takeover, and host-bound non-portable filtering.
- **10-Source SessionGraph & On-Demand Work Records**:
  - Pure-Rust incremental indexing across `dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, `codebuddy` (CodeBuddy CN), `zcode`, `qoder`, `kimi`, and pointer-only `flock_rooms` with Chinese bigram + BM25 search, 9-operation `flock_sessiongraph`, and on-demand `/work-record` inspection.
- **Flock Desktop Highlights**:
  - **3 UI Styles × Light/Dark (6 full themes)** + System mode (`Instrument`, `Graphite`, `Ledger`), **Unified `48px` Topbar** with collapsible navigation (`⌘B` / `Ctrl+B`), 8-source SessionGraph constellation wizard, cross-platform `open_in_harness`, and full EN / 简体中文 i18n.

---

## Supported Harnesses

| Harness | Adapter Crate | Integration Mode | Capabilities & Open in App | SessionGraph Indexing |
| --- | --- | --- | --- | --- |
| **Antigravity** | [`flock-adapter-antigravity`](./crates/flock-adapter-antigravity) | Official plugin (`~/.gemini/config/plugins/flock/`), `hooks.json` (`SessionStart` / `PreInvocation` / `Stop`) lifecycle sync, native MCP background tool `flock_wait_inbox` | **Dual-mode**: Desktop App + `agy` CLI (`app_first` / `app_only` / `cli_only`); activates App or resumes via `agy --resume` | Yes (`antigravity`), read-only `conversation_summaries.db` & transcripts across all 3 data dirs (`antigravity`, `antigravity-cli`, `antigravity-ide`) |
| **DeepSeek Harness Desktop (DSH)** | [`flock-adapter-dsh`](./crates/flock-adapter-dsh) | Hardened Cordis plugin (`~/.dsh/profiles/desktop/`, fenced `cordis.patch.yml`) + generic `WsAdapterBus` | **GUI App**: activates DeepSeek Harness (`dsh://open` / App focus) + copies `session_id` | Yes (`dsh`), read-only multi-frame zstd (`session.v<N>.jsonl.zstd` & legacy `session.jsonl.zstd`) |
| **ChatGPT (Codex CLI)** | [`flock-adapter-codex`](./crates/flock-adapter-codex) | `toml_edit` zero-interference `[mcp_servers.flock]` + `default_tools_approval_mode = "approve"` in `~/.codex/config.toml` (auto-discovers `ChatGPT.app`'s bundled `codex-cli`, `Codex.app`, `$PATH`, & Windows MSIX) | **Dual-mode (`ChatGPT.app` + `codex` CLI)**: outbound calls work inside `ChatGPT.app`; **Open in App** opens `codex://threads/<id>` or `codex resume` in Terminal; inbound calls run via bidirectional stdio `codex app-server` (with `exec`/`queue` fallbacks) and `ElicitationPolicy` routing for `computer-use` CUA | Yes (`chatgpt`), read-only incremental rollout logs (`sessions/` & `archived_sessions/` `.jsonl`/`.jsonl.zst`, plus WSL on Windows), `session_index.jsonl`, and work-record extraction |
| **Claude (App + Code CLI)** | [`flock-adapter-claude`](./crates/flock-adapter-claude) | Zero-interference JSON patching across `~/.claude.json` (HTTP), `claude_desktop_config.json` (stdio bridge `<flock_home>/bin/flock-mcp-bridge.mjs --peer claude`), and `~/.claude/settings.json` (`permissions.allow` for the 11 `mcp__flock__*` tools; leaves `env`/model/provider/keys untouched) | **Dual-mode (`Claude.app` + `claude` CLI, `app_first`)**: outbound calls work via MCP in both `Claude.app` & `claude` CLI (default alias `cc`); **Open in App** opens `claude://resume?session=<id>` / `open -a Claude.app` or `claude --resume` in Terminal; inbound calls dispatch via headless `claude -p --output-format stream-json --verbose --include-partial-messages` sharing `~/.claude/projects/` | Yes (`claude`), read-only incremental `~/.claude/projects/**/*.jsonl` (plus WSL `.claude/projects` on Windows) and on-demand work-record extraction |
| **Grok Build (formerly Cursor)** | [`flock-adapter-grok`](./crates/flock-adapter-grok) | Zero-interference JSON patching of `mcpServers.flock` (`{"type": "http", "url": "..."}`) in shared `~/.cursor/mcp.json`, `"Mcp(flock:*)"` in `~/.cursor/cli-config.json`, + native `~/.cursor/skills/` management (suppressing `external:cursor` duplicate probe); auto-discovers `Grok Build.app` / `Cursor.app` (`com.todesktop.230313mzl4w4u92`), `agent` / `cursor-agent` / `grok-build agent` CLI, & Windows `.exe`/`.cmd` shims | **Dual-mode (`Grok Build.app` / `Cursor.app` + `agent` CLI, `app_first`)**: outbound calls work via shared `~/.cursor/mcp.json` in both App and CLI; **Open in App** launches `Grok Build.app` / `Cursor.app` or `agent --resume` in Terminal; inbound calls dispatch via headless `agent -p --output-format stream-json --stream-partial-output --approve-mcps --trust` (`app_only` inbound defers cleanly because `cursor://` deeplinks only prefill) | Yes (`grok`), primary CLI JSONL `~/.cursor/projects/*/agent-transcripts/` + secondary strictly read-only GUI `state.vscdb` (`workspaceStorage`/`globalStorage`), deduplicated against JSONL, plus on-demand work-record extraction |
| **CodeBuddy CN** | [`flock-adapter-codebuddy`](./crates/flock-adapter-codebuddy) | Zero-interference `mcp.json` and `settings.json` (11 `mcp__flock__*` tools) in `~/.codebuddy/` | **Dual-mode (`CodeBuddy CN.app` + `buddycn` CLI)**: outbound MCP calls work in both App and CLI; **Open in App** opens `codebuddycn://` or `buddycn --cli -- -r` in Terminal; inbound calls dispatch via headless `buddycn --cli` | Yes (`codebuddy`), read-only `codebuddy.db` + `projects/` JSONL and work-record extraction |
| **ZCode** | [`flock-adapter-zcode`](./crates/flock-adapter-zcode) | Zero-interference JSON patching of `mcp.servers.flock` (strict `{type, url, enabled}` schema) in `~/.zcode/cli/config.json` + native `~/.zcode/skills/` | **Dual-mode (`ZCode.app` + headless `zcode` / bundled `glm/zcode.cjs`, `app_first`, default alias `zc`)**: **Open in App** activates `zcode://` / `ZCode.app` or resumes CLI; inbound calls dispatch via headless `--cwd ... --mode yolo --output-format stream-json -p` (`app_only` defers cleanly) | Yes (`zcode`), strictly read-only `~/.zcode/cli/db/db.sqlite` filtering `model-only`/`synthetic` internals + work-record extraction |
| **Qoder** | [`flock-adapter-qoder`](./crates/flock-adapter-qoder) | Zero-interference JSON patching of `mcpServers.flock` in `~/.qoder/settings.json` (`type: "http"`, `url`, `headers`, `alwaysAllow`) + native `~/.qoder/skills/` | **Dual-mode (`Qoder.app` / `QoderCN.app` + `qoder` / `qodercli` / bundled worker, default alias `qodercli`)**: **Open in App** activates `qoder://` or resumes `qoder -w ... -r`; inbound runs `qoder -p --output-format stream-json` | Yes (`qoder`), read-only `~/.qoder/projects/*/sessions/*.jsonl` + work-record extraction |
| **Kimi Code** | [`flock-adapter-kimi`](./crates/flock-adapter-kimi) | Zero-interference JSON patching of `mcpServers.flock` in `~/.kimi-code/mcp.json` (`transport: "http"`, `url`, `headers`; never touches `config.toml`) + native `~/.kimi-code/skills/` | **CLI mode (`MoonshotAI/kimi-code` `kimi`, default alias `kimi-code`, + `Kimi Code.app` launcher)**: **Open in App** opens `Kimi Code.app` or `kimi --session <id>`; inbound runs `kimi --prompt ... --output-format stream-json` via `Command::current_dir(cwd)` | Yes (`kimi`), read-only `~/.kimi-code/sessions/*/*/agents/main/wire.jsonl` + work-record extraction |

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

Prebuilt installers for **`v0.2.4`** bundle both **Flock Desktop** and the **`flock` CLI + self-contained adapters**—no Rust or Node toolchain required.

Visit **[GitHub Releases](https://github.com/CC19990113/flock/releases/latest)** to download:

| Platform | Package | Notes |
| --- | --- | --- |
| **macOS Apple Silicon** (M-series, `arm64`) | `Flock_0.2.4_arm64.dmg` | Drag `Flock.app` to `/Applications`. Ad-hoc signed: on first launch, run `xattr -cr /Applications/Flock.app`. |
| **macOS Intel** (`x86_64`) | `Flock_0.2.4_x86_64.dmg` | Drag `Flock.app` to `/Applications`. Ad-hoc signed: on first launch, run `xattr -cr /Applications/Flock.app`. |
| **Windows x64** (NSIS Installer) | `Flock_0.2.4_x64-setup.exe` | Recommended Windows installer; resolves paths under `%USERPROFILE%` (`C:\Users\<user>\.config\flock`). |
| **Windows x64** (MSI Installer) | `Flock_0.2.4_x64_en-US.msi` | Enterprise MSI package. |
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
    CB["CodeBuddy CN\n(CodeBuddy CN.app + buddycn CLI)"]
    ZC["ZCode\n(ZCode.app + zcode / zcode.cjs CLI)"]
  end

  subgraph Adapters["Standalone Adapter Crates"]
    AGA["flock-adapter-antigravity"]
    DSHA["flock-adapter-dsh"]
    GPTA["flock-adapter-codex"]
    CLA["flock-adapter-claude"]
    GRA["flock-adapter-grok"]
    CBA["flock-adapter-codebuddy"]
    ZCA["flock-adapter-zcode"]
    NEXT["Future flock-adapter-*"]
  end

  subgraph Hub["flockd Core (127.0.0.1:47200)"]
    MCP["/mcp Streamable HTTP\n& REST / WsAdapterBus"]
    Q["Busy-Aware Queue\n& HubInbox Room Wait"]
    GW["Unified MCP Gateway\n& Skills Engine"]
    Store[("flock.db\nSQLite WAL + FTS5")]
    SG[("sessiongraph.db\n8-Source Bigram + BM25")]
  end

  UI["Flock Desktop\n(Tauri v2 · 3 Styles × 6 Themes)"]

  AG <--> AGA
  DSH <--> DSHA
  GPT <--> GPTA
  CL <--> CLA
  GR <--> GRA
  CB <--> CBA
  ZC <--> ZCA
  AGA <--> MCP
  DSHA <--> MCP
  GPTA <--> MCP
  CLA <--> MCP
  GRA <--> MCP
  CBA <--> MCP
  ZCA <--> MCP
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
- [`crates/flock-hub`](./crates/flock-hub) — Axum HTTP/WS server, generic `WsAdapterBus`, Streamable HTTP `/mcp` server (11 tools: `flock_roster`, `flock_list_sessions`, `flock_sessiongraph`, `flock_send`, `flock_room_history`, `flock_report_status`, `flock_wait_inbox`, `flock_goal`, `flock_mcp_list`, `flock_mcp_schema`, `flock_mcp_call`), Goal DAG engine, `McpHubRuntime` proxy gateway, and Busy-Aware Queue.
- [`crates/flock-adapter-antigravity`](./crates/flock-adapter-antigravity) — Standalone Antigravity adapter (Desktop App + `agy` CLI dual-mode, `hooks.json` lifecycle sync, `flock_wait_inbox`, read-only `conversation_summaries.db` across all 3 data dirs, transcripts, installer, and asset provider).
- [`crates/flock-adapter-dsh`](./crates/flock-adapter-dsh) — Standalone DeepSeek Harness Desktop adapter (generic `WsAdapterBus` runtime, multi-frame zstd session log scanner, fenced `cordis.patch.yml` installer, and asset provider).
- [`crates/flock-adapter-codex`](./crates/flock-adapter-codex) — Standalone ChatGPT / Codex CLI adapter (`ChatGPT.app` bundled `codex-cli` & Windows MSIX discovery, `toml_edit` zero-interference `[mcp_servers.flock]` + `default_tools_approval_mode = "approve"`, rollout/WSL SessionGraph scanner, `TomlMcpServers` & `~/.codex/skills/` asset provider, and bidirectional `codex app-server` runtime with `ElicitationPolicy` routing + `exec`/`queue` fallbacks).
- [`crates/flock-adapter-claude`](./crates/flock-adapter-claude) — Standalone Claude (Claude.app + Claude Code CLI) adapter (`Claude.app`, CLI, VS Code native binary & Windows MSIX discovery, dual-config `~/.claude.json` HTTP + `claude_desktop_config.json` stdio bridge + 11-tool `permissions.allow` zero-interference installer, `~/.claude/projects/**/*.jsonl` + WSL SessionGraph scanner, `ClaudeAssetProvider`, and headless `claude -p --output-format stream-json` runtime with early `init` busy guard and `AppOnly` boundary).
- [`crates/flock-adapter-grok`](./crates/flock-adapter-grok) — Standalone Grok Build (formerly Cursor) adapter (`Grok Build.app` / `Cursor.app` & `agent` / `cursor-agent` / `grok-build` CLI + Windows `.cmd` shim discovery, zero-interference `~/.cursor/mcp.json` `mcpServers.flock` + `~/.cursor/cli-config.json` `"Mcp(flock:*)"` installer, two-tier CLI JSONL `~/.cursor/projects/*/agent-transcripts/` + strictly read-only GUI `state.vscdb` SessionGraph scanner, `GrokAssetProvider` suppressing `external:cursor`, and headless `agent -p --output-format stream-json` runtime with `AppOnly` deferral).
- [`crates/flock-adapter-codebuddy`](./crates/flock-adapter-codebuddy) — Standalone CodeBuddy CN adapter (`~/.codebuddycn` / `~/.codebuddy`, `buddycn --cli` push, `codebuddycn://` deeplinks, and SQLite/JSONL SessionGraph scanner).
- [`crates/flock-adapter-zcode`](./crates/flock-adapter-zcode) — Standalone ZCode adapter (`ZCode.app` + headless `zcode` / bundled `glm/zcode.cjs`, zero-interference `~/.zcode/cli/config.json` `mcp.servers.flock` installer, writable builtin provider config isolation, strictly read-only `~/.zcode/cli/db/db.sqlite` SessionGraph & work-record scanner, and `ZCodeAssetProvider` for `mcp.servers` + `~/.zcode/skills/`).
- [`crates/flock-cli`](./crates/flock-cli) — `flock` CLI & `flockd` daemon runner (`service` LaunchAgent management on macOS, `goal` / `mcp` / `skill` / `sessiongraph` / `wait-inbox` / `agy` subcommands, supporting all 7 bidirectional peers & `all` targets).
- [`adapters/`](./adapters) — Native runtime plugins: `antigravity-flock` (`hooks.json`, `mcp_config.json`, `SKILL.md`) & `dsh-plugin-flock` (hardened Cordis WebSocket plugin with `flock_wait_inbox` & `flock_goal`).
- [`apps/flock-desktop`](./apps/flock-desktop) — Tauri v2 + React + TypeScript desktop console (Live Rooms with collapsible thinking steps, sticky scroll, & inline delivery controls, Long-Running **Goals** DAG view & native notifications, 8-Source Cross-Harness SessionGraph & Constellation Wizard, MCP Gateway, Skills, Roster with peer aliases & Codex `ElicitationPolicy`, Harnesses, Header Queue Popover, and Settings with SHA-256 verified In-App Updates; 3 UI styles × Light/Dark 6 themes; EN / 简体中文).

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
#   dist/Flock_0.2.6_arm64.dmg
#   dist/Flock_0.2.6_x86_64.dmg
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
