import type { Desktop } from "./desktop";
import { federation, goal, message, peer, room, status } from "../../tests/ui/shared/data";
import { recall, session, untagged } from "../../tests/ui/06/S1/cases";
import type {
  ChatMessage, GoalDetail, GoalTask, PeerStatusSummary, RemoteHubSummary, Room,
  SendMessageRequest, SendMessageResponse, SessionGraphQueryRequest,
  SessionGraphRecallResponse, SessionGraphSessionEntry, SessionGraphSessionResponse,
  SessionGraphTimelineResponse,
} from "../../src/types";

export const queryPath = "/api/v1/sessiongraph/query";
export const roomB: Room = {
  ...room, id: "room-b", title: "Review room", updated_at: room.updated_at - 1,
};
export const peerB: PeerStatusSummary = { ...peer, id: "reviewer", display_name: "Reviewer" };
const otherRoom = { ...room, title: "Initial room" };
const hub = (id: string, display_name: string, peer_prefix: string): RemoteHubSummary => ({
  id, display_name, peer_prefix, enabled: true, online: true, mode: "manual",
  url: "http://flock.test/" + id, fallback_urls: [], has_token: false, token_preview: "",
  remote_peers: [], auto_sync_peers: false, created_at: room.created_at, updated_at: room.updated_at,
});
const hubs = [hub("hub-e", "East lab", "east"), hub("hub-w", "West lab", "west")];

function task(key: string, title: string, blocked_by: string[]): GoalTask {
  return {
    id: "task-" + key, goal_id: "goal-b", key, title, instruction: title,
    assignee_peer: peer.id, blocked_by, status: blocked_by.length ? "pending" : "running",
    attempt: 1, retry_count: 0, created_at: room.created_at, updated_at: room.updated_at,
  };
}
export const reviewGoal: GoalDetail = {
  ...goal, goal: { ...goal.goal, id: "goal-b", room_id: roomB.id, title: "Review pipeline" },
  tasks: [task("prepare", "Prepare assets", []), task("review", "Review assets", ["prepare"])],
};

const entry = (seq: number, text: string): SessionGraphSessionEntry => ({
  seq, text, kind: "assistant", time: untagged.time + seq, clipped: false,
});

export type Boundary = "normal" | "siblings" | "ambiguous" | "overlap";
export function gate() {
  let release!: () => void;
  const wait = new Promise<void>(resolve => { release = resolve; });
  return { wait, release };
}

// Transport only. Every read is serialized by Playwright, including replayed rows.
export class MemoryScenario {
  readonly queries: SessionGraphQueryRequest[] = [];
  readonly sent: { roomId?: string; body: SendMessageRequest }[] = [];
  readonly reads: string[] = [];
  readonly history = new Map<string, ChatMessage[]>([
    [room.id, [message]],
    [roomB.id, [{ ...message, id: "review-start", room_id: roomB.id, content: "Review channel ready" }]],
  ]);
  rooms: Room[] = [otherRoom, roomB];
  peers: PeerStatusSummary[] = [peer, peerB];
  failOnce = false;
  beforeRead?: (request: SessionGraphQueryRequest) => Promise<void>;

  constructor(readonly desktop: Desktop, readonly boundary: Boundary = "normal") {
    const { http } = desktop;
    const metadata = http.get("POST " + queryPath)!;
    http.set("GET /api/v1/federation/status", () => ({ json: { ...federation, hubs } }));
    http.set("GET /api/v1/status", () => ({
      json: { ...status, peers: this.peers, peers_online: this.peers.filter(p => p.online).length },
    }));
    http.set("GET /api/v1/rooms", () => ({ json: { rooms: this.rooms } }));
    http.set("GET /api/v1/peers", () => ({ json: this.peers }));
    http.set("GET /api/v1/goals", () => ({ json: [goal, reviewGoal] }));
    http.set("GET /api/v1/peers/reviewer/sessions", () => ({ json: [] }));
    for (const { id } of this.rooms) {
      const path = "/api/v1/rooms/" + id + "/messages";
      http.set("GET " + path, () => {
        this.reads.push(id);
        const messages = this.history.get(id)!;
        return { json: { messages: [...messages] } };
      });
      http.set("POST " + path, (_, body) => this.send(body, id));
    }
    http.set("POST /api/v1/messages", (_, body) => this.send(body));
    http.set("POST " + queryPath, async (url, raw) => {
      const req: SessionGraphQueryRequest = JSON.parse(raw ?? "null");
      if (!req || !req.operation) return this.reject("missing-operation");
      this.queries.push(req);
      await this.beforeRead?.(req);
      if (req.operation === "workspaces") return metadata(url, raw);
      const remote = hubs.find(h => h.id === req.node);
      if (req.node && !remote && !["all", "local"].includes(req.node)) return this.reject("node");
      const origin = remote ? { nodeId: remote.id, peerPrefix: remote.peer_prefix } : {};
      const label = remote?.display_name ?? "Local";
      switch (req.operation) {
        case "timeline":
          return { json: { operation: "timeline", sessions: [], truncated: false } satisfies SessionGraphTimelineResponse };
        case "recall": {
          if (req.offset || !req.limit) return this.reject("recall-page");
          if (req.query === "offline-error") return { status: 503, json: { error: "Recall unavailable" } };
          if (req.query !== "build" && req.query !== "empty" && !req.has_errors) return this.reject("query");
          const cards = req.query === "build" ? [{
            ...untagged, ...origin, title: label + " record", digest: label + " build digest",
          }] : [];
          const totalChars = cards[0]?.digest.length ?? 0;
          return { json: {
            operation: recall.operation, ...origin, cards, total: cards.length, truncated: false,
            totalChars, estimatedTokens: Math.ceil(totalChars / 4),
          } satisfies SessionGraphRecallResponse };
        }
        case "session": {
          if (req.session_id !== session.sessionId) return this.reject("session");
          return { json: { ...this.window(req, label), ...origin } };
        }
        default:
          return this.reject("operation");
      }
    });
  }

