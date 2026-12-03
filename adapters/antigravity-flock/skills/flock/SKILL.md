---
name: flock
description: >-
  Coordinate with peer AI harnesses (such as DSH Desktop) through Flock:
  register the current Antigravity conversation environment with flockd,
  discover peers and sessions via MCP, send messages, and wait asynchronously
  for replies to wake up this conversation.
---

# Flock Cross-Harness Protocol

Use this workflow whenever sending a message to another harness via Flock or waiting for a reply back in the current Antigravity conversation.

## Step 1: Register Current Conversation Environment

Register this conversation's in-memory LS callback handle with `flockd` so replies can wake or route back to it (tokens stay strictly in `flockd` memory and are never written to disk):

```bash
flock agy register-env
```

Verify the command exits `0`. (`flock agy register-env` reads `ANTIGRAVITY_CONVERSATION_ID`, `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and optional `ANTIGRAVITY_PROJECT_ID` from your shell environment.)

## Step 2: Inspect Roster and Target Sessions

1. Call `flock_roster` to verify `global_paused` is `false` and check target peer availability and permissions (`can_be_called`, `allow_new_session`, `allow_reuse_session`).
2. Call `flock_list_sessions` with the target `peer_id` (e.g. `"dsh"`), optionally filtering with `workspace_path`, `query`, `run_state`, and `limit` (default 25, max 200).
3. Use `flock_sessiongraph` when you need cross-harness history across `dsh`, `codex`, `antigravity`, `claude`, and `flock_rooms` (Chinese bigram + BM25 search). Supported `operation` values: `search` (default), `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index` (with optional `query`, `session_id`, `workspace`, `source`, `since`/`until`, `kinds`, `limit`, `dedupe_by_session`, `seq`, `window_before`/`window_after`, `force`).
4. Choose the `session_strategy` for `targets`:
   - `{"type": "Existing", "session_id": "<id>"}` (or matching schema) to continue work in a matching workspace/topic session.
   - `{"type": "Auto"}` to let `flockd` select the best session.
   - `{"type": "New", "title": "...", "cwd": "..."}` only for a fresh, unrelated task when no suitable session exists.

## Step 3: Send the Message

Call `flock_send`:

- `from_peer`: `"antigravity"`
- `from_session`: current `$ANTIGRAVITY_CONVERSATION_ID` (if known, or omit if auto-detected)
- `targets`: array with the chosen `peer_id` and `session_strategy`
- `content`: clear, self-contained request or response
- `room_id` / `reply_to`: preserve if continuing an existing room thread

`flock_send` returns immediately while `flockd` queues the delivery through its Busy-Aware Idle Delivery Queue (waiting for target idle + debounce window).

## Step 4: Wait for Replies in This Conversation

If you expect a reply back from the peer in this conversation, spawn a background listener using `run_command` with `WaitMsBeforeAsync: 500` and `NotificationTimeoutSeconds: 300`:

```bash
flock wait-inbox --peer antigravity --session "$ANTIGRAVITY_CONVERSATION_ID"
```

- Set `WaitMsBeforeAsync` to `500` (and `IsDaemon: false`).
- Tell the user concisely that you sent the message and are waiting for the peer's reply, then **end your turn** without calling more tools.
- When the peer replies, `flockd` releases the long-poll, the background command completes, and the system automatically wakes this exact conversation with the delivered message(s).

## Step 5: Handle Incoming Replies Cleanly

- Read `flock_room_history(room_id)` if you need fuller context before answering.
- Follow anti-echo etiquette: only call `flock_send` back if there is substantive new work, data, or a question; do not send empty acknowledgments.
