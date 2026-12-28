import { describe, expect, it } from "vitest";
import { normalizeSteps, toggleStep } from "../../../../src/features/rooms/record/model";
import { callA, pairingCases, resultA, text, textBlocks, thought, updates } from "./cases";

describe("normalizeSteps", () => {
  it("returns no steps for an empty snapshot", () => {
    expect(normalizeSteps([], true)).toEqual([]);
  });

  it("keeps text verbatim, distinct blocks sharing a log line, and repeated text on other lines", () => {
    const rows = normalizeSteps(textBlocks.steps);
    expect(rows.map(row => row.text)).toEqual(textBlocks.expected);
    expect(rows.map(row => row.kind)).toEqual(["thinking", "text", "text", "text", "thinking"]);
    expect(new Set(rows.map(row => row.key)).size).toBe(rows.length);
  });

  it("keeps keys through prepends, content growth, tool completion and history refresh", () => {
    const live = normalizeSteps(updates.initial, true);
    const history = normalizeSteps(updates.refreshed);
    expect(history.slice(1, 3).map(row => row.key)).toEqual(live.map(row => row.key));
    expect(history[1].text).toBe("读取中");
    expect(history[2].tool_input).toBe("a.txt:1");
    expect(history[2].tool_output).toBe("");
    expect(history.every(row => !row.defaultOpen)).toBe(true);
    expect(normalizeSteps([resultA])[0].key).toBe(live[1].key);
  });

  it.each(pairingCases)("$name", ({ steps, expected }) => {
    const input = Object.freeze(steps.map(step => Object.freeze({ ...step })));
    const rows = normalizeSteps(input);
    expect(rows).toMatchObject(expected);
    expect(rows.map(row => row.tool_output)).toEqual(expected.map(step => step.tool_output));
    expect(rows.map(row => row.is_error)).toEqual(expected.map(step => step.is_error));
    expect(new Set(rows.map(row => row.key)).size).toBe(rows.length);
    expect(normalizeSteps(rows)).toEqual(rows);
  });

  it("keeps long output and previously merged fields on an incomplete replay", () => {
    const output = "line\n".repeat(2000);
    const completed = { ...callA, tool_output: output, is_error: true };
    const [row] = normalizeSteps([completed, { ...callA, tool_input: null }, {
      ...resultA, tool_output: null, is_error: null,
    }]);
    expect(row).toMatchObject(completed);
  });
});

describe("toggleStep", () => {
  it.each([thought, callA])("collapses the default-open $kind on the first click", step => {
    const [row] = normalizeSteps([step], true);
    expect(row.defaultOpen).toBe(true);
    const initial = Object.freeze({ other: true });
    const closed = toggleStep(initial, row);
    expect(closed).toEqual({ other: true, [row.key]: false });
    expect(toggleStep(closed, row)).toEqual({ other: true, [row.key]: true });
    expect(closed[row.key]).toBe(false);
  });

  it("uses the last normalized step and keeps explicit choices after the live tail changes", () => {
    const live = normalizeSteps([...updates.initial, resultA], true);
    expect(live.map(row => row.defaultOpen)).toEqual(updates.expectedOpen);
    const closed = toggleStep({}, live[1]);
    const [first, second] = normalizeSteps([...updates.initial, text], true);
    expect(second.defaultOpen).toBe(false);
    const opened = toggleStep(closed, first);
    expect(opened).toEqual({ [first.key]: true, [second.key]: false });
    expect(toggleStep(opened, normalizeSteps([thought], true)[0])[first.key]).toBe(false);
  });
});

it("preserves explicit failure through replayed default call fields and skips malformed live steps", () => {
  const failed = { ...resultA, tool_output: "failed", is_error: true };
  const replay = { ...callA, is_error: false, tool_output: "" };
  for (const steps of [[callA, failed, replay], [failed, replay]]) {
    expect(normalizeSteps(steps, true)).toMatchObject([{ tool_output: "failed", is_error: true }]);
  }
  const broken = [null, { ...callA, time: NaN }, { ...thought, text: {} }, text];
  expect(normalizeSteps(broken as unknown as typeof updates.initial, true)).toMatchObject([text]);
});
