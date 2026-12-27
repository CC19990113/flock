import { act, createRef, type ComponentProps, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { getMessages } from "../../../../src/i18n";
import { MemoryInspector } from "../../../../src/components/memory/MemoryInspector";
import { RAW_PREVIEW_CHARS } from "../../../../src/components/memory/inspectorDecoder";
import { raw, session, windowPage } from "./cases";

vi.mock("../../../../src/PreferencesContext", () => ({
  usePreferences: () => ({ t: getMessages("en"), resolvedLocale: "en" }),
}));
vi.mock("../../../../src/components/ui/Tooltip", () => ({
  UiTooltip: ({ children }: { children: ReactNode }) => children,
}));

// Node host for React DOM event delegation, focus, disabled controls and re-renders.
class Host extends EventTarget {
  readonly nodeType = 1;
  readonly ownerDocument = document;
  readonly attributes = new Map<string, string>();
  readonly children: Host[] = [];
  readonly style = {};
  textContent = "";
  scrollIntoView = vi.fn();

  constructor(readonly tagName: string) { super(); }
  get nodeName() { return this.tagName; }
  setAttribute(name: string, value: string) { this.attributes.set(name, String(value)); }
  getAttribute(name: string) { return this.attributes.get(name); }
  removeAttribute(name: string) { this.attributes.delete(name); }
  appendChild(child: Host) { this.insertBefore(child, null); }
  insertBefore(child: Host, before: Host | null) {
    if (this.children.includes(child)) this.removeChild(child);
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, child);
  }
  removeChild(child: Host) { this.children.splice(this.children.indexOf(child), 1); }
  focus() { Object.assign(document, { activeElement: this }); }
  all(): Host[] { return [this, ...this.children.flatMap(child => child.all())]; }
  text(): string { return this.textContent + this.children.map(child => child.text()).join(""); }
  has(name: string) { return this.getAttribute("class")?.split(" ").includes(name); }
  querySelector(selector: string) {
    return this.all().find(el => selector.split(".").slice(1).every(name => el.has(name)));
  }
  byClass(name: string) { return this.querySelector("." + name)!; }
  role(name: string) { return this.all().filter(el => el.getAttribute("role") === name); }
  get disabled() { return this.attributes.has("disabled"); }
}

let root: ReturnType<typeof createRoot>;
afterEach(async () => { await act(() => root.unmount()); });

const selected = {
  ...session, node: "hub-e", title: "Demo", rowKey: "demo", aroundSeq: 12,
  anchorStartSeq: 10, anchorEndSeq: 14,
};
const page = { ...windowPage, prevSeq: 7 };
const eventKey = "demo:10:1";
const open = { open: true, loading: false, error: null, event: raw.event };
const t = getMessages("en");
type Props = ComponentProps<typeof MemoryInspector>;

function setup() {
  const createElement = (name: string) => new Host(name.toUpperCase());
  const doc = Object.assign(new EventTarget(), {
    nodeType: 9, createElement,
    createElementNS: (_: string, name: string) => createElement(name),
    createTextNode: (text: string) => Object.assign(new Host("#text"), { textContent: text }),
    getElementById: (id: string) => host.all().find(el => el.getAttribute("id") === id),
  });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", { document: doc, HTMLIFrameElement: class {} });
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const host = createElement("div");
  root = createRoot(host as unknown as HTMLElement);
  const actions = {
    onTabChange: vi.fn(), onClose: vi.fn(), onRefetch: vi.fn(), onLoadEarlier: vi.fn(),
    onLoadMore: vi.fn(), onJumpToAnchor: vi.fn(), onToggleRawEvent: vi.fn(), onCopyText: vi.fn(),
    onTraceFile: vi.fn(), onSelectSessionById: vi.fn(), onShareMemory: vi.fn(),
  };
  const props: Props = {
    ...actions, online: true, selected, activeQuery: "", inspectorTab: "context", windowTurns: 4,
    budgetChars: 12000, inspectorFoldTools: true, inspectorLoading: false, inspectorLoadingMore: false,
    inspectorLoadingEarlier: false, inspectorError: null, inspectorData: page, expandedEvents: {},
    sessionFiles: null, sessionFilesLoading: false, sessionTrace: null, sessionTraceLoading: false,
    copiedKey: null, inspectorScrollRef: createRef(), sourceLabel: s => s, entryKindLabel: k => k,
  };
  const outer = vi.fn();
  const render = (changes: Partial<Props> = {}) => act(async () => root.render(
    <div onKeyDown={outer}><MemoryInspector {...props} {...changes} /></div>
  ));
  function dispatch(target: Host, key?: string, alreadyHandled = false) {
    const event = new Event(key ? "keydown" : "click", { bubbles: true, cancelable: true });
    if (alreadyHandled) event.preventDefault();
    Object.defineProperty(event, "target", { value: target });
    host.dispatchEvent(Object.assign(event, { key }));
    return event;
  }
  const click = (target: Host) => act(async () => { dispatch(target); });
  const label = (name: string) => host.all().find(el => el.getAttribute("aria-label") === name)!;
  const button = (name: string) => host.all().find(el => el.tagName === "BUTTON" && el.text() === name)!;
  const inClass = (name: string) => host.byClass(name).all().find(el => el.tagName === "BUTTON")!;
  return { ...actions, host, outer, render, click, dispatch, label, button, inClass };
}

