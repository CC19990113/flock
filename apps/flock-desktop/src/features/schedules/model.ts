import type { ResolvedLocale } from "../../preferences";
import type {
  CreateScheduleRequest, PeerStatusSummary, ScheduledTask, ScheduleRoomMode, ScheduleRunRecord,
  ScheduleTrigger, SessionRef, SessionStrategy, TargetRoute, UpdateScheduleRequest,
} from "../../types";
import { formatCron, isValidCron, isValidTimezone } from "./cron";
import { scheduleMessages, withCount } from "./messages";

const units = { hours: 3600, minutes: 60, seconds: 1 };
export type TargetRow = TargetRoute & { key: number };
export type SchedulePeer = Pick<PeerStatusSummary, "id" | "display_name">;
export interface ScheduleDraft {
  name: string;
  prompt: string;
  enabled: boolean;
  kind: ScheduleTrigger["kind"];
  expr: string;
  timezone: string;
  value: string;
  unit: keyof typeof units;
  once: string;
  roomMode: ScheduleRoomMode;
  roomId: string;
  defaultCwd: string;
  targets: TargetRow[];
  nextKey: number;
}

function localInput(ms: number) {
  const date = new Date(ms);
  if (!Number.isFinite(date.getTime())) return "";
  return new Date(ms - date.getTimezoneOffset() * 60_000).toISOString().slice(0, -1)
    .replace(/\.000$/, "").replace(/(T\d\d:\d\d):00$/, "$1");
}

function intervalUnit(seconds: number) {
  return seconds % 3600 === 0 ? "hours" : seconds % 60 === 0 ? "minutes" : "seconds";
}

export function createDraft(task?: ScheduledTask, now = Date.now()): ScheduleDraft {
  const trigger = task?.trigger;
  const seconds = trigger?.kind === "interval" ? trigger.every_secs : 900;
  const unit = intervalUnit(seconds);
  const targets: TargetRow[] = task?.targets.length
    ? task.targets.map((target, key) => ({ ...target, key }))
    : [{ key: 0, peer_id: "", session_strategy: { kind: "auto" } }];
  return {
    name: task?.name ?? "", prompt: task?.prompt ?? "", enabled: task?.enabled ?? true,
    kind: trigger?.kind ?? "cron",
    expr: trigger?.kind === "cron" ? trigger.expr : "0 9 * * *",
    timezone: trigger?.kind === "cron" ? trigger.timezone ?? "local" : "local",
    value: String(seconds / units[unit]), unit,
    once: localInput(trigger?.kind === "once" ? trigger.run_at_ms : Math.floor(now / 60_000) * 60_000 + 3600_000),
    roomMode: task?.room_mode ?? "reuse_bound_room", roomId: task?.room_id ?? "",
    defaultCwd: task?.default_cwd ?? "", targets, nextKey: targets.length,
  };
}

export function addTarget(draft: ScheduleDraft, peer_id = ""): ScheduleDraft {
  const row: TargetRow = { key: draft.nextKey, peer_id, session_strategy: { kind: "auto" } };
  return { ...draft, targets: [...draft.targets, row], nextKey: draft.nextKey + 1 };
}

export function removeTarget(draft: ScheduleDraft, key: number) {
  if (draft.targets.length === 1) return draft;
  return { ...draft, targets: draft.targets.filter(row => row.key !== key) };
}

export function updateTarget(draft: ScheduleDraft, key: number, patch: Partial<TargetRoute>): ScheduleDraft {
  const targets = draft.targets.map((row): TargetRow => {
    if (row.key !== key) return row;
    const next = { ...row, ...patch };
    if (next.peer_id !== row.peer_id && !patch.session_strategy && next.session_strategy.kind === "existing") {
      next.session_strategy = { kind: "existing", session_id: "" };
    }
    return next;
  });
  return { ...draft, targets };
}

export function draftTrigger(draft: ScheduleDraft): ScheduleTrigger {
  switch (draft.kind) {
    case "cron": return { kind: "cron", expr: draft.expr.trim(), timezone: draft.timezone.trim() };
    case "once": return { kind: "once", run_at_ms: new Date(draft.once).getTime() };
    case "interval": return { kind: "interval", every_secs: Number(draft.value) * units[draft.unit] };
  }
}

export function validateTrigger(draft: ScheduleDraft, now: number) {
  const trigger = draftTrigger(draft);
  if (trigger.kind === "cron") {
    if (!isValidCron(trigger.expr)) return "invalidCron";
    if (!isValidTimezone(trigger.timezone ?? "local")) return "invalidTimezone";
  }
  if (trigger.kind === "once" && !(trigger.run_at_ms > now)) return "invalidOnce";
  if (trigger.kind === "interval" && (!Number.isSafeInteger(trigger.every_secs) || trigger.every_secs < 10 ||
    !Number.isInteger(Number(draft.value)))) return "invalidInterval";
  return null;
}

export function validateDraft(draft: ScheduleDraft, now: number) {
  if (!draft.name.trim()) return "missingName";
  if (!draft.prompt.trim()) return "missingPrompt";
  const error = validateTrigger(draft, now);
  if (error) return error;
  if (!draft.targets.length || draft.targets.some(row => !row.peer_id || row.peer_id === "human")) return "missingPeer";
  if (draft.targets.some(({ session_strategy: s }) => s.kind === "existing" && !s.session_id.trim())) return "missingSession";
  return null;
}

