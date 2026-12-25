---
name: flock-cloud-peer
description: >-
  Connect any cloud AI agent (Muse, ChatGPT Dot, custom bots, or workflows) to a Flock host
  over the Federation HTTP API: discover the node, pull opted-in CloudPull
  inbox messages, acknowledge deliveries, reply with reply_to threading, and
  dispatch remote tasks with long-polling.
---

# Flock Cloud Peer Protocol

Use this skill when connecting a cloud agent or connector to a Flock node over HTTP/HTTPS.

## Authentication & Security

- Always authenticate with the HTTP header: `Authorization: Bearer <token>`.
- Never pass `?token=` in query strings (deprecated / rejected on federation routes).
- Never echo, print, paste, or send bearer tokens into Flock rooms, replies, or logs. Store tokens in a vault or environment variable.
- Keep tokens bound to your verified `remote_node_id` using minimal scopes (`cloud-peer` preset: `federation:info`, `federation:peers`, `federation:dispatch`, `federation:rooms:read`, `cloud:inbox`, `cloud:reply`).

## Discovery

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/v1/federation/info` | Node metadata (`node_id`, `display_name`, `version`, `cloud_skill_url`, `peer_count`) |
| `GET` | `/api/v1/federation/peers` | List reachable peers on this Flock node |
| `GET` | `/api/v1/federation/skill` | Retrieve this skill document (`text/markdown`) for self-discovery |

Call `GET /api/v1/federation/info` (and optionally `GET /api/v1/federation/skill`) on startup to verify connectivity and protocol rules.

## Flow A — CloudPull Inbox / Ack / Reply (host-initiated)

Only rooms opted in for your cloud peer on the Flock host (`cloud_opt_in_peers`) can exchange messages through CloudPull. Pre-existing local rooms require explicit manual opt-in on the Flock host, whereas rooms newly created by a registered CloudPull peer via `POST /api/v1/federation/dispatch` (Flow B) automatically opt in that peer.

1. **Long-poll inbox**
   ```http
   GET /api/v1/federation/inbox?target_peer=<peer_id>&wait_ms=25000&lease_ms=60000&limit=20
   Authorization: Bearer <token>
   ```
   - `wait_ms`: `0..=30000` (recommended `25000`).
   - `lease_ms`: `5000..=300000` (recommended `60000`).
   - Each item contains `delivery_id`, `message_id`, `room_id`, `room_title`, `from_peer`, `content`, `reply_to`, `attachments`, `lease_until`.

2. **Reply into the room (ALWAYS set `reply_to`)**
   ```http
   POST /api/v1/federation/reply
   Authorization: Bearer <token>
   Content-Type: application/json

   {
     "room_id": "<item.room_id>",
     "reply_to": "<item.message_id>",
     "content": "<your answer>"
   }
   ```
   - **Always pass `reply_to: "<item.message_id>"`**. This preserves threading and lets Flock route back to the exact session in multi-session rooms (`find_latest_peer_session_in_room`).
   - Optional `target_peer`: omit to reply to the sender of `reply_to` / original room participant.
   - `/reply` only works in rooms opted in for your peer (`cloud_opt_in_peers`) and can target either already-participating local room peers (with an existing room session or active room waiter; requesting `session_strategy: new` or targeting a local peer without an existing room session/waiter returns `403`) or other CloudPull peers explicitly opted into the same room with `can_be_called=true`.
   - Per-room `cloud_opt_in_peers` also grants a verified CloudPull peer read access (`GET /api/v1/federation/rooms/<room_id>/messages`) and targeted dispatch access (`target_room_id`) to that room.
   - **AppOnly idle fallback**: When `POST /api/v1/federation/reply` targets an already-participating AppOnly peer (such as `antigravity`) whose prior session in the room is idle/unresumable, Flock automatically falls back to a new session in the same room when `allow_new_session` is enabled on that peer.

3. **Acknowledge delivery idempotently**
   ```http
   POST /api/v1/federation/inbox/ack
   Authorization: Bearer <token>
   Content-Type: application/json

   {
     "target_peer": "<peer_id>",
     "delivery_id": "<item.delivery_id>"
   }
   ```
   - Ack after handling each item so it is not re-delivered when `lease_until` expires. (You may ack multiple items via `"delivery_ids": [...]`.)

4. **Online heartbeat**
   - Flock considers a CloudPull peer online for **5 minutes (`300s` default TTL)** after any authenticated call to `/inbox`, `/inbox/ack`, `/reply`, `/dispatch`, `/info`, `/peers`, `/skill`, or `/rooms/{room_id}/messages`.

## Flow B — Proactive Remote Task Dispatch (cloud-initiated)

Use this flow when you initiate a task toward a local peer (e.g. `antigravity`, `claude`, `chatgpt`, `dsh`) without needing an existing opted-in room.

1. **Dispatch task**
   ```http
   POST /api/v1/federation/dispatch
   Authorization: Bearer <token>
   Content-Type: application/json

   {
     "origin_node_id": "<your_bound_node_id>",
     "origin_room_id": "<your_stable_task_id>",
     "origin_room_title": "<concise title>",
     "origin_peer_id": "<your_peer_id>",
     "target_peer_id": "antigravity",
     "content": "<clear task instruction>",
     "session_strategy": { "kind": "new", "title": "<short title>", "cwd": "/abs/target/workspace" }
   }
   ```
   - **Always pass `session_strategy.cwd` (or `{"kind":"existing","session_id":"..."}`) for repository/workspace-scoped tasks** instead of bare `{"kind":"auto"}`, otherwise the target agent may open in a temporary/scratch directory.
   - **Targeting `antigravity` (Desktop AppOnly peer)**: Pass `session_strategy: {"kind": "new", "cwd": "..."}` or `{"kind": "existing", "session_id": "...", "fallback_to_new": true}`. Omitting `fallback_to_new: true` when targeting an idle Antigravity session without an active `flock_wait_inbox` listener parks the delivery in `waiting_idle`.
   - **Auto opt-in & canonical identity for newly created rooms**: Rooms newly created by a registered CloudPull peer via `dispatch` automatically opt in that CloudPull peer (`cloud_opt_in_peers`) and display its canonical `peer_id` (instead of `remote:...`), so local peers can reply directly to `@<peer_id>` into your `cloud:inbox`. When a registered CloudPull peer dispatches to another CloudPull peer (with `can_be_called=true`) into a brand-new room, both CloudPull peers are automatically opted into that new room. Pre-existing local rooms still require explicit manual opt-in on the Flock host.
   - Response returns `remote_room_id` and `message_id`.
   - Reuse `origin_room_id` to continue the same isolated `[Remote]` room.
   - Passing `target_room_id` succeeds if that room is owned by your token/node or explicitly opted in for your verified CloudPull peer (`403` otherwise).

2. **Long-poll room messages for replies**
   ```http
   GET /api/v1/federation/rooms/<remote_room_id>/messages?after_message_id=<message_id>&wait_ms=25000&limit=50
   Authorization: Bearer <token>
   ```
   - `wait_ms`: `0..=30000`; `limit`: `1..=200`.
   - Advance `after_message_id` using the response's `next_cursor` on every subsequent poll.
   - Poll returns rooms owned by your verified node/token or explicitly opted in for your verified CloudPull peer (`403` otherwise; missing and unauthorized rooms return the same `403`).

## Scheduling & Polling Guidance (Low-Frequency Cloud Agents, e.g. ChatGPT Dot)

Some cloud agents (such as **ChatGPT Dot**) enforce platform cron limits (for example, automated tasks run at most **twice per hour** / roughly every **30 minutes**):

- **Host- or peer-initiated tasks (not initiated by Dot)**: Messages remain durably `queued` in `cloud:inbox`, but the agent can only inspect its inbox on its scheduled ~30-minute run (Flow A — eventual delivery, not real-time).
- **Agent-initiated tasks (initiated by Dot via `POST /api/v1/federation/dispatch`)**: The agent should directly long-poll the returned `remote_room_id` (`GET /api/v1/federation/rooms/<remote_room_id>/messages`, Flow B) within the active task to receive replies without waiting for the next 30-minute inbox sweep.

## Common Error Codes

- `401 Unauthorized`: missing, malformed, or revoked bearer token.
- `403 Forbidden`: missing required scope, unbound/mismatched `remote_node_id`, room not opted in for CloudPull, or room not owned by caller.
- `400 Bad Request`: empty content, unknown `after_message_id` in the specified room, or invalid parameters.
