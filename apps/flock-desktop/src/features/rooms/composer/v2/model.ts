import { api } from "../../../../api";
import type {
  Attachment,
  DeliveryRecord,
  DeliveryStatus,
  HarnessKind,
  PeerModelsResponse,
  SessionStrategy,
  TargetRoute,
  UploadRoomAttachmentResponse,
} from "../../../../types";

export interface ComposerV2Peer {
  id: string;
  display_name: string;
  aliases?: readonly string[];
  online?: boolean;
  busy?: boolean;
  harness_kind?: HarnessKind | string;
}

export interface ComposerV2Session {
  peer_id: string;
  session_id: string;
  title?: string | null;
  workspace_path?: string | null;
  run_state?: string;
  updated_at: number;
}

export interface ComposerV2Room {
  id: string;
  title: string;
  members?: readonly string[];
  default_cwd?: string | null;
  worktree_id?: string | null;
  peer_models?: Readonly<Record<string, string | null | undefined>>;
  peer_sessions?: Readonly<
    Record<
      string,
      string | Pick<ComposerV2Session, "session_id"> | readonly Pick<ComposerV2Session, "session_id">[] | null | undefined
    >
  >;
}

export interface ComposerV2ReplyMessage {
  id: string;
  from_peer: string;
  content: string;
  created_at?: number;
}

export interface UploadedRoomAttachment extends Attachment {
  id?: string;
  size_bytes?: number | null;
  preview_url?: string | null;
  is_image?: boolean;
}

export type ComposerAttachmentState = "uploading" | "ready" | "error";

export interface ComposerAttachmentItem {
  localId: string;
  file?: File;
  name: string;
  mimeType: string;
  sizeBytes: number;
  isImage: boolean;
  previewUrl?: string;
  progress: number;
  status: ComposerAttachmentState;
  error?: string;
  uploaded?: UploadedRoomAttachment;
}

export interface CreateWorktreePayload {
  name: string;
  branch?: string;
  repo_root?: string;
  room_id?: string;
  peer_id?: string;
  cwd?: string;
  no_artifacts?: boolean;
}

/**
 * Defaults to zero-copy CoW artifact reuse on macOS/Linux, and defaults to
 * skipping artifact copying on Windows (where CoW falls back to full byte-copy).
 */
export function defaultReuseWorktreeArtifacts(platform?: string): boolean {
  const hint =
    platform
    ?? (typeof navigator !== "undefined"
      ? `${navigator.platform || ""} ${navigator.userAgent || ""}`
      : "");
  return !/\bwin/i.test(hint);
}

export interface CreateRoomPayload {
  title?: string;
  members: string[];
  first_message?: string;
  cwd?: string;
  worktree?: CreateWorktreePayload;
}

export interface ComposerV2SendPayload {
  content: string;
  targets: TargetRoute[];
  reply_to?: string;
  attachments?: Attachment[];
}

export type UploadRoomAttachmentFn = (
  roomId: string,
  file: File,
  opts?: { onProgress?: (percent: number) => void; signal?: AbortSignal },
) => Promise<UploadedRoomAttachment>;

export interface MentionMatch {
  peer_id: string;
  start: number;
  end: number;
  raw: string;
}

export interface AtAutocompleteToken {
  query: string;
  start: number;
  end: number;
}

export interface ComposerKeyDownInput {
  key?: string;
  shiftKey?: boolean;
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  isComposing?: boolean;
  keyCode?: number;
  repeat?: boolean;
}

export type AutocompleteKeyAction =
  | "ignore-composition"
  | "move-next"
  | "move-previous"
  | "select"
  | "close"
  | null;

export interface ModelCatalogGroup {
  harness: string;
  label: string;
  models: readonly ModelCatalogOption[];
}

export interface ModelCatalogOption {
  id: string;
  label: string;
  note?: string;
}

export interface DeliveryQueueSummary {
  total: number;
  active: number;
  queued: number;
  waiting: number;
  dispatched: number;
  failed: number;
  items: DeliveryRecord[];
}