it("recovers from malformed data and retries with a bounded request", async () => {
  const ui = setup();
  for (const inspectorData of [{ ...page, entries: [null] }, { ...page, window: null }, { ...page, entries: {} }]) {
    await ui.render({ inspectorData: inspectorData as unknown as typeof page, budgetChars: 0 });
    expect(ui.host.role("alert")[0].text()).toMatch(/Invalid session/);
    expect(ui.host.byClass("gm-send-header-btn").disabled).toBe(true);
    await ui.click(ui.button(t.app.retry));
    expect(ui.onRefetch).toHaveBeenLastCalledWith({ maxChars: 200000 });
  }
  await ui.render({ inspectorData: null, inspectorLoading: true });
  expect(ui.host.role("alert")).toHaveLength(0);
  await ui.render({ inspectorData: null });
  expect(ui.host.role("alert")[0].text()).toContain("Missing session");
  await ui.render({ inspectorData: null, inspectorError: "offline" });
  expect(ui.host.role("alert")[0].text()).toContain("offline");
  await ui.render();
  expect(ui.host.role("alert")).toHaveLength(0);
});

it("blocks every copy and share path during a stale session, anchor change or refetch", async () => {
  const ui = setup();
  const inspectorData = { ...page, entries: [{ ...page.entries[0], text: "```\nhello\n```" }, page.entries[1]] };
  const expandedEvents = { [eventKey]: open };
  for (const changes of [
    { selected: { ...selected, sessionId: "other" } }, { selected: { ...selected, node: "hub-w" } },
    { selected: { ...selected, aroundSeq: 14 } }, { inspectorLoading: true },
  ]) {
    await ui.render({ inspectorData, expandedEvents, ...changes });
    if (changes.inspectorLoading) {
      expect(ui.host.role("status").some(el => el.text().includes(t.sessiongraph.loadingWindow)
        && el.getAttribute("aria-live") === "polite")).toBe(true);
    } else {
      expect(ui.host.role("alert")[0].text()).toContain("mismatch");
    }
    for (const control of [ui.label(t.sessiongraph.copyMarkdownBtn), ui.label(t.sessiongraph.copyMsgTooltip),
      ui.label(t.sessiongraph.copySessionTooltip), ui.host.byClass("gm-send-header-btn"),
      ui.host.byClass("gm-md-code-copy"), ui.button(t.sessiongraph.copyRawBtn)]) {
      expect(control.disabled).toBe(true);
      await ui.click(control);
    }
  }
  expect(ui.onCopyText).not.toHaveBeenCalled();
  expect(ui.onShareMemory).not.toHaveBeenCalled();
  await ui.render();
  await ui.click(ui.label(t.sessiongraph.copyMarkdownBtn));
  await ui.click(ui.host.byClass("gm-send-header-btn"));
  expect(ui.onShareMemory.mock.calls[0][0].markdownText).toEqual(ui.onCopyText.mock.calls[0][1]);
  expect(ui.onCopyText.mock.calls[0][1]).toContain("running");
});

