import type {
  ComposerLocale,
  ComposerSendPayload,
  CreateWorktreePayload,
} from "../../features/rooms/composer";
import { getHarnessMeta, resolvePeerHarnessKind } from "../../harnesses";
import type { Messages } from "../../i18n";
import type { ChatMessage, PeerStatusSummary, SendMessageRequest } from "../../types";
import type {
  ChatCreateWorktreeRequest,
  ChatRoom,
  ReplyQuote,
  RoomFilterMode,
  RoomSortMode,
  SenderDisplay,
} from "./types";

const LONG_MESSAGE_CHARS = 1400;
const LONG_MESSAGE_LINES = 28;
const SYSTEM_SENDER_IDS = new Set([
  "system",
  "flock",
  "goal",
  "flock-goal",
  "goal-system",
  "daemon",
  "hub",
  "scheduler",
]);

export function nextRoomMembers(
  members: readonly string[],
  peerId: string,
  action: "add" | "remove",
) {
  if (action === "add") {
    if (!peerId || peerId.toLowerCase() === "human" || members.includes(peerId)) return;
    return [...members, peerId];
  }
  const next = members.filter((id) => id !== peerId);
  if (next.length && next.length < members.length) return next;
}

export function findReplyQuote(
  roomMessages: readonly ChatMessage[],
  msg: ChatMessage,
): ReplyQuote | undefined {
  if (!msg.reply_to || msg.reply_to === msg.id) return;
  for (const candidate of roomMessages) {
    if (candidate.room_id !== msg.room_id) continue;
    if (candidate.id === msg.id) break;
    if (candidate.id !== msg.reply_to || candidate.created_at > msg.created_at) continue;
    const text = candidate.content.replace(/\s+/g, " ").trim();
    return {
      message_id: candidate.id,
      from_peer: candidate.from_peer,
      snippet: text.length > 160 ? text.slice(0, 157).trimEnd() + "…" : text,
    };
  }
}

export function mapComposerSendPayload(
  roomId: string,
  payload: ComposerSendPayload,
  channel: Pick<SendMessageRequest, "channel_id" | "channel_peers"> = {},
): SendMessageRequest {
  return {
    ...channel,
    from_peer: "human",
    room_id: roomId,
    targets: payload.targets.map((target) => {
      const model = typeof target.model === "string" ? target.model.trim() : "";
      return model
        ? { peer_id: target.peer_id, session_strategy: target.session_strategy, model }
        : { peer_id: target.peer_id, session_strategy: target.session_strategy };
    }),
    content: payload.content,
    ...(payload.reply_to ? { reply_to: payload.reply_to } : {}),
  };
}

export function mapCreateWorktreePayload(
  roomId: string,
  defaultCwd: string | null | undefined,
  payload: CreateWorktreePayload,
  locale: ComposerLocale = "en",
): ChatCreateWorktreeRequest {
  const repoRoot = (payload.repo_root || payload.cwd || defaultCwd || "").trim();
  if (!repoRoot) {
    throw new Error(
      locale === "zh"
        ? "请先填写仓库根目录或工作区路径。"
        : "Specify a repository root or workspace path before creating a worktree.",
    );
  }
  return {
    repo_root: repoRoot,
    name: payload.name,
    ...(payload.peer_id ? { peer_id: payload.peer_id } : {}),
    ...(payload.branch ? { branch: payload.branch } : {}),
    room_id: roomId,
  };
}

/**
 * Strictly resolve a message's sender identity.
 * NEVER fabricates empty/missing/unknown `from_peer` values as `"human"`.
 */
export function resolveSenderDisplay(
  fromPeer: string | null | undefined,
  peers: readonly PeerStatusSummary[],
  t: Messages,
): SenderDisplay {
  const raw = typeof fromPeer === "string" ? fromPeer.trim() : "";
  if (!raw) {
    return {
      kind: "unknown",
      rawId: "",
      label: t.rooms.unknownSender,
      isHuman: false,
      isUnknown: true,
      isSystem: false,
      harnessKind: null,
      isRemote: false,
      cliOnly: false,
    };
  }

  const lower = raw.toLowerCase();
  if (lower === "human") {
    return {
      kind: "human",
      rawId: raw,
      label: t.rooms.humanSender,
      isHuman: true,
      isUnknown: false,
      isSystem: false,
      harnessKind: null,
      isRemote: false,
      cliOnly: false,
    };
  }

  if (SYSTEM_SENDER_IDS.has(lower)) {
    return {
      kind: "system",
      rawId: raw,
      label: lower === "system" ? t.rooms.systemSender : raw,
      isHuman: false,
      isUnknown: false,
      isSystem: true,
      harnessKind: null,
      isRemote: false,
      cliOnly: false,
    };
  }

  const peerList = peers as PeerStatusSummary[];
  const peer = peerList.find((p) => p.id === raw);
  const harnessKind = resolvePeerHarnessKind(raw, peerList);
  return {
    kind: "peer",
    rawId: raw,
    label: `@${raw}`,
    isHuman: false,
    isUnknown: false,
    isSystem: false,
    peer,
    harnessKind,
    isRemote: peer?.endpoint.kind === "remote",
    cliOnly: peer?.permissions.dispatch_preference === "cli_only",
  };
}