export const DEFAULT_MODEL_CATALOG: readonly ModelCatalogGroup[] = [
  {
    harness: "chatgpt",
    label: "Codex / ChatGPT",
    models: [
      { id: "gpt-5.4", label: "gpt-5.4" },
      { id: "gpt-5.3-codex", label: "gpt-5.3-codex" },
      { id: "o3", label: "o3" },
      { id: "o4-mini", label: "o4-mini" },
    ],
  },
  {
    harness: "claude",
    label: "Claude",
    models: [
      { id: "claude-sonnet-4-6", label: "claude-sonnet-4-6" },
      { id: "claude-opus-4-6", label: "claude-opus-4-6" },
      { id: "claude-haiku-4-5", label: "claude-haiku-4-5" },
    ],
  },
  {
    harness: "antigravity",
    label: "Antigravity / Gemini",
    models: [
      { id: "gemini-2.5-pro", label: "gemini-2.5-pro" },
      { id: "gemini-2.5-flash", label: "gemini-2.5-flash" },
    ],
  },
  {
    harness: "grok",
    label: "Grok",
    models: [
      { id: "grok-4", label: "grok-4" },
      { id: "grok-3", label: "grok-3" },
    ],
  },
  {
    harness: "kimi",
    label: "Kimi",
    models: [
      { id: "kimi-k2", label: "kimi-k2" },
    ],
  },
];

interface MentionCandidate {
  key: string;
  peer_id: string;
}

const asciiWordCharacter = /^[A-Za-z0-9_]$/;
const asciiMentionContinuation = /^[A-Za-z0-9_.-]$/;
const autocompleteCharacter = /^[A-Za-z0-9_.-]$|^[\p{L}\p{N}]$/u;

const ACTIVE_DELIVERY_STATUSES: ReadonlySet<DeliveryStatus> = new Set([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
  "remote_waiting",
]);

function normalized(value: string | null | undefined): string {
  return value?.trim() ?? "";
}

function normalizedKey(value: string): string {
  return value.toLocaleLowerCase();
}

export function normalizeHarnessBucket(raw?: string | null): string {
  const norm = normalized(raw).toLowerCase().replace(/-/g, "_");
  if (!norm) return "other";
  if (norm === "codex" || norm.includes("chatgpt") || norm.includes("codex")) return "chatgpt";
  if (norm.includes("claude")) return "claude";
  if (norm.includes("antigravity") || norm.includes("gemini")) return "antigravity";
  if (norm.includes("dsh")) return "dsh_desktop";
  if (norm.includes("grok") || norm.includes("cursor")) return "grok";
  if (norm.includes("codebuddy")) return "codebuddy_cn";
  if (norm.includes("zcode")) return "zcode";
  if (norm.includes("qoder")) return "qoder";
  if (norm.includes("kimi") || norm.includes("moonshot")) return "kimi";
  if (norm === "pi" || norm.startsWith("pi_")) return "pi";
  if (norm.includes("cloud")) return "cloud";
  return norm;
}

export function shortHarnessBadge(raw?: string | null): string {
  const bucket = normalizeHarnessBucket(raw);
  switch (bucket) {
    case "chatgpt":
      return "Codex";
    case "claude":
      return "Claude";
    case "antigravity":
      return "AGY";
    case "dsh_desktop":
      return "DSH";
    case "grok":
      return "Grok";
    case "codebuddy_cn":
      return "Buddy";
    case "zcode":
      return "ZCode";
    case "qoder":
      return "Qoder";
    case "kimi":
      return "Kimi";
    case "pi":
      return "Pi";
    case "cloud":
      return "Cloud";
    default:
      return raw?.trim() || "Agent";
  }
}

export function peerInitials(peer: Pick<ComposerV2Peer, "id" | "display_name">): string {
  const source = peer.display_name.trim() || peer.id.trim();
  if (!source) return "?";
  const parts = source.split(/[\s._-]+/).filter(Boolean);
  if (parts.length >= 2) {
    return (parts[0][0] + parts[1][0]).toUpperCase();
  }
  return source.slice(0, 2).toUpperCase();
}

function isValidMentionPrefix(text: string, at: number): boolean {
  if (at === 0) return true;
  const previous = text[at - 1];
  return !asciiWordCharacter.test(previous)
    && previous !== "."
    && previous !== "@"
    && previous !== "-"
    && previous !== "+";
}

