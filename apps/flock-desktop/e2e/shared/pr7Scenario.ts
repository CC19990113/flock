import type { Locator, Page } from "@playwright/test";
import { expect, type Desktop } from "./desktop";
import { settle } from "./navigation";
import { getMessages } from "../../src/i18n";
import { SOURCES, type SearchMode } from "../../src/components/memory/memoryUtils";
import { federation, goal, message, peer, room, status } from "../../tests/ui/shared/data";
import { session, untagged, warning } from "../../tests/ui/06/S1/cases";
import type {
  ChatMessage, GoalDetail, GoalTask, PeerStatusSummary, RemoteHubSummary, Room,
  SendMessageRequest, SendMessageResponse, SessionGraphQueryRequest,
  SessionGraphRecallResponse, SessionGraphSessionEntry, SessionGraphSessionResponse,
  SessionGraphTimelineResponse, SessionGraphEventResponse, SessionGraphTraceResponse,
  SessionGraphSearchResponse, SessionGraphTouchedResponse, SessionGraphStatusResponse,
  SessionGraphOperation, SessionGraphSourceProgress, SessionGraphSourceStat, SessionGraphProgressPayload,
  SessionGraphSourceDiscovery, SessionGraphRemoteError,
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
export const hubs = [hub("hub-e", "East lab", "east"), hub("hub-w", "West lab", "west")];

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


export const { app, sessiongraph: sg, wizard } = getMessages("en");
export const graphPath = "/api/v1/sessiongraph";
export const button = (root: Page | Locator, name: string) => root.getByRole("button", { name, exact: true });
export const pane = (page: Page) => page.locator(".gm-workbench aside").filter({
  has: button(page, sg.inspectorCloseBtn),
});
export const input = (page: Page) => page.locator(".gm-search-input");
export const feed = (page: Page) => page.locator(".gm-feed-pane");
export const rows = (page: Page, mode: SearchMode | "timeline" = "recall") => page.locator({
  recall: ".gm-recall-card", search: ".gm-hit-card", touched: ".gm-feed-pane .gm-card-list article", timeline: ".gm-recent-card",
}[mode]);

export async function choose(page: Page, label: string, name: string) {
  await page.getByRole("combobox", { name: label, exact: true }).click();
  await page.getByRole("option", { name, exact: true }).click();
}

export async function modeButton(page: Page, mode: SearchMode) {
  const name = { recall: sg.recallModeShort, search: sg.searchModeShort, touched: sg.modeTouched }[mode];
  await button(page.locator(".gm-command-deck"), name).click();
}

export async function submit(page: Page, query = "build", mode: SearchMode = "recall") {
  await input(page).fill(query);
  // Mode switches immediately submit the existing draft, including empty File Trail queries.
  if (mode === "recall") await page.locator(".gm-submit-btn").click();
  else await modeButton(page, mode);
}

export const sourceStrip = (page: Page) => feed(page).getByRole("group", { name: sg.sourceLabel, exact: true });
export const bySource = (): SessionGraphSourceStat[] => SOURCES.map((source, i) => ({
  source, sessions: 2 * (i + 1), entries: 20 * (i + 1), digests: i + 1,
}));
export const per_source = (): SessionGraphSourceProgress[] => bySource().map(row => ({
  source: row.source, discovered: row.sessions, processed: row.sessions / 2, entries: row.entries / 2, status: "parsing",
}));
export const discovery = (): SessionGraphSourceDiscovery[] => bySource().map((row, i) => ({
  source: row.source, display_name: sg.sources[SOURCES[i]], available: true,
  root_path: "/demo/" + row.source, total_bytes: 512, session_count: row.sessions, workspaces_sample: ["/demo"],
}));
export const progress = (run_id: string, phase = "parsing"): SessionGraphProgressPayload => ({
  run_id, phase, total_sessions: 132, processed_sessions: phase === "done" ? 132 : 66,
  entries_indexed: phase === "done" ? 1320 : 660, elapsed_ms: 400, recent_items: [run_id + " progress"],
  per_source: per_source().map(row => phase === "done" ? { ...row, status: phase, processed: row.discovered } : row),
});

export const initialSetup = { initialized: false, enabled_sources: [], updated_at: 0, syncing: false };
export function setupWizard(desktop: Desktop) {
  mockMemoryShell(desktop);
  desktop.http.set("GET " + graphPath + "/setup", () => ({ json: initialSetup }));
  desktop.http.set("GET " + graphPath + "/discover", () => ({ json: { sources: discovery() } }));
}

type Fault = 400 | 409 | 412 | 422 | 500 | 503;
type Operation = SessionGraphOperation | "send" | "vault" | "save" | "delete" | "consolidate" | "context" | "maintenance";
type Faults = Partial<Record<Operation, Fault>>;
type Reply = { status?: number; json: unknown };
export interface Exchange {
  operation: Operation;
  method: string;
  url: string;
  body: unknown;
  ifMatch?: string;
  response?: { status: number; json: unknown; etag?: string };
}
export interface OffsetPage {
  ids: string[];
  truncated: boolean;
  nextOffset?: number | null;
}
export type OffsetPlan = Partial<Record<SearchMode | "timeline", Record<number, OffsetPage>>>;
export interface ScenarioOptions {
  remotePlan?: { errors: SessionGraphRemoteError[]; nodes: string[] };
  faults?: Faults;
  failOnce?: Faults;
  offsetPlan?: OffsetPlan;
  files?: string[];
  tool?: boolean;
  vault?: VaultOptions;
}

export const partialHubs = { errors: [warning], nodes: ["hub-e", "hub-w"] };
const south = hub("hub-s", "South", "south");
const allHubs = [...hubs, south];
const unavailable = (operation: Operation, status: Fault) => ({
  status, json: { error: operation + " unavailable (" + status + ")" },
});

export async function openMemoryPanel(page: Page) {
  await button(page, "Open Settings Center").click();
  await button(page.getByRole("dialog"), "Memory").click();
}

export async function visitMemorySettings(page: Page) {
  await openMemoryPanel(page);
  await expect(page.locator(".gm-workbench")).toBeVisible();
  await settle(page);
}

export function mockMemoryShell(desktop: Desktop, peers = [peer]) {
  for (const endpoint of ["schedules", "approvals"]) {
    desktop.http.set("GET /api/v1/" + endpoint, () => ({ json: [] }));
  }
  desktop.native.set("report_frontend", () => null);
  desktop.http.set("GET /api/v1/github/reminders", () => ({ json: { items: [] } }));
  desktop.http.set("GET /api/v1/rooms/room-a/usage", () => ({ json: {
    room_id: "room-a", message_count: 0, input_tokens: 0, output_tokens: 0,
    cache_read_tokens: 0, cache_write_tokens: 0, total_tokens: 0, estimated_count: 0, by_peer: {},
  } }));
  for (const peer of peers) {
    desktop.http.set("GET /api/v1/peers/" + peer.id + "/models", () => ({ json: {
      peer_id: peer.id, harness_kind: peer.harness_kind, supports_model_override: false, models: [],
    } }));
  }
  desktop.http.set("GET /api/v1/modules", () => ({
    json: [{ id: "memory", installed: true, enabled: true, running: true, installing: false,
      descriptor: { id: "memory", display_name: "Memory v2", description: "Vault", cli_aliases: [], dependencies: [],
        npm_package: "@flock-hub/memory", binary_name: "flock-memory", standalone_capable: true, mcp_tools: ["flock_memory"] },
      update_available: false, existing_data_detected: false }],
  }));
}

export async function openMemory(desktop: Desktop, options: ScenarioOptions = {}, width = 1440) {
  const scenario = new MemoryScenario(desktop, "normal", { tool: true, ...options });
  await desktop.page.setViewportSize({ width, height: width < 1024 ? 660 : 900 });
  await desktop.open({ preferences: { locale: "en" } });
  await visitMemorySettings(desktop.page);
  await expect(desktop.page.locator(".gm-workbench")).toBeVisible();
  return scenario;
}

export async function inspect(desktop: Desktop, options: ScenarioOptions = {}) {
  const scenario = await openMemory(desktop, options);
  await submit(desktop.page);
  await expect(pane(desktop.page).getByText("Local anchor", { exact: true })).toBeVisible();
  return scenario;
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
  readonly exchanges: Exchange[] = [];
  readonly faults: Faults;
  // The legacy boolean still targets the next send only.
  failOnce: boolean | Faults;
  readonly vault: VaultMock;
  beforeRead?: (request: SessionGraphQueryRequest) => Promise<void>;

  constructor(readonly desktop: Desktop, readonly boundary: Boundary = "normal", readonly options: ScenarioOptions = {}) {
    this.faults = { ...options.faults };
    this.failOnce = options.failOnce ? { ...options.failOnce } : false;
    this.vault = new VaultMock(this, options.vault);
    mockMemoryShell(desktop, this.peers);
    const { http } = desktop;
    http.set("GET /api/v1/federation/status", () => ({ json: { ...federation, hubs: options.remotePlan ? allHubs : hubs } }));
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
      http.set("POST " + path, (url, body) => this.send(url, body, id));
    }
    http.set("POST /api/v1/messages", (url, body) => this.send(url, body));
    http.set("GET " + graphPath + "/status", url => {
      const record = this.begin("status", "GET", url, null);
      const stats = bySource();
      const sum = (key: "sessions" | "entries" | "digests") => stats.reduce((n, row) => n + row[key], 0);
      return this.finish(record, this.fault("status") ?? { json: {
        operation: "status", indexed: true, indexPath: "/demo", schemaVersion: 6, workspaces: 2,
        sessions: sum("sessions"), entries: sum("entries"), digests: sum("digests"), liveSessions: 0,
        bytes: 2048, bySource: stats,
      } satisfies SessionGraphStatusResponse });
    });
    http.set("POST " + queryPath, async (url, raw) => {
      const req: SessionGraphQueryRequest = JSON.parse(raw ?? "null");
      if (!req?.operation) return this.reject("missing-operation");
      this.queries.push(req);
      const record = this.begin(req.operation, "POST", url, req);
      // The dashboard issues its own background recall. Do not consume a foreground failure.
      const fault = this.dashboard(req) ? undefined : this.fault(req.operation);
      await this.beforeRead?.(req);
      return this.finish(record, fault ?? this.read(req));
    });
  }

  begin(operation: Operation, method: string, url: URL, body: unknown, ifMatch?: string): Exchange {
    const record = { operation, method, url: url.href, body, ifMatch };
    this.exchanges.push(record);
    return record;
  }

  finish(record: Exchange, reply: Reply, etag?: string) {
    record.response = { status: reply.status ?? 200, json: structuredClone(reply.json), etag };
    return reply;
  }

  fault(operation: Operation) {
    if (this.failOnce === true && operation === "send") {
      this.failOnce = false;
      return { status: 503, json: { error: "Send unavailable" } };
    }
    const once = typeof this.failOnce === "object" && this.failOnce[operation];
    if (once && typeof this.failOnce === "object") delete this.failOnce[operation];
    const code = once || this.faults[operation];
    return code ? unavailable(operation, code) : undefined;
  }

  private dashboard(q: SessionGraphQueryRequest) {
    return q.operation === "recall" && q.has_errors && q.limit === 5 && q.offset == null;
  }

  requests(operation: SessionGraphOperation) {
    return this.queries.filter(q => q.operation === operation && !this.dashboard(q));
  }

  private read(req: SessionGraphQueryRequest): Reply {
    const operation = req.operation;
    const remote = allHubs.find(h => h.id === req.node || h.peer_prefix === req.node);
    if (req.node && !remote && !["all", "local"].includes(req.node)) return this.reject("node");
    const tag = (h?: RemoteHubSummary) => h
      ? { nodeId: h.id, nodeName: h.display_name, peerPrefix: h.peer_prefix } : {};
    const origin = tag(remote);
    const label = remote?.display_name ?? "Local";
    const sid = req.session_id ?? session.sessionId;
    const target = { ...session, sessionId: sid, title: label + " record", ...origin };
    if (operation === "workspaces") {
      const workspaces = ["/demo", "/other"].map(workspace => ({
        workspace, sessions: 2, entries: 7, firstAt: 1, lastAt: 9,
      }));
      return { json: { operation, workspaces, total: workspaces.length } };
    }
    if (operation === "session") {
      if (!req.session_id) return this.reject("session");
      return { json: { ...this.window(req, label), session: target, ...origin } };
    }
    if (operation === "event") {
      if (!req.session_id || req.seq !== 11) return this.reject("event");
      return { json: {
        operation, session: target, ...origin, before: [], after: [],
        event: { seq: req.seq, time: 11, type: "tool", data: { command: "demo", session: sid, hub: label } },
      } satisfies SessionGraphEventResponse };
    }
    if (operation === "trace") {
      if (!req.session_id) return this.reject("trace");
      return { json: {
        operation, kind: "session", target, complete: true,
        ancestors: [{ ...target, title: label + " parent " + sid, sessionId: "parent-" + sid }],
        descendants: [{ session: { ...target, title: label + " child " + sid, sessionId: "child-" + sid }, descendants: [] }],
      } satisfies SessionGraphTraceResponse };
    }
    if (operation === "index") return { json: {
      indexPath: "/demo", added: 1, updated: 0, skipped: 0, removed: 0, discovered: 1,
      failed: [], entries: 7, sessions: 2, workspaces: 1, bytes: 2048, elapsedMs: 40,
    } };
    if (operation !== "recall" && operation !== "timeline" && operation !== "search" && operation !== "touched")
      return this.reject("operation");
    if (!req.limit) return this.reject("limit");
    if (req.query === "offline-error") return { status: 503, json: { error: "Recall unavailable" } };

    const plan = req.node === "all" ? this.options.remotePlan : undefined;
    const offset = req.offset ?? 0;
    const pages = req.session_id || this.dashboard(req) ? undefined : this.options.offsetPlan?.[operation];
    const page = pages?.[offset];
    if (!page && (pages || offset)) return bad(400, "Unexpected " + operation + " offset " + offset);
    const ids = this.dashboard(req) || req.query === "empty" ? [] : page?.ids ?? [sid];
    const items = (plan ? allHubs.filter(h => plan.nodes.includes(h.id)) : [remote]).flatMap(h =>
      ids.map((sessionId, i) => {
        const name = h?.display_name ?? "Local";
        const title = name + " record" + (sessionId === "shared" ? "" : " " + sessionId);
        return {
          row: { ...session, source: req.source ?? session.source, workspace: req.workspace ?? session.workspace,
            sessionId, title, ...tag(h) },
          name, score: (i + 1) / 10,
        };
      }));
    const meta = {
      ...origin, truncated: page?.truncated ?? false,
      ...(page?.nextOffset !== undefined ? { nextOffset: page.nextOffset } : {}),
      ...(plan ? { degraded: plan.errors.length > 0, remoteErrors: plan.errors } : {}),
    };
    const total = offset + items.length + Number(meta.truncated);
    switch (operation) {
      case "timeline":
        return { json: { operation, ...meta, sessions: items.map(({ row }) => row) } satisfies SessionGraphTimelineResponse };
      case "recall": {
        const cards = items.map(({ row, name, score }) => ({
          ...untagged, ...row, score, files: this.options.files ?? [],
          digest: name + " " + req.query + " digest",
        }));
        const totalChars = cards.reduce((n, card) => n + card.digest.length, 0);
        return { json: { operation, ...meta, cards, total, totalChars,
          estimatedTokens: Math.ceil(totalChars / 4) } satisfies SessionGraphRecallResponse };
      }
      case "search": {
        const snippet = "Found [" + req.query + "] in notes";
        const hits = items.map(({ row }) => ({
          ...row, seq: 12, time: 9, snippet, length: snippet.length, kind: req.kinds?.[0] ?? "assistant",
        }));
        return { json: { operation, ...meta, hits, total } satisfies SessionGraphSearchResponse };
      }
      case "touched": {
        const files = items.flatMap(({ row, name }) => {
          const paths = req.session_id ? ["/dev/null", "/demo/" + name + "-" + sid + ".ts"]
            : ["/demo/" + (req.query || "trail") + "-" + row.sessionId + ".ts"];
          return paths.map(path => ({ path, count: 3, lastAt: 9, tools: ["edit"], sessionIds: [row.sessionId] }));
        });
        return { json: { operation, ...meta, files, total: req.session_id ? files.length : total } satisfies SessionGraphTouchedResponse };
      }
    }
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
    const suffix = req.session_id === "shared" ? "" : " " + req.session_id;
    const anchor = entry(12, label + " anchor" + suffix);
    const middle = this.options.tool && req.fold_tools
      ? { ...entry(11, "Window context"), kind: "tool", folded: true, eventSeq: 11 }
      : entry(11, "Window context");
    const overlap = this.boundary === "overlap";
    const ambiguous = this.boundary === "ambiguous";
    let entries: SessionGraphSessionEntry[];
    let prevSeq: number | null = null;
    let nextSeq: number | null = null;
    let startSeq: number;
    let endSeq: number;
    if (req.start_seq === 0 && req.around_seq == null && req.before_seq == null) {
      startSeq = 0;
      endSeq = 12;
      entries = [entry(0, "Session opening"), middle, anchor];
    } else if (req.around_seq === 12 && req.window_turns && req.before_seq == null && req.start_seq == null) {
      startSeq = 10;
      endSeq = 16;
      entries = [entry(10, "Opening context"), middle, anchor];
      if (this.boundary === "siblings") entries.push(entry(12, "Second sibling"), entry(12, "Third sibling"));
      prevSeq = 9;
      nextSeq = ambiguous ? 12 : 13;
    } else if ((req.before_seq === 10 || req.before_seq === 9) && req.start_seq == null && req.around_seq == null) {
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

  private send(url: URL, raw: string | null, roomId?: string) {
    const record = this.begin("send", "POST", url, JSON.parse(raw ?? "null"));
    return this.finish(record, this.deliver(raw, roomId));
  }

  private deliver(raw: string | null, roomId?: string) {
    const body: SendMessageRequest = JSON.parse(raw ?? "null");
    this.sent.push({ roomId, body });
    if (!body?.content?.trim() || body.from_peer !== "human" || !Array.isArray(body.targets))
      return this.reject("send-body");
    if (roomId && !this.rooms.some(r => r.id === roomId && !r.archived))
      return { status: 404, json: { error: "Room missing" } };
    if (body.targets.some(t => !this.peers.some(p => p.id === t.peer_id)))
      return { status: 404, json: { error: "Peer missing" } };
    const failure = this.fault("send");
    if (failure) return failure;
    const id = roomId ?? "discussion-" + this.sent.length;
    if (!roomId) {
      if (!body.targets.length) return this.reject("send-target");
      this.rooms = [...this.rooms, { ...room, id, title: body.room_title || "Discussion" }];
      this.history.set(id, []);
      this.desktop.http.set("GET /api/v1/rooms/" + id + "/channels", () => ({ json: { channels: [] } }));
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
    return { json: { message_id: row.id, room_id: id, channel_id: row.channel_id ?? "main", deliveries: [] } satisfies SendMessageResponse };
  }
}

export const scopes = ["global", "workspace", "agent", "shared"] as const;
export const kinds = ["user", "feedback", "project", "reference"] as const;
export type MemoryVaultScope = typeof scopes[number];
export type MemoryVaultKind = typeof kinds[number];

export interface VaultDraft {
  id?: string;
  scope: MemoryVaultScope;
  kind: MemoryVaultKind;
  title: string;
  content: string;
  workspace?: string | null;
  agent?: string | null;
  tags?: string[];
  draft?: boolean;
  staleness_days?: number;
}
export interface VaultNote extends Required<VaultDraft> {
  updated_at: number;
  etag: string;
  stale: boolean;
}
interface VaultIndex {
  etag: string;
  indexLines: number;
  indexBytes: number;
  memory_md: string;
  warnings: string[];
}
export interface MemoryVaultSnapshot extends VaultIndex {
  notes: VaultNote[];
  total: number;
  staleness_days: number;
  stale: boolean;
}
export interface MemoryVaultSaveResponse extends VaultIndex {
  note: VaultNote;
}
export interface ConsolidateRequest {
  scope?: MemoryVaultScope;
  kind?: MemoryVaultKind;
  dry_run?: boolean;
}
export interface MaintenanceRequest {
  action: "quick_check" | "vacuum" | "prune";
  dry_run?: boolean;
  days?: number;
  max_mb?: number;
}
export interface VaultOptions {
  missing?: boolean;
  offline?: boolean;
  rejectPolicy?: 400 | 422;
  conflict?: 409 | 412;
  seed?: VaultDraft[];
}
export const policyMarker = "vault-policy-reject-marker";
const day = 86_400_000;
const bad = (status: number, error: string) => ({ status, json: { error } });
const bytes = (s: string) => new TextEncoder().encode(s).length;

export class VaultMock {
  private notes: VaultNote[] = [];
  private version = 0;
  private now = Date.UTC(2026, 0, 1);

  constructor(private scenario: MemoryScenario, readonly options: VaultOptions = {}) {
    for (const draft of options.seed ?? []) {
      if (this.save(draft).status) throw new Error("Invalid vault seed");
    }
  }

  advanceDays(days: number) {
    this.now += days * day;
  }

  // Desktop.http deliberately exposes no headers. A scoped page route lets the
  // tests exercise real HTTP If-Match and ETag headers without changing Desktop.
  async install() {
    const { desktop } = this.scenario;
    await desktop.page.route(/^http:\/\/flock\.test\/api\/v1\/sessiongraph\/(?:vault(?:\/[^?]+)?|context|maintenance)(?:\?.*)?$/, async route => {
      const request = route.request();
      const method = request.method();
      const url = new URL(request.url());
      const path = url.pathname.slice(graphPath.length);
      const body = request.postData() ? request.postDataJSON() : null;
      const ifMatch = request.headers()["if-match"];
      desktop.requests.push(method + " " + url.pathname);
      const operation = path === "/context" ? "context" : path === "/maintenance" ? "maintenance"
        : path === "/vault/consolidate" ? "consolidate" : method === "DELETE" ? "delete"
        : method === "POST" ? "save" : "vault";
      const record = this.scenario.begin(operation, method, url, body, ifMatch);
      if (this.options.offline) {
        this.scenario.finish(record, bad(0, "offline"));
        return route.abort("internetdisconnected");
      }
      const reply = this.options.missing ? bad(404, "Memory service unavailable")
        : this.scenario.fault(operation) ?? this.handle(method, path, url.searchParams, body, ifMatch);
      const etag = !reply.status && (operation === "vault" || operation === "save" || operation === "delete")
        ? '"' + (reply.json as VaultIndex).etag + '"' : undefined;
      this.scenario.finish(record, reply, etag);
      await route.fulfill({ ...reply, headers: etag ? { ETag: etag } : {} });
    });
  }

  private handle(method: string, path: string, params: URLSearchParams, body: unknown, match?: string): Reply {
    if (method === "GET" && path === "/vault") return { json: this.snapshot(params) };
    if (method === "GET" && path === "/context") return this.context(params);
    if (method === "DELETE" && path.startsWith("/vault/")) {
      const id = decodeURIComponent(path.slice("/vault/".length));
      const note = this.notes.find(n => n.id === id);
      if (!note) return bad(404, "Note missing");
      if (!this.matches(match, note)) return bad(this.options.conflict ?? 412, "Revision changed");
      this.notes = this.notes.filter(n => n.id !== id);
      this.version++;
      return { json: { deleted: true, id, etag: note.etag } };
    }
    if (method !== "POST" || !body || typeof body !== "object") return bad(400, "Invalid request");
    if (path === "/vault") {
      // The Hub accepts both spellings. The panel submits type, the desktop API submits kind.
      const input = body as VaultDraft & { type?: MemoryVaultKind; body?: string };
      return this.save({ ...input, kind: input.kind ?? input.type, content: input.content ?? input.body }, match);
    }
    if (path === "/vault/consolidate") return this.consolidate(body as ConsolidateRequest);
    if (path === "/maintenance") return this.maintenance(body as MaintenanceRequest);
    return bad(404, "Unknown route");
  }

  private get etag() {
    return "revision-" + this.version;
  }

  private matches(match?: string, prior?: VaultNote) {
    if (match == null) return true;
    if (!prior) return false;
    return match.split(",").some(value => {
      const tag = value.trim().replace(/^"(.+)"$/, "$1");
      return tag === "*" || tag === this.etag || tag === prior.etag;
    });
  }

  private index(notes = this.notes): VaultIndex {
    const memory_md = notes.map(n => {
      const dir = n.scope === "workspace" ? "workspaces/" + n.workspace
        : n.scope === "agent" ? "agents/" + n.agent : n.scope;
      return "- [" + n.kind + "] [" + (n.title || n.id).replace(/[\r\n]/g, " ")
        + "](<" + dir + "/" + n.id + ".md>)\n";
    }).join("");
    const indexLines = notes.length;
    const indexBytes = bytes(memory_md);
    const warnings = indexLines >= 160 || indexBytes >= 20_000
      ? ["MEMORY.md uses at least 80% of its budget. Run consolidate."] : [];
    return { etag: this.etag, indexLines, indexBytes, memory_md, warnings };
  }

  private snapshot(params: URLSearchParams): MemoryVaultSnapshot {
    const override = params.has("staleness_days") ? Number(params.get("staleness_days")) : undefined;
    const scope = params.get("scope");
    const kind = params.get("kind") ?? params.get("type");
    const notes = this.notes.filter(n => (!scope || scope === "all" || scope === n.scope)
      && (!kind || kind === n.kind)
      && (!params.has("workspace") || n.workspace === params.get("workspace"))
      && (!params.has("agent") || n.agent === params.get("agent")))
      .map(n => {
        const days = override ?? n.staleness_days;
        return { ...n, staleness_days: days, stale: this.now - n.updated_at > days * day };
      }).filter(n => params.get("stale_only") !== "true" || n.stale);
    return {
      ...this.index(), total: notes.length, notes, stale: notes.some(n => n.stale),
      staleness_days: notes.length ? Math.min(...notes.map(n => n.staleness_days)) : override ?? 30,
    };
  }

  private save(draft: VaultDraft, match?: string): Reply {
    if (!scopes.includes(draft.scope) || !kinds.includes(draft.kind)
      || typeof draft.title !== "string" || typeof draft.content !== "string") return bad(400, "Invalid note");
    if ((draft.scope === "agent" && !draft.agent) || (draft.scope === "workspace" && !draft.workspace))
      return bad(400, "Named scope requires its workspace or agent");
    if (this.options.rejectPolicy && [draft.title, draft.content].some(value => value.includes(policyMarker)))
      return bad(this.options.rejectPolicy, "Vault policy rejected note");
    const id = draft.id ?? "note-" + (this.version + 1);
    const prior = this.notes.find(n => n.id === id);
    if (!this.matches(match, prior)) return bad(this.options.conflict ?? 412, "Revision changed");
    const note: VaultNote = {
      id, kind: draft.kind, scope: draft.scope, title: draft.title, content: draft.content,
      workspace: draft.workspace ?? null, agent: draft.agent ?? null, tags: [...new Set(draft.tags)].sort(),
      draft: draft.draft ?? false, updated_at: this.now, stale: false,
      etag: "note-revision-" + (this.version + 1), staleness_days: draft.staleness_days ?? prior?.staleness_days ?? 30,
    };
    const next = [note, ...this.notes.filter(n => n.id !== id)];
    const index = this.index(next);
    if (index.indexLines > 200 || index.indexBytes > 25_000) return bad(413, "MEMORY.md exceeds budget");
    this.notes = next;
    this.version++;
    return { json: { note, ...index, etag: this.etag } satisfies MemoryVaultSaveResponse };
  }

  private consolidate({ scope, kind, dry_run = false }: ConsolidateRequest): Reply {
    const winners = new Map<string, VaultNote>();
    let scanned = 0;
    const next: VaultNote[] = [];
    for (const n of this.notes) {
      if ((scope && scope !== n.scope) || (kind && kind !== n.kind)) {
        next.push(n);
        continue;
      }
      scanned++;
      const key = JSON.stringify([n.scope, n.kind, n.workspace, n.agent, n.draft, n.title.trim(), n.title.trim() || n.content]);
      const winner = winners.get(key);
      if (winner) {
        const merged = [...new Set([...winner.tags, ...n.tags])].sort();
        if (merged.length !== winner.tags.length) {
          winner.tags = merged;
          winner.etag = "merged-" + (this.version + 1) + "-" + winner.id;
        }
      } else {
        const copy = { ...n };
        winners.set(key, copy);
        next.push(copy);
      }
    }
    const removed = this.notes.length - next.length;
    if (!dry_run && removed) {
      this.notes = next;
      this.version++;
    }
    const { indexLines, indexBytes, warnings } = this.index(next);
    return { json: { dry_run, scanned, duplicates: removed, merged: removed, removed, stale_removed: 0,
      index_lines: indexLines, index_bytes: indexBytes, warnings } };
  }

  private context(params: URLSearchParams): Reply {
    const budget = Math.min(1000, Number(params.get("max_tokens") ?? 1000));
    if (!Number.isSafeInteger(budget) || budget < 0) return bad(400, "Invalid budget");
    const note_ids: string[] = [];
    let context = "";
    let tokens = 0;
    let truncated = false;
    outer: for (const n of this.notes) {
      if (n.draft || (n.workspace && params.get("workspace") !== n.workspace)
        || (n.agent && params.get("agent") !== n.agent)) continue;
      if (tokens === budget) { truncated = true; break; }
      note_ids.push(n.id);
      for (const ch of "[" + n.scope + "] " + (n.title || n.id) + "\n" + n.content + "\n") {
        const size = bytes(ch);
        if (tokens + size > budget) { truncated = true; break outer; }
        context += ch;
        tokens += size;
      }
    }
    return { json: { context, note_ids, tokens, truncated } };
  }

  private maintenance({ action, days, max_mb, dry_run = false }: MaintenanceRequest): Reply {
    if (!["quick_check", "vacuum", "prune"].includes(action)) return bad(400, "Unknown action");
    if (action === "prune" && !dry_run) {
      const cap = max_mb == null ? Infinity : max_mb * 1_048_576;
      let size = this.notes.reduce((sum, n) => sum + bytes(n.content), 0);
      const remove = new Set<VaultNote>();
      for (const n of [...this.notes].reverse()) {
        if (n.draft && (this.now - n.updated_at >= (days ?? 30) * day || size > cap)) {
          remove.add(n);
          size -= bytes(n.content);
        }
      }
      if (remove.size) {
        this.notes = this.notes.filter(n => !remove.has(n));
        this.version++;
      }
    }
    return { json: { action, dry_run, days: days ?? null, max_mb: max_mb ?? null, ok: true,
      status: dry_run ? "dry_run" : "ok", details: action + " complete", warnings: [] } };
  }
}
