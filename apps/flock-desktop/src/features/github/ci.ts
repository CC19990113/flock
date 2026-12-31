/** Normalized by the host. One aggregate run per PR, including a new ordinal for each rerun. */
export type CiCheck = { run: number } & (
  { status: "running" | "passed" } | { status: "failed"; failure: CiFailure }
);

export type CiEvent = CiCheck & {
  repo: string;
  branch: string;
  head: string;
  pr: number;
  eventId: string;
};

/** Only display-safe annotations belong here, never the job log. */
export interface CiFailure {
  check: string;
  step: string;
  summary: string;
  file?: string;
  line?: number;
}

export function isNewer(event: CiEvent, current?: CiCheck): boolean {
  if (!Number.isSafeInteger(event.run) || event.run < 1 || !event.eventId.trim()) return false;
  if (!current || event.run > current.run) return true;
  return event.run === current.run && current.status === "running" && event.status !== "running";
}
