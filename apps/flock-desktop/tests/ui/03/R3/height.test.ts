import { expect, it, vi } from "vitest";
import { observeHeight } from "../../../../src/features/rooms/record/view/height";

it("reports only changed heights and ignores queued callbacks after cleanup", () => {
  let height = 36;
  const measure = vi.fn(() => ({ height }));
  const element = { getBoundingClientRect: measure } as unknown as HTMLElement;
  const observe = vi.fn();
  const disconnect = vi.fn();
  let resize!: () => void;
  vi.stubGlobal("ResizeObserver", class {
    constructor(callback: (entries: unknown[]) => void) {
      resize = () => callback([{ borderBoxSize: [{ blockSize: height }] }]);
    }
    observe = observe;
    disconnect = disconnect;
  });
  const notify = vi.fn();
  const stop = observeHeight(element, notify);
  expect(observe).toHaveBeenCalledWith(element, { box: "border-box" });
  resize();
  expect(notify).not.toHaveBeenCalled();
  height = 72;
  resize();
  height = 301.5;
  resize();
  resize();
  height = 36;
  resize();
  stop();
  height = 320;
  resize();
  expect(notify.mock.calls).toEqual([[72, 36], [301.5, 72], [36, 301.5]]);
  expect(measure).toHaveBeenCalledOnce();
  expect(disconnect).toHaveBeenCalledOnce();
});
