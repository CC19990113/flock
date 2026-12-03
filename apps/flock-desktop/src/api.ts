import type {
  ApplyResult,
  ChatMessage,
  DeliveryRecord,
  DoctorReport,
  HarnessDetection,
  HarnessTarget,
  HealthResponse,
  PeerProfile,
  PeerStatusSummary,
  Room,
  SendMessageRequest,
  SendMessageResponse,
  SessionRef,
  StatusResponse,
} from "./types";

let baseHttpUrl = "http://127.0.0.1:47200";
let baseWsUrl = "ws://127.0.0.1:47200/ws/ui";

export function isTauriEnv(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function initDaemonUrls(): Promise<{ httpUrl: string; wsUrl: string }> {
  if (isTauriEnv()) {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const res = await invoke<{ httpUrl: string; wsUrl: string }>("get_daemon_urls");
      if (res?.httpUrl) baseHttpUrl = res.httpUrl;
      if (res?.wsUrl) baseWsUrl = res.wsUrl;
    } catch {
      // Fallback to defaults
    }
  }
  return { httpUrl: baseHttpUrl, wsUrl: baseWsUrl };
}

export function getHttpUrl(): string {
  return baseHttpUrl;
}

export function getWsUrl(): string {
  return baseWsUrl;
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const resp = await fetch(`${baseHttpUrl}${path}`, {
    ...init,
    headers: {
      "Content-Type": "application/json",
      ...(init?.headers ?? {}),
    },
  });
  if (!resp.ok) {
    const body = await resp.text().catch(() => "");
    throw new Error(body || `HTTP ${resp.status} ${resp.statusText}`);
  }
  if (resp.status === 204) {
    return undefined as T;
  }
  const text = await resp.text();
  if (!text) return undefined as T;
  return JSON.parse(text) as T;
}

function unwrapList<T>(data: unknown, key: string): T[] {
  if (Array.isArray(data)) return data as T[];
  if (data && typeof data === "object" && key in data) {
    const val = (data as Record<string, unknown>)[key];
    if (Array.isArray(val)) return val as T[];
  }
  return [];
}

export const api = {
  healthz: () => request<HealthResponse>("/healthz"),
  status: () => request<StatusResponse>("/api/v1/status"),

  listPeers: async (): Promise<PeerStatusSummary[]> =>
    unwrapList<PeerStatusSummary>(await request<unknown>("/api/v1/peers"), "peers"),
  updatePeer: (id: string, profile: PeerProfile) =>
    request<PeerProfile>(`/api/v1/peers/${encodeURIComponent(id)}`, {
      method: "PUT",
      body: JSON.stringify(profile),
    }),
  deletePeer: (id: string) =>
    request<void>(`/api/v1/peers/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  listPeerSessions: async (id: string): Promise<SessionRef[]> =>
    unwrapList<SessionRef>(
      await request<unknown>(`/api/v1/peers/${encodeURIComponent(id)}/sessions`),
      "sessions"
    ),

  listRooms: async (): Promise<Room[]> =>
    unwrapList<Room>(await request<unknown>("/api/v1/rooms"), "rooms"),
  listRoomMessages: async (roomId: string): Promise<ChatMessage[]> =>
    unwrapList<ChatMessage>(
      await request<unknown>(`/api/v1/rooms/${encodeURIComponent(roomId)}/messages`),
      "messages"
    ),
  sendRoomMessage: (roomId: string, body: SendMessageRequest) =>
    request<SendMessageResponse>(
      `/api/v1/rooms/${encodeURIComponent(roomId)}/messages`,
      {
        method: "POST",
        body: JSON.stringify(body),
      }
    ),

  listDeliveries: async (): Promise<DeliveryRecord[]> =>
    unwrapList<DeliveryRecord>(
      await request<unknown>("/api/v1/deliveries"),
      "deliveries"
    ),
  cancelDelivery: (id: string) =>
    request<DeliveryRecord>(
      `/api/v1/deliveries/${encodeURIComponent(id)}/cancel`,
      {
        method: "POST",
      }
    ),

  pause: () =>
    request<{ paused: boolean }>("/api/v1/control/pause", { method: "POST" }),
  resume: () =>
    request<{ paused: boolean }>("/api/v1/control/resume", { method: "POST" }),

  listHarnesses: async (): Promise<HarnessDetection[]> =>
    unwrapList<HarnessDetection>(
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

export function formatUptime(secs: number): string {
  if (secs < 60) return `${secs}s`;
  const m = Math.floor(secs / 60);
  const h = Math.floor(m / 60);
  if (h > 0) return `${h}h ${m % 60}m`;
  return `${m}m ${secs % 60}s`;
}
