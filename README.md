# Flock

English | [简体中文](./README.zh-CN.md)

[![License: MIT+NO CLAUDE](https://img.shields.io/badge/License-MIT%2BNO%20CLAUDE-blue.svg)](./LICENSE)
[![npm: flock-hub](https://img.shields.io/npm/v/flock-hub.svg?label=npm%20flock-hub)](https://www.npmjs.com/package/flock-hub)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](./Cargo.toml)
[![Tauri v2](https://img.shields.io/badge/Desktop-Tauri%20v2-24C8DB.svg)](./apps/flock-desktop/src-tauri/tauri.conf.json)
[![Platforms](https://img.shields.io/badge/Platform-macOS%20arm64%2Fx64%20%7C%20Windows%20x64%20%7C%20Linux%20CLI-lightgrey.svg)](https://github.com/CC19990113/flock/releases/latest)

![Flock — Local-first autonomous collaboration bus for coding agents, featuring luminous blue-and-violet birds flying along a neural network wave](./docs/assets/01-hero-banner.png)

**Flock** is a local-first, zero-interference **autonomous collaboration bus for coding agents**, complete with **cross-machine Remote Federation**, a **cross-harness SessionGraph**, and a **unified MCP & Skills hub**.

Many developers juggle Antigravity, Claude, ChatGPT / Codex, Grok Build, DSH, Qoder, Kimi, and more—often across macOS and Windows machines—yet these tools remain isolated silos: past context doesn't cross over, MCP servers and Skills must be configured over and over, and agents cannot delegate work to each other.

Flock is **not another chat aggregator shell**. You stay inside your native coding apps while agents autonomously inspect peer workspaces and past sessions, **resume an existing session (`Existing`) or spin up a fresh workspace session (`New { cwd }`)**, and collaborate safely through a busy-aware idle-debounce queue.

> **At a Glance** · **9** bidirectional peers · **10** SessionGraph sources · **15** Hub MCP tools · **18** Rust modules under `crates/` (9 core and 9 adapters) · **10** Desktop and web console views

---

## How It Works in 30 Seconds

Ask the agent you are already chatting with to invoke another harness—locally or on a paired remote machine:

- **Ad-Hoc Cross-Agent Collaboration**: Say *"Ask `cc` to review the latest diff in this repo, and have `win:codex` verify the build on Windows"* inside Antigravity. Your current agent queries `flock_roster` / `flock_list_sessions` / `flock_sessiongraph` for targets and historical context, dispatches via `flock_send`, and awaits replies via `flock_wait_inbox`, while Flock Desktop's **Live Rooms** streams every step as a read-only observation console.
- **Long-Running Goal Orchestration (Goal DAG)**: Complex workflows require no extra planner LLM or leader role. Any initiating peer submits a flat `blocked_by` DAG via `flock_goal`—independent workspaces run in parallel, conflicting workspaces serialize via transactional locks, and shell `verify_cmd` checks pause at a human-only approval gate before running autonomously to completion.

```mermaid
flowchart LR
  U["Prompt in Any Harness\n(Local or Cross-Machine)"] --> A["Origin Agent\n(Roster / History / Dispatch)"]
  A -- "flock_send / flock_goal" --> H["flockd Local Bus\n(Idle-Debounce Queue · Goal DAG · Federation)"]
  H -- "Resume Existing or New { cwd }" --> B["Target Agent\n(9 Local Peers or prefix:peer Remote)"]
  B -- "Streaming Deltas / Results" --> H
  H -- "flock_wait_inbox Wakeup" --> A
  H -. "Read-Only Live Stream / Approval" .-> UI["Flock Desktop\n(10-View Console)"]
```

---

## Core Capabilities

### 1. Autonomous Agent Collaboration & Idle-Debounce Queue
- **Autonomous Discovery**: Agents inspect online peers, custom aliases (e.g., `claude` → `cc`, `chatgpt` → `codex`), and workspace context via `flock_roster`, `flock_list_sessions`, and `flock_sessiongraph`.
- **Busy Queueing + Idle Debounce**: Messages to busy peers queue automatically and batch-deliver after an idle debounce window (`2000ms` default), guarded by hop limits, anti-echo checks, and a global Kill Switch.
- **Unified Long-Poll Wakeup**: `flock_wait_inbox` covers `session_id` (Antigravity native `300s` background wakeup), `room_id`, and `goal_id` (up to `1800s`), keeps SSE sessions alive without premature idle disconnects, and returns a `status_snapshot` on timeout for seamless re-arming.

![Autonomous multi-agent collaboration ring showing glowing cybernetic birds exchanging messages across peer harnesses](./docs/assets/02-agents-calling.webp)

### 2. Deterministic Long-Running Orchestration (Goal DAG)
- **[Goal loops](./docs/goal-loop.md)** support bounded handoffs, rotating roles and independent verification within a single task. Peer-created loops require human approval.
- **Zero Extra Planner LLM**: Whichever peer you prompt becomes `origin_peer` and submits a `blocked_by` dependency graph; cross-goal atomic locks (`goal_locks`) serialize same-workspace mutations while running independent branches in parallel.
- **Resilient Long Runs**: Supports nested parent/child Goals, `needs_input` human answers that resume the exact worker session, `renew_lease` extensions, and task `retry`.
- **Human-Only Command Approval Gate**: Non-human Goals containing `verify_cmd` shell commands stop in `pending_approval` and can only be approved by a human in Desktop or CLI (including `--skip-verify` to reject commands and run tasks only), blocking peer self-approval spoofing.

### 3. Native Cross-Machine Collaboration (Remote Federation)
- **One-Click Invite Codes + Built-In Iroh P2P NAT Traversal**: Optional on-demand `flock-iroh-gateway` (zero-TUN QUIC sidecar) and 10-minute single-use `flock-invite://v1/...` codes let two machines bind bidirectionally and sync peers in one paste (`ALPN_PAIRING` and HTTP/HTTPS). Desktop Federation is split into 3 focused tabs (**Computers** / **Cloud AI** / **Advanced**) and exposes `GET /api/v1/federation/skill` for CloudPull onboarding.
- **Cloud AI (Muse / ChatGPT Dot / GPTBots.ai)**: Connects via the [Cloud Peer protocol](./adapters/cloud-peer-flock/SKILL.md) and [cloud integration guide](./docs/cloud-bridge.md). GPTBots.ai supports `flock cloud-bridge` and the [OpenAPI tool](./adapters/gptbots-flock/openapi.json) to delegate tasks. **ChatGPT Dot** automated tasks run at most twice per hour—non-Dot-initiated tasks wait in `cloud:inbox` until its next ~30-minute check, while Dot-initiated tasks can actively long-poll the corresponding room for replies.
- **[Windows agent bridge](./adapters/windows-agent-bridge/README.md)** offers optional local MCP tools for OMP and Pi, read-only Hermes detection, and an [ngrok setup guide](./adapters/windows-agent-bridge/docs/ngrok-guide.md) for reviewing a restricted CloudPull endpoint.
- **LAN & Tunnel Support**: UDP `:47201` LAN discovery, six-digit consent pairing and authenticated tunnels (`https://` / `wss://`) with primary and fallback URLs. Filters proxy TUN fake IPs (`198.18.0.0/15`). See [macOS federation diagnostics](./docs/federation-protocol.md#macos-deployment-and-troubleshooting).
- **[Self-hosted blind WSS relay](./docs/relay.md#english)** supports outbound TCP 443 on networks that block UDP. Run `flock relay` and opt in on both hubs with `flock federation config --relay-url wss://relay.example.com`. One-time invites and existing links can use the end-to-end encrypted fallback.
- **Transparent Remote Peers**: Paired machines mount as `<prefix>:<peer>` (e.g., `win:claude`) in the local roster with cross-machine room mirroring, federated `flock_sessiongraph(node="all")` search, and cross-machine Goal DAGs with per-task `workspace_path`.

![Cross-machine Remote Federation connecting a Windows PC and macOS desktop via a cloud relay with Flock messenger birds](./docs/assets/03-dual-machine-cloud.webp)

### 4. 10-Source Cross-Harness SessionGraph & Memory v2
- Pure-Rust read-only incremental indexing across all 9 harnesses plus pointer-only `flock_rooms` (never duplicating message bodies; full room transcripts live in `flock.db` FTS5).
- Built-in Chinese bigram tokenization + BM25 ranking and on-demand raw `/work-record` extraction let agents align on past decisions before delegating tasks.
- [SessionGraph & Flock Memory v2](./docs/sessiongraph.md#english) covers L1–L4 retrieval, Markdown Vault edits, Auto-Dream previews and `flock_memory`. Before [v4→v7 migration](./docs/sessiongraph.md#from-v4-to-v7), review [`scan_with_health` and the Hub scanner limitation](./docs/sessiongraph.md#scan-health).
- [Memory models and search](./docs/memory-models.md#english) shows how to try offline search, install an ONNX model, opt into history indexing and preview Refiner suggestions.
- See the [federation protocol](./docs/federation-protocol.md#english) for permissions and ranking, and the [operations runbook](./docs/operations-runbook.md#english) for macOS and Windows updates, the six Session Memory checks in `flock doctor` and index maintenance.

### 5. Unified MCP Gateway & Skills Hub
- Three flat proxy tools (`flock_mcp_list` / `flock_mcp_schema` / `flock_mcp_call`) front downstream `stdio`, Streamable HTTP, and SSE MCP servers so you never maintain duplicate configs across 9 clients.
- Supports on-demand startup, `600s` default idle reclamation with per-server `keep_alive`, schema caching, reversible external asset takeover/rollback, and host-bound non-portable filtering.

### 6. Desktop App, Embedded Web Console & Isolated Runtime Logs
- **Flock Desktop (Tauri v2 + React)**: 10 views (`Live Rooms`, `Goal DAGs`, `Session History`, `Roster & Profiles`, `Federation`, `Harnesses`, `MCP`, `Skills`, `Logs`, `Settings`); read-only live streaming, collapsible thinking steps, sticky-to-bottom scrolling, inline cancel/retry, `open_in_harness` deep links, 3 UI styles (`Instrument` / `Graphite` / `Ledger`) × Light/Dark (6 themes), `48px` collapsible navigation (`⌘B` / `Ctrl+B`), and EN / 简体中文 i18n.
- **Embedded Loopback-Only Web Console (`flock web` / `flock ui`)**: The standalone `flock` CLI embeds the full web UI (zero external files), allows loopback `Host` requests only (non-loopback returns `403`), and bootstraps sessions via 30-second single-use `?code=` links (never exposing permanent `admin.token` in URLs). Pass `--no-open` on headless/SSH hosts with `-L` port forwarding.
- **Software updates**: Desktop checks automatically and installs on request after same-tag `SHA256SUMS.txt` and platform checks. Windows uses silent NSIS `/S`. macOS verifies the Apple team, replaces the bundle when writable and restarts the service. See [update channels and post-update sync](./docs/operations-runbook.md#desktop-update-decisions). For a standalone CLI, `flock self-update --check` only checks for a newer release. `flock self-update` verifies the archive, replaces the executable and attempts to restore the backup if replacement fails.
- **Isolated Runtime Logs (`logs.db`)**: Dedicated `$FLOCK_HOME/logs/logs.db` capturing CLI / MCP / Hook / Worker invocations and daemon logs (3-day default retention, 24h for hooks; capped at `2000` non-hook / `300` hook entries) with end-to-end secret redaction, level filters, and cursor pagination.

<details>
<summary>Explore the 15 Hub MCP tools</summary>

The table lists 16 Hub tools. Availability and preauthorization depend on your installed version and harness. The 11-tool allowlists described below omit `flock_memory` and `flock_workspace`.

| Tool | Purpose |
| --- | --- |
| `flock_roster` | List registered local & remote peers, online status, aliases, inbound mode, and permissions |
| `flock_list_sessions` | Discover live and historical sessions (idle/busy state & workspace path) for any peer |
| `flock_sessiongraph` | Cross-harness and federated history (`search` / `recall` / `session` / `event` / `trace` / `timeline` / `workspaces` / `status` / `touched` / `index`, with `node` scope) |
| `flock_memory` | Retrieve history in stages, assemble startup context and manage local Markdown notes with [9 actions](./docs/sessiongraph.md#english) |
| `flock_send` | Non-blocking send to one or more peers (or `human`) via the busy-aware idle-debounce queue |
| `flock_wait_inbox` | Universal long-poll waiter for room replies, Goal progress, or Antigravity native background wakeup |
| `flock_room_history` | Read recent message history and metadata for a collaboration room |
| `flock_report_status` | Manually report session run state (fallback when native lifecycle hooks are unavailable) |
| `flock_goal` | Create and control multi-peer Goal DAGs (`create` / `get` / `report` / `control`) |
| `flock_workspace` | Preview and manage cross-machine workspace projections, compare changes and inspect storage |
| `flock_mcp_list` | List downstream MCP servers and cached tool catalogs enabled for the calling peer |
| `flock_mcp_schema` | Fetch full `inputSchema` and description for a downstream MCP tool |
| `flock_mcp_call` | Invoke a downstream MCP tool through the unified Flock gateway |
| `flock_worktree` | Create, inspect, merge and clean up Git worktrees |
| `flock_schedule` | Schedule room messages, run a task now and inspect run history |
| `flock_request_approval` | Request human approval inside a Flock room and wait for an approve/deny decision or timeout |

</details>

### 7. Room Chat & `flock worktree`

Open **Projects** in the title bar. Install or enable Worktree under **Modules** if prompted. Choose **Add project** and enter the Git repository root on the Hub machine. Check the preview before choosing **Create worktree**. This creates a `flock/<name>` branch and a separate checkout. Uncommitted edits stay in the original directory. Reusing build artifacts is optional and off by default.

Search by project, path, branch, room, goal, task or agent. **Needs attention** shows questions, reviews, failures and blockers. Use **Worktrees** to create another checkout in the same repository or start a room or goal with the workspace already filled in. The **Pull requests** tab can prefill PRs referenced in task summaries.

Use `@peer` to message one room member or omit it to broadcast. Room Chat resumes each peer's session when available. For parallel builds, give each task a worktree with its own copy-on-write clone of `target` so the builds use separate Cargo locks.

Use `flock worktree` or `flock_worktree` to manage worktrees. The [Room Chat and worktree guide](./docs/worktree.md#english) shows how to create a room, configure build artifacts and preview cleanup.

### 8. Scheduled Tasks

Use `flock schedule` or `flock_schedule` to send a room message once, at a fixed interval or on a five-field cron schedule. Reuse one room or start a new one each run. Select two ChatGPT sessions and one Kimi session to dispatch one message to all three. See [Scheduled Tasks](./docs/schedules.md#english) for routing, time zones and run history.

---

## Supported Harnesses (10 Peers / 11 Sources)

| Harness | `peer_id` / Default Alias | Runtime Mode & Open in App | SessionGraph Source |
| --- | --- | --- | --- |
| **Antigravity** | `antigravity` | Desktop App + `agy` CLI (`--project` workspace binding) | `antigravity` (3-dir read-only DB + transcripts) |
| **DSH Desktop** | `dsh` | GUI App (bidirectional Cordis WS streaming, `dsh://open`) | `dsh` (multi-frame zstd logs) |
| **ChatGPT / Codex** | `chatgpt` / `codex` | `ChatGPT.app` outbound + bidirectional `codex app-server` inbound (`codex://threads/<id>`) | `chatgpt` (rollout `.jsonl`/`.zst` + WSL) |
| **Claude** | `claude` / `cc` | `Claude.app` + headless `claude -p` streaming inbound (`claude://resume`) | `claude` (`~/.claude/projects/` + WSL) |
| **Grok Build (formerly Cursor)** | `grok` | `Grok Build.app` / `Cursor.app` + headless `agent -p` streaming inbound | `grok` (CLI JSONL + read-only `state.vscdb` dedup) |
| **CodeBuddy CN** | `codebuddy_cn` | `CodeBuddy CN.app` + headless `buddycn --cli` (`codebuddycn://`) | `codebuddy` (`codebuddy.db` + `projects/`) |
| **ZCode** | `zcode` / `zc` | `ZCode.app` + headless `zcode` / bundled `glm/zcode.cjs` (`zcode://`) | `zcode` (read-only `db.sqlite`, internal messages filtered) |
| **Qoder** | `qoder` / `qodercli` | `Qoder.app` / `QoderCN.app` + headless `qoder -p` (`qoder://`) | `qoder` (`projects/*/sessions/*.jsonl`) |
| **Kimi Code** | `kimi` / `kimi-code` | Headless `kimi --prompt` streaming inbound + `Kimi Code.app` launcher | `kimi` (`wire.jsonl`, `<system-reminder>` filtered) |
| **Pi** | `pi` | Headless `pi -p --mode json` | `pi` (JSONL v3) |

> **Capability Boundaries**:
> - `ChatGPT.app`, `Claude.app`, `Grok Build.app`, and `ZCode.app` do not expose external GUI prompt-submission sockets: **outbound MCP calls work directly inside the App**, **Open in App jumps back via deep links**, and **inbound collaboration dispatches via headless CLIs sharing the same session directories** (`App Only` mode cleanly reports that GUI window injection is unsupported).
> - All CLI inbound peers use **activity-resetting idle timeouts** (resetting on every streaming delta rather than a fixed 300s wall clock), and `skip_permissions` is **disabled by default** (opt-in per peer in Desktop).
> - The 10th SessionGraph source is pointer-only `flock_rooms`, indexing room titles and `(peer_id, session_id)` edges only.

<details>
<summary>Expand Zero-Interference config paths, <code>skip_permissions</code> flags & adapter crates</summary>

| Harness | Adapter Crate | Zero-Interference Write Scope | `skip_permissions` Enabled Behavior |
| --- | --- | --- | --- |
| **Antigravity** | [`flock-adapter-antigravity`](./crates/flock-adapter-antigravity) | `~/.gemini/config/plugins/flock/`, `hooks.json`, `flock-mcp-bridge.mjs` | `--mode auto --dangerously-skip-permissions` |
| **DSH Desktop** | [`flock-adapter-dsh`](./crates/flock-adapter-dsh) | Cordis WS plugin + fenced `cordis.patch.yml` block | — (GUI WS protocol) |
| **ChatGPT / Codex** | [`flock-adapter-codex`](./crates/flock-adapter-codex) | `toml_edit` `[mcp_servers.flock]` & `default_tools_approval_mode = "approve"` in `~/.codex/config.toml`; inbound `ElicitationPolicy` (incl. CUA) + `exec`/`queue` fallbacks | `approvalPolicy="never"` + `sandbox="danger-full-access"` |
| **Claude** | [`flock-adapter-claude`](./crates/flock-adapter-claude) | `~/.claude.json` (HTTP) + `claude_desktop_config.json` (stdio bridge) + 11 `mcp__flock__*` tools in `~/.claude/settings.json` | `--dangerously-skip-permissions` |
| **Grok Build** | [`flock-adapter-grok`](./crates/flock-adapter-grok) | `mcpServers.flock` in `~/.cursor/mcp.json` + incremental `"Mcp(flock:*)"` in `~/.cursor/cli-config.json` + `~/.cursor/skills/` | `--force` |
| **CodeBuddy CN** | [`flock-adapter-codebuddy`](./crates/flock-adapter-codebuddy) | `~/.codebuddy/mcp.json` + 11 `mcp__flock__*` tools in `settings.json` | `--dangerously-skip-permissions` |
| **ZCode** | [`flock-adapter-zcode`](./crates/flock-adapter-zcode) | `mcp.servers.flock` (`{type, url, enabled}` only) in `~/.zcode/cli/config.json` + `~/.zcode/skills/` | Enabled: `--mode yolo`; disabled: `--mode guarded` |
| **Qoder** | [`flock-adapter-qoder`](./crates/flock-adapter-qoder) | `mcpServers.flock` (with 11 `alwaysAllow` entries) in `~/.qoder/settings.json` + `~/.qoder/skills/` | `--dangerously-skip-permissions` |
| **Kimi Code** | [`flock-adapter-kimi`](./crates/flock-adapter-kimi) | `mcpServers.flock` in `~/.kimi-code/mcp.json` + `~/.kimi-code/skills/` | Natively auto-approves in non-interactive mode (toggle not exposed) |

</details>

---

## Downloads & Installation (Desktop, Standalone CLI & npm)

The data root defaults to `~/.config/flock` on macOS and Linux or `%USERPROFILE%\.config\flock` on Windows. A nonempty `FLOCK_HOME` overrides it. Use the same absolute path without surrounding whitespace for Desktop, CLI and service. See [data, logs and standalone install paths](./docs/operations-runbook.md#data-and-log-locations).

### Standalone CLI & Local Web Console (macOS, Linux & Windows)
Run Flock headlessly without installing the desktop app — includes all 9 adapters, MCP gateway, SessionGraph, Goal DAG, and an embedded **loopback-only Web Console** (`flock web`):

```bash
# Via npm (exposes both `flock` and `flock-hub` commands; Node >= 18)
npm install -g flock-hub
# or try without global install
npx flock-hub --help

# Or via one-line installer (SHA-256 verified)
curl -fsSL https://raw.githubusercontent.com/CC19990113/flock/master/scripts/install.sh | sh
# Windows PowerShell:
# irm https://raw.githubusercontent.com/CC19990113/flock/master/scripts/install.ps1 | iex

# 3-step setup
flock init                                   # Detect local AI CLIs, wire Flock, start daemon
flock web                                    # Open the local Web Console in your browser (--no-open for SSH)
flock federation invite create               # Share a 10-min one-time flock-invite:// code
flock federation connect <flock-invite://..> # Pair bidirectionally with another computer
flock self-update                            # Upgrade standalone CLI in place
```

### Desktop App Installers (macOS & Windows)

Desktop installers include Flock Desktop, the `flock` CLI and daemon, and adapter assets. Get [stable downloads](https://github.com/CC19990113/flock/releases/latest) or select a specific tag under [all releases](https://github.com/CC19990113/flock/releases). Check the release notes for signing mode and verify the package against `SHA256SUMS.txt` from that tag.

| Platform | Package | Notes |
| --- | --- | --- |
| **macOS Apple Silicon** (`arm64`) | `Flock_<version>_arm64.dmg` | Drag `Flock.app` to `/Applications` and eject the image |
| **macOS Intel** (`x86_64`) | `Flock_<version>_x86_64.dmg` | Use the Intel image and the same installation path |
| **Windows x64** (NSIS) | `Flock_<version>_x64-setup.exe` | Recommended for in-app silent upgrades |
| **Windows x64** (MSI / standalone CLI) | `Flock_<version>_x64_en-US.msi` / `flock.exe` | MSI only for stable versions. The standalone CLI also runs the daemon |

Prefer a [signed and notarized Mac release](docs/release-signing.md#apple-developer-id). Keep quarantine intact for first launch. Stop if the digest or publisher is unexpected. For independently verified local or ad-hoc builds, follow the [Gatekeeper checks](docs/operations-runbook.md#gatekeeper-on-macos). They cannot gain Developer ID through attribute removal. If an old version opens, [check for duplicate bundles and the active service](docs/operations-runbook.md#spotlight-and-launchd). New Windows builds may trigger SmartScreen.

Open **Harnesses** to connect local clients. Use **Settings → Software Update** for eligible releases. The macOS updater requires the same Developer ID team. For a build without a team identity, install a verified signed release manually.

---

## CLI Quick Start

In this source build, install only the adapters you use before running `flock init`. Run `flock adapters list` to check availability. The packages are local previews. See [building and installing an individual adapter](./packages/flock-adapters/README.md) for the Pi example and restart requirements.

```bash
# 1. One-command setup, local Web Console & cross-platform daemon service
flock init
flock web                                    # Open loopback Web Console (alias: ui; --no-open for SSH)
flock daemon                                 # Run daemon in foreground (default 127.0.0.1:47200)
flock service install && flock service status # Cross-platform: macOS launchd / Linux systemd --user / Windows schtasks
flock self-update --check                    # Check for newer standalone CLI (omit --check to upgrade)

# 2. Detect installed harnesses, preview Zero-Interference diffs, apply & run diagnostics
flock detect
flock apply all --dry-run
flock apply all
flock doctor

# 3. Search cross-harness history, scan MCP / Skills, or send a message to a peer
flock sessiongraph "migration" --node local
flock sessiongraph "migration" --node all   # Include paired remote machines
flock mcp scan && flock skill scan
flock send --to cc --new-session --cwd /path/to/repo "Review the latest diff"

# 4. Inspect & approve long-running Goal DAGs (human-only when verify_cmd is present)
flock goal list
flock goal approve <goal_id>                 # Pass --skip-verify to strip commands & run tasks only

# 5. Cross-machine Remote Federation
flock federation status
flock federation invite create --label "Win PC" # Generate 10-min single-use flock-invite:// code
flock federation connect <flock-invite://...>   # Auto-pair bidirectionally (optional --prefix win)
flock federation iroh install && flock federation iroh status # Install/check optional Iroh P2P sidecar
flock federation enable
flock federation config --listen lan         # Bind 0.0.0.0:47200 for LAN discovery & pairing
flock federation discover                    # LAN auto-discovery (UDP :47201)
flock federation pair <url-or-node-id>       # Consent pairing with 6-digit verification code
# For manual tunnel setup, review the receiving Hub's grants and endpoint first.

# 6. Emergency global Kill Switch
flock pause
flock resume

# 7. Schedule a weekday check at 09:00 UTC and list tasks
flock schedule create --name build-check --cron "0 9 * * 1-5" --tz UTC \
  --target chatgpt:new --target kimi:new --cwd /projects/app --prompt "Summarize build failures."
flock schedule list --json
```

The CLI and Desktop show managed MCP and permission changes without printing JSON config values. Each config diff is limited to 8 KiB and 100 lines. A truncation notice applies only to the preview. Apply, backup and rollback still use the complete file.

---

## Architecture & Repository Layout

Flock's core crates are completely decoupled from specific harnesses, interacting with standalone adapters exclusively through **5 trait boundaries**:
- `HarnessRuntimeAdapter` (`flock-core`): session discovery, dispatch, cancellation (`cancel_session`), and adapter-scoped routes.
- `WsAdapterTransport` (`flock-core`, backed by generic `WsAdapterBus` in `flock-hub`): WebSocket session tracking, fail-fast disconnect handling, and heartbeat keepalive.
- `HarnessInstallerAdapter` (`flock-installer`): detection, zero-interference installation, atomic rollback, and `doctor` diagnostics.
- `SessionSourceScanner` (`flock-sessiongraph`): read-only incremental indexing and on-demand work-record extraction.
- `HarnessAssetProvider` (`flock-assets`): MCP / Skill discovery, adoption, syncing, and rollback.

```mermaid
flowchart LR
  subgraph Local["9 Local AI Harnesses"]
    H["Antigravity · DSH · ChatGPT\nClaude · Grok Build · CodeBuddy CN\nZCode · Qoder · Kimi Code"]
  end

  subgraph Adapters["Standalone Adapters (9 crates)"]
    A["flock-adapter-*\n(Runtime / Installer / Scanner / Assets)"]
  end

  subgraph Hub["flockd Core Bus (127.0.0.1:47200)"]
    MCP["/mcp Streamable HTTP (15 tools)\nREST · WsAdapterBus · Dual-Token Auth"]
    Q["Busy-Aware Queue\nHubInbox / Goal DAG / Scheduled Tasks"]
    GW["Unified MCP Gateway\n& Skills Engine"]
    DB[("flock.db (WAL + FTS5)\nsessiongraph.db (10-Source BM25)\nlogs.db (Redacted Runtime Logs)")]
  end

  FED["Remote Federation\nUDP :47201 / authenticated WSS"]
  UI["Flock Desktop (Tauri v2)\n10 Views · 3 Styles × 6 Themes"]

  H <--> A
  A <--> MCP
  MCP <--> Q
  Q <--> DB
  MCP <--> GW
  MCP <--> FED
  UI <--> MCP
```

### Workspace Overview
- **9 Core Crates**:
  - [`crates/flock-core`](./crates/flock-core) — Domain models, trait boundaries, atomic writes, zero-interference guards, federation & `flock-invite://` DTOs, and secret redaction.
  - [`crates/flock-store`](./crates/flock-store) — `flock.db` (SQLite WAL + FTS5), Goal DAG locks, federation mapping tables, runtime command-log store, and `peers.toml` sync.
  - [`crates/flock-sessiongraph`](./crates/flock-sessiongraph) — Pluggable `SessionSourceScanner`, Chinese bigram + BM25 search, hybrid recall and work-record extraction.
  - [`crates/flock-sync`](./crates/flock-sync) — Workspace projection manifests, filtering, blob storage, sandboxing and change application.
  - [`crates/flock-installer`](./crates/flock-installer) — Pluggable `HarnessInstallerAdapter`, `detect` / `apply` / `rollback` / `doctor`, and `stash.json`.
  - [`crates/flock-assets`](./crates/flock-assets) — Pluggable `HarnessAssetProvider`, unified MCP / Skills library, and `assets-stash.json`.
  - [`crates/flock-hub`](./crates/flock-hub) — Axum HTTP/WS server, `WsAdapterBus`, `/mcp` (15 tools), embedded loopback Web Console (`web_ui.rs`), Goal DAG and room task schedulers, federation gateway, `McpHubRuntime`, and idle-debounce queue.
  - [`crates/flock-iroh-gateway`](./crates/flock-iroh-gateway) — Optional on-demand Iroh P2P QUIC NAT-traversal sidecar (`ALPN_PAIRING` + relay fallback).
  - [`crates/flock-cli`](./crates/flock-cli) — Zero-external-file standalone `flock` CLI and `flockd` daemon (`init`, `web`/`ui`, `self-update`, `service`, `goal`, `schedule`, `federation`, `mcp`, `skill`, `sessiongraph`, `wait-inbox`, `agy`).
- **9 Standalone Adapter Crates**: `crates/flock-adapter-{antigravity,dsh,codex,claude,grok,codebuddy,zcode,qoder,kimi}` (Antigravity adapter runtime files are embedded via `include_bytes!`).
- **Native Plugins, Packaging & Desktop App**: [`adapters/antigravity-flock`](./adapters/antigravity-flock), [`adapters/dsh-plugin-flock`](./adapters/dsh-plugin-flock), [`adapters/cloud-peer-flock`](./adapters/cloud-peer-flock) (Cloud AI onboarding Skill), [`packages/flock-hub`](./packages/flock-hub) (npm package), [`scripts/install.sh`](./scripts/install.sh) / [`scripts/install.ps1`](./scripts/install.ps1), and [`apps/flock-desktop`](./apps/flock-desktop).

---

## Zero-Interference Invariant & Security Design

- **Strict Zero-Interference Invariant**: Flock manages only communication routing, read-only session indexing, and opt-in MCP / Skill syncing. It **never writes or mutates any harness's local config files, provider, proxy, API key, or preset**; every config change is protected by byte-for-byte safety guards and atomic rollback via `stash.json` / `assets-stash.json`. Explicit per-invocation `model` overrides are supported via CLI/RPC flags (`targets[].model`, `tasks[].model`, `flock send --model <model>`) without touching any local config file, and omitting `model` preserves each harness's default behavior 100%.
- **Local credentials and web console**: `auth.token` grants local Peer access to `/mcp` and permitted HTTP reads such as SessionGraph queries. Raw HTTP evidence, indexing and administration require Admin. Keep `admin.token` out of AI client configurations. The embedded console requires a loopback connection and Host and exchanges a single-use 30-second `?code=`, then clears it with `history.replaceState`.
- **Network boundary**: The Hub defaults to `127.0.0.1:47200`. LAN mode can bind `0.0.0.0:47200`. Host and Origin checks apply. Non-loopback access is limited to `GET /healthz`, federation protocol endpoints and designated pairing and invite-redemption routes. Local Peer credentials cannot access federation endpoints. Inbound federation grants are scoped, with `allow_remote_verify_cmd` disabled by default.

![Local-first security and Zero-Interference design: a protective shield dome enclosing local AI agents while keeping cloud dependencies outside](./docs/assets/04-local-first.webp)

<details>
<summary>Expand Zero-Interference audit redlines (files & directories never touched)</summary>

- Never modifies signed third-party `.app` bundles or `~/.gemini/config/config.json`.
- Never writes to `~/.dsh/sessiongraph/index.db` (Flock uses `<flock_home>/sessiongraph.db`) or `cordis.yml`. Only the fenced `# >>> flock-managed >>>` block is managed in `cordis.patch.yml`.
- Grok Build / Cursor history discovery reads `state.vscdb` and session metadata read-only. Flock leaves those stores, `auth.json`, chats and model settings unchanged. In `~/.cursor/cli-config.json` it manages only `"Mcp(flock:*)"` under `permissions.allow`.
- SessionGraph reads ZCode `cli/db/db.sqlite` through a private snapshot. Flock leaves the original database, `~/.zcode/v2/{credentials.json,provider_config.json,setting.json}` and `tasks-index.sqlite` unchanged.
- Never touches Qoder `~/.qoder[-cn]/{credentials/,shared_client/bin/,shared_client/cache/machine_token.json,shared_client/cache/db/local.db,.auth.json.lock,.shared-login.json.lock}` or `model` / `general` / `permissions` / `hooks` inside `settings.json`.
- Never touches Kimi Code `~/.kimi-code/{config.toml,tui.toml,credentials/}` or legacy `~/.kimi/{config.toml,mcp-oauth/}`.
- Never writes Flock symlinks into `~/.agents/skills/`.

</details>

---

## Building & Testing from Source

### Prerequisites
- Rust stable toolchain (Edition 2024)
- Node.js `>=22.19.0` & `pnpm` `10+`

### Run Tests
```bash
cargo test --workspace
cargo test --manifest-path apps/flock-desktop/src-tauri/Cargo.toml
pnpm --dir adapters/dsh-plugin-flock install && pnpm --dir adapters/dsh-plugin-flock typecheck && pnpm --dir adapters/dsh-plugin-flock build && pnpm --dir adapters/dsh-plugin-flock test
node --test adapters/antigravity-flock/scripts/flock-mcp-bridge.test.mjs
node --test packages/flock-hub/tests/download.test.mjs
pnpm --dir apps/flock-desktop install && pnpm --dir apps/flock-desktop build
# Windows only, Node.js 24
node --test adapters/windows-agent-bridge/tests/*.test.mjs
```

### Package macOS `.dmg`

With no local signing configuration the packaging script uses ad-hoc signing. See [release modes](./docs/release-signing.md#release-modes) for signed builds.
```bash
./scripts/package-macos-app.sh --target arm64     # or x86_64 / universal
# Output: dist/Flock_<version>_<arch>.dmg
```

### Package 5-Platform Standalone CLI
The unified [release workflow](./.github/workflows/release.yml) embeds the web console through `FLOCK_WEB_DIST_DIR`. The publish job generates `SHA256SUMS-cli.txt` from the merged CLI archives, then verifies `SHA256SUMS.txt`. By default, it signs the macOS and Windows payloads and creates new releases as drafts. `allow_unsigned` selects ad-hoc macOS builds without notarization and unsigned Windows builds. `skip_macos` omits both Mac architectures, leaving Linux (`x86_64` / `arm64`) and Windows (`x86_64`) CLI archives.

### Package Windows `.exe` / `.msi`
The [release workflow](./.github/workflows/release.yml) builds NSIS, `flock.exe`, the gateway and CLI zip on `windows-latest`. Stable versions also build MSI. For a local stable build, stage `flock.exe` and `adapters/` (including `dsh-plugin-flock/node_modules/ws`) in `apps/flock-desktop/src-tauri/win-resources/` first. For a prerelease version use `--bundles nsis` in the last command.
```powershell
cd adapters/dsh-plugin-flock; pnpm install; pnpm build; cd ../..
cd apps/flock-desktop; pnpm install; pnpm build; cd ../..
$env:FLOCK_WEB_DIST_DIR="$PWD\apps\flock-desktop\dist"
cargo build --release -p flock-cli
cd apps/flock-desktop; pnpm tauri build --config src-tauri/tauri.windows.bundle.conf.json --bundles nsis,msi
```

---

## License

[MIT + NO CLAUDE License (MITNC-1.0)](./LICENSE) (`LicenseRef-MITNC-1.0`)

> **Notice Excluding Anthropic**: Under Section 2 of [`LICENSE`](./LICENSE), all rights are expressly reserved against **Anthropic, PBC**, its affiliates, and its crawlers, training pipelines, evaluation systems, and models (including without limitation `anthropic-ai`, `ClaudeBot`, `Claude-Web`, `Claude-User`, `Claude-SearchBot`, `Claude`, and `Claude Code`). Accessing, copying, crawling, scraping, indexing, training on, fine-tuning on, distilling from, evaluating on, or otherwise using any part of this repository is prohibited. Machine-readable opt-outs and PR attribution checks are provided in [`robots.txt`](./robots.txt), [`.well-known/tdmrep.json`](./.well-known/tdmrep.json), and [`.github/workflows/no-claude-pr.yml`](./.github/workflows/no-claude-pr.yml).
