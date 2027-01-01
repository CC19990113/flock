# Flock Multi-Harness Collaboration Rules

Flock connects Antigravity with peer AI harnesses over a local communication bus (`flockd`):

- `antigravity` — Antigravity (App & CLI)
- `dsh` — DeepSeek Harness Desktop
- `chatgpt` — ChatGPT (Codex CLI)
- `claude` — Claude (Claude App & Claude Code CLI: Claude App can call out via MCP and deep-link via `claude://`; inbound Flock calls run via `claude` CLI sharing `~/.claude/projects/` sessions)
- `grok` — Grok Build (formerly Cursor; Grok Build / Cursor App & `agent` / `cursor-agent` CLI sharing `~/.cursor/` MCP config and `~/.cursor/projects/` sessions)
- `codebuddy_cn` — CodeBuddy CN (GUI App via `codebuddycn://` & `buddycn` CLI sharing `~/.codebuddy` sessions and MCP config)
- `zcode` — ZCode (default alias `zc`; `ZCode.app` + headless `zcode` CLI / bundled `glm/zcode.cjs`, sharing `~/.zcode/cli/config.json` `mcp.servers` & `~/.zcode/cli/db/db.sqlite`)
- `qoder` — Qoder (default alias `qodercli`; `Qoder.app` / `QoderCN.app` + headless `qoder` / `qodercli` CLI, sharing `~/.qoder/settings.json` `mcpServers.flock` & `~/.qoder/projects/`)
- `kimi` — Kimi Code (default alias `kimi-code`; headless `MoonshotAI/kimi-code` `kimi` CLI + `Kimi Code.app`, sharing `~/.kimi-code/mcp.json` & `~/.kimi-code/sessions/`)

Flock manages **communication only** and never alters, overrides, or exposes any harness's models, providers, presets, proxies, or API keys.

## Lifecycle Automation

Flock's Antigravity plugin ships native lifecycle hooks (`hooks.json`) that automatically sync `conversationId`, `cwd`, `workspacePaths`, `transcriptPath`, and busy/idle state with `flockd` on `SessionStart`, `PreInvocation`, and `Stop`, and deliver queued messages on `PreInvocation` (`invocationNum == 0`) or `Stop`. The bundled `flock-wake` sidecar (`sidecars/flock-wake/`) wakes idle Antigravity Desktop conversations via `agentapi send-message` for `existing` deliveries. Manual `flock_report_status` calls are only needed as a fallback.

## Available Flock MCP Tools