it("locks both pagers on synchronous reentry, pending promises and either parent loading flag", async () => {
  const ui = setup();
  const earlier = () => ui.inClass("gm-inspector-top-pager");
  const more = () => ui.inClass("gm-inspector-footer");
  await ui.render();
  vi.useFakeTimers({ toFake: ["setTimeout"] });
  try {
    await act(async () => {
      ui.dispatch(earlier());
      ui.dispatch(earlier());
      ui.dispatch(more());
      await Promise.resolve();
      ui.dispatch(more());
    });
    expect(ui.onLoadEarlier).toHaveBeenCalledOnce();
    expect(ui.onLoadMore).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(0);
  } finally {
    vi.useRealTimers();
  }
  let release!: () => void;
  ui.onLoadMore.mockReturnValueOnce(new Promise<void>(resolve => { release = resolve; }));
  await ui.click(more());
  await ui.click(earlier());
  expect(ui.onLoadMore).toHaveBeenCalledOnce();
  expect(ui.onLoadEarlier).toHaveBeenCalledOnce();
  release();
  for (const flag of ["inspectorLoadingEarlier", "inspectorLoadingMore"]) {
    await ui.render({ [flag]: true });
    expect(earlier().disabled && more().disabled).toBe(true);
    await ui.click(more());
    await ui.click(earlier());
  }
  expect(ui.onLoadEarlier).toHaveBeenCalledOnce();
  expect(ui.onLoadMore).toHaveBeenCalledOnce();
  await ui.render();
  await ui.click(earlier());
  expect(ui.onLoadEarlier).toHaveBeenCalledTimes(2);
});

it("never delegates a zero budget, even for a legacy zero selection or paging callback", async () => {
  const ui = setup();
  await ui.render({ budgetChars: 0 });
  expect(ui.button("200K").getAttribute("aria-pressed")).toBe("true");
  expect(ui.button("±4").getAttribute("aria-pressed")).toBe("true");
  expect(ui.host.role("status").some(el => el.text().includes("200K"))).toBe(true);
  for (const name of ["gm-inspector-top-pager", "gm-inspector-footer"]) {
    expect(ui.inClass(name).disabled).toBe(true);
    await ui.click(ui.inClass(name));
  }
  expect(ui.onLoadEarlier).not.toHaveBeenCalled();
  expect(ui.onLoadMore).not.toHaveBeenCalled();
  for (const name of ["8K", "12K", "24K", "200K", "±2"]) await ui.click(ui.button(name));
  const checkbox = ui.host.all().find(el => el.tagName === "INPUT")!;
  await ui.click(checkbox);
  expect(ui.onRefetch.mock.calls.map(([options]) => options.maxChars))
    .toEqual([8000, 12000, 24000, 200000, 200000, 200000]);
  expect(ui.onRefetch).toHaveBeenLastCalledWith({ foldTools: false, maxChars: 200000 });
  const sessionTrace = {
    operation: "trace" as const, kind: "session" as const, ancestors: [session],
    descendants: [{ session, descendants: [] }],
  };
  await ui.render({ inspectorTab: "lineage", sessionTrace, budgetChars: 0 });
  const links = ui.host.all().filter(el => el.has("gm-lineage-card"));
  expect(links).toHaveLength(2);
  for (const link of links) {
    expect(link.disabled).toBe(true);
    await ui.click(link);
  }
  expect(ui.onSelectSessionById).not.toHaveBeenCalled();
  await ui.render({ inspectorTab: "lineage", sessionTrace });
  await ui.click(ui.host.byClass("gm-lineage-card"));
  expect(ui.onSelectSessionById).toHaveBeenCalledOnce();
});

