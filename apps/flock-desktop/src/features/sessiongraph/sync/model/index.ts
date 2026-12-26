import type { SessionGraphProgressPayload } from "../../../../types";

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
  const error = progress?.error || null;
  const phase = error ? "error" : progress?.phase ?? null;
  const terminal = phase === "done" || phase === "error";
  const running = syncing && !terminal;
  return {
    phase,
    value: progress && !error ? progressValue(progress) : null,
    error,
    terminal,
    running,
    animate: running && foreground && visible && !reducedMotion,
  };
}