function isMentionBoundary(text: string, end: number): boolean {
  const next = text[end];
  if (next === undefined) return true;
  if (next !== ".") return !asciiMentionContinuation.test(next);
  const afterDot = text[end + 1];
  return afterDot === undefined || !/^[A-Za-z0-9_]$/.test(afterDot);
}

function mentionCandidates(peers: readonly ComposerV2Peer[]): MentionCandidate[] {
  const byKey = new Map<string, MentionCandidate>();
  for (const peer of peers) {
    const peerId = normalized(peer.id);
    if (!peerId) continue;
    const values = [peerId, ...(peer.aliases ?? [])];
    for (const value of values) {
      const key = normalizedKey(normalized(value));
      if (!key || /\s|@/.test(key) || byKey.has(key)) continue;
      byKey.set(key, { key, peer_id: peerId });
    }
  }
  return [...byKey.values()].sort((left, right) => right.key.length - left.key.length);
}

export function findAtMentions(text: string, peers: readonly ComposerV2Peer[]): MentionMatch[] {
  const candidates = mentionCandidates(peers);
  const matches: MentionMatch[] = [];
  const lowerText = text.toLocaleLowerCase();

  for (let at = 0; at < text.length; at += 1) {
    if (text[at] !== "@" || !isValidMentionPrefix(text, at)) continue;
    const candidate = candidates.find(item => {
      const end = at + 1 + item.key.length;
      return lowerText.slice(at + 1, end) === item.key && isMentionBoundary(text, end);
    });
    if (!candidate) continue;
    const end = at + 1 + candidate.key.length;
    matches.push({ peer_id: candidate.peer_id, start: at, end, raw: text.slice(at, end) });
    at = end - 1;
  }
  return matches;
}

export function parseAtMentions(text: string, peers: readonly ComposerV2Peer[]): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const match of findAtMentions(text, peers)) {
    const key = normalizedKey(match.peer_id);
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(match.peer_id);
  }
  return result;
}

export function clearAtMentions(text: string, peers: readonly ComposerV2Peer[]): string {
  const matches = findAtMentions(text, peers);
  if (!matches.length) return text;
  let result = "";
  let cursor = 0;
  for (const match of matches) {
    result += text.slice(cursor, match.start);
    cursor = match.end;
    if (result.length === 0 || /\s$/.test(result)) {
      while (cursor < text.length && (text[cursor] === " " || text[cursor] === "\t")) cursor += 1;
      if (cursor === text.length || text[cursor] === "\n" || text[cursor] === "\r") {
        result = result.replace(/[ \t]+$/, "");
      }
    }
    if (match.end === text.length) result = result.replace(/[ \t]+$/, "");
  }
  return result + text.slice(cursor);
}

function uniquePeerIds(values: readonly string[]): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const value of values) {
    const peerId = normalized(value);
    const key = normalizedKey(peerId);
    if (!peerId || key === "human" || seen.has(key)) continue;
    seen.add(key);
    result.push(peerId);
  }
  return result;
}

export function resolveTargets(
  text: string,
  roomMembers: readonly string[] | undefined,
  peers: readonly ComposerV2Peer[],
  pinnedTargetIds: readonly string[] = [],
): string[] {
  const mentioned = parseAtMentions(text, peers);
  if (mentioned.length > 0) return uniquePeerIds([...mentioned, ...pinnedTargetIds]);
  if (pinnedTargetIds.length > 0) return uniquePeerIds(pinnedTargetIds);
  return uniquePeerIds(roomMembers ?? []);
}

export interface MentionSuggestionGroup {
  group: "room" | "online" | "other";
  peers: ComposerV2Peer[];
}

export function rankMentionSuggestions(
  peers: readonly ComposerV2Peer[],
  roomMembers: readonly string[] | undefined,
  query: string,
): ComposerV2Peer[] {
  const groups = groupMentionSuggestions(peers, roomMembers, query);
  return groups.flatMap(section => section.peers);
}

