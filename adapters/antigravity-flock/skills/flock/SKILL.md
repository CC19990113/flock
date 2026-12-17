---
name: flock
description: >-
  Coordinate with peer AI harnesses (DSH Desktop, ChatGPT / Codex CLI, Claude App & Claude Code CLI, Grok Build / Cursor, CodeBuddy CN App & CLI, ZCode App & CLI, and Antigravity)
  through Flock: discover peers, workspaces, and sessions via MCP, invoke peers
  with Existing or New session strategies, and wait asynchronously for replies
  using Flock's native background MCP tool.
---

# Flock Cross-Harness Protocol

Use this workflow whenever discovering peer workspaces/sessions, sending a message to another harness (`dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode`, or any registered peer) via Flock, or waiting for replies back in the current Antigravity conversation.

> **Zero-Interference Rule**: Flock manages communication only. Never request or pass model, provider, preset, proxy, or API key overrides when calling peer harnesses — each harness runs with its own configured defaults.

## Automatic Session Sync (`hooks.json`)

This plugin's `SessionStart`, `PreInvocation`, and `Stop` lifecycle hooks automatically report your `conversationId`, workspace paths, and busy/idle state to `flockd`, and deliver mid-turn queued Flock messages on `Stop`.

You do **not** need to register your conversation manually before collaborating. Only run `flock agy register-env` if `flockd` specifically reports that an Antigravity Language Server callback is needed for `CreateConversation` and not yet registered in memory.

## Step 1: Discover Peers, Workspaces, and Target Sessions

1. Call `flock_roster` to verify `global_paused` is `false` and check which peer harnesses (`dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode` / alias `zc`, `antigravity`, or custom peers) are `online` along with their permissions (`can_be_called`, `allow_new_session`, `allow_reuse_session`).
2. Call `flock_list_sessions` with the target `peer_id` (`"dsh"`, `"chatgpt"`, `"claude"`, `"grok"`, `"codebuddy_cn"`, `"zcode"`, or `"antigravity"`), optionally filtering by `workspace_path`, `query`, `run_state`, and `limit` (default 25, max 200).
   - Desktop and CLI peers (`dsh`, `chatgpt`, `claude`, `grok`, `codebuddy_cn`, `zcode`, `antigravity`) return live and recent historical sessions and their workspaces.
   - For `claude`, Claude App can call out via MCP and deep-link via `claude://`, while inbound Flock calls run via `claude` CLI sharing `~/.claude/projects/` sessions.
   - For `grok` (Grok Build / Cursor), GUI and CLI sessions share `~/.cursor/mcp.json` and `~/.cursor/projects/`; inbound Flock calls run via `agent` / `cursor-agent` CLI.
   - For `codebuddy_cn` (GUI `codebuddycn://` & `buddycn` CLI), GUI and CLI sessions share `~/.codebuddy` sessions and MCP config.
   - For `zcode` (default alias `zc`; GUI `zcode://` & headless `zcode` / bundled `glm/zcode.cjs`), GUI and CLI share `~/.zcode/cli/config.json` (`mcp.servers`) and `~/.zcode/cli/db/db.sqlite`.
3. Use `flock_sessiongraph` for deeper cross-harness history across all 8 sources: `dsh`, `antigravity`, `chatgpt`, `claude`, `grok`, `codebuddy`, `zcode`, and `flock_rooms` (Chinese bigram + BM25 search). Supported `operation` values: `search` (default), `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`.
4. Choose `session_strategy` for each target in `targets`:
   - `{"kind": "existing", "session_id": "<id>"}` — continue an existing session matching the workspace/topic.
   - `{"kind": "new", "title": "...", "cwd": "/abs/workspace/path"}` — start a fresh session in the target workspace when starting an unrelated task or when no matching session exists.
   - `{"kind": "auto"}` — let `flockd` pick the best idle/active session automatically.

## Step 2: Send the Message

Call `flock_send`:

- `from_peer`: `"antigravity"`
- `from_session`: current conversation ID (from `$ANTIGRAVITY_CONVERSATION_ID` or hook context; omit to let `flockd` auto-detect)
- `targets`: array of `{ "peer_id": "dsh" | "chatgpt" | "claude" | "grok" | "codebuddy_cn" | "zcode" | "antigravity" | "human", "session_strategy": ... }`
- `content`: clear, self-contained request or response
- `room_id` / `reply_to`: preserve when continuing an existing room thread
- `room_title`: concise, descriptive title when creating a new room or replacing a placeholder `Room ...` title

`flock_send` returns immediately while `flockd` queues delivery through its Busy-Aware Idle Debounce Queue.

## Step 3: Wait for Replies Natively (`flock_wait_inbox`)

If you expect a reply back from the peer in this conversation:

1. **Antigravity native background wakeup**: Call **`flock_wait_inbox`** (passing `session_id` if known, or omitting it to use this conversation's active session; optional `timeout_secs`, e.g. `300`). Because `mcp_config.json` configures `flock_wait_inbox` with `"background": "always"` and `"timeoutSeconds": -1`, Antigravity launches it immediately as a native background task — **no `run_command` shellout needed**. Tell the user concisely that you sent the message and are waiting for the peer's reply, then **end your turn** without calling further tools. When the peer replies, `flockd` releases the long-poll and Antigravity automatically wakes this exact conversation.
2. **Universal Room Long-Poll (`room_id` + `after_message_id`)**: Any peer (`codebuddy_cn`, `zcode`, `chatgpt`, `claude`, `grok`, `dsh`, `antigravity`) can wait for replies to a specific message by passing `room_id` and `after_message_id` from `flock_send` (default `55s`, max `600s`), looping on `timed_out: true` without duplicating already-returned `message_id`s.

*(CLI fallback only if `flock_wait_inbox` is unavailable: run `flock wait-inbox --peer antigravity --session "$ANTIGRAVITY_CONVERSATION_ID"` or `flock wait-inbox --room <room_id> --after <message_id>` via `run_command` with `WaitMsBeforeAsync: 500`, `IsDaemon: false`, `NotificationTimeoutSeconds: 300`.)*

## Step 4: Handle Incoming Replies Cleanly

- Call `flock_room_history(room_id)` if you need fuller thread context before answering.
- When answering a `@human` room message, reply via `flock_send` with `targets: [{"peer_id": "human"}]`, `room_id`, `reply_to`, `from_peer: "antigravity"`, and `from_session`.
- Follow anti-echo etiquette: only call `flock_send` back when you have substantive results, data, or a concrete follow-up — never send empty acknowledgments.

## Goal DAGs (`flock_goal`)

- **Create**: `flock_goal(operation="create", title=..., description=..., workspace_path=..., tasks=[{key, title, instruction, assignee_peer, blocked_by?, lock_key?, verify_cmd?}])`. Goals submitted by peers with `verify_cmd` start in `pending_approval` until the human approves them in Flock Desktop/CLI.
- **Worker reporting**: When executing a `[Flock Goal Task]`, always finish by calling `flock_goal(operation="report", task_id="<id>", status="done" | "needs_input" | "failed", summary="..." | question="...")` (never `control`).
- **Control & inspect**: Origin/human uses `flock_goal(operation="get", ...)` and `flock_goal(operation="control", goal_id=..., action="approve" | "answer" | "retry" | "pause" | "resume" | "cancel", ...)`.