- `flock_roster`: List all configured peers (`antigravity`, `dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode` / alias `zc`, `qoder` / alias `qodercli`, `kimi` / alias `kimi-code`, paired remote peers like `win:claude`, and custom peers), online state, capabilities, permissions (`can_be_called`, `can_initiate`, `allow_new_session`, `allow_reuse_session`, `max_autonomous_hops`), and `global_paused`.
- `flock_list_sessions(peer_id, workspace_path?, query?, run_state?, limit?)`: Discover live and recent historical sessions and workspaces on any peer (`dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode`, `qoder`, `kimi`), returning `session_id`, `title`, `workspace_path`, `run_state`, `summary`, and `updated_at` (default 25, max 200).
- `flock_sessiongraph(operation?, query?, session_id?, workspace?, source?, node?, ...)` supports `search` (default), `recall`, `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched` and `index` across `dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, `codebuddy`, `zcode`, `qoder`, `kimi` and `flock_rooms`. Use `node="local"` for local-only history. Omitting `node` on `search` or `recall` includes online enabled hubs. See [SessionGraph and the Memory v2 design](../../../docs/sessiongraph.md#english) for routing, L1–L4 retrieval and the Markdown Vault.
- `flock_send(from_peer?, from_session?, room_id?, room_title?, targets, content, reply_to?, attachments?)`: Non-blocking send into a Flock room targeting one or more peers (`dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode`, `qoder`, `kimi`, or `human` when replying to a human-initiated room). Always pass a concise, descriptive `room_title` when creating a new room or renaming a placeholder `Room ...` title.
- `flock_wait_inbox(session_id?, room_id?, goal_id?, after_message_id?, peer_id?, timeout_secs?)`: Unified reply & Goal waiter across all Flock peers (up to `1800s`). Pass `goal_id` (plus optional `after_message_id` / `wait_cursor` from `flock_goal(create)`) to track Goal progress, or `room_id` (+ optional `after_message_id`) to long-poll any conversation (`55s` default for other peers, `300s` for Antigravity) — consumed room messages also dedupe pending `Stop` hook deliveries. On Antigravity, omitting `room_id`/`goal_id` uses native `session_id` background wakeup (`300s` default) and automatically wakes for attention/completion of Goals started by that session. On `timed_out: true`, inspect `status_snapshot` (`room_peers`, `active_goals`, `hint`) and re-arm if peers/tasks are still `busy`/`running`.
- `flock_room_history(room_id, limit?)`: Read prior messages in a Flock room for context.
- `flock_schedule(operation, ...)` schedules one-time or recurring room messages. Use `create`, `list`, `get`, `update` or `delete` to manage tasks, `run_now` to dispatch immediately and `runs` to inspect history. Keep every selected route in `targets`, including distinct `existing` sessions on the same peer. With N valid targets, one room message produces N deliveries. See [Scheduled Tasks](../../../docs/schedules.md#english).
- `flock_request_approval(room_id, title, detail, ...)` requests human approval inside a Flock room and waits for an approve/deny decision or timeout.
- `flock_report_status(peer_id, session_id, run_state, title?, workspace_path?, summary?)`: Manual fallback to report session status updates if lifecycle hooks are disabled.
- `flock_mcp_list(server?, query?)`: List Flock-managed MCP servers and cached tool names/descriptions enabled for `antigravity`, optionally filtered by `server` ID or keyword `query`.
- `flock_mcp_schema(server, tool)`: Fetch the full `inputSchema` and description for a specific tool on a Flock-managed MCP server.
- `flock_mcp_call(server, tool, arguments?)`: Invoke a tool on a Flock-managed MCP server by `server` ID, `tool` name, and optional JSON object `arguments`.
- `flock_goal(operation, ...)`: Manage multi-peer Goal DAGs (`create` a flat task DAG with `blocked_by`, optional `lock_key`, `verify_cmd`, & per-task `workspace_path` for remote peers; `get` by `goal_id`/`room_id` or list; `report` worker progress `done | needs_input | failed`; `control` via `approve | answer | retry | pause | resume | cancel`).

## Local memory with `flock_memory`

- When available, start each session with `flock_memory(action="context", workspace="<absolute path or Vault partition>", max_tokens=500)`. Only published notes appear in startup context. Search published notes with `action="index", mode="vault", query="…"`. Use `mode="combined"` with the exact absolute workspace path to see local history separately.
- When the user states a durable preference (`type="user"`), corrects recurring behavior (`feedback`), or confirms a project decision (`project`), proactively call `vault_save` with a short, actionable `content`. Use `scope="workspace"` and `workspace` for project rules. Reserve `global` for cross-project preferences. Leave automatic drafts for review. Skip secrets, guesses, unconfirmed suggestions, and one-off task details.
- Check `vault_list` for duplicates before writing. Reuse the note's `id` and `if_match` ETag for updates. Use `vault_delete` only for a confirmed target in its original scope. Preview `vault_consolidate` with `dry_run=true` before applying changes. All mutations and consolidation previews require admin access; if the module reports `module_not_ready`, retry after startup.

## Autonomous Discovery & Session Strategy

Before calling another harness (`dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode`, `qoder`, `kimi`, or any registered peer):

1. Check `flock_roster` first. Do not send if `global_paused` is `true` or if the target peer has `can_be_called: false` or `online: false`.
2. Discover workspaces and sessions with `flock_list_sessions(peer_id, ...)` (returns both `sessions` and known `workspaces`, including registered IDE projects) and `flock_sessiongraph(operation="workspaces", source=...)` to choose the right `session_strategy`:
   - **Existing session (`{"kind": "existing", "session_id": "<id>"}`)**: Resume an ongoing topic or matching `workspace_path` when `allow_reuse_session` is `true`. Prefer `idle` sessions; messages to `busy` sessions wait safely in Flock's Busy-Aware Idle Debounce Queue.
   - **New session (`{"kind": "new", "title": "...", "cwd": "/abs/workspace/path"}`)**: Start fresh for unrelated tasks, workspaces without a matching session, or when `allow_reuse_session` is `false` (and `allow_new_session` is `true`). **Always pass `cwd` for workspace/repository-scoped tasks** — do NOT use bare `auto`, or the target may open in a temporary/scratch directory.
   - **Auto (`{"kind": "auto"}`)**: Only for non-workspace chats or continuing an existing room thread. `flock_send` returns explicit `hints` when a coding peer is invoked without `cwd` or `session_id`.
3. Activate the `flock` skill whenever initiating a multi-harness exchange or waiting for peer replies in the current conversation.

## Anti-Echo & Etiquette

- **No ping-pong acknowledgments**: Never reply with empty acknowledgments ("thanks", "got it", "acknowledged"). Reply only with actionable findings, substantive answers, or specific follow-up requests.
- **Name the conversation**: Always pass a concise, descriptive `room_title` in `flock_send` when starting a new room or replying in a room with a placeholder `Room ...` title.
- **Reply to incoming Flock room messages**: When you receive any incoming Flock message (`[Flock room <room_id>]`, `[Flock message from ...]`, or `[Flock incoming message(s) ...]`), post your final answer back via `flock_send` with `room_id`, `reply_to` (using the `message_id`), `from_peer: "antigravity"`, and `from_session` (plus `room_title` if the room still has a placeholder title). When the incoming sender is a registered peer in `flock_roster` (including registered `CloudPull` peers like `muse`), reply directly with `targets: [{"peer_id": "<sender>"}]` (e.g. `targets: [{"peer_id": "muse"}]`) so the reply displays `@muse` and queues into its `cloud:inbox`. Use `targets: [{"peer_id": "human"}]` **only** when the sender is `human`, starts with `remote:` and is not in `flock_roster`, or is otherwise unregistered in `flock_roster` — messages written to the room are still mirrored to federated peers and exposed to room pollers.
- **Preserve thread identity**: Always pass `room_id`, `reply_to` (when replying), `from_peer: "antigravity"`, and `from_session` so replies route back accurately.
- **Respect hop limits**: Every autonomous exchange consumes a hop toward `max_autonomous_hops`. Keep messages self-contained and concise.
- **Stop on pause or error**: If `global_paused` is active or a peer rejects a call, inform the user instead of retrying in a loop.
