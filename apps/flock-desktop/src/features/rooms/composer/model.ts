export interface PeerStatusSummary {
  id: string;
  display_name: string;
  aliases?: readonly string[];
  online?: boolean;
  busy?: boolean;
  harness_kind?: string;
}

export type ComposerPeer = PeerStatusSummary;

export interface SessionRef {
  peer_id: string;
  session_id: string;
  title?: string | null;
  workspace_path?: string | null;
  run_state?: string;
  updated_at: number;
}

export type ComposerSession = SessionRef;

export interface Room {
  id: string;
  title: string;
  members?: readonly string[];
  default_cwd?: string | null;
  worktree_id?: string | null;
  peer_sessions?: Readonly<Record<
    string,
    string | Pick<SessionRef, "session_id"> | readonly Pick<SessionRef, "session_id">[] | null | undefined
  >>;
}

export type ComposerRoom = Room;

export interface ChatMessage {
  id: string;
  from_peer: string;
  content: string;
  created_at?: number;
}

export type SessionStrategy =
  | { kind: "auto" }
  | { kind: "new"; title?: string; cwd?: string }
  | { kind: "existing"; session_id: string };

export interface TargetRoute {
  peer_id: string;
  session_strategy: SessionStrategy;
  model?: string;
}

export interface CreateWorktreePayload {
  name: string;
  branch?: string;
  repo_root?: string;
  room_id?: string;
  peer_id?: string;
  cwd?: string;
}

export interface CreateWorktreeResult {
  id: string;
  path: string;
}

export interface CreateRoomPayload {
  title?: string;
  members: string[];
  first_message?: string;
  cwd?: string;
  worktree_id?: string;
  worktree?: CreateWorktreePayload;
}

export interface ComposerSendPayload {
  content: string;
  targets: TargetRoute[];
  reply_to?: string;
}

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

interface MentionCandidate {
  key: string;
  peer_id: string;
}

const asciiWordCharacter = /^[A-Za-z0-9_]$/;
const asciiMentionContinuation = /^[A-Za-z0-9_.-]$/;
const autocompleteCharacter = /^[A-Za-z0-9_.-]$|^[\p{L}\p{N}]$/u;

function normalized(value: string | null | undefined) {
  return value?.trim() ?? "";
}

function normalizedKey(value: string) {
  return value.toLocaleLowerCase();
}

function isValidMentionPrefix(text: string, at: number) {
  if (at === 0) return true;
  const previous = text[at - 1];
  return !asciiWordCharacter.test(previous)
    && previous !== "."
    && previous !== "@"
    && previous !== "-"
    && previous !== "+";
}

function isMentionBoundary(text: string, end: number) {
  const next = text[end];
  if (next === undefined) return true;
  if (next !== ".") return !asciiMentionContinuation.test(next);
  const afterDot = text[end + 1];
  return afterDot === undefined || !/^[A-Za-z0-9_]$/.test(afterDot);
}

function mentionCandidates(peers: readonly PeerStatusSummary[]): MentionCandidate[] {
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

export function findAtMentions(text: string, peers: readonly PeerStatusSummary[]): MentionMatch[] {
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

export function parseAtMentions(text: string, peers: readonly PeerStatusSummary[]): string[] {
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

export function clearAtMentions(text: string, peers: readonly PeerStatusSummary[]): string {
  const matches = findAtMentions(text, peers);
  if (!matches.length) return text;
  let result = "";
  let cursor = 0;
  for (const match of matches) {
    result += text.slice(cursor, match.start);
    cursor = match.end;
    if (result.length === 0 || /\s$/.test(result)) {
      while (cursor < text.length && (text[cursor] === " " || text[cursor] === "\t")) cursor += 1;
      if (cursor === text.length || (text[cursor] === "\n" || text[cursor] === "\r")) {
        result = result.replace(/[ \t]+$/, "");
      }
    }
    if (match.end === text.length) result = result.replace(/[ \t]+$/, "");
  }
  return result + text.slice(cursor);
}

function uniquePeerIds(values: readonly string[]) {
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
  peers: readonly PeerStatusSummary[],
): string[] {
  const mentioned = parseAtMentions(text, peers);
  return uniquePeerIds(mentioned.length ? mentioned : roomMembers ?? []);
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
  value: string | Pick<SessionRef, "session_id"> | readonly Pick<SessionRef, "session_id">[] | null | undefined,
) {
  if (value == null) return "";
  if (typeof value === "string") return normalized(value);
  if (Array.isArray(value)) return value.map(item => normalized(item.session_id)).find(Boolean) ?? "";
  return normalized((value as Pick<SessionRef, "session_id">).session_id);
}

export function suggestedWorktreeName(title: string, peerId: string, roomId: string): string {
  const slug = (value: string) => value.replace(/[^a-zA-Z0-9]+/g, "-").replace(/^-+|-+$/g, "");
  const label = slug(title).slice(0, 36) || "task";
  const peer = slug(peerId).slice(0, 24) || "peer";
  const suffix = slug(roomId).slice(-16) || "room";
  return `${label}-${peer}-${suffix}`;
}

export function buildTargetRoutes(
  targetPeerIds: readonly string[],
  room: Room,
  overrides: Readonly<Record<string, SessionStrategy | undefined>> = {},
  modelOverrides: Readonly<Record<string, string | undefined>> = {},
): TargetRoute[] {
  const peerIds = uniquePeerIds(targetPeerIds);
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
    const model = normalized(modelOverrides[peer_id]);
    return {
      peer_id,
      session_strategy,
      ...(model ? { model } : {}),
    };
  });
}

export function collectWorkspaceCandidates(sessions: readonly SessionRef[]): string[] {
  const entries = sessions
    .map((session, index) => ({
      path: normalized(session.workspace_path),
      updated_at: session.updated_at,
      index,
    }))
    .filter(entry => entry.path.length > 0)
    .sort((left, right) => right.updated_at - left.updated_at || left.index - right.index);
  const seen = new Set<string>();
  const result: string[] = [];
  for (const entry of entries) {
    if (seen.has(entry.path)) continue;
    seen.add(entry.path);
    result.push(entry.path);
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
