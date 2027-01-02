import type { Board, Discussion, FilePage, Inspection, PullApi, PullReminder } from "./features/github/intake";
import { decodeFederation, decodeList, decodeStatus, isConcreteSessionId, rows } from "./runtime/decode";
import { trackCommandLogRead } from "./runtime/commandLogs";
import { reportFailure, type FrontendReport } from "./runtime/diagnostics";
import type { TimelinePage, TimelineQuery } from "./features/logs/model/timeline";
import { getScopeId, observeProcess, resetScope } from "./runtime/scope";
import type {
  AddAssetSourceRequest,
  AdoptMcpRequest,
  AdoptSkillRequest,
  ApplyResult,
  AssetMutationResult,
  ChatMessage,
  RoomMessagePage,
  CommandLogsResponse,
  CreateFederationInviteResponse,
  CreateFederationTokenRequest,
  CreateFederationTokenResponse,
  CreateGoalRequest,
  CreateRemoteHubRequest,
  CreateRoomRequest,
  CreateScheduleRequest,
  ScheduledTask,
  ScheduleRunRecord,
  UpdateScheduleRequest,
  CreateWorktreeRequest,
  DaemonLogsResponse,
  DeliveryRecord,
  DiscoveredLanNode,
  DoctorReport,
  ExternalSourceInfo,
  FederationConfigView,
  FederationInviteSummary,
  FederationPairRequest,
  FederationStatusResponse,
  FederationTestResult,
  IrohModuleActionResponse,
  GoalControlRequest,
  GoalDetail,
  GoalEventsPage,
  GoalStatus,
  HarnessDetection,
  HarnessTarget,
  HealthResponse,
  HumanMessagePreview,
  HumanMessageRequest,
  StopRequestResponse,
  ImportSkillRequest,
  ManagedMcpServer,
  ManagedSkill,
  McpDisconnectResponse,
  McpOverviewResponse,
  McpRefreshResponse,
  McpToolsListRequest,
  McpToolsListResponse,
  McpToolsSchemaRequest,
  McpToolsSchemaResponse,
  MessageSearchHit,
  SleepStatusPayload,
  MessageWorkRecordResponse,
  OutboundPairTracker,
  PairRequestsResponse,
  PeerProfile,
  PeerStatusSummary,
  RedeemFederationInviteResult,
  RemoteHubSummary,
  ResolveRoomApprovalRequest,
  RollbackMcpRequest,
  RollbackSkillRequest,
  Room,
  RoomApproval,
  RoomSummaryWriteRequest,
  RoomApprovalStatus,
  RoomChannel,
  RoomTokenUsageSummary,
  SendMessageRequest,
  SendMessageResponse,
  UploadRoomAttachmentRequest,
  UploadRoomAttachmentResponse,
  SessionFilter,
  SessionGraphProgressPayload,
  SessionGraphQueryRequest,
  SessionGraphSetupResponse,
  SessionGraphSourceDiscovery,
  SessionGraphStatusResponse,
  SessionGraphSyncRequest,
  SessionRef,
  SkillContentResponse,
  SkillsOverviewResponse,
  StatusResponse,
  UpdateFederationConfigRequest,
  UpdateRemoteHubRequest,
  UpdateRoomRequest,
  UpsertMcpServerRequest,
  UpsertSkillRequest,
  WorktreeGcRequest,
  WorktreeGcResult,
  WorktreeMergeRequest,
  WorktreeMergeResult,
  WorktreeStatusView,
  CreateInboundWebhookRequest,
  CreateOutboundWebhookRequest,
  InboundWebhookSecretResponse,
  InboundWebhookView,
  OutboundWebhookView,
  UpdateInboundWebhookRequest,
  UpdateOutboundWebhookRequest,
  WebhookDeliveryLog,
  WebhookTestResponse,
  ModuleActionRequest,
  ModuleActionResponse,
  ModuleId,
  ModuleStatusSnapshot,
  LearningRequest, LearningReport,
  WorkspaceReviewRequest, WorkspaceReviewReport,
  MemoryVaultScope, MemoryVaultSnapshot, MemoryVaultListQuery, MemoryVaultDeleteResponse,
  MemoryVaultSearchQuery, MemoryVaultSearchResponse,
  MemoryVaultSaveRequest, MemoryVaultSaveResponse,
  MemoryVaultConsolidateRequest, MemoryVaultConsolidateResponse,
  MemoryMaintenanceRequest, MemoryMaintenanceResponse, MemoryContextParams, MemoryContextResponse,
} from "./types";

export type {
  MemoryVaultKind, MemoryVaultNote,
  MemoryVaultScope, MemoryVaultSnapshot, MemoryVaultListQuery, MemoryVaultDeleteResponse,
  MemoryVaultSearchQuery, MemoryVaultSearchResponse,
  MemoryVaultSaveRequest, MemoryVaultSaveResponse,
  MemoryVaultConsolidateRequest, MemoryVaultConsolidateResponse,
  MemoryMaintenanceRequest, MemoryMaintenanceResponse, MemoryContextParams, MemoryContextResponse,
} from "./types";

let baseHttpUrl = "http://127.0.0.1:47200";
let baseWsUrl = "ws://127.0.0.1:47200/ws/ui";
let authToken: string | null = null;
let adminTokenReady = false;

export class ApiError extends Error {
  readonly status: number;
  readonly body: string;

  constructor(status: number, body: string, statusText: string) {
    super(body || `HTTP ${status} ${statusText}`);
    this.name = "ApiError";
    this.status = status;
    this.body = body;
  }
}

export function isTauriEnv(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

const WEB_SESSION_TOKEN_KEY = "flock.web.adminToken";

if (
  typeof window !== "undefined" &&
  !isTauriEnv() &&
  (window.location.protocol === "http:" || window.location.protocol === "https:")
) {
  baseHttpUrl = window.location.origin;
  const wsProto = window.location.protocol === "https:" ? "wss:" : "ws:";
  baseWsUrl = `${wsProto}//${window.location.host}/ws/ui`;
}

function setConnection(token: string | null, admin: boolean, http = baseHttpUrl, ws = baseWsUrl) {
  if (authToken === token && adminTokenReady === admin && baseHttpUrl === http && baseWsUrl === ws) return;
  authToken = token;
  adminTokenReady = admin;
  baseHttpUrl = http;
  baseWsUrl = ws;
  resetScope();
}

export function setWebSessionToken(token: string, isAdmin = true): void {
  const trimmed = token.trim();
  if (!trimmed) return;
  setConnection(trimmed, isAdmin);
  try {
    window.sessionStorage.setItem(WEB_SESSION_TOKEN_KEY, trimmed);
  } catch {
    // ignore storage errors
  }
}

export function clearWebSessionToken(): void {
  setConnection(null, false);
  try {
    window.sessionStorage.removeItem(WEB_SESSION_TOKEN_KEY);
  } catch {
    // ignore storage errors
  }
}

let initializing: ReturnType<typeof resolveDaemonUrls> | undefined;

export function initDaemonUrls() {
  // StrictMode and concurrent 401s must share the one-shot Web exchange / native lookup.
  return initializing ??= resolveDaemonUrls().finally(() => { initializing = undefined; });
}

async function resolveDaemonUrls() {
  const scopeId = getScopeId();
  if (isTauriEnv()) {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const res = await invoke<{
        httpUrl: string;
        wsUrl: string;
        authToken?: string | null;
        isAdminToken?: boolean;
      }>("get_daemon_urls");
      if (scopeId === getScopeId()) {
        setConnection(
          typeof res?.authToken === "string" ? res.authToken.trim() || null : null,
          Boolean(res?.isAdminToken),
          res?.httpUrl || baseHttpUrl,
          res?.wsUrl || baseWsUrl
        );
      }
    } catch (error) {
      reportFailure("startup", error);
    }
  } else if (typeof window !== "undefined") {
    const params = new URLSearchParams(window.location.search);
    const code = params.get("code")?.trim();
    if (code) {
      // Scrub ?code= from URL immediately so it never lingers in browser history.
      params.delete("code");
      const qs = params.toString();
      const nextUrl = `${window.location.pathname}${qs ? `?${qs}` : ""}${window.location.hash}`;
      window.history.replaceState(null, "", nextUrl);
      try {
        const resp = await fetch(`${baseHttpUrl}/api/v1/ui/exchange`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ code }),
        });
        if (resp.ok) {
          const data = (await resp.json()) as { token?: string; is_admin?: boolean };
          if (scopeId === getScopeId() && data?.token && data.token.trim().length > 0) {
            setWebSessionToken(data.token, Boolean(data.is_admin));
          }
        }
      } catch {
        // Leave authToken empty so the Unlock card is displayed.
      }
    } else if (!authToken) {
      try {
        const saved = window.sessionStorage.getItem(WEB_SESSION_TOKEN_KEY);
        if (saved && saved.trim().length > 0) {
          setConnection(saved.trim(), true);
        }
      } catch {
        // ignore storage errors
      }
    }
  }
  return { httpUrl: baseHttpUrl, wsUrl: baseWsUrl, authToken, isAdminToken: adminTokenReady };
}