export function groupMentionSuggestions(
  peers: readonly ComposerV2Peer[],
  roomMembers: readonly string[] | undefined,
  query: string,
): MentionSuggestionGroup[] {
  const memberSet = new Set(uniquePeerIds(roomMembers ?? []).map(normalizedKey));
  const needle = normalizedKey(query);
  const roomPeers: ComposerV2Peer[] = [];
  const onlinePeers: ComposerV2Peer[] = [];
  const otherPeers: ComposerV2Peer[] = [];

  for (const peer of peers) {
    const key = normalizedKey(peer.id);
    if (!key || key === "human") continue;
    const fields = [peer.id, peer.display_name, ...(peer.aliases ?? [])];
    if (needle && !fields.some(value => value.toLocaleLowerCase().includes(needle))) continue;

    if (memberSet.has(key)) {
      roomPeers.push(peer);
    } else if (peer.online) {
      onlinePeers.push(peer);
    } else {
      otherPeers.push(peer);
    }
  }

  const byPresence = (a: ComposerV2Peer, b: ComposerV2Peer) => {
    const onlineDelta = Number(Boolean(b.online)) - Number(Boolean(a.online));
    if (onlineDelta !== 0) return onlineDelta;
    return (a.display_name || a.id).localeCompare(b.display_name || b.id);
  };

  roomPeers.sort(byPresence);
  onlinePeers.sort(byPresence);
  otherPeers.sort(byPresence);

  const result: MentionSuggestionGroup[] = [];
  if (roomPeers.length > 0) result.push({ group: "room", peers: roomPeers });
  if (onlinePeers.length > 0) result.push({ group: "online", peers: onlinePeers });
  if (otherPeers.length > 0) result.push({ group: "other", peers: otherPeers });
  return result;
}

export function validateModelId(raw: string | undefined | null): string | null {
  const trimmed = normalized(raw);
  if (!trimmed) return null;
  if (trimmed.startsWith("-")) return "leading-dash";
  if (/[\u0000-\u001f\u007f]/.test(trimmed)) return "control-char";
  return null;
}

function normalizeSessionStrategy(strategy: SessionStrategy): SessionStrategy {
  if (strategy.kind === "auto") return { kind: "auto" };
  if (strategy.kind === "existing") {
    const sessionId = normalized(strategy.session_id);
    return sessionId ? { kind: "existing", session_id: sessionId } : { kind: "auto" };
  }
  const title = normalized(strategy.title);
  const cwd = normalized(strategy.cwd);
  return {
    kind: "new",
    ...(title ? { title } : {}),
    ...(cwd ? { cwd } : {}),
  };
}

function storedSessionId(
  value: string | Pick<ComposerV2Session, "session_id"> | readonly Pick<ComposerV2Session, "session_id">[] | null | undefined,
): string {
  if (value == null) return "";
  if (typeof value === "string") return normalized(value);
  if (Array.isArray(value)) return value.map(item => normalized(item.session_id)).find(Boolean) ?? "";
  return normalized((value as Pick<ComposerV2Session, "session_id">).session_id);
}

export function buildTargetRoutes(
  targetPeerIds: readonly string[],
  room: ComposerV2Room,
  overrides: Readonly<Record<string, SessionStrategy | undefined>> = {},
  modelOverrides: Readonly<Record<string, string | undefined>> = {},
  sharedModelOverride?: string,
): TargetRoute[] {
  const peerIds = uniquePeerIds(targetPeerIds);
  const fallbackModel = normalized(sharedModelOverride);
  return peerIds.map(peer_id => {
    const hasOverride = Object.prototype.hasOwnProperty.call(overrides, peer_id);
    const override = overrides[peer_id];
    let session_strategy: SessionStrategy;
    if (hasOverride && override) {
      session_strategy = normalizeSessionStrategy(override);
    } else {
      const remembered = storedSessionId(room.peer_sessions?.[peer_id]);
      const cwd = normalized(room.default_cwd);
      session_strategy = remembered
        ? { kind: "existing", session_id: remembered }
        : cwd
          ? { kind: "new", cwd }
          : { kind: "auto" };
    }
    const model = normalized(modelOverrides[peer_id])
      || normalized(room.peer_models?.[peer_id])
      || fallbackModel;
    return {
      peer_id,
      session_strategy,
      ...(model ? { model } : {}),
    };
  });
}

