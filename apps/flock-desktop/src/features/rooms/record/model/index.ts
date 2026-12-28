import type { WorkRecordStep } from "../../../../types";

export function validStep(step: WorkRecordStep) {
  return step != null && Number.isFinite(step.seq) && Number.isFinite(step.time) &&
    ["thinking", "text", "tool_call", "tool_result"].includes(step.kind) &&
    [step.text, step.call_id, step.tool_name, step.tool_input, step.tool_output]
      .every(value => value == null || typeof value === "string") &&
    (step.is_error == null || typeof step.is_error === "boolean");
}

export type NormalizedStep = Readonly<WorkRecordStep & {
  key: string;
  defaultOpen: boolean;
}>;

export type StepExpansion = Readonly<Partial<Record<string, boolean>>>;

export function toggleStep(
  open: StepExpansion,
  { key, defaultOpen }: Pick<NormalizedStep, "key" | "defaultOpen">,
): StepExpansion {
  return { ...open, [key]: !(open[key] ?? defaultOpen) };
}

function withResult(call: WorkRecordStep, result: WorkRecordStep): WorkRecordStep {
  return {
    ...call,
    tool_name: call.tool_name ?? result.tool_name,
    tool_output: result.tool_output ?? call.tool_output ?? "",
    is_error: result.is_error ?? call.is_error,
  };
}

function mergeTool(previous: WorkRecordStep, step: WorkRecordStep): WorkRecordStep {
  // These are snapshots, not input deltas. A replay must not append input or erase a result.
  return {
    ...previous,
    tool_name: step.tool_name ?? previous.tool_name,
    tool_input: step.tool_input ?? previous.tool_input,
    tool_output: step.tool_output ?? previous.tool_output,
    is_error: step.is_error ?? previous.is_error,
  };
}

const blockFields = ["text", "tool_name", "tool_input", "tool_output", "is_error"] as const;

function sameBlock(a: WorkRecordStep, b: WorkRecordStep) {
  // Historical DTOs can omit fields set to null on live steps.
  return blockFields.every(field => (a[field] ?? null) === (b[field] ?? null));
}

function collectSteps(steps: readonly WorkRecordStep[]) {
  const rows = new Map<string, WorkRecordStep>();
  const blocks = new Map<string, WorkRecordStep[]>();
  // Merge calls and results independently so a replayed call's defaults
  // cannot overwrite the explicit outcome, regardless of arrival order.
  const results = new Map<string, WorkRecordStep>();
  if (!Array.isArray(steps)) return rows;
  for (const step of steps) {
    if (!validStep(step)) continue;
    const isTool = step.kind === "tool_call" || step.kind === "tool_result";
    const id = isTool && step.call_id?.trim();
    if (id) {
      const key = `tool:${id}`;
      const previous = rows.get(key);
      if (step.kind === "tool_result") {
        const result = results.get(key);
        results.set(key, result ? mergeTool(result, step) : step);
        if (!previous) rows.set(key, step);
      } else {
        rows.set(key, previous?.kind === "tool_call" ? mergeTool(previous, step) : step);
      }
      continue;
    }

    // A source log line can contain several blocks of the same kind. Count siblings
    // only within that line so unrelated insertions and streaming edits keep their keys.
    const base = `${step.kind}:${step.seq}`;
    const siblings = blocks.get(base) ?? [];
    if (siblings.some(other => sameBlock(other, step))) continue;
    rows.set(`${base}:${siblings.length}`, step);
    siblings.push(step);
    blocks.set(base, siblings);
  }
  for (const [key, result] of results) {
    const row = rows.get(key)!;
    rows.set(key, row.kind === "tool_call" ? withResult(row, result) : result);
  }
  return rows;
}

/** Normalize one record at a time. Expansion overrides belong to that same record. */
export function normalizeSteps(
  steps: readonly WorkRecordStep[],
  streaming = false,
): NormalizedStep[] {
  // Resolve IDs across the entire snapshot before any weaker name-only match.
  const rows = collectSteps(steps);
  const pending = new Map<string, string | null>();
  for (const [key, step] of rows) {
    const name = step.tool_name?.trim();
    if (!name) continue;
    if (step.kind === "tool_call" && step.tool_output == null && step.is_error !== true) {
      // null means there are multiple candidates. Leave ambiguous results visible.
      pending.set(name, pending.has(name) ? null : key);
    } else if (step.kind === "tool_result" && !step.call_id?.trim()) {
      const callKey = pending.get(name);
      if (!callKey) continue;
      rows.set(callKey, withResult(rows.get(callKey)!, step));
      rows.delete(key);
      pending.delete(name);
    }
  }

  return Array.from(rows, ([key, step], index) => ({
    ...step,
    key,
    defaultOpen: streaming && index === rows.size - 1 &&
      (step.kind === "thinking" || step.kind === "tool_call"),
  }));
}
