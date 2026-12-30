import type {
  ApprovalBlockedPayload,
  ChatMessage,
  CreateScheduleRequest,
  DeliveryRecord,
  DeliveryStatus,
  GoalDetail,
  LiveStreamState,
  PeerStatusSummary,
  Room,
  ScheduledTask,
  SessionRef,
  UpdateRoomRequest,
  WorkRecordStep,
} from "../../types";
import type {
  CreateRoomPayload,
  CreateWorktreeResult,
} from "../../features/rooms/composer";
import type { createDeliveryLock } from "../../features/rooms/timeline/model";

export type ChatRoom = Room & {
  members?: string[];
  default_cwd?: string;
  worktree_id?: string;
  peer_sessions?: Record<string, string>;
};

export type ChatUpdateRoomRequest = UpdateRoomRequest & {
  members?: string[];
  default_cwd?: string;
  worktree_id?: string;
};

export type ChatSendRoomMessageRequest = {
  from_peer?: string;
  room_id?: string;
  targets: Array<{ peer_id: string; session_strategy: unknown; model?: string | null }>;
  content: string;
  reply_to?: string;
};

export type ChatCreateWorktreeRequest = {
  peer_id?: string;
  repo_root: string;
  name: string;
  branch?: string;
  room_id?: string;
};

export type RoomFilterMode = "active" | "all" | "archived";
export type RoomSortMode = "recent" | "title" | "members";

export type SenderKind = "human" | "peer" | "system" | "unknown";

export interface SenderDisplay {
  kind: SenderKind;
  rawId: string;
  label: string;
  isHuman: boolean;
  isUnknown: boolean;
  isSystem: boolean;
  peer?: PeerStatusSummary;
  harnessKind: ReturnType<typeof import("../../harnesses").resolvePeerHarnessKind> | null;
  isRemote: boolean;
  cliOnly: boolean;
}

export interface ReplyQuote {
  message_id: string;
  from_peer: string;
  snippet: string;
}

export interface RoomsViewProps {
  rooms: ChatRoom[];
  selectedRoomId: string;
  onSelectRoom: (roomId: string) => void;
  onCreateRoom?: (req: CreateRoomPayload) => Promise<void | string | Pick<Room, "id">>;
  messages: ChatMessage[];
  deliveries: DeliveryRecord[];
  peers: PeerStatusSummary[];
  sessions: SessionRef[];
  liveStreams: Record<string, LiveStreamState>;
  recentWorkRecords: Record<string, WorkRecordStep[]>;
  approvalAlerts: ApprovalBlockedPayload[];
  paused: boolean;
  onUpdateRoom: (id: string, body: ChatUpdateRoomRequest) => Promise<void>;
  onSendRoomMessage?: (roomId: string, body: ChatSendRoomMessageRequest) => Promise<unknown>;
  onCreateWorktree?: (req: ChatCreateWorktreeRequest) => Promise<CreateWorktreeResult | void>;
  onDeleteRoom: (id: string) => Promise<void>;
  onCancelDelivery?: (id: string) => Promise<void>;
  onRetryDelivery?: (id: string) => Promise<void>;
  /** Share the UI lock with the queue across route changes. Acquire it only once per action. */
  deliveryLock?: ReturnType<typeof createDeliveryLock>;
  peerAvatars?: Record<string, string>;
  goalDetail?: GoalDetail | null;
  onOpenGoal?: (goalId: string) => void;
  onCreateSchedule?: (body: CreateScheduleRequest) => Promise<void | ScheduledTask>;
  onOpenSchedule?: (scheduleId?: string) => void;
}

export const CANCELLABLE_DELIVERY_STATUSES = new Set<DeliveryStatus>([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
]);

export const RETRYABLE_DELIVERY_STATUSES = new Set<DeliveryStatus>([
  "failed",
  "cancelled",
]);

export const ACTIVE_DELIVERY_STATUSES = new Set<DeliveryStatus>([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
  "remote_waiting",
]);

export const DELIVERY_TONE: Record<DeliveryStatus, string> = {
  queued: "slate",
  waiting_idle: "amber",
  debouncing: "blue",
  dispatched: "accent",
  remote_waiting: "amber",
  delivered: "green",
  failed: "red",
  cancelled: "slate",
};