  refresh(rooms: Room[], peers: PeerStatusSummary[]) {
    this.rooms = rooms;
    this.peers = peers;
    this.desktop.send({
      type: "snapshot",
      payload: { rooms, peers, paused: false, sessions: [], deliveries: [], goals: [goal, reviewGoal] },
    });
  }

  private reject(reason: string): never {
    this.desktop.errors.push("pr7-contract-" + reason);
    throw new Error("pr7-contract-" + reason);
  }

  private window(req: SessionGraphQueryRequest, label: string): SessionGraphSessionResponse {
    const anchor = entry(12, label + " anchor");
    const overlap = this.boundary === "overlap";
    const ambiguous = this.boundary === "ambiguous";
    let entries: SessionGraphSessionEntry[];
    let prevSeq: number | null = null;
    let nextSeq: number | null = null;
    let startSeq: number;
    let endSeq: number;
    if (req.around_seq === 12 && req.window_turns && req.before_seq == null && req.start_seq == null) {
      startSeq = 10;
      endSeq = 16;
      entries = [entry(10, "Opening context"), entry(11, "Window context"), anchor];
      if (this.boundary === "siblings") entries.push(entry(12, "Second sibling"), entry(12, "Third sibling"));
      prevSeq = 9;
      nextSeq = ambiguous ? 12 : 13;
    } else if (req.before_seq === 10 && req.start_seq == null && req.around_seq == null) {
      startSeq = 8;
      endSeq = 9;
      entries = [entry(8, "Earlier context"), entry(9, "Earlier boundary")];
    } else if (req.start_seq === (ambiguous ? 12 : 13) && req.before_seq == null && req.around_seq == null) {
      startSeq = req.start_seq;
      endSeq = req.end_seq ?? 16;
      if (ambiguous) {
        // No event ID. An equal JSON value at the inclusive cursor can be a second real row.
        entries = [anchor, entry(12, "Unambiguous sibling")];
        nextSeq = 12;
      } else {
        entries = [entry(13, "Later context"), entry(14, "Last context")];
        // The exact row below the requested cursor was already read. Both #13s are new.
        if (overlap) entries = [anchor, entries[0], entry(13, "Later sibling"), entries[1]];
      }
    } else {
      return this.reject("window-bounds");
    }
    return {
      operation: "session", session: { ...session, title: label + " record" }, entries, children: [],
      budgetChars: req.max_chars ?? 10000, usedChars: entries.reduce((n, item) => n + item.text.length, 0),
      truncated: nextSeq !== null, nextSeq, prevSeq,
      window: {
        startSeq, endSeq, aroundSeq: req.around_seq ?? null, windowTurns: req.window_turns ?? null,
        foldTools: req.fold_tools ?? false,
      },
    };
  }

  private send(raw: string | null, roomId?: string) {
    const body: SendMessageRequest = JSON.parse(raw ?? "null");
    this.sent.push({ roomId, body });
    if (!body?.content?.trim() || body.from_peer !== "human" || !Array.isArray(body.targets))
      return this.reject("send-body");
    if (roomId && !this.rooms.some(r => r.id === roomId && !r.archived))
      return { status: 404, json: { error: "Room missing" } };
    if (body.targets.some(t => !this.peers.some(p => p.id === t.peer_id)))
      return { status: 404, json: { error: "Peer missing" } };
    if (this.failOnce) {
      this.failOnce = false;
      return { status: 503, json: { error: "Send unavailable" } };
    }
    const id = roomId ?? "discussion-" + this.sent.length;
    if (!roomId) {
      if (!body.targets.length) return this.reject("send-target");
      this.rooms = [...this.rooms, { ...room, id, title: body.room_title || "Discussion" }];
      this.history.set(id, []);
      this.desktop.http.set("GET /api/v1/rooms/" + id + "/messages", () => {
        this.reads.push(id);
        return { json: { messages: [...this.history.get(id)!] } };
      });
    }
    const row: ChatMessage = {
      ...message, id: "sent-" + this.sent.length, room_id: id, content: body.content,
      from_peer: body.from_peer, created_at: room.updated_at + this.sent.length,
    };
    this.history.get(id)!.push(row);
    return { json: { message_id: row.id, room_id: id, deliveries: [] } satisfies SendMessageResponse };
  }
}