export function getHttpUrl(): string {
  return baseHttpUrl;
}

export function getWsUrl(): string {
  if (!authToken) return baseWsUrl;
  const sep = baseWsUrl.includes("?") ? "&" : "?";
  return `${baseWsUrl}${sep}token=${encodeURIComponent(authToken)}`;
}

export function getAuthToken(): string | null {
  return authToken;
}

export function hasAdminToken(): boolean {
  return adminTokenReady;
}

export async function sendFrontendReport(report: FrontendReport): Promise<void> {
  if (isTauriEnv()) {
    const { invoke } = await import("@tauri-apps/api/core");
    return invoke<void>("report_frontend", { report });
  }
  if (adminTokenReady) {
    await requestOnce<void>("/api/v1/logs/frontend", {
      method: "POST", body: JSON.stringify(report), signal: AbortSignal.timeout(3000),
    });
  }
}

export async function request<T>(path: string, init?: RequestInit): Promise<T> {
  try {
    return await requestOnce<T>(path, init);
  } catch (error) {
    if (!init?.signal?.aborted && !path.startsWith("/api/v1/logs/")) {
      reportFailure("request", error, error instanceof ApiError ? error.status : undefined);
    }
    throw error;
  }
}

async function requestOnce<T>(path: string, init?: RequestInit): Promise<T> {
  const origin = baseHttpUrl;
  let scopeId = getScopeId();
  const ensureNotAborted = () => {
    if (!init?.signal?.aborted) return;
    const reason = init.signal.reason;
    if (reason instanceof Error) throw reason;
    const error = new Error("The operation was aborted.");
    error.name = "AbortError";
    throw error;
  };
  function ensureCurrent() {
    if (scopeId !== getScopeId()) throw new Error("Desktop connection changed");
  }
  const buildHeaders = () => {
    const headers: Record<string, string> = {
      "Content-Type": "application/json",
    };
    if (init?.headers) {
      const incoming = new Headers(init.headers);
      incoming.forEach((value, key) => {
        headers[key] = value;
      });
    }
    if (authToken && !headers["Authorization"] && !headers["authorization"]) {
      headers["Authorization"] = `Bearer ${authToken}`;
    }
    return headers;
  };

  ensureNotAborted();
  let resp = await fetch(`${baseHttpUrl}${path}`, {
    ...init,
    headers: buildHeaders(),
  });
  ensureNotAborted();
  ensureCurrent();

  if ((resp.status === 401 || resp.status === 403) && isTauriEnv()) {
    const prevToken = authToken;
    const wasAdmin = adminTokenReady;
    ensureNotAborted();
    await initDaemonUrls();
    if (origin === baseHttpUrl && authToken && (authToken !== prevToken || (!wasAdmin && adminTokenReady))) {
      scopeId = getScopeId();
      ensureNotAborted();
      resp = await fetch(`${baseHttpUrl}${path}`, {
        ...init,
        headers: buildHeaders(),
      });
      ensureNotAborted();
    }
  }

  ensureNotAborted();
  ensureCurrent();
  if (!resp.ok) {
    let body = "";
    try {
      body = await resp.text();
    } catch {
      ensureNotAborted();
    }
    ensureNotAborted();
    ensureCurrent();
    throw new ApiError(resp.status, body, resp.statusText);
  }
  if (resp.status === 204) {
    ensureNotAborted();
    return undefined as T;
  }
  ensureNotAborted();
  const text = await resp.text();
  ensureNotAborted();
  ensureCurrent();
  if (!text) return undefined as T;
  const data = JSON.parse(text) as T;
  ensureNotAborted();
  return data;
}

export function createVaultApi(send: <T>(path: string, init: RequestInit) => Promise<T>) {
  return {
    vaultConflicts: (body: WorkspaceReviewRequest, opts: { ifMatch?: string; signal: AbortSignal }) =>
      send<WorkspaceReviewReport>("/api/v1/sessiongraph/conflicts", {
        method: "POST",
        headers: opts.ifMatch ? { "If-Match": opts.ifMatch } : {},
        body: JSON.stringify(body),
        signal: opts.signal,
      }),
    vaultLearn: (body: LearningRequest, opts: { ifMatch?: string; signal: AbortSignal }) =>
      send<LearningReport>("/api/v1/sessiongraph/learning", {
        method: "POST",
        headers: opts.ifMatch ? { "If-Match": opts.ifMatch } : {},
        body: JSON.stringify(body),
        signal: opts.signal,
      }),
    vaultSearch: (params: MemoryVaultSearchQuery, opts?: { signal?: AbortSignal }) => {
      const query = new URLSearchParams({ query: params.query.trim() });
      if (params.workspace?.trim()) query.set("workspace", params.workspace.trim());
      if (params.agent?.trim()) query.set("agent", params.agent.trim());
      if (params.history) query.set("history", "true");
      if (params.limit !== undefined) query.set("limit", String(params.limit));
      return send<MemoryVaultSearchResponse>(`/api/v1/sessiongraph/vault-search?${query}`, {
        method: "GET", signal: opts?.signal,
      });
    },
    vaultList: (
      params?: MemoryVaultListQuery,
      opts?: { signal?: AbortSignal }
    ) => {
      const query = new URLSearchParams();
      if (params?.id) query.set("id", params.id);
      if (params?.scope && params.scope !== "all") query.set("scope", params.scope);
      const kind = params?.kind ?? params?.type;
      if (kind) query.set("kind", kind);
      if (params?.stale_only != null) query.set("stale_only", String(params.stale_only));
      if (params?.staleness_days != null) query.set("staleness_days", String(params.staleness_days));
      if (params?.workspace?.trim()) query.set("workspace", params.workspace.trim());
      if (params?.agent?.trim()) query.set("agent", params.agent.trim());
      const term = params?.query?.trim() || params?.q?.trim();
      if (term) query.set("query", term);
      if (typeof params?.limit === "number" && Number.isFinite(params.limit) && params.limit > 0) {
        query.set("limit", String(Math.floor(params.limit)));
      }
      const suffix = query.toString() ? `?${query.toString()}` : "";
      return send<MemoryVaultSnapshot>(`/api/v1/sessiongraph/vault${suffix}`, {
        method: "GET", signal: opts?.signal,
      });
    },
    vaultSave: (
      body: MemoryVaultSaveRequest,
      opts?: { ifMatch?: string; signal?: AbortSignal }
    ) => {
      const headers: Record<string, string> = {};
      if (opts?.ifMatch !== undefined) headers["If-Match"] = opts.ifMatch;
      return send<MemoryVaultSaveResponse>("/api/v1/sessiongraph/vault", {
        method: "POST",
        headers,
        body: JSON.stringify(body),
        signal: opts?.signal,
      });
    },
    vaultDelete: (
      id: string,
      params?: { scope?: MemoryVaultScope; workspace?: string; agent?: string },
      opts?: { ifMatch?: string; signal?: AbortSignal }
    ) => {
      const query = new URLSearchParams();
      if (params?.scope) query.set("scope", params.scope);
      if (params?.workspace?.trim()) query.set("workspace", params.workspace.trim());
      if (params?.agent?.trim()) query.set("agent", params.agent.trim());
      const suffix = query.toString() ? `?${query.toString()}` : "";
      const headers: Record<string, string> = {};
      if (opts?.ifMatch !== undefined) headers["If-Match"] = opts.ifMatch;
      return send<MemoryVaultDeleteResponse>(
        `/api/v1/sessiongraph/vault/${encodeURIComponent(id)}${suffix}`,
        { method: "DELETE", headers, signal: opts?.signal }
      );
    },
    vaultConsolidate: (
      body?: MemoryVaultConsolidateRequest,
      opts?: { ifMatch?: string; signal?: AbortSignal }
    ) => {
      const headers: Record<string, string> = {};
      if (opts?.ifMatch !== undefined) headers["If-Match"] = opts.ifMatch;
      return send<MemoryVaultConsolidateResponse>(
        "/api/v1/sessiongraph/vault/consolidate",
        {
          method: "POST",
          headers,
          body: JSON.stringify({ ...body, dry_run: body?.dry_run ?? true }),
          signal: opts?.signal,
        }
      );
    },
  };
}