it("previews a bounded raw event, copies the full text and retries invalid events", async () => {
  const ui = setup();
  const full = "x".repeat(RAW_PREVIEW_CHARS) + "tail";
  const show = (event: typeof raw.event | null) => ui.render({ expandedEvents: { [eventKey]: { ...open, event } } });
  await show({ ...raw.event, data: full });
  expect(ui.host.byClass("gm-raw-pre").text()).toBe(full.slice(0, RAW_PREVIEW_CHARS));
  expect(ui.host.text()).toContain(String(full.length));
  await ui.click(ui.button(t.sessiongraph.copyRawBtn));
  expect(ui.onCopyText).toHaveBeenCalledWith("ev:" + eventKey, full);
  await ui.click(ui.button("Show full event"));
  expect(ui.host.byClass("gm-raw-pre").text()).toBe(full);
  await show({ ...raw.event, data: full + "new" });
  expect(ui.host.byClass("gm-raw-pre").text()).not.toContain("tail");
  await ui.click(ui.button("Show full event"));
  await ui.click(ui.button("Collapse"));
  expect(ui.host.byClass("gm-raw-pre").text()).not.toContain("tail");
  const cycle: unknown[] = [];
  cycle.push(cycle);
  for (const event of [null, { ...raw.event, seq: 40 }, { ...raw.event, data: cycle }]) {
    await show(event);
    expect(ui.host.role("alert")[0].text()).toMatch(/event|JSON/i);
    expect(ui.host.text()).not.toContain("[object Object]");
    expect(ui.button(t.sessiongraph.copyRawBtn)).toBeUndefined();
    await ui.click(ui.button(t.app.retry));
    expect(ui.onToggleRawEvent).toHaveBeenLastCalledWith(eventKey, 11, true);
  }
  await ui.render({ expandedEvents: { [eventKey]: { ...open, loading: true } } });
  expect(ui.host.role("status").some(el => el.text().includes(t.sessiongraph.loadingEvent))).toBe(true);
});

it("links tab panels, roves focus with wraparound and respects handled Escape", async () => {
  const ui = setup();
  await ui.render();
  const names = ["context", "files", "lineage"] as const;
  let active = 0;
  for (const [key, next] of [["ArrowLeft", 2], ["ArrowRight", 0], ["End", 2], ["Home", 0], ["ArrowRight", 1]] as const) {
    const tabs = ui.host.role("tab");
    expect(tabs.map(el => el.getAttribute("tabindex"))).toEqual(names.map((_, i) => i === active ? "0" : "-1"));
    for (const tab of tabs) {
      const panel = ui.host.role("tabpanel").find(el => el.getAttribute("id") === tab.getAttribute("aria-controls"))!;
      expect(panel.getAttribute("aria-labelledby")).toBe(tab.getAttribute("id"));
      expect(panel.attributes.has("hidden")).toBe(tab !== tabs[active]);
    }
    await act(() => { expect(ui.dispatch(tabs[active], key).defaultPrevented).toBe(true); });
    expect(document.activeElement).toBe(tabs[next]);
    expect(ui.onTabChange).toHaveBeenLastCalledWith(names[next]);
    active = next;
    await ui.render({ inspectorTab: names[next], sessionFilesLoading: true });
  }
  expect(ui.host.role("status")[0].text()).toContain(t.sessiongraph.filesLoading);
  await act(() => {
    expect(ui.dispatch(ui.label(t.sessiongraph.inspectorCloseBtn), "Escape").defaultPrevented).toBe(true);
    expect(ui.dispatch(ui.host.byClass("gm-inspector-scroll"), "Escape").defaultPrevented).toBe(true);
  });
  expect(ui.outer).not.toHaveBeenCalled();
  expect(ui.onClose).toHaveBeenCalledTimes(2);
  await act(() => { ui.dispatch(ui.host.role("tab")[1], "Escape", true); });
  expect(ui.onClose).toHaveBeenCalledTimes(2);
});

it("jumps without smooth scrolling for reduced motion", async () => {
  const ui = setup();
  await ui.render({ reducedMotion: true });
  await ui.click(ui.label(t.sessiongraph.jumpToAnchorBtn));
  expect(ui.host.byClass("anchored").scrollIntoView).toHaveBeenCalledWith({ behavior: "auto", block: "center" });
  expect(ui.onJumpToAnchor).not.toHaveBeenCalled();
  await ui.render();
  await ui.click(ui.label(t.sessiongraph.jumpToAnchorBtn));
  expect(ui.onJumpToAnchor).toHaveBeenCalledOnce();
});
