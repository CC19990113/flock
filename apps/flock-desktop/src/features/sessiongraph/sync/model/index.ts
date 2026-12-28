import type { SessionGraphIndexResponse, SessionGraphProgressPayload, SessionGraphSetupResponse, SessionGraphSourceProgress } from "../../../../types";

type ProgressPayload = Pick<SessionGraphProgressPayload, "phase" | "phase_progress" | "error"> &
  Partial<Pick<SessionGraphProgressPayload, "processed_sessions" | "total_sessions">>;

interface SyncSnapshot {
  syncing: boolean;
  progress?: ProgressPayload | null;
}

interface ProgressView {
  /** Whether the app is in the foreground. */
  foreground: boolean;
  /** Visibility of this surface, independent of the window being in the foreground. */
  visible: boolean;
  reducedMotion: boolean;
}

export interface SyncProgress {
  phase: string | null;
  /** Overall percentage for ProgressBar. Null means no measurable progress. */
  value: number | null;
  error: string | null;
  terminal: boolean;
  running: boolean;
  animate: boolean;
}

export function isTerminalSyncPhase(phase: string | null) {
  return phase === "done" || phase === "error" || phase === "cancelled" || phase === "idle";
}

function syncPhase(progress: ProgressPayload) {
  if (progress.phase === "cancelled" || progress.phase === "idle") return progress.phase;
  return progress.error ? "error" : progress.phase;
}

export function validRunId(id: unknown): id is string {
  return typeof id === "string" && id.trim().length > 0;
}

// Without an ID a stop cannot retire the tracked run. Allow manual recovery
// while listening for a matching progress frame.
export const UNCONFIRMED_STOP = Symbol("unconfirmed stop");

export interface SyncRunState {
  expectedRunId: string | null;
  active: boolean;
  progress: SessionGraphProgressPayload | null;
  pollError: string | typeof UNCONFIRMED_STOP | null;
  setupError: string | null;
  revision: number;
  // Only populated between submitting a POST and learning its run ID.
  pending: ReadonlyMap<string, SessionGraphProgressPayload> | null;
  retired: ReadonlySet<string>;
}

export const initialSyncRun: SyncRunState = {
  expectedRunId: null, active: false, progress: null, pollError: null, setupError: null,
  revision: 0, pending: null, retired: new Set(),
};

type SyncAction =
  | { type: "pending"; pending: boolean }
  | { type: "started"; runId: string }
  | { type: "push"; progress: SessionGraphProgressPayload }
  | { type: "poll"; revision: number; syncing: boolean; progress?: SessionGraphProgressPayload | null }
  | { type: "pollError"; revision: number; error: string }
  | { type: "setup"; revision: number; setup: SessionGraphSetupResponse }
  | { type: "setupError"; error: string };

// A later HTTP read may still return an earlier snapshot. Never discard a
// terminal frame based on counters: the final report may reset them.
function isLateFrame(previous: SessionGraphProgressPayload | null, next: SessionGraphProgressPayload) {
  if (!previous || isTerminalSyncPhase(syncPhase(next))) return false;
  if (previous.elapsed_ms > next.elapsed_ms) return true;
  if (previous.phase === "writing" && (next.phase === "parsing" || next.phase === "discovering")) return true;
  if (previous.phase === "parsing" && next.phase === "discovering") return true;
  if (previous.phase === "parsing" && next.phase === "parsing") {
    return previous.processed_sessions > next.processed_sessions;
  }
  return previous.phase === "writing" && next.phase === "writing" &&
    (previous.phase_progress ?? 0) > (next.phase_progress ?? 0);
}

// An HTTP response can be older than a push even within the same run. Advance
// the revision only for accepted updates, including batched React dispatches.
function acceptProgress(state: SyncRunState, progress: SessionGraphProgressPayload, syncing = true): SyncRunState {
  const id = progress.run_id;
  if (!validRunId(id) || state.retired.has(id)) return state;
  if (state.expectedRunId !== null && id !== state.expectedRunId) return state;
  // A stopped poll can precede the final push. Never reopen the run for live frames.
  if (state.expectedRunId !== null && !state.active &&
      !(state.progress?.phase === "idle" && ["done", "error", "cancelled"].includes(syncPhase(progress)))) return state;
  if (isLateFrame(state.progress, progress)) return state;
  const terminal = isTerminalSyncPhase(syncPhase(progress));
  return {
    ...state, expectedRunId: id, active: syncing && !terminal,
    progress: syncing || terminal ? progress : { ...progress, phase: "idle" },
    pollError: null, revision: state.revision + 1,
  };
}

