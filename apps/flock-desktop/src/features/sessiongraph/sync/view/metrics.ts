import type { SessionGraphProgressPayload } from "../../../../types";

export function metric(value: number | undefined) {
  return value != null && Number.isFinite(value) && value >= 0 ? value : undefined;
}

// Both wizards use the final report's duration once available.
export function syncMetrics(progress?: SessionGraphProgressPayload | null) {
  const processed = metric(progress?.processed_sessions);
  const elapsed = metric(progress?.report?.elapsedMs) ?? metric(progress?.elapsed_ms);
  return {
    processed: processed ?? "—",
    total: metric(progress?.total_sessions) || "—",
    entries: metric(progress?.entries_indexed),
    duration: elapsed == null ? "—" : (elapsed / 1000).toFixed(1) + "s",
    rate: processed != null && elapsed != null && elapsed > 200
      ? (processed / (elapsed / 1000)).toFixed(1) : null,
  };
}
