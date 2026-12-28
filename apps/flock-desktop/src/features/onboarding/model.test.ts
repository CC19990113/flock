import { expect, it } from "vitest";
import { guideStep, moveStep, exitGuide, displayCount } from "./model";

it("accepts valid saved progress and falls back to valid host progress", () => {
  expect(guideStep(3, 2, 5)).toBe(3);
  for (const invalid of [-1, 0.5, 5, NaN, null]) expect(guideStep(invalid, 2, 5)).toBe(2);
  expect(guideStep(null, 10, 5)).toBe(0);
});

it("keeps back and next inside the tour and only resumes dismissed steps", () => {
  expect(moveStep(0, -1, 5)).toBe(0);
  expect(moveStep(4, 1, 5)).toBe(4);
  expect(moveStep(1, 1, 5)).toBe(2);
  expect(moveStep(1, -1, 5)).toBe(0);
  expect(exitGuide("dismiss", 3)).toEqual({ reason: "dismiss", saved: 3 });
  for (const reason of ["skip", "complete"] as const) expect(exitGuide(reason, 3)).toEqual({ reason, saved: 0 });
});

it("does not present an initial zero as a successful scan", () => {
  expect(displayCount(0)).toBeNull();
  expect(displayCount(0, true)).toBe(0);
  expect(displayCount(4, false)).toBeNull();
  expect(displayCount(2)).toBe(2);
  expect(displayCount(-1, true)).toBeNull();
});