export function reduceSyncRun(state: SyncRunState, action: SyncAction): SyncRunState {
  switch (action.type) {
    case "pending":
      return { ...state, pending: action.pending ? new Map() : null };
    case "started": {
      const id = action.runId;
      if (!validRunId(id) || state.retired.has(id) || id === state.expectedRunId) return state;
      const progress = state.pending?.get(id) ?? null;
      return {
        ...state, expectedRunId: id, active: !progress || !isTerminalSyncPhase(syncPhase(progress)),
        progress, pending: null, pollError: null, revision: state.revision + 1,
        retired: state.expectedRunId ? new Set(state.retired).add(state.expectedRunId) : state.retired,
      };
    }
    case "push": {
      const { progress } = action;
      const id = progress.run_id;
      if (state.pending && id !== state.expectedRunId) {
        if (!validRunId(id) || state.retired.has(id)) return state;
        const buffered = state.pending.get(id);
        if (buffered && (isTerminalSyncPhase(syncPhase(buffered)) || isLateFrame(buffered, progress))) return state;
        return { ...state, pending: new Map(state.pending).set(id, progress) };
      }
      return acceptProgress(state, progress);
    }
    case "poll":
      if (action.revision !== state.revision) return state;
      if (!state.active) return state.progress?.phase === "idle" && action.progress
        ? acceptProgress(state, action.progress, action.syncing) : state;
      if (!action.syncing && !validRunId(action.progress?.run_id)) {
        return state.pollError === UNCONFIRMED_STOP ? state : { ...state, pollError: UNCONFIRMED_STOP };
      }
      if (!action.progress) return { ...state, pollError: null };
      return acceptProgress(state, action.progress, action.syncing);
    case "pollError":
      return state.active && action.revision === state.revision ? { ...state, pollError: action.error } : state;
    case "setupError":
      return { ...state, setupError: action.error };
    case "setup": {
      const next = state.setupError === null ? state : { ...state, setupError: null };
      if (state.revision !== action.revision || state.pending) return next;
      const { progress, syncing } = action.setup;
      if (progress) return acceptProgress(next, progress, syncing);
      return syncing && !next.expectedRunId ? { ...next, active: true } : next;
    }
  }
}

export function sourceProgress(source: SessionGraphSourceProgress, completed: boolean) {
  const done = source.status === "done" ||
    (completed && ["pending", "scanning", "parsing", "writing"].includes(source.status));
  const measurable = Number.isSafeInteger(source.discovered) && source.discovered > 0 &&
    Number.isSafeInteger(source.processed) && source.processed >= 0;
  const value = done ? 100 : measurable
    ? Math.max(0, Math.min(100, Math.round(source.processed * 100 / source.discovered))) : null;
  return { done, value, status: done ? "done" : source.status };
}

// Keep the wizard's scale: parsing 8–91, writing 92–99, done 100.
// Discovery counts are provisional. Writing reports its own percentage.
function progressValue(progress: ProgressPayload): number | null {
  switch (progress.phase) {
    case "parsing": {
      const { processed_sessions: processed, total_sessions: total } = progress;
      if (total == null || !Number.isSafeInteger(total) || total <= 0) return null;
      if (processed == null || !Number.isSafeInteger(processed) || processed < 0 || processed > total) {
        return null;
      }
      return 8 + Math.round((processed / total) * 83);
    }
    case "writing": {
      const pct = progress.phase_progress;
      if (pct == null || !Number.isFinite(pct) || pct < 0 || pct > 100) return null;
      return 92 + Math.round((pct / 100) * 7);
    }
    case "done":
      return 100;
    default:
      return null;
  }
}

/** Select from the current run only. Visibility and motion never control syncing. */
export function selectProgress(
  { syncing, progress }: SyncSnapshot,
  { foreground, visible, reducedMotion }: ProgressView,
): SyncProgress {
  const phase = progress ? syncPhase(progress) : null;
  const error = phase === "error" ? progress?.error || null : null;
  const terminal = isTerminalSyncPhase(phase);
  const known = !progress || phase === "discovering" || phase === "scanning" ||
    phase === "parsing" || phase === "writing";
  const running = syncing && !terminal;
  return {
    phase,
    value: progress && !error ? progressValue(progress) : null,
    error,
    terminal,
    running,
    animate: running && known && foreground && visible && !reducedMotion,
  };
}

export function validIndexReport(report: SessionGraphProgressPayload["report"]): report is SessionGraphIndexResponse {
  return Array.isArray(report?.failed) &&
    report.failed.every(item => typeof item?.path === "string" && typeof item.reason === "string") &&
    [report.discovered, report.added, report.updated, report.skipped, report.elapsedMs]
      .every(value => Number.isSafeInteger(value) && value >= 0);
}
