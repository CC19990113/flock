import { decodeFederation, decodeList, decodeStatus, rows } from "./runtime/decode";
import { trackCommandLogRead } from "./runtime/commandLogs";
import { getScopeId, observeProcess, resetScope } from "./runtime/scope";
import type {
  AddAssetSourceRequest,
  AdoptMcpRequest,
  AdoptSkillRequest,
  ApplyResult,
  AssetMutationResult,
  ChatMessage,
  CommandLogsResponse,
  CreateFederationInviteResponse,
  CreateFederationTokenRequest,
  CreateFederationTokenResponse,
  CreateGoalRequest,
  CreateRemoteHubRequest,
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
  RollbackMcpRequest,
  RollbackSkillRequest,
  Room,
  SendMessageRequest,
  SendMessageResponse,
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
} from "./types";

export type MemoryVaultScope = "global" | "workspace" | "agent" | "shared";
export type MemoryVaultKind = "user" | "feedback" | "project" | "reference";

export interface MemoryVaultNote {
  id: string;
  scope: MemoryVaultScope;
  kind: MemoryVaultKind;
  title: string;
  content: string;
  key?: string;
  slug?: string;
  path?: string;
  type?: MemoryVaultKind;
  body?: string;
  summary?: string;
  workspace?: string | null;
  agent?: string | null;
  tags?: string[];
  etag?: string;
  updated_at?: number | string;
  created_at?: number | string;
  stale?: boolean;
  staleness_days?: number;
  draft?: boolean;
  [key: string]: unknown;
}

export interface MemoryVaultSnapshot {
  notes: MemoryVaultNote[];
  total: number;
  etag: string;
  indexLines: number;
  indexBytes: number;
  staleness_days: number;
  stale: boolean;
  memory_md: string;
  warnings: string[];
}

export interface MemoryVaultSaveRequest {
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
  [key: string]: unknown;
}

export interface MemoryVaultSaveResponse {
  note: MemoryVaultNote;
  etag: string;
  indexLines: number;
  indexBytes: number;
  memory_md: string;
  warnings: string[];
}

export interface MemoryVaultConsolidateRequest {
  scope?: MemoryVaultScope;
  kind?: MemoryVaultKind;
  dry_run?: boolean;
}

export interface MemoryVaultConsolidateResponse {
  dry_run?: boolean;
  summary?: string;
  scanned?: number;
  duplicates?: number;
  merged?: number;
  removed?: number;
  stale_removed?: number;
  index_lines?: number;
  index_bytes?: number;
  indexLines?: number;
  indexBytes?: number;
  warnings?: string[];
  [key: string]: unknown;
}

export interface MemoryMaintenanceRequest {
  action: "quick_check" | "vacuum" | "prune";
  dry_run?: boolean;
  days?: number;
  max_mb?: number;
}

export interface MemoryMaintenanceResponse {
  ok?: boolean;
  status?: string;
  details?: string;
  warnings?: string[];
  action?: MemoryMaintenanceRequest["action"];
  dry_run?: boolean;
  days?: number;
  max_mb?: number;
  [key: string]: unknown;
}

export interface MemoryContextParams {
  workspace?: string;
  agent?: string;
  max_tokens?: number;
}