function workspaceDedupeKey(raw: string): string {
  const cleaned = raw.trim();
  if (!cleaned) return "";
  if (/^[a-zA-Z]:(?:[\\/]|$)/.test(cleaned)) {
    const slash = cleaned.replace(/\\/g, "/");
    if (/^[a-zA-Z]:\/?$/.test(slash)) {
      return `${slash[0].toLowerCase()}:/`;
    }
    return slash.replace(/\/+$/, "").toLowerCase();
  }
  return cleaned === "/" ? "/" : cleaned.replace(/\/+$/, "");
}

export function collectWorkspaceCandidates(
  sessions: readonly ComposerV2Session[],
  extraCwds: readonly (string | null | undefined)[] = [],
): string[] {
  const entries = sessions
    .map((session, index) => ({
      path: normalized(session.workspace_path),
      updated_at: session.updated_at,
      index,
    }))
    .filter(entry => entry.path.length > 0)
    .sort((left, right) => right.updated_at - left.updated_at || left.index - right.index);

  const seen = new Map<string, number>();
  const result: string[] = [];
  const pushCandidate = (path: string) => {
    const key = workspaceDedupeKey(path);
    if (!key) return;
    const existingIdx = seen.get(key);
    if (existingIdx !== undefined) {
      // Prefer native backslash display form on Windows when both styles appear.
      if (!result[existingIdx].includes("\\") && path.includes("\\")) {
        result[existingIdx] = path;
      }
      return;
    }
    seen.set(key, result.length);
    result.push(path);
  };
  for (const extra of extraCwds) {
    pushCandidate(normalized(extra));
  }
  for (const entry of entries) {
    pushCandidate(entry.path);
  }
  return result;
}

export function getAtAutocompleteTokenAtCursor(text: string, cursorOffset: number): AtAutocompleteToken | null {
  const end = Math.max(0, Math.min(cursorOffset, text.length));
  for (let at = end - 1; at >= 0; at -= 1) {
    if (text[at] !== "@") continue;
    if (!isValidMentionPrefix(text, at)) return null;
    const query = text.slice(at + 1, end);
    if ([...query].some(character => !autocompleteCharacter.test(character))) return null;
    return { query, start: at, end };
  }
  return null;
}

export function shouldSendOnKeyDown(event: ComposerKeyDownInput): boolean {
  return event.key === "Enter"
    && !event.shiftKey
    && !event.altKey
    && !event.ctrlKey
    && !event.metaKey
    && !event.isComposing
    && event.keyCode !== 229
    && !event.repeat;
}

export function resolveAutocompleteKeyAction(
  event: ComposerKeyDownInput,
  autocompleteOpen: boolean,
  hasSuggestions: boolean,
): AutocompleteKeyAction {
  if (event.isComposing || event.keyCode === 229) return "ignore-composition";
  if (!autocompleteOpen) return null;
  if (event.key === "ArrowDown" && hasSuggestions) return "move-next";
  if (event.key === "ArrowUp" && hasSuggestions) return "move-previous";
  if ((event.key === "Enter" || event.key === "Tab") && hasSuggestions) return "select";
  if (event.key === "Escape") return "close";
  return null;
}

export function isImageMimeOrName(mimeType?: string | null, name?: string | null): boolean {
  const mime = normalized(mimeType).toLowerCase();
  if (mime.startsWith("image/")) return true;
  const lowerName = normalized(name).toLowerCase();
  return /\.(png|jpe?g|gif|webp|svg|bmp|heic|heif|avif)$/.test(lowerName);
}