function cleanStrategy(strategy: SessionStrategy): SessionStrategy {
  if (strategy.kind === "existing") return { ...strategy, session_id: strategy.session_id.trim() };
  if (strategy.kind === "auto") return strategy;
  const title = strategy.title?.trim();
  const cwd = strategy.cwd?.trim();
  return { kind: "new", ...(title && { title }), ...(cwd && { cwd }) };
}

export function toCreateRequest(draft: ScheduleDraft): CreateScheduleRequest {
  const cwd = draft.defaultCwd.trim();
  return {
    name: draft.name.trim(), prompt: draft.prompt.trim(), enabled: draft.enabled,
    trigger: draftTrigger(draft), room_mode: draft.roomMode,
    targets: draft.targets.map(({ peer_id, session_strategy }) => ({ peer_id, session_strategy: cleanStrategy(session_strategy) })),
    ...(draft.roomMode === "reuse_bound_room" && draft.roomId && { room_id: draft.roomId }),
    ...(cwd && { default_cwd: cwd }),
  };
}

function sameTargets(before: TargetRoute[], after: TargetRoute[]) {
  return before.length === after.length && before.every((target, index) => {
    const next = after[index];
    if (target.peer_id !== next.peer_id) return false;
    const a = target.session_strategy;
    const b = next.session_strategy;
    if (a.kind === "existing" && b.kind === "existing") {
      return a.session_id === b.session_id && (a.fallback_to_new ?? false) === (b.fallback_to_new ?? false);
    }
    if (a.kind === "new" && b.kind === "new") return a.title === b.title && a.cwd === b.cwd;
    return a.kind === "auto" && b.kind === "auto";
  });
}

// Avoid resetting the server's next run or overwriting an automatically bound
// room when the user only edits another field.
export function toUpdateRequest(draft: ScheduleDraft, original: ScheduledTask): UpdateScheduleRequest {
  const before = toCreateRequest(createDraft(original));
  const after = toCreateRequest(draft);
  const patch: UpdateScheduleRequest = {};
  if (after.name !== before.name) patch.name = after.name;
  if (after.prompt !== before.prompt) patch.prompt = after.prompt;
  if (after.enabled !== before.enabled) patch.enabled = after.enabled;
  if (after.room_mode !== before.room_mode) patch.room_mode = after.room_mode;
  if (JSON.stringify(after.trigger) !== JSON.stringify(before.trigger)) patch.trigger = after.trigger;
  if (!sameTargets(before.targets, after.targets)) patch.targets = after.targets;
  if (after.room_id !== before.room_id) {
    if (after.room_id) patch.room_id = after.room_id;
    else patch.clear_room_id = true;
  }
  if (after.default_cwd !== before.default_cwd) {
    if (after.default_cwd) patch.default_cwd = after.default_cwd;
    else patch.clear_default_cwd = true;
  }
  return patch;
}

export function filterSessions(sessions: SessionRef[], peerId: string, query: string) {
  const text = query.trim().toLowerCase();
  return sessions.filter(session => session.peer_id === peerId &&
    [session.title, session.session_id, session.workspace_path].some(s => s?.toLowerCase().includes(text)))
    .sort((a, b) => b.updated_at - a.updated_at);
}

export function sessionLabel(id: string, session?: SessionRef) {
  const short = id.length > 12 ? id.slice(0, 8) + "…" + id.slice(-4) : id;
  return [session?.title, short, session?.workspace_path].filter(Boolean).join(" · ");
}

export function formatTarget(target: TargetRoute, peers: SchedulePeer[], sessions: SessionRef[], locale: ResolvedLocale) {
  const name = peers.find(peer => peer.id === target.peer_id)?.display_name || target.peer_id;
  const s = target.session_strategy;
  const t = scheduleMessages[locale];
  if (s.kind === "existing") {
    const session = sessions.find(item => item.peer_id === target.peer_id && item.session_id === s.session_id);
    return name + " · " + sessionLabel(s.session_id, session);
  }
  return (s.kind === "new" ? [name, t.new, s.title, s.cwd] : [name, t.auto]).filter(Boolean).join(" · ");
}

export function formatInterval(seconds: number, locale: ResolvedLocale) {
  const unit = intervalUnit(seconds);
  const n = seconds / units[unit];
  const t = scheduleMessages[locale];
  if (n === 1) return unit === "hours" ? t.hour : unit === "minutes" ? t.minute : t.second;
  return withCount(t[unit], n);
}

export function formatDate(ms: number | null | undefined, locale: ResolvedLocale) {
  return ms == null || !Number.isFinite(new Date(ms).getTime()) ? "—" :
    new Date(ms).toLocaleString(locale, { dateStyle: "medium", timeStyle: "medium" });
}

export function formatTrigger(trigger: ScheduleTrigger, locale: ResolvedLocale) {
  const t = scheduleMessages[locale];
  if (trigger.kind === "interval") return formatInterval(trigger.every_secs, locale);
  if (trigger.kind === "once") return t.once + " · " + formatDate(trigger.run_at_ms, locale);
  const tz = trigger.timezone;
  return formatCron(trigger.expr, locale) + " · " + (!tz || tz === "local" ? t.local : tz);
}

export function sortSchedules(tasks: ScheduledTask[]) {
  return [...tasks].sort((a, b) => b.updated_at - a.updated_at || a.id.localeCompare(b.id));
}

export function mergeRuns(current: ScheduleRunRecord[], incoming: ScheduleRunRecord[]) {
  const unique = new Map([...current, ...incoming].map(run => [run.id, run]));
  return [...unique.values()].sort((a, b) => b.triggered_at - a.triggered_at).slice(0, 50);
}
