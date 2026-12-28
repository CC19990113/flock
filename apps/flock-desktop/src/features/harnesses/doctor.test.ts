import { expect, it } from "vitest";
import { normalizeDoctor } from "./doctor";

it("keeps valid checks and orders failures, unknown rows and passes without inventing severity", () => {
  const checks = [
    { name: "sessiongraph_sync", message: "unknown", ok: true },
    { name: "new_check", message: "not a boolean", ok: "false", target: "future" },
    { name: "codex_install", message: "missing", ok: false, target: "chatgpt" },
    null, { name: "codex_install", message: "second", ok: false },
  ];
  const result = normalizeDoctor({ checks });
  expect(result.rows.map(row => row.status)).toEqual(["fail", "fail", "unknown", "unknown", "pass"]);
  expect(result.rows[0]).toMatchObject(checks[2]!);
  expect(result.rows[2]).toMatchObject({ name: "new_check", message: "not a boolean", target: "future" });
  expect(result).toMatchObject({ failed: 2, unknown: 2 });
});

it("distinguishes an empty report from a missing checks collection", () => {
  expect(normalizeDoctor({ checks: [] }).rows).toEqual([]);
  for (const invalid of [null, {}, { checks: "invalid" }]) expect(() => normalizeDoctor(invalid)).toThrow();
});

it("keeps text and targets intact even for unfamiliar names", () => {
  const row = { name: "future", ok: false, target: "new", message: "<b>check</b>" };
  expect(normalizeDoctor({ checks: [row] }).rows[0]).toMatchObject({ ...row, status: "fail" });
});
