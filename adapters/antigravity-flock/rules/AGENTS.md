# Flock Multi-Harness Collaboration Rules

Flock connects Antigravity with peer AI harnesses over a local communication bus (`flockd`):

- `antigravity` — Antigravity IDE
- `dsh` — DeepSeek Harness Desktop
- `claude` — Claude Code CLI
- `codex` — Codex CLI
- `opencode` — OpenCode CLI
- `gemini` — Gemini CLI

Flock manages **communication only** and never alters, overrides, or exposes any harness's models, providers, presets, proxies, or API keys.

## Available Flock MCP Tools

- `flock_roster`: List all configured peers (`antigravity`, `dsh`, `claude`, `codex`, `opencode`, `gemini`, and any custom peers), their capabilities, online state, permissions (`can_be_called`, `can_initiate`, `allow_new_session`, `allow_reuse_session`, `max_autonomous_hops`), and whether global pause (`global_paused`) is active.
- `flock_list_sessions(peer_id, workspace_path?, query?, run_state?, limit?)`: Discover live and recent historical sessions and workspaces on any peer (`dsh`, `claude`, `codex`, `opencode`, `gemini`, `antigravity`), returning `session_id`, `title`, `workspace_path`, `run_state`, `summary`, and `updated_at`, with optional workspace, search query, run state, or limit filters (default 25, max 200).
- `flock_sessiongraph(operation?, query?, session_id?, workspace?, source?, ...)`: 9-operation cross-harness history search & inspection (`search` default with Chinese bigram + BM25 ranking, `session`, `event`, `trace`, `timeline`, `workspaces`, `status`, `touched`, `index`) across `dsh`, `codex`, `antigravity`, `claude`, and `flock_rooms`.
- `flock_send(from_peer?, from_session?, room_id?, room_title?, targets, content, reply_to?, attachments?)`: Non-blocking send into a Flock room targeting one or more peers (`dsh`, `claude`, `codex`, `opencode`, `gemini`, or `human` when replying directly to a human-initiated room). Always pass a concise, descriptive `room_title` when creating a new room or naming an untitled placeholder room. Respects peer permissions, hop limits, and busy-aware idle debouncing.
- `flock_room_history(room_id, limit?)`: Read prior messages in a Flock room for context.
- `flock_report_status(peer_id, session_id, run_state, title?, workspace_path?, summary?)`: Report session status updates if needed.
- `flock_mcp_list(server?, query?)`: List Flock-managed MCP servers and cached tool names/descriptions enabled for `antigravity`, optionally filtered by `server` ID or keyword `query`.
- `flock_mcp_schema(server, tool)`: Fetch the full `inputSchema` and description for a specific tool on a Flock-managed MCP server.
- `flock_mcp_call(server, tool, arguments?)`: Invoke a tool on a Flock-managed MCP server by `server` ID, `tool` name, and optional JSON object `arguments`.

## Autonomous Discovery & Session Strategy

Before calling another harness (`dsh`, `claude`, `codex`, `opencode`, or `gemini`):

1. Check `flock_roster` first. Do not send if `global_paused` is `true` or if the target peer has `can_be_called: false` or `online: false`.
2. Discover workspaces and sessions with `flock_list_sessions(peer_id, ...)` (and `flock_sessiongraph` if searching older context) to decide the right `session_strategy`:
   - **Resume an existing session (`{"kind": "existing", "session_id": "<id>"}`)** when continuing an ongoing topic or working in the same `workspace_path`, provided `allow_reuse_session` is `true`. Prefer `idle` sessions when available; queued messages to a `busy` session wait safely via Flock's Busy-Aware Idle Debounce Queue.
   - **Start a new session (`{"kind": "new", "title": "...", "cwd": "/abs/workspace/path"}`)** when starting an unrelated task, targeting a workspace with no matching session, or when `allow_reuse_session` is `false` (and `allow_new_session` is `true`). Always pass `cwd` when starting a workspace-scoped task in `dsh`, `claude`, `codex`, `opencode`, or `gemini`.
   - **Use `{"kind": "auto"}`** when you want `flockd` to pick the best active/idle session automatically.
3. Activate the `flock` skill whenever initiating a multi-harness exchange or waiting for replies in the current conversation.

## Anti-Echo & Etiquette

- **No ping-pong acknowledgments**: Do not send a reply that only says "thanks", "got it", or "acknowledged". Reply only when you have actionable findings, a substantive answer, or a specific follow-up request.
- **Name the conversation**: Whenever you initiate a new Flock room or reply in a room that still has a placeholder `Room ...` title, pass a concise, descriptive `room_title` in `flock_send` summarizing the task/topic.
- **Reply to human room messages**: When you receive a `[Flock message from @human in room <room_id> (message_id: <id>)]` message, post your answer back into the Flock Room via `flock_send` using `room_id`, `reply_to`, `from_peer: "antigravity"`, `from_session`, and `targets: [{"peer_id": "human"}]` (and include `room_title` if the room still has a placeholder title).
- **Preserve thread identity**: Always pass the current `room_id` and `reply_to` (when replying) and include `from_peer: "antigravity"` and `from_session` so responses route back accurately.
- **Respect hop limits**: Each autonomous exchange consumes a hop toward `max_autonomous_hops`. Keep messages self-contained and concise to resolve tasks in minimal turns.
- **Stop on pause or error**: If `global_paused` is active or a peer rejects a call, inform the user instead of retrying in a loop.
