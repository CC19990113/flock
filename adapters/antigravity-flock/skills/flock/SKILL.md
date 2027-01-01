---
name: flock
description: >-
  Coordinate with peer AI harnesses (DSH Desktop, ChatGPT / Codex CLI, Claude App & Claude Code CLI, Grok Build / Cursor, CodeBuddy CN App & CLI, ZCode App & CLI, Qoder, Kimi Code, and Antigravity)
  through Flock: discover peers, workspaces, and sessions via MCP, invoke peers
  with Existing or New session strategies, and wait asynchronously for replies
  using Flock's native background MCP tool.
---

# Flock Cross-Harness Protocol

Use this workflow whenever discovering peer workspaces/sessions, sending a message to another harness (`dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode`, `qoder`, `kimi`, or any registered peer) via Flock, or waiting for replies back in the current Antigravity conversation.

> **Zero-Interference Rule**: Flock manages communication only. Never request or pass model, provider, preset, proxy, or API key overrides when calling peer harnesses — each harness runs with its own configured defaults.

## Automatic Session Sync (`hooks.json`)

This plugin's `SessionStart`, `PreInvocation`, and `Stop` lifecycle hooks automatically report your `conversationId`, workspace paths, and busy/idle state to `flockd`, and deliver mid-turn queued Flock messages on `Stop`.

You do **not** need to register your conversation manually before collaborating. Only run `flock agy register-env` if `flockd` specifically reports that an Antigravity Language Server callback is needed for `CreateConversation` and not yet registered in memory.

## Recall and save local memory

When `flock_memory` is available, use it directly in the current session. The lifecycle hooks sync session status. Saving a durable note takes a separate call.

1. At session start, call `flock_memory(action="context", workspace="<absolute path or Vault partition>", max_tokens=500)`. Only published notes appear in startup context. For a specific question, use `action="index", mode="vault", query="…"` to search published notes. With `mode="combined"`, supply the exact absolute workspace path to include separate local history evidence.
2. Proactively save explicit, lasting preferences (`user`), reusable corrections (`feedback`) and confirmed project decisions (`project`). Check `action="vault_list"` first. Write one short rule per note, leave automatic drafts for review, and omit secrets, transcripts, agent proposals, and temporary instructions. For example, after the user confirms the repository's package manager, call `flock_memory(action="vault_save", scope="workspace", workspace="<absolute path>", type="project", content="Use pnpm for dependency changes in this repository.")`. Use `scope="global"` without `workspace` only for rules that apply across projects.
3. For updates or confirmed removals (`action="vault_delete"`), pass the original scope, note `id` and current ETag as `if_match`. Preview `action="vault_consolidate", dry_run=true` and review `would_remove` before applying with the preview ETag. Writes and previews require admin access. If the module reports `module_not_ready`, retry after startup. Report a save only after it succeeds.

## Step 1: Discover Peers, Workspaces, and Target Sessions

1. Call `flock_roster` to verify `global_paused` is `false` and check which peer harnesses (`dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode` / alias `zc`, `qoder` / alias `qodercli`, `kimi` / alias `kimi-code`, `antigravity`, or custom peers) are `online` along with their permissions (`can_be_called`, `allow_new_session`, `allow_reuse_session`).
2. Call `flock_list_sessions` with the target `peer_id` (`"dsh"`, `"chatgpt"`, `"claude"`, `"grok"`, `"codebuddy_cn"`, `"zcode"`, `"qoder"`, `"kimi"`, or `"antigravity"`), optionally filtering by `workspace_path`, `query`, `run_state`, and `limit` (default 25, max 200). Returns both `sessions` and known `workspaces` (including registered IDE/harness projects even before any session exists).
   - Desktop and CLI peers (`dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode`, `qoder`, `kimi`, `antigravity`) return live and recent historical sessions and their workspaces.
   - For `claude`, Claude App can call out via MCP and deep-link via `claude://`, while inbound Flock calls run via `claude` CLI sharing `~/.claude/projects/` sessions.
   - For `grok` (Grok Build / Cursor), GUI and CLI sessions share `~/.cursor/mcp.json` and `~/.cursor/projects/`; inbound Flock calls run via `agent` / `cursor-agent` CLI.
   - For `codebuddy_cn` (GUI `codebuddycn://` & `buddycn` CLI), GUI and CLI sessions share `~/.codebuddy` sessions and MCP config.
   - For `zcode` (default alias `zc`; GUI `zcode://` & headless `zcode` / bundled `glm/zcode.cjs`), GUI and CLI share `~/.zcode/cli/config.json` (`mcp.servers`) and `~/.zcode/cli/db/db.sqlite`.
   - For `qoder` (default alias `qodercli`; GUI `qoder://` & headless `qoder` / `qodercli` CLI), GUI and CLI share `~/.qoder/settings.json` (`mcpServers.flock`) and `~/.qoder/projects/`.
   - For `kimi` (default alias `kimi-code`; `MoonshotAI/kimi-code` `kimi` CLI & `Kimi Code.app`), sessions live under `~/.kimi-code/sessions/` and MCP config lives in `~/.kimi-code/mcp.json`.
