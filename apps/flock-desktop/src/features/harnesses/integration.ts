import type { HarnessDetection, HarnessTarget } from "../../types";

export type IntegrationChange = {
  action: "applyHarness" | "rollbackHarness";
  /** Omitted for a batch. Never send the aggregate "all" target. */
  id?: string;
  onlyNew?: boolean;
};

type Target = Exclude<HarnessTarget, "all">;
// Only exact installer IDs are writable. Display aliases and unknown IDs are read-only.
const targets: readonly Target[] = [
  "antigravity", "dsh_desktop", "chatgpt", "claude", "grok", "codebuddy_cn", "zcode", "qoder", "kimi", "pi",
];

export function writableTarget(h: HarnessDetection) {
  return h.phase2 ? null : targets.find(target => target === h.id) ?? null;
}

export function canReviewRollback(h: HarnessDetection) {
  if (!writableTarget(h)) return false;
  if (h.applied) return true;
  if (h.id !== "dsh_desktop") return false;
  // Only use explicit detection flags, never a path substring or a failed check alone.
  return /(?:^|,\s*)(?:symlink_ok|cordis_patch_fenced)=true(?=\s|,|$)/.test(h.details);
}

export function integrationRequests(change: IntegrationChange, list: readonly HarnessDetection[]) {
  const requests: { action: IntegrationChange["action"]; target: Target }[] = [];
  for (const h of list) {
    if (change.id !== undefined && h.id !== change.id) continue;
    if (change.onlyNew && h.applied) continue;
    const target = writableTarget(h);
    if (!target) continue;
    const eligible = change.action === "applyHarness" ? h.installed :
      change.id === undefined ? h.applied : canReviewRollback(h);
    if (eligible) requests.push({ action: change.action, target });
  }
  return requests;
}

// Running and idle transitions do not change a reviewed file operation.
export function unchangedTarget(id: string, before: readonly HarnessDetection[], now: readonly HarnessDetection[]) {
  const source = before.find(h => h.id === id);
  const current = now.find(h => h.id === id);
  return !!source && !!current && !!writableTarget(current) &&
    current.details === source.details && current.installed === source.installed && current.applied === source.applied;
}

export function parseHarnessDetails(
  details: string,
  labels: { path: string; binary: string; status: string }
): Array<{ key: string; value: string }> {
  const trimmed = details.trim();
  if (!trimmed) return [];
  const parts = trimmed.split(/,\s+(?=[a-zA-Z_]\w*=)/).map((p) => p.trim()).filter(Boolean);
  const pathEntries: string[] = [];
  let binEntry = "";
  const flagEntries: string[] = [];

  for (const part of parts) {
    const eqIdx = part.indexOf("=");
    if (eqIdx === -1) {
      flagEntries.push(part);
      continue;
    }
    const k = part.slice(0, eqIdx).trim();
    const v = part.slice(eqIdx + 1).trim();
    if (k === "bin" || k === "binary") {
      binEntry = v;
    } else if (
      k === "config" ||
      k === "plugin_dir" ||
      k === "profile_dir" ||
      k === "gemini_home" ||
      k.endsWith("_dir") ||
      k.endsWith("_path")
    ) {
      pathEntries.push(
        k === "config" || k === "plugin_dir" || k === "profile_dir"
          ? v
          : `${k}=${v}`
      );
    } else {
      flagEntries.push(part);
    }
  }

  const rows: Array<{ key: string; value: string }> = [];
  if (pathEntries.length > 0) {
    rows.push({ key: labels.path, value: pathEntries.join(" · ") });
  }
  if (binEntry) {
    rows.push({ key: labels.binary, value: binEntry });
  }
  if (flagEntries.length > 0) {
    rows.push({ key: labels.status, value: flagEntries.join(" · ") });
  }
  if (rows.length === 0) {
    rows.push({ key: labels.status, value: trimmed });
  }
  return rows;
}