export function resolvePeerAvatarUrl(
  peerId: string,
  peerAvatars: Record<string, string> | undefined,
  kind?: ReturnType<typeof resolvePeerHarnessKind> | null,
) {
  if (!peerAvatars || !peerId) return undefined;
  if (peerAvatars[peerId]) return peerAvatars[peerId];
  if (kind) {
    const defaultId = getHarnessMeta(kind).defaultPeerId;
    if (peerAvatars[defaultId]) return peerAvatars[defaultId];
  }
  return undefined;
}

export function filterAndSortRooms(
  rooms: readonly ChatRoom[],
  filterMode: RoomFilterMode,
  sortMode: RoomSortMode,
  query: string,
): ChatRoom[] {
  const q = query.trim().toLowerCase();
  const filtered = rooms.filter((room) => {
    if (filterMode === "active" && room.archived) return false;
    if (filterMode === "archived" && !room.archived) return false;
    if (!q) return true;
    const haystacks = [
      room.title,
      room.id,
      room.default_cwd,
      room.worktree_id,
      ...(room.members ?? []),
    ];
    return haystacks.some((val) => val && val.toLowerCase().includes(q));
  });

  return [...filtered].sort((a, b) => {
    if (sortMode === "title") {
      return (a.title || a.id).localeCompare(b.title || b.id);
    }
    if (sortMode === "members") {
      const diff = (b.members?.length ?? 0) - (a.members?.length ?? 0);
      if (diff !== 0) return diff;
    }
    return b.updated_at - a.updated_at;
  });
}

export function shouldFoldMessage(content: string): { foldable: boolean; lineCount: number } {
  const lineCount = content.split("\n").length;
  return {
    foldable: content.length > LONG_MESSAGE_CHARS || lineCount > LONG_MESSAGE_LINES,
    lineCount,
  };
}

export function truncateFoldedContent(content: string): string {
  const lines = content.split("\n");
  if (lines.length > 16) {
    return lines.slice(0, 14).join("\n") + "\n…";
  }
  if (content.length > 820) {
    return content.slice(0, 800).trimEnd() + "…";
  }
  return content;
}

export function normalizeEpochMs(ts: number): number {
  return ts < 1_000_000_000_000 ? ts * 1000 : ts;
}

export function getDateBucketKey(ts: number): string {
  const d = new Date(normalizeEpochMs(ts));
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

export function formatDateDivider(ts: number, locale: string, t: Messages): string {
  const d = new Date(normalizeEpochMs(ts));
  const now = new Date();
  const startOf = (date: Date) => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
  const diffDays = Math.round((startOf(now) - startOf(d)) / 86_400_000);
  if (diffDays === 0) return t.rooms.todayLabel;
  if (diffDays === 1) return t.rooms.yesterdayLabel;
  try {
    return new Intl.DateTimeFormat(locale === "zh-CN" ? "zh-CN" : "en-US", {
      month: "short",
      day: "numeric",
      year: d.getFullYear() === now.getFullYear() ? undefined : "numeric",
    }).format(d);
  } catch {
    return getDateBucketKey(ts);
  }
}

export function getRoomUnreadCount(
  roomId: string,
  messages: readonly ChatMessage[],
  lastSeenByRoom: ReadonlyMap<string, number>,
): number {
  const rawLastSeen = lastSeenByRoom.get(roomId);
  if (rawLastSeen === undefined) return 0;
  const lastSeenMs = normalizeEpochMs(rawLastSeen);
  let count = 0;
  for (const m of messages) {
    if (m.room_id === roomId && normalizeEpochMs(m.created_at) > lastSeenMs) {
      count += 1;
    }
  }
  return count;
}