export interface MemoryContextResponse {
  context: string;
  note_ids: string[];
  tokens: number;
  truncated: boolean;
  [key: string]: unknown;
}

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
    } catch {
      // Fallback to defaults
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

async function request<T>(path: string, init?: RequestInit): Promise<T> {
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

export const api = {
  healthz: async () => {
    const health = await request<HealthResponse>("/healthz");
    if (!Number.isInteger(health?.pid) || health.ok !== true) throw new Error("Invalid health response");
    observeProcess(health.pid);
    return health;
  },
  status: (opts?: { passive?: boolean }) =>
    request<StatusResponse>(
      opts?.passive ? "/api/v1/status?passive=1" : "/api/v1/status",
      opts?.passive ? { headers: { "x-flock-passive": "1" } } : undefined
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

  listRooms: async (): Promise<Room[]> =>
    decodeList<Room>(await request<unknown>("/api/v1/rooms"), "rooms", rows.room),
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
  listRoomMessages: async (roomId: string, limit?: number): Promise<ChatMessage[]> => {
    const query = limit !== undefined && Number.isFinite(limit)
      ? `?limit=${Math.max(1, Math.min(500, Math.floor(limit)))}`
      : "";
    const data = await request<unknown>(`/api/v1/rooms/${encodeURIComponent(roomId)}/messages${query}`);
    const messages = decodeList<ChatMessage>(data, "messages", rows.message);
    const owner = (data as { room?: { id?: unknown } }).room;
    if ((owner !== undefined && owner?.id !== roomId) ||
        messages.some((message) => message.room_id !== roomId)) {
      throw new Error("Room messages belong to a different room");
    }
    return messages;
  },
  getMessageWorkRecord: (roomId: string, messageId: string) =>
    request<MessageWorkRecordResponse>(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/messages/${encodeURIComponent(messageId)}/work-record`
    ),
  searchMessages: async (
    query: string,
    roomId?: string,
    limit?: number
  ): Promise<MessageSearchHit[]> => {
    const params = new URLSearchParams();
    params.set("q", query);
    if (roomId?.trim()) params.set("room_id", roomId.trim());
    if (typeof limit === "number" && limit > 0) {
      params.set("limit", String(Math.floor(limit)));
    }
    return decodeList<MessageSearchHit>(
      await request<unknown>(`/api/v1/messages/search?${params.toString()}`),
      "hits", rows.hit
    );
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

  listDeliveries: async (): Promise<DeliveryRecord[]> =>
    decodeList<DeliveryRecord>(
      await request<unknown>("/api/v1/deliveries"),
      "deliveries", rows.delivery
    ),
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

  querySessionGraph: async <T = unknown>(
    req: SessionGraphQueryRequest,
    opts?: { signal?: AbortSignal }
  ) => {
    const maxChars = req.max_chars;
    if (
      maxChars !== undefined &&
      (!Number.isFinite(maxChars) || !Number.isInteger(maxChars) || maxChars <= 0)
    ) {
      throw new Error("max_chars must be a positive finite integer");
    }
    return request<T>("/api/v1/sessiongraph/query", {
      method: "POST",
      body: JSON.stringify(req),
      signal: opts?.signal,
    });
  },
  sessionGraphStatus: (
    nodeOrOpts?: string | { signal?: AbortSignal },
    opts?: { signal?: AbortSignal }
  ) => {
    const node = typeof nodeOrOpts === "string" ? nodeOrOpts : undefined;
    const signal = typeof nodeOrOpts === "string" ? opts?.signal : nodeOrOpts?.signal;
    const trimmed = node?.trim();
    const qs =
      trimmed && trimmed !== "local"
        ? `?node=${encodeURIComponent(trimmed)}`
        : "?node=local";
    return request<SessionGraphStatusResponse>(
      `/api/v1/sessiongraph/status${qs}`,
      { signal }
    );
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

  vaultList: (
    params?: {
      scope?: MemoryVaultScope | "all";
      kind?: MemoryVaultKind;
      workspace?: string;
      agent?: string;
      q?: string;
      limit?: number;
    },
    opts?: { signal?: AbortSignal }
  ) => {
    const query = new URLSearchParams();
    if (params?.scope) query.set("scope", params.scope);
    if (params?.kind) query.set("kind", params.kind);
    if (params?.workspace?.trim()) query.set("workspace", params.workspace.trim());
    if (params?.agent?.trim()) query.set("agent", params.agent.trim());
    if (params?.q?.trim()) query.set("q", params.q.trim());
    if (typeof params?.limit === "number" && Number.isFinite(params.limit) && params.limit > 0) {
      query.set("limit", String(Math.floor(params.limit)));
    }
    const suffix = query.toString() ? `?${query.toString()}` : "";
    return request<MemoryVaultSnapshot>(`/api/v1/sessiongraph/vault${suffix}`, {
      signal: opts?.signal,
    });
  },
  vaultSave: (
    body: MemoryVaultSaveRequest,
    opts?: { ifMatch?: string; signal?: AbortSignal }
  ) => {
    const headers: Record<string, string> = {};
    if (opts?.ifMatch !== undefined) headers["If-Match"] = opts.ifMatch;
    return request<MemoryVaultSaveResponse>("/api/v1/sessiongraph/vault", {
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
    return request<{ deleted: boolean; id: string; etag?: string }>(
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
    return request<MemoryVaultConsolidateResponse>(
      "/api/v1/sessiongraph/vault/consolidate",
      {
        method: "POST",
        headers,
        body: JSON.stringify(body ?? {}),
        signal: opts?.signal,
      }
    );
  },
  memoryContext: (
    params?: MemoryContextParams,
    opts?: { signal?: AbortSignal }
  ) => {
    const query = new URLSearchParams();
    if (params?.workspace?.trim()) query.set("workspace", params.workspace.trim());
    if (params?.agent?.trim()) query.set("agent", params.agent.trim());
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

  listGoals: async (status?: GoalStatus) => {
    const qs = status ? `?status=${encodeURIComponent(status)}` : "";
    return decodeList<GoalDetail>(await request<unknown>(`/api/v1/goals${qs}`), "goals", rows.goal);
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

  getFederationStatus: (opts?: { checkUpdate?: boolean }) =>
    request<FederationStatusResponse>(
      `/api/v1/federation/status${opts?.checkUpdate ? "?check_update=1" : ""}`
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
};

export function formatTimestamp(ts: number, locale?: string): string {
  if (!ts) return "—";
  const ms = ts > 1_000_000_000_000 ? ts : ts * 1000;
  const d = new Date(ms);
  return d.toLocaleTimeString(locale || undefined, {
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function formatDateTime(ts: number, locale?: string): string {
  if (!ts) return "—";
  const ms = ts > 1_000_000_000_000 ? ts : ts * 1000;
  const d = new Date(ms);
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
  if (!bytes || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}