3. Use `flock_sessiongraph` for deeper cross-harness history across all 10 sources: `dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, `codebuddy`, `zcode`, `qoder`, `kimi`, and `flock_rooms` (Chinese bigram + BM25 search). Baseline `operation` values: `search` (default), `recall`, `session`, `event`, `trace`, `timeline`, `workspaces` (supports `source` & `workspace` filters and includes registered IDE workspaces even before any session exists), `status`, `touched`, `index`. Use `node="local"` to stay on this machine. For `search` and `recall`, omitting `node` or passing `node="all"` includes online enabled hubs. Use a paired Hub ID or prefix to target one remote. Reuse the `nodeId` from the selected card for `session` and `event`. See [docs/sessiongraph.md](../../../../docs/sessiongraph.md#english) for baseline vs. Memory v2 architecture (Markdown Vault, L1–L4 progressive disclosure, and `SCHEMA_VERSION=7`).
4. Choose `session_strategy` for each target in `targets`:
   - `{"kind": "existing", "session_id": "<id>"}` — continue an existing session matching the workspace/topic.
   - `{"kind": "new", "title": "...", "cwd": "/abs/workspace/path"}` — start a fresh session in the target workspace (**required for repository/workspace-scoped tasks** so the peer does not open in a temporary/scratch directory).
   - `{"kind": "auto"}` — only for non-workspace chats or continuing an existing room thread. `flock_send` returns explicit `hints` when a coding peer is invoked without `cwd` or `session_id`.

## Step 2: Send the Message

Call `flock_send`:

- `from_peer`: `"antigravity"`
- `from_session`: current conversation ID (from `$ANTIGRAVITY_CONVERSATION_ID` or hook context; omit to let `flockd` auto-detect)
- `targets`: array of `{ "peer_id": "dsh" | "chatgpt" | "claude" | "grok" | "codebuddy_cn" | "zcode" | "qoder" | "kimi" | "antigravity" | "<registered_peer>" | "<prefix>:<peer>" | "human", "session_strategy": ... }`
- `content`: clear, self-contained request or response
- `room_id` / `reply_to`: preserve when continuing an existing room thread
- `room_title`: concise, descriptive title when creating a new room or replacing a placeholder `Room ...` title

`flock_send` returns immediately while `flockd` queues delivery through its Busy-Aware Idle Debounce Queue.

### Scheduled room messages (`flock_schedule`)

For a scheduled prompt, skip the immediate `flock_send` above. Use `flock_schedule` with `operation` set to `create`, `list`, `get`, `update` or `delete` to manage one-time and recurring tasks. Use `run_now` for an immediate dispatch and `runs` to check the result. Deleting a task also deletes its run history.

Keep one `targets` entry per selection. Two `existing` routes with different `session_id` values on `chatgpt` plus one `kimi` route produce one room message and three deliveries when all succeed. Only room membership is deduplicated by `peer_id`. For `new` routes, an empty `cwd` inherits the task's `default_cwd`. See [docs/schedules.md](../../../../docs/schedules.md#english) for examples and partial failures.

### In-room approvals (`flock_request_approval`)

Use `flock_request_approval` to pause for explicit human approval inside a Flock room before running sensitive actions. It returns `id`, `status`, `decision`, `note`, `scope`, and `expired`.

## Step 3: Wait for Replies Natively (`flock_wait_inbox`)

Use `flock_wait_inbox` for **both** normal chats and Goal DAGs:

1. **Goal DAGs (`goal_id` + `wait_cursor`, or `session_id`)**:
   - Prefer `flock_wait_inbox(goal_id="<goal_id>", after_message_id="<wait_cursor>", timeout_secs=300)` — wakes immediately on task completion/failure, attention/approval requests, or terminal completion and includes a compact `goal` snapshot.
   - Even if you wait with `flock_wait_inbox(session_id="<conversation_id>")`, Goal attention/completion events for Goals started by that session now wake the active waiter directly (even under default `callback_mode="notify"`).
2. **Normal Chats (`room_id` + `after_message_id`, or `session_id`)**:
   - **Room long-poll (recommended when tracking a specific thread)**: Pass `room_id` and `after_message_id` from `flock_send` (default `300s` for Antigravity, `55s` for other peers, max `1800s`). Already-consumed room messages automatically mark pending Antigravity deliveries `delivered` so `Stop` hooks won't replay them twice.
   - **Antigravity native session wakeup**: Pass `session_id` (or omit it to resolve the active conversation). Because `mcp_config.json` configures `flock_wait_inbox` with `"background": "always"` and `"timeoutSeconds": -1`, Antigravity launches it natively in the background — tell the user concisely and **end your turn** without calling further tools.
3. **Resilient Relay on `timed_out: true` (for >5 min tasks)**:
   - Every `timed_out: true` response now includes `status_snapshot` (live peer `run_state`, `unresolved_deliveries`, `active_goals` / `goal`, and `hint`).
   - If the peer or Goal task is still `busy` / `running`, simply call `flock_wait_inbox` again (advancing `after_message_id` only past messages already returned) to relay cleanly; if peers are `idle` or a Goal needs attention/failed, inspect or handle it immediately.

*(CLI fallback only if `flock_wait_inbox` is unavailable: run `flock wait-inbox --peer antigravity --session "$ANTIGRAVITY_CONVERSATION_ID"`, `flock wait-inbox --room <room_id> --after <message_id>`, or `flock wait-inbox --goal <goal_id> --after <wait_cursor>` via `run_command` with `WaitMsBeforeAsync: 500`, `IsDaemon: false`, `NotificationTimeoutSeconds: 300`.)*

## Step 4: Handle Incoming Replies Cleanly

- Call `flock_room_history(room_id)` if you need fuller thread context before answering.
- When answering any incoming Flock room message (`[Flock room ...]`, `[Flock message from ...]`, or `[Flock incoming message(s) ...]`), reply via `flock_send` with `room_id`, `reply_to` (`message_id`), `from_peer: "antigravity"`, and `from_session`:
  - When the incoming sender is a registered peer in `flock_roster` (including registered `CloudPull` peers like `muse`), reply directly with `targets: [{"peer_id": "<sender>"}]` (e.g. `targets: [{"peer_id": "muse"}]`) so the reply displays `@muse` and queues into its `cloud:inbox`.
  - Use `targets: [{"peer_id": "human"}]` **only** when the sender is `human`, starts with `remote:` and is not in `flock_roster`, or is otherwise unregistered in `flock_roster`.
- Follow anti-echo etiquette: only call `flock_send` back when you have substantive results, data, or a concrete follow-up — never send empty acknowledgments.

## Goal DAGs (`flock_goal`)

- **Create**: `flock_goal(operation="create", title=..., description=..., workspace_path=..., tasks=[{key, title, instruction, assignee_peer, blocked_by?, lock_key?, verify_cmd?, workspace_path?}])`. For cross-machine tasks assigned to a remote peer (e.g. `win:claude`), set per-task `workspace_path` using that remote machine's own path. Goals submitted by peers with `verify_cmd` start in `pending_approval` until the human approves them in Flock Desktop/CLI.
- **Worker reporting**: When executing a `[Flock Goal Task]`, always finish by calling `flock_goal(operation="report", task_id="<id>", status="done" | "needs_input" | "failed", summary="..." | question="...")` (never `control`).
- **Control & inspect**: Origin/human uses `flock_goal(operation="get", ...)` and `flock_goal(operation="control", goal_id=..., action="approve" | "answer" | "retry" | "pause" | "resume" | "cancel", ...)`.
