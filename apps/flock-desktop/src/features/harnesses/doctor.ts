export type DiagnosticStatus = "fail" | "unknown" | "pass";

export interface DiagnosticRow {
  index: number;
  status: DiagnosticStatus;
  name: string;
  message: string;
  target: string | null;
  ok?: boolean;
}

export function normalizeDoctor(report: unknown) {
  if (!report || typeof report !== "object" || !("checks" in report) || !Array.isArray(report.checks)) {
    throw new TypeError("Invalid doctor report");
  }
  const groups: Record<DiagnosticStatus, DiagnosticRow[]> = { fail: [], unknown: [], pass: [] };
  for (const [index, value] of report.checks.entries()) {
    const check: Record<string, unknown> = value && typeof value === "object" ? value : {};
    const { ok, name, message, target } = check;
    const valid = typeof ok === "boolean" && typeof name === "string" && name.trim() &&
      typeof message === "string" && (target == null || typeof target === "string");
    const status = !valid ? "unknown" : ok ? "pass" : "fail";
    groups[status].push({
      index, status,
      name: typeof name === "string" && name.trim() ? name : "—",
      message: typeof message === "string" ? message : "",
      target: typeof target === "string" ? target : null,
      ok: typeof ok === "boolean" ? ok : undefined,
    });
  }
  return {
    rows: [...groups.fail, ...groups.unknown, ...groups.pass],
    failed: groups.fail.length,
    unknown: groups.unknown.length,
  };
}

export interface DoctorState {
  report?: ReturnType<typeof normalizeDoctor>;
  error?: string;
  checking: boolean;
  stale: boolean;
}
