import type { CommandLogEntry } from "../../../../src/types";
import type { LogPageSnapshot } from "../../../../src/features/logs/model";

const baseTimestamp = 1_750_000_000_000;

export function logEntry(seq: number, overrides: Partial<CommandLogEntry> = {}): CommandLogEntry {
  return {
    id: `log-${seq}`,
    seq,
    timestamp_ms: baseTimestamp + seq,
    command: "status",
    argv: ["status"],
    command_line: `flock status #${seq}`,
    cwd: "/demo",
    source: "cli",
    pid: 42,
    exit_code: 0,
    ok: true,
    duration_ms: 5,
    output: `Result ${seq}`,
    error: null,
    ...overrides,
  };
}

export function page(entries: readonly CommandLogEntry[], totalCount = entries.length): LogPageSnapshot {
  return {
    entries,
    total_count: totalCount,
    filtered_count: entries.length,
    has_more: entries.length < totalCount,
  };
}

export const firstPage = page(Array.from({ length: 200 }, (_, index) => logEntry(600 - index)), 600);
export const secondPage = page(Array.from({ length: 200 }, (_, index) => logEntry(400 - index)), 600);
export const thirdPage = page(Array.from({ length: 200 }, (_, index) => logEntry(200 - index)), 600);
export const pushedAfterThreePages = logEntry(601, { output: "live result" });

export const filterFixtures: CommandLogEntry[] = [
  logEntry(1, { id: "mcp-failed", source: "mcp:filesystem", ok: false, exit_code: 1, error: "permission denied" }),
  logEntry(2, { id: "mcp-ok", source: "mcp:filesystem", output: "read complete" }),
  logEntry(3, { id: "worker-failed", source: "worker:sync", ok: false, exit_code: 2, error: "timeout" }),
  logEntry(4, { id: "cli-ok", source: "cli", output: "read complete" }),
];