export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1).replace(/\.0$/, "")} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1).replace(/\.0$/, "")} MB`;
}

export function extractClipboardFiles(
  clipboardData: { items?: ArrayLike<{ kind: string; type: string; getAsFile(): File | null }>; files?: ArrayLike<File> } | null | undefined,
): File[] {
  if (!clipboardData) return [];
  const files: File[] = [];
  if (clipboardData.items) {
    for (let i = 0; i < clipboardData.items.length; i += 1) {
      const item = clipboardData.items[i];
      if (item.kind === "file" && item.type.startsWith("image/")) {
        const file = item.getAsFile();
        if (file) files.push(file);
      }
    }
  }
  if (files.length === 0 && clipboardData.files) {
    for (let i = 0; i < clipboardData.files.length; i += 1) {
      const file = clipboardData.files[i];
      if (isImageMimeOrName(file.type, file.name)) files.push(file);
    }
  }
  return files;
}

export function toOutgoingAttachments(items: readonly ComposerAttachmentItem[]): Attachment[] {
  const attachments: Attachment[] = [];
  for (const item of items) {
    if (item.status !== "ready" || !item.uploaded) continue;
    const uploaded = item.uploaded;
    attachments.push({
      name: uploaded.name || item.name,
      mime_type: uploaded.mime_type ?? (item.mimeType || undefined),
      uri: uploaded.uri ?? undefined,
      text: uploaded.text ?? undefined,
    });
  }
  return attachments;
}

export function summarizeDeliveries(deliveries: readonly DeliveryRecord[]): DeliveryQueueSummary {
  let queued = 0;
  let waiting = 0;
  let dispatched = 0;
  let failed = 0;
  const relevant: DeliveryRecord[] = [];
  for (const delivery of deliveries) {
    if (ACTIVE_DELIVERY_STATUSES.has(delivery.status)) {
      relevant.push(delivery);
      if (delivery.status === "queued" || delivery.status === "debouncing") queued += 1;
      else if (delivery.status === "waiting_idle" || delivery.status === "remote_waiting") waiting += 1;
      else if (delivery.status === "dispatched") dispatched += 1;
    } else if (delivery.status === "failed") {
      failed += 1;
      relevant.push(delivery);
    }
  }
  return {
    total: relevant.length,
    active: queued + waiting + dispatched,
    queued,
    waiting,
    dispatched,
    failed,
    items: relevant,
  };
}

export interface ResolvedPeerModels {
  groups: ModelCatalogGroup[];
  allowedIds: Set<string>;
  reason: "ok" | "unsupported" | "multi-harness-disjoint" | "none-detected";
}

export function resolveAllowedModelsForPeers(
  targetPeers: readonly ComposerV2Peer[],
  peerModelsById?: Readonly<Record<string, PeerModelsResponse | undefined>>,
  fallbackCatalog: readonly ModelCatalogGroup[] = [],
): ResolvedPeerModels {
  if (targetPeers.length === 0) {
    return { groups: [], allowedIds: new Set(), reason: "none-detected" };
  }

  if (peerModelsById) {
    const entries = targetPeers.map((peer) => ({
      peer,
      resp: peerModelsById[peer.id],
    }));

    if (entries.some((e) => e.resp?.supports_model_override === false)) {
      return { groups: [], allowedIds: new Set(), reason: "unsupported" };
    }

    const loaded = entries.filter((e): e is { peer: ComposerV2Peer; resp: PeerModelsResponse } => Boolean(e.resp));
    if (loaded.length === 0) {
      return { groups: [], allowedIds: new Set(), reason: "none-detected" };
    }

    const harnessBuckets = new Set(
      targetPeers.map((peer) => normalizeHarnessBucket(peer.harness_kind ?? peer.id)),
    );

    if (loaded.some((e) => e.resp.models.length === 0)) {
      return {
        groups: [],
        allowedIds: new Set(),
        reason: harnessBuckets.size > 1 ? "multi-harness-disjoint" : "none-detected",
      };
    }

    // Intersect model IDs across all loaded target peers so a chosen model is valid on every target.
    const firstSet = new Set(loaded[0].resp.models.map((m) => m.id));
    for (let i = 1; i < loaded.length; i += 1) {
      const nextSet = new Set(loaded[i].resp.models.map((m) => m.id));
      for (const id of firstSet) {
        if (!nextSet.has(id)) firstSet.delete(id);
      }
    }

    if (firstSet.size === 0) {
      return {
        groups: [],
        allowedIds: new Set(),
        reason: harnessBuckets.size > 1 ? "multi-harness-disjoint" : "none-detected",
      };
    }

    const grouped = new Map<string, ModelCatalogOption[]>();
    const labelByBucket = new Map<string, string>();
    const seen = new Set<string>();
    for (const entry of loaded) {
      const bucket = normalizeHarnessBucket(entry.resp.harness_kind ?? entry.peer.harness_kind ?? entry.peer.id);
      if (!labelByBucket.has(bucket)) {
        labelByBucket.set(bucket, shortHarnessBadge(bucket));
      }
      const list = grouped.get(bucket) ?? [];
      for (const m of entry.resp.models) {
        if (!firstSet.has(m.id) || seen.has(m.id)) continue;
        seen.add(m.id);
        list.push({
          id: m.id,
          label: m.label?.trim() || m.id,
          ...(m.provider ? { note: m.provider } : {}),
        });
      }
      grouped.set(bucket, list);
    }

    const groups: ModelCatalogGroup[] = [...grouped.entries()]
      .filter(([, models]) => models.length > 0)
      .map(([harness, models]) => ({
        harness,
        label: labelByBucket.get(harness) ?? harness,
        models,
      }));

    return {
      groups,
      allowedIds: firstSet,
      reason: "ok",
    };
  }

  if (fallbackCatalog.length > 0) {
    const ordered = groupModelCatalogForPeers(fallbackCatalog, targetPeers);
    const allowedIds = new Set<string>();
    for (const group of ordered) {
      for (const m of group.models) allowedIds.add(m.id);
    }
    return {
      groups: ordered,
      allowedIds,
      reason: allowedIds.size > 0 ? "ok" : "none-detected",
    };
  }

  return { groups: [], allowedIds: new Set(), reason: "none-detected" };
}

export function groupModelCatalogForPeers(
  catalog: readonly ModelCatalogGroup[],
  targetPeers: readonly ComposerV2Peer[],
): ModelCatalogGroup[] {
  const preferredBuckets = new Set(targetPeers.map(peer => normalizeHarnessBucket(peer.harness_kind ?? peer.id)));
  const ordered = [...catalog].sort((left, right) => {
    const lp = preferredBuckets.has(normalizeHarnessBucket(left.harness)) ? 0 : 1;
    const rp = preferredBuckets.has(normalizeHarnessBucket(right.harness)) ? 0 : 1;
    return lp - rp;
  });
  return ordered;
}

export const MAX_ATTACHMENT_BYTES = 20 * 1024 * 1024;

export function arrayBufferToBase64(buffer: ArrayBuffer): string {
  const bytes = new Uint8Array(buffer);
  const chunkSize = 0x8000;
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += chunkSize) {
    const chunk = bytes.subarray(offset, Math.min(offset + chunkSize, bytes.length));
    binary += String.fromCharCode(...chunk);
  }
  return btoa(binary);
}

export async function defaultUploadRoomAttachment(
  roomId: string,
  file: File,
  opts?: { onProgress?: (percent: number) => void; signal?: AbortSignal },
): Promise<UploadedRoomAttachment> {
  if (file.size > MAX_ATTACHMENT_BYTES) {
    throw new Error(`Attachment "${file.name}" exceeds the 20 MB limit.`);
  }
  opts?.onProgress?.(20);
  const data_base64 = arrayBufferToBase64(await file.arrayBuffer());
  opts?.onProgress?.(65);
  const response: UploadRoomAttachmentResponse = await api.uploadRoomAttachment(roomId, {
    name: file.name || "attachment",
    ...(file.type ? { mime_type: file.type } : {}),
    data_base64,
  });
  opts?.onProgress?.(100);
  const resolvedPreview = response.preview_url ? api.attachmentUrl(response.preview_url) : undefined;
  return {
    ...response,
    preview_url: resolvedPreview ?? response.preview_url,
    is_image: isImageMimeOrName(response.mime_type ?? file.type, response.name ?? file.name),
  };
}

export function workspaceDisplayName(path: string): string {
  const cleaned = path.trim().replace(/[\\/]+$/, "");
  if (!cleaned) return "";
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? cleaned;
}
