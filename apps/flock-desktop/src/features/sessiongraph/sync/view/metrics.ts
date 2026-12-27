import { countValue } from "../../../../formatCounts";
import type { SessionGraphProgressPayload } from "../../../../types";

export { countValue as metric };

// Both wizards use the final report's duration once available.
export function syncMetrics(progress?: SessionGraphProgressPayload | null) {
  const processed = countValue(progress?.processed_sessions);
  const elapsed = countValue(progress?.report?.elapsedMs) ?? countValue(progress?.elapsed_ms);
  const rate = processed != null && elapsed != null && elapsed > 200
    ? processed / (elapsed / 1000) : undefined;
  return {
    processed: processed ?? "—",
    total: countValue(progress?.total_sessions) || "—",
    entries: countValue(progress?.entries_indexed),
    duration: elapsed == null ? "—" : (elapsed / 1000).toFixed(1) + "s",
    rate: rate != null && Number.isFinite(rate) ? rate.toFixed(1) : null,
  };
}
