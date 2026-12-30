import { describe, expect, it } from "vitest";
import { shouldSmoothWheelEvent } from "@/lib/useSmoothWheelScroll";

describe("shouldSmoothWheelEvent", () => {
  const base = {
    deltaMode: 0,
    deltaX: 0,
    deltaY: 100,
    ctrlKey: false,
    metaKey: false,
    elapsedMs: 120,
    reducedMotion: false,
  };

  it("smooths discrete mouse wheel line, page, and stepped pixel events", () => {
    expect(shouldSmoothWheelEvent({ ...base, deltaMode: 1, deltaY: 3 })).toBe(true);
    expect(shouldSmoothWheelEvent({ ...base, deltaMode: 2, deltaY: 1 })).toBe(true);
    expect(shouldSmoothWheelEvent({ ...base, deltaMode: 0, deltaY: 100, elapsedMs: 120 })).toBe(true);
    expect(shouldSmoothWheelEvent({ ...base, deltaMode: 0, deltaY: -120, elapsedMs: 16 })).toBe(true);
  });

  it("passes native macOS trackpad continuous streams through untouched", () => {
    // Fractional pixel deltas are always continuous precision devices.
    expect(shouldSmoothWheelEvent({ ...base, deltaMode: 0, deltaY: 12.5, elapsedMs: 16 })).toBe(false);
    // High-frequency small integer deltas indicate trackpad momentum.
    expect(shouldSmoothWheelEvent({ ...base, deltaMode: 0, deltaY: 14, elapsedMs: 12 })).toBe(false);
  });

  it("skips reduced motion, zoom gestures, zero deltas, and horizontal scrolls", () => {
    expect(shouldSmoothWheelEvent({ ...base, reducedMotion: true })).toBe(false);
    expect(shouldSmoothWheelEvent({ ...base, ctrlKey: true })).toBe(false);
    expect(shouldSmoothWheelEvent({ ...base, metaKey: true })).toBe(false);
    expect(shouldSmoothWheelEvent({ ...base, deltaY: 0 })).toBe(false);
    expect(shouldSmoothWheelEvent({ ...base, deltaX: 80, deltaY: 20 })).toBe(false);
  });
});
