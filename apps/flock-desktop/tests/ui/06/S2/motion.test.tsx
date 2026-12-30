import { act, type ReactNode } from "react";
import { expect, it, vi } from "vitest";
import { TitleBar } from "../../../../src/app/TitleBar";
import type { Controller } from "../../../../src/app/controller";
import { SessionGraphRingParticles } from "../../../../src/components/SessionGraphRingParticles";
import { initialSyncRun } from "../../../../src/features/sessiongraph/sync/model";
import { active } from "./cases";
import { createHost } from "./mount";

let reduce = false;
vi.mock("../../../../src/PreferencesContext", async () => {
  const t = (await import("../../../../src/i18n")).getMessages("en");
  return { usePreferences: () => ({ t, resolvedLocale: "en", reducedMotion: reduce }) };
});
vi.mock("../../../../src/assets/flock-logo.png", () => ({ default: "logo" }));
vi.mock("../../../../src/app/Queue", () => ({ Queue: () => null }));
vi.mock("../../../../src/app/Sidebar", () => ({ LegacyBarNav: () => null }));
vi.mock("../../../../src/components/ui/Tooltip", () => ({
  UiTooltip: ({ children }: { children: ReactNode }) => children,
  Tooltip: ({ children }: { children: ReactNode }) => children,
  TooltipContent: ({ children }: { children: ReactNode }) => children,
  TooltipProvider: ({ children }: { children: ReactNode }) => children,
  TooltipTrigger: ({ children }: { children: ReactNode }) => children,
}));

it("halts only the title pulse on blur, hidden or reduced motion, then detaches all listeners", async () => {
  const { win, doc, container, render } = createHost();
  const focus = vi.spyOn(doc, "hasFocus");
  const add = vi.spyOn(win, "addEventListener");
  const remove = vi.spyOn(win, "removeEventListener");
  const addDoc = vi.spyOn(doc, "addEventListener");
  const removeDoc = vi.spyOn(doc, "removeEventListener");
  const bar = (phase = "parsing") => {
    const model = { online: true, activeTab: "rooms", visiblePeers: [], peersOnlineCount: 0,
      sgRun: { ...initialSyncRun, active: true, progress: { ...active.progress, phase } },
    } as unknown as Controller;
    return <TitleBar model={model} workspace={false} collapsed={false} toggle={vi.fn()} />;
  };
  const pulse = () => container.hasClass("sync-pill-dot");
  await render(bar());
  expect(pulse()).toBe(true);
  focus.mockReturnValue(false);
  act(() => { win.dispatchEvent(new Event("blur")); });
  expect(container.hasClass("sync-pill")).toBe(true);
  expect(pulse()).toBe(false);
  focus.mockReturnValue(true);
  act(() => { win.dispatchEvent(new Event("focus")); });
  expect(pulse()).toBe(true);
  doc.hidden = true;
  act(() => { doc.dispatchEvent(new Event("visibilitychange")); });
  expect(pulse()).toBe(false);
  doc.hidden = false;
  act(() => { doc.dispatchEvent(new Event("visibilitychange")); });
  expect(pulse()).toBe(true);
  reduce = true;
  await render(bar());
  expect(pulse()).toBe(false);
  reduce = false;
  await render(bar("future"));
  expect(pulse()).toBe(false);
  await render(bar("idle"));
  expect(container.hasClass("sync-pill")).toBe(false);
  await render(null);
  for (const event of ["focus", "blur"]) {
    expect(remove).toHaveBeenCalledWith(event, add.mock.calls.find(([name]) => name === event)?.[1]);
  }
  expect(removeDoc).toHaveBeenCalledWith("visibilitychange",
    addDoc.mock.calls.find(([name]) => name === "visibilitychange")?.[1]);
});

it("rebinds resolution on monitor changes, avoids redundant buffer resets and cleans up RAF and observers", async () => {
  const { win, doc, render } = createHost();
  const media: EventTarget[] = [];
  const matchMedia = vi.fn(() => {
    const target = new EventTarget();
    vi.spyOn(target, "removeEventListener");
    media.push(target);
    return target;
  });
  let tick!: FrameRequestCallback;
  const cancelAnimationFrame = vi.fn();
  Object.assign(win, { matchMedia, cancelAnimationFrame,
    requestAnimationFrame: (callback: FrameRequestCallback) => { tick = callback; return 1; } });
  const remove = vi.spyOn(win, "removeEventListener");
  const observe = vi.fn();
  const disconnect = vi.fn();
  let notify!: () => void;
  vi.stubGlobal("ResizeObserver", class {
    constructor(callback: () => void) { notify = callback; }
    observe = observe;
    disconnect = disconnect;
  });
  vi.stubGlobal("MutationObserver", class { observe = observe; disconnect = disconnect; });
  vi.stubGlobal("getComputedStyle", () => ({ getPropertyValue: () => "" }));
  const context = { setTransform: vi.fn(), clearRect: vi.fn(), save: vi.fn(), restore: vi.fn(),
    beginPath: vi.fn(), arc: vi.fn(), fill: vi.fn() };
  const canvas = Object.assign(doc.createElement("canvas"), {
    getContext: () => context,
    getBoundingClientRect: () => ({ width: 320, height: 160 }),
  });
  const widths: number[] = [];
  const heights: number[] = [];
  Object.defineProperties(canvas, {
    width: { get: () => widths.at(-1), set: (n: number) => widths.push(n) },
    height: { get: () => heights.at(-1), set: (n: number) => heights.push(n) },
  });
  vi.spyOn(doc, "createElement").mockReturnValue(canvas);
  await render(<SessionGraphRingParticles pct={0} active isDone={false} isError={false} />);
  expect(observe).toHaveBeenCalledWith(canvas);
  expect(matchMedia).toHaveBeenCalledWith("(resolution: 1dppx)");
  win.devicePixelRatio = 1.25;
  media[0].dispatchEvent(new Event("change"));
  expect(media[0].removeEventListener).toHaveBeenCalledWith("change", expect.any(Function));
  expect(matchMedia).toHaveBeenLastCalledWith("(resolution: 1.25dppx)");
  win.devicePixelRatio = 2;
  win.dispatchEvent(new Event("resize"));
  expect(media[1].removeEventListener).toHaveBeenCalledWith("change", expect.any(Function));
  expect(matchMedia).toHaveBeenLastCalledWith("(resolution: 2dppx)");
  notify();
  win.dispatchEvent(new Event("resize"));
  expect(widths).toEqual([320, 400, 640]);
  expect(heights).toEqual([160, 200, 320]);
  tick(16);
  tick(32);
  expect(context.setTransform.mock.calls).toEqual([[2, 0, 0, 2, 0, 0], [2, 0, 0, 2, 0, 0]]);
  await render(null);
  expect(media[2].removeEventListener).toHaveBeenCalledWith("change", expect.any(Function));
  expect(remove).toHaveBeenCalledWith("resize", expect.any(Function));
  expect(disconnect).toHaveBeenCalledTimes(2);
  expect(cancelAnimationFrame).toHaveBeenCalledWith(1);
  win.devicePixelRatio = 1;
  win.dispatchEvent(new Event("resize"));
  media[2].dispatchEvent(new Event("change"));
  notify();
  expect(matchMedia).toHaveBeenCalledTimes(3);
  tick(48);
  expect(context.setTransform).toHaveBeenCalledTimes(2);
  expect(widths).toHaveLength(3);
});
