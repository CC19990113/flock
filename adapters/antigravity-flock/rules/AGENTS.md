# Flock Multi-Harness Collaboration Rules

Flock connects Antigravity with peer AI harnesses (such as DeepSeek Harness Desktop) over a local communication bus (`flockd`). Flock manages **communication only** and never alters models, providers, presets, or credentials.

## Available Flock MCP Tools

- `flock_roster`: List configured peers, their capabilities, online state, permissions (`can_be_called`, `can_initiate`, `allow_new_session`, `allow_reuse_session`, `max_autonomous_hops`), and whether global pause (`global_paused`) is active.
- `flock_list_sessions(peer_id, workspace_path?, query?, run_state?, limit?)`: Inspect existing sessions on a peer (`session_id`, `title`, `workspace_path`, `run_state`, `summary`, `updated_at`), optionally filtering by workspace, search query, run state, or limit (default 25, max 200).
- `flock_sessiongraph(operation?, query?, session_id?, workspace?, source?, ...)`: 9-operation cross-harness history search & inspection (`search` default with Chinese bigram + BM25 ranking, `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`) across `dsh`, `codex`, `antigravity`, `claude`, and `flock_rooms`.
- `flock_send(from_peer?, from_session?, room_id?, targets, content, reply_to?, attachments?)`: Non-blocking send into a Flock room. Respects peer permissions, hop limits, and busy-aware idle debouncing.
- `flock_room_history(room_id, limit?)`: Read prior messages in a Flock room for context.
- `flock_report_status(peer_id, session_id, run_state, title?, workspace_path?, summary?)`: Report session status updates if needed.

## Autonomous Calling & Session Strategy

Before calling another harness:

1. Check `flock_roster` first. Do not send if `global_paused` is `true` or if the target peer has `can_be_called: false`.
2. Call `flock_list_sessions` on the target peer to decide the best `session_strategy`:
   - **Reuse an existing session (`Existing { session_id }`)** when continuing an ongoing topic or working in the same `workspace_path`, provided `allow_reuse_session` is `true`. Prefer `Idle` sessions when available; queued messages to a `Busy` session wait until it becomes idle.
   - **Use `Auto`** when the daemon should pick the best active/idle session automatically.
   - **Create a new session (`New { title, cwd }`)** only when starting an unrelated task, when no suitable session exists, or when `allow_reuse_session` is `false` (and `allow_new_session` is `true`).
3. Activate the `flock` skill whenever initiating a multi-harness exchange or waiting for replies in the current conversation.

## Anti-Echo & Etiquette

- **No ping-pong acknowledgments**: Do not send a reply that only says "thanks", "got it", or "acknowledged". Reply only when you have actionable findings, a substantive answer, or a specific follow-up request.
- **Preserve thread identity**: Always pass the current `room_id` and `reply_to` (when replying) and include `from_peer: "antigravity"` and `from_session` so responses route back accurately.
- **Respect hop limits**: Each autonomous exchange consumes a hop toward `max_autonomous_hops`. Keep messages self-contained and concise to resolve tasks in minimal turns.
- **Stop on pause or error**: If `global_paused` is active or a peer rejects a call, inform the user instead of retrying in a loop.
