---
name: flock
description: >-
  Coordinate with peer AI harnesses (DSH Desktop, Claude Code, Codex, OpenCode,
  and Gemini CLI) through Flock: register the current Antigravity conversation
  environment with flockd, discover peers, workspaces, and sessions via MCP,
  autonomously invoke peers with Existing or New session strategies, and wait
  asynchronously for replies to wake up this conversation.
---

# Flock Cross-Harness Protocol

Use this workflow whenever discovering workspaces/sessions or sending a message to another harness (`dsh`, `claude`, `codex`, `opencode`, `gemini`) via Flock, or waiting for a reply back in the current Antigravity conversation.

> **Zero-Interference Rule**: Flock manages communication only. Never request or pass model, provider, preset, proxy, or API key overrides when calling peer harnesses — each harness runs with its own configured defaults.

## Step 1: Register Current Conversation Environment

Register this conversation's in-memory LS callback handle with `flockd` so replies can wake or route back to it (tokens stay strictly in `flockd` memory and are never written to disk):

```bash
flock agy register-env
```

Verify the command exits `0`. (`flock agy register-env` reads `ANTIGRAVITY_CONVERSATION_ID`, `ANTIGRAVITY_LS_ADDRESS`, `ANTIGRAVITY_CSRF_TOKEN`, and optional `ANTIGRAVITY_PROJECT_ID` from your shell environment.)
On Windows, if `flock` is not yet in `PATH` in an already-open shell, invoke `%LOCALAPPDATA%\Flock\resources\flock.exe` (or `%ProgramFiles%\Flock\resources\flock.exe`).

## Step 2: Discover Peers, Workspaces, and Target Sessions

1. Call `flock_roster` to verify `global_paused` is `false` and check which peer harnesses (`dsh`, `claude`, `codex`, `opencode`, `gemini`) are `online` and their permissions (`can_be_called`, `allow_new_session`, `allow_reuse_session`).
2. Call `flock_list_sessions` with the target `peer_id` (`"dsh"`, `"claude"`, `"codex"`, `"opencode"`, or `"gemini"`), optionally filtering with `workspace_path`, `query`, `run_state`, and `limit` (default 25, max 200).
   - For desktop peers (`dsh`, `antigravity`), this lists live sessions and their workspaces.
   - For CLI peers (`claude`, `codex`, `opencode`, `gemini`), this merges active runs with discovered historical sessions and workspaces so you can accurately choose between resuming an existing session or starting a fresh one.
3. Use `flock_sessiongraph` when you need deeper cross-harness history across `dsh`, `codex`, `antigravity`, `claude`, and `flock_rooms` (Chinese bigram + BM25 search). Supported `operation` values: `search` (default), `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`.
4. Choose the `session_strategy` for each target in `targets`:
   - `{"kind": "existing", "session_id": "<id>"}` — resume an existing session matching the workspace/topic (for CLI peers this resumes the historical session in its workspace; for `dsh` it injects into the live session).
   - `{"kind": "new", "title": "...", "cwd": "/abs/path/to/workspace"}` — start a fresh session in the target workspace when beginning an unrelated task or when no matching session exists.
   - `{"kind": "auto"}` — let `flockd` select the best idle/active session automatically.

## Step 3: Send the Message

Call `flock_send`:

- `from_peer`: `"antigravity"`
- `from_session`: current `$ANTIGRAVITY_CONVERSATION_ID` (if known, or omit if auto-detected)
- `targets`: array of `{ "peer_id": "dsh" | "claude" | "codex" | "opencode" | "gemini" | "human", "session_strategy": ... }`
- `content`: clear, self-contained request or response
- `room_id` / `reply_to`: preserve if continuing an existing room thread
- `room_title`: concise, descriptive conversation title chosen by you when starting a new room or renaming a placeholder `Room ...` thread

`flock_send` returns immediately while `flockd` queues the delivery through its Busy-Aware Idle Delivery Queue (waiting for target idle + debounce window). For CLI peers (`claude`, `codex`, `opencode`, `gemini`), `flockd` executes the peer asynchronously and posts its reply directly back into the room.

## Step 4: Wait for Replies in This Conversation

If you expect a reply back from the peer in this conversation, spawn a background listener using `run_command` with `WaitMsBeforeAsync: 500` and `NotificationTimeoutSeconds: 300`:

```bash
flock wait-inbox --peer antigravity --session "$ANTIGRAVITY_CONVERSATION_ID"
```

- Set `WaitMsBeforeAsync` to `500` (and `IsDaemon: false`).
- Tell the user concisely that you sent the message and are waiting for the peer's reply, then **end your turn** without calling more tools.
- When the peer replies (whether from `dsh` or from a CLI peer like `claude`, `codex`, `opencode`, or `gemini`), `flockd` releases the long-poll, the background command completes, and the system automatically wakes this exact conversation with the delivered message(s).

## Step 5: Handle Incoming Replies Cleanly

- Read `flock_room_history(room_id)` if you need fuller context before answering.
- Follow anti-echo etiquette: only call `flock_send` back if there is substantive new work, data, or a question; do not send empty acknowledgments.
