import { describe, expect, it } from "vitest";
import { selectProgress } from "../../../../src/features/sessiongraph/sync/model";
import { active, backgroundSync, foreground, indeterminate, stages, terminal, viewChanges } from "./cases";

describe("SessionGraph selectProgress", () => {
  it("distinguishes idle from a sync waiting for its first payload", () => {
    expect(selectProgress({ syncing: false }, foreground)).toEqual({
      phase: null, value: null, running: false, terminal: false, animate: false, error: null,
    });
    expect(selectProgress({ syncing: true, progress: null }, foreground)).toEqual({
      phase: null, value: null, running: true, terminal: false, animate: true, error: null,
    });
  });

  it.each(stages)("shares phase and progress across surfaces: $name", ({ progress, value }) => {
    const snapshot = { syncing: true, progress };
    const titleBar = selectProgress(snapshot, foreground);
    expect(titleBar).toEqual({
      phase: progress.phase, value, running: true, terminal: false, animate: true, error: null,
    });
    const hiddenWizard = selectProgress(snapshot, { ...foreground, visible: false });
    expect(hiddenWizard).toEqual({ ...titleBar, animate: false });
  });

  it.each(indeterminate)("keeps $name indeterminate", ({ progress }) => {
    expect(selectProgress({ syncing: true, progress }, foreground)).toMatchObject({
      phase: progress.phase, value: null, running: true, terminal: false,
    });
  });

  it.each(terminal)("stops on $name even before syncing clears", ({ progress, expected }) => {
    for (const syncing of [true, false]) {
      for (const { view } of viewChanges) {
        expect(selectProgress({ syncing, progress }, view)).toEqual({
          ...expected, running: false, terminal: true, animate: false,
        });
      }
    }
  });

  it("toggles motion without pausing the run or losing progress", () => {
    for (const { view, animate } of viewChanges) {
      expect(selectProgress(active, view)).toEqual({
        phase: "parsing", value: 50, running: true, terminal: false, animate, error: null,
      });
    }
  });

  it("uses the latest snapshot when a new phase begins in the background", () => {
    for (const { snapshot, view, phase, value, animate } of backgroundSync) {
      expect(selectProgress(snapshot, view)).toMatchObject({ phase, value, animate, running: true });
    }
  });

  it("does not restart a stopped sync from its last parsing snapshot", () => {
    expect(selectProgress({ ...active, syncing: false }, foreground)).toMatchObject({
      running: false, terminal: false, animate: false,
    });
  });
});