function worktreeQuery(params?: Record<string, string | boolean | undefined>) {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params ?? {})) {
    if (value !== undefined) query.set(key, String(value));
  }
  return query.size ? `?${query}` : "";
}

async function setRoomPaused(roomId: string, paused: boolean) {
  const result = await request<{ room_id: string; paused: boolean }>(
    `/api/v1/rooms/${encodeURIComponent(roomId)}/${paused ? "pause" : "resume"}`, { method: "POST" },
  );
  if (result?.room_id !== roomId || result.paused !== paused) throw new Error("Room state was not confirmed");
  return result;
}

function validateHumanRoutes(body: HumanMessageRequest) {
  for (const ids of [body.targets, body.routes?.map(route => route.peer_id)]) {
    if (ids && (ids.some(id => !id.trim()) || new Set(ids).size !== ids.length)) {
      throw new Error("Expected unique, non-empty recipients and routes");
    }
  }
  if ((body.reply_strategy ?? "single") === "single" && (body.targets?.length ?? 0) > 1) {
    throw new Error("Expected at most one selected recipient");
  }
  if (body.routes?.some(({ session_strategy: s }) => s.kind === "existing" && !isConcreteSessionId(s.session_id))) {
    throw new Error("Expected a real session ID");
  }
}

function validHumanDeliveries(result: SendMessageResponse, body: HumanMessageRequest) {
  const deliveries = result.deliveries;
  if (!Array.isArray(deliveries)) return false;
  // Legacy main-room sends predate channel IDs and confirmed previews.
  if (!deliveries.length) return result.channel_id === undefined && !body.channel_id &&
    !body.channel_peers && !body.routes?.length && !body.supplement_request_id && !body.preview_fingerprint;
  if ((body.reply_strategy ?? "single") === "single" && deliveries.length !== 1) return false;
  const selected = new Set(body.targets);
  if (selected.size && selected.size !== deliveries.length) return false;
  const ids = new Set<string>();
  const peers = new Set<string>();
  for (const row of deliveries) {
    if (!rows.delivery(row) || !row.id.trim() || !row.target_peer.trim() ||
        row.room_id !== result.room_id || row.message_id !== result.message_id ||
        ids.has(row.id) || peers.has(row.target_peer) ||
        (selected.size && !selected.has(row.target_peer)) ||
        (body.channel_peers && !body.channel_peers.includes(row.target_peer))) return false;
    ids.add(row.id);
    peers.add(row.target_peer);
  }
  return true;
}

