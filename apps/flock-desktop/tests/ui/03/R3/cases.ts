import type { WorkRecordStep } from "../../../../src/types";

export const thought: WorkRecordStep = { kind: "thinking", seq: 2, time: 20, text: "读" };
export const text: WorkRecordStep = { kind: "text", seq: 3, time: 30, text: "  结果\n第二行  " };
export const callA: WorkRecordStep = {
  kind: "tool_call", seq: 4, time: 40, call_id: "a", tool_name: "read", tool_input: "a.txt",
};
export const callB: WorkRecordStep = {
  ...callA, seq: 5, time: 50, call_id: "b", tool_input: "b.txt",
};
export const resultA: WorkRecordStep = {
  kind: "tool_result", seq: 7, time: 70, call_id: "a", tool_output: "", is_error: false,
};
const resultB: WorkRecordStep = {
  ...resultA, seq: 6, time: 60, call_id: "b", tool_output: "missing", is_error: true,
};
const anonymousCall: WorkRecordStep = { ...callA, call_id: null };
const byName: WorkRecordStep = { ...resultA, call_id: null, tool_name: "read", tool_output: "ok" };
const otherResult: WorkRecordStep = { ...byName, call_id: "unknown" };

export const pairingCases = [
  {
    name: "pairs interleaved calls by ID and preserves empty output and errors",
    steps: [callA, callB, resultB, resultA],
    expected: [
      { ...callA, tool_output: "", is_error: false },
      { ...callB, tool_output: "missing", is_error: true },
    ],
  },
  {
    name: "keeps a result with a conflicting ID separate even when the name matches",
    steps: [callA, otherResult],
    expected: [callA, otherResult],
  },
  {
    name: "pairs a result received before its call and deduplicates replays",
    steps: [resultB, { ...resultB }, callB, { ...callB, seq: 8 }, { ...resultB, seq: 9 }],
    expected: [{ ...callB, tool_output: "missing", is_error: true }],
  },
  {
    name: "reserves explicit matches before resolving a single name-only candidate",
    steps: [callA, callB, byName, resultB],
    expected: [
      { ...callA, tool_output: "ok", is_error: false },
      { ...callB, tool_output: "missing", is_error: true },
    ],
  },
  {
    name: "does not guess between outstanding calls with the same name",
    steps: [anonymousCall, callB, byName],
    expected: [anonymousCall, callB, byName],
  },
  {
    name: "does not apply a replayed anonymous result to the next call",
    steps: [
      anonymousCall, { ...anonymousCall, tool_output: null }, byName, callB,
      { ...byName, tool_input: null, time: 80 },
    ],
    expected: [{ ...anonymousCall, tool_output: "ok", is_error: false }, callB],
  },
  {
    name: "does not overwrite a completed call with a name-only result",
    steps: [{ ...callA, tool_output: "", is_error: false }, byName],
    expected: [{ ...callA, tool_output: "", is_error: false }, byName],
  },
  {
    name: "keeps unpaired results without a usable ID or name visible",
    steps: [anonymousCall, { ...byName, tool_name: null }],
    expected: [anonymousCall, { ...byName, tool_name: null }],
  },
] satisfies { name: string; steps: WorkRecordStep[]; expected: WorkRecordStep[] }[];

export const textBlocks = {
  steps: [
    thought, text, { ...text }, { ...text, text: "另一块" },
    { ...text, seq: 4, time: 40 }, { ...thought, seq: 4, time: 40 },
  ],
  expected: ["读", "  结果\n第二行  ", "另一块", "  结果\n第二行  ", "读"],
};

export const updates = {
  initial: [thought, callA],
  refreshed: [
    { ...text, seq: 1, time: 10 },
    { ...thought, text: "读取中", time: 22 },
    { ...callA, seq: 42, time: 60, tool_input: "a.txt:1" },
    resultA,
    text,
  ],
  expectedOpen: [false, true],
};
