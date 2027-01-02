import type { WsUiEvent } from "../types";

export const NAV_TABS = [
  "rooms", "goals", "schedules", "sessiongraph", "roster", "federation",
  "harnesses", "webhooks", "mcp", "skills", "logs", "settings",
] as const;

export type NavTab = (typeof NAV_TABS)[number];

interface Destinations {
  rooms: { roomId?: string; messageId?: string; newRoom?: { workspace: string; worktreeId: string } };
  goals: { goalId?: string; taskId?: string; newGoalWorkspace?: string };
  schedules: { scheduleId?: string };
  roster: { peerId?: string };
  federation: { hubId?: string; section?: string };
}

export type RouteTarget = {
  [K in NavTab]: K extends keyof Destinations ? { tab: K } & Destinations[K] : { tab: K }
}[NavTab];

export type Navigate = (target: RouteTarget) => void;
export type WsListener = (event: WsUiEvent) => void;
export type Unsubscribe = () => void;

export interface Desktop {
  /** Opaque, local generation. Never contains an endpoint or a credential. */
  readonly scopeId: number;
  readonly route: RouteTarget;
  readonly navigate: Navigate;
  readonly subscribeWs: (listener: WsListener) => Unsubscribe;
  readonly online: boolean;
  readonly paused: boolean;
  readonly sleeping: boolean;
}

export interface Resource<T> {
  readonly status: "loading" | "ready" | "empty" | "error";
  /** Last successful value, including a confirmed empty result. */
  readonly data: T | null;
  readonly refreshing: boolean;
  readonly error: Error | null;
  readonly retry: () => Promise<void>;
}