export const api = {
  healthz: async (opts?: { signal?: AbortSignal }) => {
    const health = await request<HealthResponse>("/healthz", opts);
    if (!Number.isInteger(health?.pid) || health.ok !== true) throw new Error("Invalid health response");
    observeProcess(health.pid);
    return health;
  },
  status: (opts?: { passive?: boolean; signal?: AbortSignal }): Promise<StatusResponse> =>
    request<unknown>(
      opts?.passive ? "/api/v1/status?passive=1" : "/api/v1/status",
      { signal: opts?.signal, headers: opts?.passive ? { "x-flock-passive": "1" } : undefined }
    ).then(decodeStatus),

  listPeers: async (): Promise<PeerStatusSummary[]> =>
    decodeList<PeerStatusSummary>(await request<unknown>("/api/v1/peers"), "peers", rows.peer),
  updatePeer: (id: string, profile: PeerProfile) =>
    request<PeerProfile>(`/api/v1/peers/${encodeURIComponent(id)}`, {
      method: "PUT",
      body: JSON.stringify(profile),
    }),
  deletePeer: (id: string) =>
    request<void>(`/api/v1/peers/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  listPeerSessions: async (
    id: string,
    filter?: SessionFilter & { signal?: AbortSignal },
    opts?: { signal?: AbortSignal }
  ): Promise<SessionRef[]> => {
    const signal = opts?.signal ?? filter?.signal;
    const params = new URLSearchParams();
    if (filter?.workspace_path?.trim()) {
      params.set("workspace_path", filter.workspace_path.trim());
    }
    if (filter?.query?.trim()) {
      params.set("query", filter.query.trim());
    }
    if (filter?.run_state) {
      params.set("run_state", filter.run_state);
    }
    if (typeof filter?.limit === "number" && filter.limit > 0) {
      params.set("limit", String(Math.floor(filter.limit)));
    }
    if (typeof filter?.offset === "number" && filter.offset >= 0) {
      params.set("offset", String(Math.floor(filter.offset)));
    }
    const qs = params.toString();
    return decodeList<SessionRef>(
      await request<unknown>(
        `/api/v1/peers/${encodeURIComponent(id)}/sessions${qs ? `?${qs}` : ""}`,
        { signal }
      ),
      "sessions", rows.session
    );
  },

  getPeerModels: (
    id: string,
    opts?: { refresh?: boolean; signal?: AbortSignal }
  ): Promise<import("./types").PeerModelsResponse> => {
    const qs = opts?.refresh ? "?refresh=true" : "";
    return request<import("./types").PeerModelsResponse>(
      `/api/v1/peers/${encodeURIComponent(id)}/models${qs}`,
      { signal: opts?.signal }
    );
  },

  listPeerWorkspaces: async (
    id: string,
    opts?: { limit?: number; signal?: AbortSignal }
  ): Promise<import("./types").PeerWorkspaceOption[]> => {
    const qs = typeof opts?.limit === "number" && opts.limit > 0
      ? `?limit=${Math.floor(opts.limit)}`
      : "";
    const data = await request<{ peer_id?: string; workspaces?: unknown[] }>(
      `/api/v1/peers/${encodeURIComponent(id)}/workspaces${qs}`,
      { signal: opts?.signal }
    );
    const items = Array.isArray(data?.workspaces) ? data.workspaces : [];
    return items.filter(
      (item): item is import("./types").PeerWorkspaceOption =>
        Boolean(item)
        && typeof item === "object"
        && typeof (item as { workspace?: unknown }).workspace === "string"
        && (item as { workspace: string }).workspace.trim().length > 0
    );
  },

  listRooms: async (opts?: { signal?: AbortSignal }): Promise<Room[]> =>
    decodeList<Room>(await request<unknown>("/api/v1/rooms", opts), "rooms", rows.room),
  createRoom: (body: CreateRoomRequest, opts?: { signal?: AbortSignal }) =>
    request<Room>("/api/v1/rooms", {
      method: "POST",
      body: JSON.stringify(body),
      signal: opts?.signal,
    }),
  updateRoom: (id: string, body: UpdateRoomRequest) =>
    request<Room>(`/api/v1/rooms/${encodeURIComponent(id)}`, {
      method: "PATCH",
      body: JSON.stringify(body),
    }),
  deleteRoom: (id: string) =>
    request<{ deleted: boolean; id: string }>(
      `/api/v1/rooms/${encodeURIComponent(id)}`,
      {
        method: "DELETE",
      }
    ),
  putRoomSummary: (
    id: string,
    body: RoomSummaryWriteRequest,
    opts?: { signal?: AbortSignal }
  ) => request<Room>(`/api/v1/rooms/${encodeURIComponent(id)}/summary`, {
    method: "PUT",
    body: JSON.stringify(body),
    signal: opts?.signal,
  }),
  deleteRoomSummary: (
    id: string,
    baseRev?: number,
    opts?: { signal?: AbortSignal }
  ) => {
    const query = baseRev === undefined ? "" : `?base_rev=${encodeURIComponent(baseRev)}`;
    return request<Room>(`/api/v1/rooms/${encodeURIComponent(id)}/summary${query}`, {
      method: "DELETE",
      signal: opts?.signal,
    });
  },
  listRoomChannels: async (roomId: string, opts?: { signal?: AbortSignal }): Promise<RoomChannel[]> => {
    const data = await request<unknown>(`/api/v1/rooms/${encodeURIComponent(roomId)}/channels`, opts);
    const channels = decodeList<RoomChannel>(data, "channels", rows.roomChannel);
    if (channels.some((channel) => channel.room_id !== roomId)) {
      throw new Error("Room channels belong to a different room");
    }
    return channels;
  },
  listRoomMessages: async (roomId: string, limit?: number, opts?: {
    signal?: AbortSignal; channel_id?: string; message_id?: string;
    after_message_id?: string; before_message_id?: string;
  }): Promise<RoomMessagePage> => {
    const { signal, channel_id: channel, message_id: exact, after_message_id: after, before_message_id: before } = opts ?? {};
    const cursors = [after, before, exact].filter(id => id !== undefined);
    if (cursors.length > 1 || cursors.some(id => !id?.trim()) ||
        (channel !== undefined && !channel.trim())) {
      throw new Error("Expected one non-empty room cursor or message ID");
    }
    const params = new URLSearchParams();
    if (limit !== undefined && Number.isFinite(limit)) {
      params.set("limit", String(Math.max(1, Math.min(500, Math.floor(limit)))));
    }
    if (channel) params.set("channel_id", channel);
    if (after) params.set("after_message_id", after);
    if (before) params.set("before_message_id", before);
    if (exact) params.set("message_id", exact);
    const query = params.size ? `?${params}` : "";
    const data = await request<unknown>(`/api/v1/rooms/${encodeURIComponent(roomId)}/messages${query}`, { signal });
    const messages = decodeList<ChatMessage>(data, "messages", rows.message);
    const owner = (data as { room?: { id?: unknown } }).room;
    if ((owner !== undefined && owner?.id !== roomId) ||
        messages.some((message) => message.room_id !== roomId)) {
      throw new Error("Room messages belong to a different room");
    }
    const more = (data as { has_more?: unknown }).has_more;
    if (channel && messages.some(message => (message.channel_id ?? "main") !== channel)) {
      throw new Error("Room messages belong to a different channel");
    }
    if (exact && (messages.length > 1 || messages.some(message => message.id !== exact))) {
      throw new Error("Hub did not confirm the requested message");
    }
    if (more === undefined) return messages;
    if (typeof more !== "boolean" || (more && !messages.length)) {
      throw new Error("Invalid room history page");
    }
    // Preserve the array shape for callers that serialize or enumerate rows.
    return Object.defineProperty(messages, "has_more", { value: more });
  },
  getRoomMessage: async (roomId: string, messageId: string): Promise<ChatMessage> => {
    const message = await request<ChatMessage>(`/api/v1/rooms/${encodeURIComponent(roomId)}/messages/${encodeURIComponent(messageId)}`);
    if (!rows.message(message) || message.room_id !== roomId || message.id !== messageId) throw new Error("Invalid source message");
    return message;
  },
  getMessageWorkRecord: (roomId: string, messageId: string, opts?: { signal?: AbortSignal }) =>
    request<MessageWorkRecordResponse>(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/messages/${encodeURIComponent(messageId)}/work-record`, opts
    ),
  getRoomUsage: (roomId: string, opts?: { signal?: AbortSignal }): Promise<RoomTokenUsageSummary> =>
    request<RoomTokenUsageSummary>(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/usage`, opts
    ),
  searchMessages: async (
    query: string,
    roomId?: string,
    limit?: number,
    opts?: { signal?: AbortSignal; channel_id?: string }
  ): Promise<MessageSearchHit[]> => {
    const params = new URLSearchParams();
    params.set("q", query);
    if (roomId?.trim()) params.set("room_id", roomId.trim());
    if (opts?.channel_id !== undefined) {
      if (!roomId?.trim() || !opts.channel_id.trim()) throw new Error("Channel search requires a room and channel");
      params.set("channel_id", opts.channel_id);
    }
    if (typeof limit === "number" && limit > 0) {
      params.set("limit", String(Math.floor(limit)));
    }
    const hits = decodeList<MessageSearchHit>(
      await request<unknown>(`/api/v1/messages/search?${params.toString()}`, { signal: opts?.signal }),
      "hits", rows.hit
    );
    if (roomId?.trim() && hits.some(hit => hit.message.room_id !== roomId.trim())) {
      throw new Error("Search results belong to a different room");
    }
    if (opts?.channel_id && hits.some(hit => (hit.message.channel_id ?? "main") !== opts.channel_id)) {
      throw new Error("Search results belong to a different channel");
    }
    return hits;
  },
  previewHumanMessage: async (roomId: string, body: HumanMessageRequest, signal?: AbortSignal) => {
    validateHumanRoutes(body);
    const plan = await request<HumanMessagePreview>(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/human-message/preview`,
      { method: "POST", body: JSON.stringify(body), signal },
    );
    if (plan?.room_id !== roomId || plan.op_id !== body.op_id ||
        plan.reply_strategy !== (body.reply_strategy ?? "single") ||
        typeof plan.fingerprint !== "string" || !plan.fingerprint.trim() ||
        !Array.isArray(plan.targets) || !plan.targets.length ||
        !plan.targets.every(t => rows.target(t) && t.peer_id.trim() &&
          (t.model == null || typeof t.model === "string") &&
          (t.session_strategy.kind !== "existing" || isConcreteSessionId(t.session_strategy.session_id))) ||
        new Set(plan.targets.map(t => t.peer_id)).size !== plan.targets.length ||
        (plan.reply_strategy === "single" && plan.targets.length !== 1) ||
        (plan.supplement_request_id ?? null) !== (body.supplement_request_id ?? null)) {
      throw new Error("Invalid human message preview");
    }
    if (body.channel_peers) {
      const peers = new Set(body.channel_peers);
      if (!peers.size || (plan.channel_id !== null &&
          (typeof plan.channel_id !== "string" || !plan.channel_id.trim() || plan.channel_id === "main")) ||
          !Array.isArray(plan.channel_peers) ||
          plan.channel_peers.length !== peers.size || new Set(plan.channel_peers).size !== peers.size ||
          !plan.channel_peers.every(peer => peers.has(peer)) ||
          !plan.targets.every(target => peers.has(target.peer_id))) {
        throw new Error("Hub did not confirm the requested channel members");
      }
    } else if ((plan.channel_id ?? "main") !== (body.channel_id ?? "main")) {
      throw new Error("Hub did not confirm the requested channel");
    }
    const workspaces = plan.workspaces;
    if ((body.routes?.length || workspaces !== undefined) &&
        (!workspaces || typeof workspaces !== "object" || Array.isArray(workspaces) ||
         plan.targets.some(({ peer_id }) => workspaces[peer_id] !== null && typeof workspaces[peer_id] !== "string"))) {
      throw new Error("Hub did not confirm target workspaces");
    }
    const selected = new Set(body.targets);
    if (selected.size && (selected.size !== plan.targets.length || plan.targets.some(t => !selected.has(t.peer_id)))) {
      throw new Error("Hub did not confirm the selected recipients");
    }
    // Auto can resolve to a bound session or worktree. Explicit choices must
    // survive preview, except supplements which inherit the original route.
    if (!body.supplement_request_id && body.routes?.length) {
      for (const target of plan.targets) {
        const route = body.routes.find(r => r.peer_id === target.peer_id);
        if (!route) continue;
        const chosen = route.session_strategy, resolved = target.session_strategy;
        if ((route.model && route.model !== target.model) ||
            (chosen.kind !== "auto" && chosen.kind !== resolved.kind) ||
            (chosen.kind === "existing" && resolved.kind === "existing" &&
              (chosen.session_id !== resolved.session_id || resolved.fallback_to_new))) {
          throw new Error("Hub did not confirm the selected session or model");
        }
      }
    }
    return plan;
  },
  sendHumanMessage: async (roomId: string, body: HumanMessageRequest) => {
    validateHumanRoutes(body);
    const result = await request<SendMessageResponse>(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/human-message`,
      { method: "POST", body: JSON.stringify(body) },
    );
    if (result?.room_id !== roomId || typeof result.message_id !== "string" || !result.message_id.trim() ||
        !validHumanDeliveries(result, body) ||
        (result.execution_started !== undefined && typeof result.execution_started !== "boolean") ||
        (result.supplement_request_id ?? null) !== (body.supplement_request_id ?? null) ||
        (body.supplement_request_id && result.request_id != null && result.request_id !== body.supplement_request_id) ||
        (body.channel_peers
          ? typeof result.channel_id !== "string" || !result.channel_id.trim() || result.channel_id === "main"
          : (result.channel_id ?? "main") !== (body.channel_id ?? "main"))) {
      throw new Error("Human message was not confirmed");
    }
    return result.channel_id ? result : { ...result, channel_id: "main" };
  },
  sendMessage: (body: SendMessageRequest, opts?: { signal?: AbortSignal }) =>
    request<SendMessageResponse>("/api/v1/messages", {
      method: "POST",
      body: JSON.stringify(body),
      signal: opts?.signal,
    }),
  sendRoomMessage: (
    roomId: string,
    body: SendMessageRequest,
    opts?: { signal?: AbortSignal }
  ) =>
    request<SendMessageResponse>(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/messages`,
      {
        method: "POST",
        body: JSON.stringify(body),
        signal: opts?.signal,
      }
    ),

  githubProject: (root: string, signal: AbortSignal) =>
    request<Board>(`/api/v1/github/project?root=${encodeURIComponent(root)}&passive=1`, { signal }),
  githubRead: (body: Parameters<PullApi["githubRead"]>[0], signal: AbortSignal) =>
    request<Awaited<ReturnType<PullApi["githubRead"]>>>("/api/v1/github/read", {
      method: "POST", body: JSON.stringify(body), signal,
    }).catch(error => {
      if (error instanceof ApiError && error.status === 400) return {error: "invalid"};
      throw error;
    }),
  githubQueue: (body: Parameters<NonNullable<PullApi["githubQueue"]>>[0], signal: AbortSignal) =>
    request<Board>("/api/v1/github/queue", {method: "POST", body: JSON.stringify(body), signal}),
  githubInspect: (body: Inspection, signal: AbortSignal) =>
    request<FilePage | Discussion | {error: string}>("/api/v1/github/inspect", {
      method: "POST", body: JSON.stringify(body), signal,
    }),
  githubReminders: (signal: AbortSignal) =>
    request<{ items: PullReminder[] }>("/api/v1/github/reminders?passive=1", { signal }),
  listWorktrees: async (
    params?: { repo_root?: string; room_id?: string; goal_id?: string },
    opts?: { signal?: AbortSignal }
  ): Promise<WorktreeStatusView[]> =>
    decodeList<WorktreeStatusView>(
      await request<unknown>(`/api/v1/worktrees${worktreeQuery(params)}`, opts),
      "worktrees", rows.worktree
    ),
  createWorktree: (body: CreateWorktreeRequest, opts?: { signal?: AbortSignal }) =>
    request<WorktreeStatusView>("/api/v1/worktrees", {
      method: "POST",
      body: JSON.stringify(body),
      signal: opts?.signal,
    }),
  getWorktree: (id: string, repoRoot?: string, opts?: { signal?: AbortSignal }) =>
    request<WorktreeStatusView>(
      `/api/v1/worktrees/${encodeURIComponent(id)}${worktreeQuery({ repo_root: repoRoot })}`, opts
    ),
  mergeWorktree: (id: string, body: WorktreeMergeRequest, repoRoot?: string) =>
    request<WorktreeMergeResult>(
      `/api/v1/worktrees/${encodeURIComponent(id)}/merge${worktreeQuery({ repo_root: repoRoot })}`,
      { method: "POST", body: JSON.stringify(body) }
    ),
  removeWorktree: (id: string, opts?: { force?: boolean; keep_branch?: boolean; repo_root?: string }) =>
    request<unknown>(`/api/v1/worktrees/${encodeURIComponent(id)}${worktreeQuery(opts)}`, {
      method: "DELETE",
    }),
  gcWorktrees: (body: WorktreeGcRequest) =>
    request<WorktreeGcResult>("/api/v1/worktrees/gc", {
      method: "POST",
      body: JSON.stringify(body),
    }),

  listDeliveries: async (opts?: { signal?: AbortSignal }): Promise<DeliveryRecord[]> =>
    decodeList<DeliveryRecord>(
      await request<unknown>("/api/v1/deliveries", opts),
      "deliveries", rows.delivery
    ),
  stopRequest: async (requestId: string) => {
    if (!requestId.trim()) throw new Error("Missing request ID");
    const result = await request<StopRequestResponse>(
      `/api/v1/requests/${encodeURIComponent(requestId)}/stop`, { method: "POST" },
    );
    if (result?.request_id !== requestId || result.stopped !== true ||
        !Array.isArray(result.deliveries) || !result.deliveries.every(rows.delivery)) {
      throw new Error("Request stop was not confirmed");
    }
    if (result.targets !== undefined) {
      const byId = new Map(result.deliveries.map(row => [row.id, row]));
      if (!Array.isArray(result.targets) || result.targets.length !== byId.size || result.targets.some(target => {
        const delivery = byId.get(target?.delivery_id);
        if (!delivery) return true;
        byId.delete(delivery.id);
        return delivery.target_peer !== target.target_peer ||
          (delivery.target_session ?? null) !== (target.target_session ?? null) ||
          delivery.status !== target.status ||
          !["stopped", "already_failed", "already_received", "unconfirmed"].includes(target.stop_status);
      })) {
        throw new Error("Inconsistent stop target receipts");
      }
    }
    return result;
  },
  pauseRoom: (roomId: string) => setRoomPaused(roomId, true),
  resumeRoom: (roomId: string) => setRoomPaused(roomId, false),
  cancelDelivery: (id: string) =>
    request<DeliveryRecord>(
      `/api/v1/deliveries/${encodeURIComponent(id)}/cancel`,
      {
        method: "POST",
      }
    ),
  retryDelivery: (id: string) =>
    request<DeliveryRecord>(
      `/api/v1/deliveries/${encodeURIComponent(id)}/retry`,
      {
        method: "POST",
      }
    ),

  listPendingApprovals: async (opts?: { signal?: AbortSignal }): Promise<RoomApproval[]> =>
    decodeList<RoomApproval>(
      await request<unknown>("/api/v1/approvals?status=pending", opts),
      "approvals",
      rows.approval
    ),
  listRoomApprovals: async (
    roomId: string,
    status?: RoomApprovalStatus,
    opts?: { signal?: AbortSignal }
  ): Promise<RoomApproval[]> => {
    const qs = status ? `?status=${encodeURIComponent(status)}` : "";
    return decodeList<RoomApproval>(
      await request<unknown>(`/api/v1/rooms/${encodeURIComponent(roomId)}/approvals${qs}`, opts),
      "approvals",
      rows.approval
    );
  },
  resolveApproval: (id: string, body: ResolveRoomApprovalRequest) =>
    request<RoomApproval>(`/api/v1/approvals/${encodeURIComponent(id)}/resolve`, {
      method: "POST",
      body: JSON.stringify(body),
    }),

  uploadRoomAttachment: (roomId: string, payload: UploadRoomAttachmentRequest) =>
    request<UploadRoomAttachmentResponse>(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/attachments`,
      {
        method: "POST",
        body: JSON.stringify(payload),
      }
    ),
  attachmentUrl: (pathOrUri: string): string => {
    const trimmed = pathOrUri.trim();
    if (!trimmed) return "";
    if (/^https?:\/\//i.test(trimmed)) return trimmed;
    let relPath = "";
    if (trimmed.startsWith("/api/v1/attachments/")) {
      relPath = trimmed;
    } else {
      const normalized = trimmed.replace(/\\/g, "/");
      const marker = "/attachments/";
      const idx = normalized.lastIndexOf(marker);
      if (idx !== -1) {
        const rest = normalized.slice(idx + marker.length);
        const parts = rest.split("/").filter(Boolean);
        if (parts.length === 2) {
          relPath = `/api/v1/attachments/${encodeURIComponent(parts[0])}/${encodeURIComponent(parts[1])}`;
        }
      }
    }
    if (!relPath) return "";
    const base = `${baseHttpUrl}${relPath}`;
    if (!authToken) return base;
    const sep = base.includes("?") ? "&" : "?";
    return `${base}${sep}token=${encodeURIComponent(authToken)}`;
  },

  querySessionGraph: async <T = unknown>(
    req: SessionGraphQueryRequest,
    opts?: { signal?: AbortSignal }
  ) => {
    const maxChars = req.max_chars;
    if (
      maxChars !== undefined &&
      (!Number.isInteger(maxChars) || maxChars <= 0 || maxChars > 200_000)
    ) {
      throw new Error("max_chars must be an integer between 1 and 200000");
    }
    return request<T>("/api/v1/sessiongraph/query", {
      method: "POST",
      body: JSON.stringify(req),
      signal: opts?.signal,
    });
  },
  sessionGraphStatus: async (
    nodeOrOpts?: string | { signal?: AbortSignal },
    opts?: { signal?: AbortSignal }
  ): Promise<SessionGraphStatusResponse> => {
    const node = typeof nodeOrOpts === "string" ? nodeOrOpts : undefined;
    const signal = typeof nodeOrOpts === "string" ? opts?.signal : nodeOrOpts?.signal;
    const trimmed = node?.trim();
    const qs =
      trimmed && trimmed !== "local"
        ? `?node=${encodeURIComponent(trimmed)}`
        : "?node=local";
    const { schema_version, ...status } = await request<SessionGraphStatusResponse & { schema_version?: number }>(
      `/api/v1/sessiongraph/status${qs}`,
      { signal }
    );
    return { ...status, schemaVersion: status.schemaVersion ?? schema_version };
  },
  sessionGraphSetup: () =>
    request<SessionGraphSetupResponse>("/api/v1/sessiongraph/setup"),
  discoverSessionGraph: async (): Promise<SessionGraphSourceDiscovery[]> =>
    decodeList<SessionGraphSourceDiscovery>(
      await request<unknown>("/api/v1/sessiongraph/discover"),
      "sources", rows.source
    ),
  startSessionGraphSync: (req: SessionGraphSyncRequest) =>
    request<{ run_id: string; started: boolean }>("/api/v1/sessiongraph/sync", {
      method: "POST",
      body: JSON.stringify(req),
    }),
  sessionGraphSyncStatus: () =>
    request<{
      syncing: boolean;
      progress?: SessionGraphProgressPayload | null;
    }>("/api/v1/sessiongraph/sync-status"),

  ...createVaultApi(request),
  memoryContext: (
    params?: MemoryContextParams,
    opts?: { signal?: AbortSignal }
  ) => {
    const query = new URLSearchParams();
    if (params?.workspace?.trim()) query.set("workspace", params.workspace.trim());
    if (params?.agent?.trim()) query.set("agent", params.agent.trim());
    if (params?.query?.trim()) query.set("query", params.query.trim());
    if (params?.limit && Number.isSafeInteger(params.limit) && params.limit > 0) {
      query.set("limit", String(params.limit));
    }
    if (params?.adaptive === true) query.set("adaptive", "true");
    if (params?.max_tokens !== undefined) {
      const value = Number.isFinite(params.max_tokens)
        ? Math.floor(params.max_tokens)
        : 1;
      query.set("max_tokens", String(Math.max(1, Math.min(1000, value))));
    }
    const suffix = query.toString() ? `?${query.toString()}` : "";
    return request<MemoryContextResponse>(`/api/v1/sessiongraph/context${suffix}`, {
      signal: opts?.signal,
    });
  },
  memoryMaintenance: (
    body: MemoryMaintenanceRequest,
    opts?: { signal?: AbortSignal }
  ) =>
    request<MemoryMaintenanceResponse>("/api/v1/sessiongraph/maintenance", {
      method: "POST",
      body: JSON.stringify(body),
      signal: opts?.signal,
    }),

  pause: () =>
    request<{ paused: boolean }>("/api/v1/control/pause", { method: "POST" }),
  resume: () =>
    request<{ paused: boolean }>("/api/v1/control/resume", { method: "POST" }),
  getSleepStatus: () => request<SleepStatusPayload>("/api/v1/control/sleep"),
  sleepDaemon: (force = false) =>
    request<SleepStatusPayload>("/api/v1/control/sleep", {
      method: "POST",
      body: JSON.stringify({ force }),
    }),
  wakeDaemon: () =>
    request<SleepStatusPayload>("/api/v1/control/wake", { method: "POST" }),
  setSleepConfig: (idle_sleep_minutes: number) =>
    request<SleepStatusPayload>("/api/v1/control/sleep-config", {
      method: "PUT",
      body: JSON.stringify({ idle_sleep_minutes }),
    }),

  listHarnesses: async (): Promise<HarnessDetection[]> =>
    decodeList<HarnessDetection>(
      await request<unknown>("/api/v1/harnesses"),
      "harnesses"
    ),
  applyHarness: (target: HarnessTarget, dry_run: boolean) =>
    request<ApplyResult>("/api/v1/harnesses/apply", {
      method: "POST",
      body: JSON.stringify({ target, dry_run }),
    }),
  rollbackHarness: (target: HarnessTarget, dry_run: boolean) =>
    request<ApplyResult>("/api/v1/harnesses/rollback", {
      method: "POST",
      body: JSON.stringify({ target, dry_run }),
    }),
  doctorHarnesses: () => request<DoctorReport>("/api/v1/harnesses/doctor"),

  getMcpOverview: () => request<McpOverviewResponse>("/api/v1/mcp/overview"),
  upsertMcpServer: (body: UpsertMcpServerRequest) =>
    request<ManagedMcpServer>("/api/v1/mcp/servers", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  deleteMcpServer: (id: string) =>
    request<{ deleted: boolean; id: string }>(
      `/api/v1/mcp/servers/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  setMcpServerPeers: (id: string, enabled_peers: string[]) =>
    request<ManagedMcpServer>(
      `/api/v1/mcp/servers/${encodeURIComponent(id)}/peers`,
      {
        method: "PUT",
        body: JSON.stringify({ enabled_peers }),
      }
    ),
  refreshMcpServer: (id: string) =>
    request<McpRefreshResponse>(
      `/api/v1/mcp/servers/${encodeURIComponent(id)}/refresh`,
      { method: "POST" }
    ),
  disconnectMcpServer: (id: string) =>
    request<McpDisconnectResponse>(
      `/api/v1/mcp/servers/${encodeURIComponent(id)}/disconnect`,
      { method: "POST" }
    ),
  adoptMcp: (body: AdoptMcpRequest) =>
    request<AssetMutationResult>("/api/v1/mcp/adopt", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  rollbackMcp: (body: RollbackMcpRequest) =>
    request<AssetMutationResult>("/api/v1/mcp/rollback", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  listMcpTools: (body: McpToolsListRequest) =>
    request<McpToolsListResponse>("/api/v1/mcp/tools/list", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  getMcpToolSchema: (body: McpToolsSchemaRequest) =>
    request<McpToolsSchemaResponse>("/api/v1/mcp/tools/schema", {
      method: "POST",
      body: JSON.stringify(body),
    }),

  getSkillsOverview: () => request<SkillsOverviewResponse>("/api/v1/skills/overview"),
  getSkillContent: (id: string) =>
    request<SkillContentResponse>(
      `/api/v1/skills/${encodeURIComponent(id)}/content`
    ),
  upsertSkill: (body: UpsertSkillRequest) =>
    request<ManagedSkill>("/api/v1/skills", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  importSkill: (body: ImportSkillRequest) =>
    request<ManagedSkill>("/api/v1/skills/import", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  deleteSkill: (id: string) =>
    request<{ deleted: boolean; id: string }>(
      `/api/v1/skills/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  setSkillPeers: (id: string, enabled_peers: string[]) =>
    request<ManagedSkill>(
      `/api/v1/skills/${encodeURIComponent(id)}/peers`,
      {
        method: "PUT",
        body: JSON.stringify({ enabled_peers }),
      }
    ),
  adoptSkill: (body: AdoptSkillRequest) =>
    request<AssetMutationResult>("/api/v1/skills/adopt", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  rollbackSkill: (body: RollbackSkillRequest) =>
    request<AssetMutationResult>("/api/v1/skills/rollback", {
      method: "POST",
      body: JSON.stringify(body),
    }),

  listAssetSources: async (): Promise<ExternalSourceInfo[]> =>
    decodeList<ExternalSourceInfo>(
      await request<unknown>("/api/v1/assets/sources"),
      "sources"
    ),
  addAssetSource: (body: AddAssetSourceRequest) =>
    request<ExternalSourceInfo>("/api/v1/assets/sources", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  removeAssetSource: (kind: string, id: string) =>
    request<{ deleted: boolean }>(
      `/api/v1/assets/sources/${encodeURIComponent(kind)}/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),

  listSchedules: async (opts?: { signal?: AbortSignal }) =>
    decodeList<ScheduledTask>(await request<unknown>("/api/v1/schedules", opts), "schedules", rows.schedule),
  createSchedule: (body: CreateScheduleRequest) =>
    request<ScheduledTask>("/api/v1/schedules", { method: "POST", body: JSON.stringify(body) }),
  getSchedule: (id: string) =>
    request<{ schedule: ScheduledTask; recent_runs: ScheduleRunRecord[] }>(`/api/v1/schedules/${encodeURIComponent(id)}`),
  updateSchedule: (id: string, body: UpdateScheduleRequest) =>
    request<ScheduledTask>(`/api/v1/schedules/${encodeURIComponent(id)}`, {
      method: "PATCH", body: JSON.stringify(body),
    }),
  deleteSchedule: (id: string) =>
    request<{ deleted: boolean; id: string }>(`/api/v1/schedules/${encodeURIComponent(id)}`, { method: "DELETE" }),
  runScheduleNow: (id: string) =>
    request<{ schedule: ScheduledTask; run: ScheduleRunRecord }>(
      `/api/v1/schedules/${encodeURIComponent(id)}/run`, { method: "POST" }
    ),
  listScheduleRuns: async (id: string, limit = 50, opts?: { signal?: AbortSignal }) =>
    decodeList<ScheduleRunRecord>(
      await request<unknown>(`/api/v1/schedules/${encodeURIComponent(id)}/runs?limit=${limit}`, opts),
      "runs", rows.scheduleRun
    ),

  listGoals: async (status?: GoalStatus, opts?: { signal?: AbortSignal }) => {
    const qs = status ? `?status=${encodeURIComponent(status)}` : "";
    return decodeList<GoalDetail>(await request<unknown>(`/api/v1/goals${qs}`, opts), "goals", rows.goal);
  },
  getGoal: (id: string) =>
    request<GoalDetail>(`/api/v1/goals/${encodeURIComponent(id)}`),
  listGoalEvents: (id: string, opts?: { limit?: number; offset?: number }) => {
    const params = new URLSearchParams();
    if (opts?.limit !== undefined) params.set("limit", String(opts.limit));
    if (opts?.offset !== undefined) params.set("offset", String(opts.offset));
    const qs = params.toString();
    return request<GoalEventsPage>(
      `/api/v1/goals/${encodeURIComponent(id)}/events${qs ? `?${qs}` : ""}`
    );
  },
  createRoomGoal: (roomId: string, body: CreateGoalRequest) =>
    request<GoalDetail>("/api/v1/rooms/" + encodeURIComponent(roomId) + "/goals", {
      method: "POST",
      body: JSON.stringify({ ...body, from_peer: "human" }),
    }),
  createGoal: (body: CreateGoalRequest) =>
    request<GoalDetail>("/api/v1/goals", {
      method: "POST",
      body: JSON.stringify({ from_peer: "human", ...body }),
    }),
  controlGoal: (id: string, body: GoalControlRequest) =>
    request<GoalDetail>(`/api/v1/goals/${encodeURIComponent(id)}/control`, {
      method: "POST",
      body: JSON.stringify({ from_peer: "human", ...body }),
    }),
  deleteGoal: (id: string) =>
    request<{ deleted: boolean; id: string }>(`/api/v1/goals/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  async getTimeline(query: TimelineQuery) {
    if (isTauriEnv()) {
      const { invoke } = await import("@tauri-apps/api/core");
      return invoke<TimelinePage>("local_timeline", { query });
    }
    const params = new URLSearchParams();
    for (const [key, value] of Object.entries(query)) {
      if (value !== undefined) params.set(key, String(value));
    }
    return request<TimelinePage>(`/api/v1/logs/timeline?${params}`, {
      headers: { "x-flock-passive": "1" }, signal: AbortSignal.timeout(8000),
    });
  },
  async clearDiagnostics() {
    if (isTauriEnv()) {
      const { invoke } = await import("@tauri-apps/api/core");
      return invoke<void>("clear_local_diagnostics");
    }
    await request("/api/v1/logs/timeline", { method: "DELETE", signal: AbortSignal.timeout(8000) });
  },
  getCommandLogs: (params?: {
    limit?: number;
    before_seq?: number;
    query?: string;
    command?: string;
    source?: string;
    ok?: boolean;
  }) => {
    const sp = new URLSearchParams();
    if (params?.limit != null) sp.set("limit", String(params.limit));
    if (params?.before_seq != null) sp.set("before_seq", String(params.before_seq));
    if (params?.query) sp.set("query", params.query);
    if (params?.command) sp.set("command", params.command);
    if (params?.source) sp.set("source", params.source);
    if (params?.ok !== undefined) sp.set("ok", String(params.ok));
    const qs = sp.toString();
    const read = request<CommandLogsResponse>(`/api/v1/logs/commands${qs ? `?${qs}` : ""}`);
    return trackCommandLogRead(read);
  },
  clearCommandLogs: () =>
    request<{ cleared: boolean }>("/api/v1/logs/commands", { method: "DELETE" }),
  getDaemonLogs: (params?: { lines?: number; query?: string }) => {
    const sp = new URLSearchParams();
    if (params?.lines != null) sp.set("lines", String(params.lines));
    if (params?.query) sp.set("query", params.query);
    const qs = sp.toString();
    return request<DaemonLogsResponse>(`/api/v1/logs/daemon${qs ? `?${qs}` : ""}`);
  },

  getFederationStatus: (opts?: { checkUpdate?: boolean; signal?: AbortSignal }) =>
    request<FederationStatusResponse>(
      `/api/v1/federation/status${opts?.checkUpdate ? "?check_update=1" : ""}`,
      { signal: opts?.signal }
    ).then(decodeFederation),
  updateFederationConfig: (body: UpdateFederationConfigRequest) =>
    request<FederationConfigView>("/api/v1/federation/config", {
      method: "PUT",
      body: JSON.stringify(body),
    }),
  installIrohModule: () =>
    request<IrohModuleActionResponse>("/api/v1/federation/iroh/install", {
      method: "POST",
      body: JSON.stringify({}),
    }),
  updateFederationIrohModule: () =>
    request<IrohModuleActionResponse>("/api/v1/federation/iroh/update", {
      method: "POST",
      body: JSON.stringify({}),
    }),
  uninstallIrohModule: () =>
    request<IrohModuleActionResponse>("/api/v1/federation/iroh/install", {
      method: "DELETE",
    }),
  createFederationToken: (body: CreateFederationTokenRequest) =>
    request<CreateFederationTokenResponse>("/api/v1/federation/tokens", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  deleteFederationToken: (id: string) =>
    request<{ deleted: boolean; id: string }>(
      `/api/v1/federation/tokens/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  getWorkspaceStorage: () =>
    request<import("./types").ProjectionStorageSummary>("/api/v1/workspaces/storage"),
  getWorkspaceProjectionDiff: (id: string, refresh = false) =>
    request<import("./types").ProjectionApplyResult>(
      `/api/v1/workspaces/projections/${encodeURIComponent(id)}/diff?refresh=${refresh ? "true" : "false"}`
    ),
  applyWorkspaceProjection: (id: string) =>
    request<import("./types").ProjectionApplyResult>(
      `/api/v1/workspaces/projections/${encodeURIComponent(id)}/apply`,
      { method: "POST", body: JSON.stringify({}) }
    ),
  rollbackWorkspaceProjection: (id: string) =>
    request<{ ok: boolean; projection_id: string; restored_files: number }>(
      `/api/v1/workspaces/projections/${encodeURIComponent(id)}/rollback`,
      { method: "POST", body: JSON.stringify({}) }
    ),
  deleteWorkspaceProjection: (id: string) =>
    request<import("./types").ProjectionGcResult>(
      `/api/v1/workspaces/projections/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  gcWorkspaceStorage: () =>
    request<import("./types").ProjectionGcResult>("/api/v1/workspaces/storage/gc", {
      method: "POST",
      body: JSON.stringify({}),
    }),
  listRemoteHubs: async () =>
    decodeList<RemoteHubSummary>(await request<unknown>("/api/v1/federation/hubs"), "hubs"),
  createRemoteHub: (body: CreateRemoteHubRequest) =>
    request<RemoteHubSummary>("/api/v1/federation/hubs", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  updateRemoteHub: (id: string, body: UpdateRemoteHubRequest) =>
    request<RemoteHubSummary>(`/api/v1/federation/hubs/${encodeURIComponent(id)}`, {
      method: "PUT",
      body: JSON.stringify(body),
    }),
  deleteRemoteHub: (id: string) =>
    request<{ deleted: boolean; id: string }>(
      `/api/v1/federation/hubs/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  testRemoteHub: (id: string) =>
    request<FederationTestResult>(
      `/api/v1/federation/hubs/${encodeURIComponent(id)}/test`,
      { method: "POST" }
    ),
  syncRemoteHub: (id: string) =>
    request<FederationTestResult>(
      `/api/v1/federation/hubs/${encodeURIComponent(id)}/sync`,
      { method: "POST" }
    ),
  listFederationInvites: async () =>
    decodeList<FederationInviteSummary>(await request<unknown>("/api/v1/federation/invites"), "invites", rows.invite),
  createFederationInvite: (body?: { label?: string; ttl_secs?: number }) =>
    request<CreateFederationInviteResponse>("/api/v1/federation/invites", {
      method: "POST",
      body: JSON.stringify(body ?? {}),
    }),
  revokeFederationInvite: (id: string) =>
    request<{ revoked: boolean; id: string }>(
      `/api/v1/federation/invites/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  connectFederationInvite: (body: { invite_code: string; peer_prefix?: string }) =>
    request<RedeemFederationInviteResult>("/api/v1/federation/invites/connect", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  listLanNodes: async () =>
    decodeList<DiscoveredLanNode>(await request<unknown>("/api/v1/federation/lan-nodes"), "nodes", rows.node),
  initiatePairing: (body: { target_url: string; peer_prefix?: string }) =>
    request<OutboundPairTracker>("/api/v1/federation/pair/initiate", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  listPairRequests: () =>
    request<PairRequestsResponse>("/api/v1/federation/pair/requests"),
  approvePairRequest: (id: string) =>
    request<FederationPairRequest>(
      `/api/v1/federation/pair/requests/${encodeURIComponent(id)}/approve`,
      { method: "POST" }
    ),
  rejectPairRequest: (id: string) =>
    request<FederationPairRequest>(
      `/api/v1/federation/pair/requests/${encodeURIComponent(id)}/reject`,
      { method: "POST" }
    ),
  listOutboundWebhooks: () =>
    request<OutboundWebhookView[]>("/api/webhooks/outbound"),
  createOutboundWebhook: (body: CreateOutboundWebhookRequest) =>
    request<OutboundWebhookView>("/api/webhooks/outbound", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  updateOutboundWebhook: (id: string, body: UpdateOutboundWebhookRequest) =>
    request<OutboundWebhookView>(
      `/api/webhooks/outbound/${encodeURIComponent(id)}`,
      { method: "PATCH", body: JSON.stringify(body) }
    ),
  deleteOutboundWebhook: (id: string) =>
    request<{ deleted: boolean; id: string }>(
      `/api/webhooks/outbound/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  testOutboundWebhook: (id: string) =>
    request<WebhookTestResponse>(
      `/api/webhooks/outbound/${encodeURIComponent(id)}/test`,
      { method: "POST" }
    ),
  listOutboundDeliveries: (id: string, limit = 50) =>
    request<WebhookDeliveryLog[]>(
      `/api/webhooks/outbound/${encodeURIComponent(id)}/deliveries?limit=${encodeURIComponent(String(limit))}`
    ),
  listAllWebhookDeliveries: (limit = 50) =>
    request<WebhookDeliveryLog[]>(
      `/api/webhooks/deliveries?limit=${encodeURIComponent(String(limit))}`
    ),
  listInboundWebhooks: () =>
    request<InboundWebhookView[]>("/api/webhooks/inbound"),
  createInboundWebhook: (body: CreateInboundWebhookRequest) =>
    request<InboundWebhookSecretResponse>("/api/webhooks/inbound", {
      method: "POST",
      body: JSON.stringify(body),
    }),
  updateInboundWebhook: (id: string, body: UpdateInboundWebhookRequest) =>
    request<InboundWebhookView>(
      `/api/webhooks/inbound/${encodeURIComponent(id)}`,
      { method: "PATCH", body: JSON.stringify(body) }
    ),
  deleteInboundWebhook: (id: string) =>
    request<{ deleted: boolean; id: string }>(
      `/api/webhooks/inbound/${encodeURIComponent(id)}`,
      { method: "DELETE" }
    ),
  rotateInboundWebhookToken: (id: string) =>
    request<InboundWebhookSecretResponse>(
      `/api/webhooks/inbound/${encodeURIComponent(id)}/rotate-token`,
      { method: "POST" }
    ),
  listModules: (opts?: { signal?: AbortSignal }) =>
    request<ModuleStatusSnapshot[]>("/api/v1/modules", { signal: opts?.signal }),
  getModule: (id: ModuleId, opts?: { signal?: AbortSignal }) =>
    request<ModuleStatusSnapshot>(`/api/v1/modules/${encodeURIComponent(id)}`, {
      signal: opts?.signal,
    }),
  installModule: (id: ModuleId, body?: ModuleActionRequest, signal?: AbortSignal) =>
    request<ModuleActionResponse>(
      `/api/v1/modules/${encodeURIComponent(id)}/install`,
      {
        method: "POST", signal,
        body: JSON.stringify(body ?? {}),
      }
    ),
  uninstallModule: (id: ModuleId, signal?: AbortSignal) =>
    request<ModuleActionResponse>(
      `/api/v1/modules/${encodeURIComponent(id)}/uninstall`,
      { method: "POST", signal }
    ),
  updateModule: (id: ModuleId, body?: ModuleActionRequest, signal?: AbortSignal) =>
    request<ModuleActionResponse>(
      `/api/v1/modules/${encodeURIComponent(id)}/update`,
      {
        method: "POST", signal,
        body: JSON.stringify(body ?? {}),
      }
    ),
  enableModule: (id: ModuleId, signal?: AbortSignal) =>
    request<ModuleStatusSnapshot>(
      `/api/v1/modules/${encodeURIComponent(id)}/enable`,
      { method: "POST", signal }
    ),
  disableModule: (id: ModuleId, signal?: AbortSignal) =>
    request<ModuleStatusSnapshot>(
      `/api/v1/modules/${encodeURIComponent(id)}/disable`,
      { method: "POST", signal }
    ),
};

function dateFromTimestamp(ts: number): Date | null {
  if (!Number.isFinite(ts) || ts <= 0) return null;
  // Legacy Unix seconds have at most ten digits. Milliseconds before
  // September 2001 can have fewer than thirteen digits.
  const date = new Date(ts < 10_000_000_000 ? ts * 1000 : ts);
  return Number.isFinite(date.getTime()) ? date : null;
}

export function formatTimestamp(ts: number, locale?: string): string {
  const d = dateFromTimestamp(ts);
  if (!d) return "—";
  return d.toLocaleTimeString(locale || undefined, {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function formatDateTime(ts: number, locale?: string): string {
  const d = dateFromTimestamp(ts);
  if (!d) return "—";
  return d.toLocaleString(locale || undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function formatUptime(secs: number): string {
  if (secs < 60) return `${secs}s`;
  const m = Math.floor(secs / 60);
  const h = Math.floor(m / 60);
  if (h > 0) return `${h}h ${m % 60}m`;
  return `${m}m ${secs % 60}s`;
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  let value = bytes / 1024;
  for (const unit of ["KB", "MB"]) {
    const rounded = value.toFixed(1);
    if (Number(rounded) < 1024) return rounded + " " + unit;
    value /= 1024;
  }
  return value.toFixed(2) + " GB";
}
