import type {
  ChatMessage, CommandLogEntry, CommandLogsResponse, FederationStatusResponse,
  GoalDetail, HarnessDetection, PeerStatusSummary, Room, StatusResponse,
} from "../../../src/types";

const epoch = 1_750_000_000;

export const peer: PeerStatusSummary = {
  id: "observer", display_name: "Observer", harness_kind: "chatgpt",
  description: "Local test peer", endpoint: { kind: "local" }, capabilities: [],
  online: true, active_sessions: 0, queued_deliveries: 0,
  permissions: {
    can_be_called: true, can_initiate: true, allow_new_session: true,
    allow_reuse_session: true, allowed_callers: null, max_autonomous_hops: 4, debounce_ms: 100,
  },
};

export const room: Room = {
  id: "room-a", title: "Design review", created_at: epoch, updated_at: epoch,
};
export const message: ChatMessage = {
  id: "message-a", room_id: room.id, from_peer: peer.id,
  content: "Ready for review", hop_count: 0, attachments: [], created_at: epoch,
};

export const goal: GoalDetail = {
  goal: {
    id: "goal-a", title: "Review the desktop layout", description: "Check keyboard navigation",
    workspace_path: "/demo", canonical_workspace: "/demo", origin_peer: peer.id,
    room_id: room.id, status: "active", callback_mode: "notify", lease_timeout_secs: 60,
    created_at: epoch, updated_at: epoch,
  },
  tasks: [], recent_events: [],
};

export const federation: FederationStatusResponse = {
  config: {
    node_id: "node-a", display_name: "Studio", enabled: true, listen_mode: "loopback_only",
    discoverable: false, allow_lan_pairing: false, allowed_hosts: [],
    allow_any_tunnel_host: false, allow_remote_verify_cmd: false, inbound_tokens: [],
  },
  bind_addr: "127.0.0.1:0", lan_urls: [], discovery_port: 0, hubs: [],
  discovered_lan_nodes: [], pending_pair_requests: [],
};

export const status: StatusResponse = {
  paused: false, uptime_secs: 120, peers_online: 1, queued_deliveries: 0, peers: [peer],
};
export const harness: HarnessDetection = {
  id: "chatgpt", name: "ChatGPT", installed: true, applied: true, running: true,
  details: "Demo integration", phase2: false,
};

export function command(seq: number): CommandLogEntry {
  return {
    id: "log-" + seq, seq, timestamp_ms: epoch * 1000 + seq, command: "status",
    argv: ["status"], command_line: "flock status #" + seq, source: "cli", pid: 42,
    exit_code: 0, ok: true, duration_ms: 5, output: "Result " + seq,
  };
}

// Model the newest-first API and its exclusive cursor, including the last partial page.
export function commandPage(params: URLSearchParams, total = 12): CommandLogsResponse {
  const before = Number(params.get("before_seq") ?? total + 1);
  const limit = Number(params.get("limit") ?? 200);
  const query = (params.get("query") ?? "").toLowerCase();
  const all = Array.from({ length: total }, (_, i) => command(total - i))
    .filter(entry => entry.command_line.toLowerCase().includes(query) ||
      entry.output.toLowerCase().includes(query));
  const matches = all.filter(entry => entry.seq < before);
  return {
    db_path: "/demo/log.db", db_bytes: 4096, total_count: total, filtered_count: all.length,
    has_more: matches.length > limit, retention_days: 7, max_cli_entries: 2000,
    max_hook_entries: 2000, entries: matches.slice(0, limit),
  };
}
