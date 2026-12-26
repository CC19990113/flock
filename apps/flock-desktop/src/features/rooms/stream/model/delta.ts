import type { LiveStreamState, StreamDeltaPayload, WorkRecordStep } from "../../../../types";

// Only assemble fragments here. Tool results remain separate for the same
// normalization pass as the steps returned by the work-record endpoint.
function appendStep(
  steps: WorkRecordStep[],
  delta: StreamDeltaPayload,
  time: number,
): WorkRecordStep[] {
  const { kind, call_id, tool_name, tool_input, tool_output, is_error } = delta;
  const seq = steps.length + 1;
  if (kind === "thinking") {
    const last = steps.at(-1);
    if (last?.kind === "thinking") {
      return [...steps.slice(0, -1), { ...last, time, text: (last.text ?? "") + delta.delta }];
    }
    return [...steps, { seq, time, kind, text: delta.delta }];
  }
  if (kind === "tool_call") {
    const index = call_id
      ? steps.findIndex(step => step.kind === kind && step.call_id === call_id)
      : -1;
    if (index < 0) return [...steps, { seq, time, kind, call_id, tool_name, tool_input }];
    const previous = steps[index];
    const next = steps.slice();
    next[index] = {
      ...previous, time,
      tool_name: tool_name || previous.tool_name,
      tool_input: tool_input ? (previous.tool_input ?? "") + tool_input : previous.tool_input,
    };
    return next;
  }
  if (kind === "tool_result") {
    return [...steps, { seq, time, kind, call_id, tool_name, tool_output, is_error }];
  }
  return steps;
}

export function appendDelta(
  stream: LiveStreamState,
  delta: StreamDeltaPayload,
  time: number,
): LiveStreamState {
  const text = (delta.kind ?? "text") === "text" ? stream.text + delta.delta : stream.text;
  return { ...stream, text, steps: appendStep(stream.steps, delta, time), updated_at: time };
}
