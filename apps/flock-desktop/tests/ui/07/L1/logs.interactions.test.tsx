import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, test, vi } from "vitest";
import { LogsPage, type LogsDataSource, type LogsPageProps } from "../../../../src/features/logs";
import { getMessages } from "../../../../src/i18n";
import { commandPage } from "../../shared/data";
import { logEntry } from "./cases";

vi.mock("../../../../src/PreferencesContext", () => ({
  usePreferences: () => ({ t: getMessages("en"), resolvedLocale: "en" }),
}));
vi.mock("sonner", () => ({ toast: { info: vi.fn(), error: vi.fn() } }));

const t = getMessages("en").logs;

// Vitest runs in Node. Supply only the host operations needed by React DOM.
// No layout engine: the tests check scroll offsets, Chrome checks actual geometry.
class Host extends EventTarget {
  readonly nodeType = 1;
  readonly ownerDocument = document;
  readonly attributes = new Map<string, string>();
  readonly children: Host[] = [];
  readonly style: Record<string, string> = {};
  readonly clientHeight = 427;
  private top = 0;
  textContent = "";

  constructor(readonly tagName: string) { super(); }
  setAttribute(name: string, value: string) { this.attributes.set(name, String(value)); }
  getAttribute(name: string) { return this.attributes.get(name); }
  removeAttribute(name: string) { this.attributes.delete(name); }
  appendChild(node: Host) { this.insertBefore(node, null); }
  removeChild(node: Host) { this.children.splice(this.children.indexOf(node), 1); }
  insertBefore(node: Host, before: Host | null) {
    if (this.children.includes(node)) this.removeChild(node);
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, node);
  }
  get options() { return this.children; }
  get scrollTop() { return this.top; }
  set scrollTop(top: number) {
    const height = parseFloat(this.children[0]?.style.height ?? "0") || 0;
    this.top = Math.max(0, Math.min(top, height - this.clientHeight));
  }
  scrollTo({ top }: { top: number }) {
    this.scrollTop = top;
    this.dispatchEvent(new Event("scroll"));
  }
  focus() { Object.assign(document, { activeElement: this }); }
  all(): Host[] { return [this, ...this.children.flatMap(child => child.all())]; }
  text(): string { return this.textContent + this.children.map(child => child.text()).join(""); }
}

let root: ReturnType<typeof createRoot>;
afterEach(async () => { await act(() => root.unmount()); });

function setup(total = 12) {
  const createElement = (name: string) => new Host(name.toUpperCase());
  const doc = Object.assign(new EventTarget(), {
    nodeType: 9, createElement,
    createElementNS: (_ns: string, name: string) => createElement(name),
    createTextNode: (text: string) => Object.assign(new Host("#text"), { textContent: text }),
  });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", Object.assign(new EventTarget(), {
    document: doc, HTMLIFrameElement: class {}, setTimeout, clearTimeout,
    requestAnimationFrame: (callback: () => void) => callback(),
  }));
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const container = createElement("div");
  root = createRoot(container as unknown as HTMLElement);
  const getCommandLogs = vi.fn<LogsDataSource["getCommandLogs"]>(async params => {
    const query = new URLSearchParams();
    if (params?.before_seq != null) query.set("before_seq", String(params.before_seq));
    return commandPage(query, total);
  });
  const dataSource = {
    getCommandLogs, clearCommandLogs: vi.fn(async () => ({ cleared: true })),
    getDaemonLogs: vi.fn(async () => ({ log_path: "demo", total_lines: 1, lines: ["INFO ready"] })),
  };
  const render = (props: Partial<LogsPageProps> = {}, key = 1) =>
    act(async () => root.render(<LogsPage key={key} online dataSource={dataSource} {...props} />));
  const button = (label: string) =>
    container.all().find(node => node.tagName === "BUTTON" && node.text() === label)!;
  const list = () => container.all().find(node => node.getAttribute("role") === "listbox")!;
  const ids = () => list().all().filter(node => node.getAttribute("role") === "option")
    .map(node => node.getAttribute("id"));
  const press = (target: Host, key?: string) => act(async () => {
    const event = new Event(key ? "keydown" : "click", { bubbles: true, cancelable: true });
    Object.defineProperty(event, "target", { value: target });
    container.dispatchEvent(Object.assign(event, { key }));
  });
  const oldest = async () => {
    await render();
    for (const count of [200, 400]) await press(button(`Load older (${count}/600)`));
    await press(list(), "End");
    expect(list().getAttribute("aria-activedescendant")).toBe("log-row-log-1");
    expect(ids()).toContain("log-row-log-1");
  };
  return { ...dataSource, render, button, list, ids, press, oldest };
}

test("a remount treats the previous WS clear as history and accepts a fresh read and pushes", async () => {
  const { render, getCommandLogs, ids, button } = setup();
  await render();
  expect(ids()).toContain("log-row-log-12");
  await render({ clearSignal: 1 });
  expect(ids()).toEqual([]);
  getCommandLogs.mockResolvedValueOnce({ ...commandPage(new URLSearchParams(), 1), entries: [logEntry(51)] });
  await render({ clearSignal: 1 }, 2);
  expect(getCommandLogs).toHaveBeenCalledTimes(2);
  expect(ids()).toEqual(["log-row-log-51"]);
  expect(button(t.refresh).attributes.has("disabled")).toBe(false);
  await render({ clearSignal: 1, liveEntry: logEntry(52) }, 2);
  expect(ids()).toEqual(["log-row-log-52", "log-row-log-51"]);
});

test("a clear retires an outstanding read; zero on later frames is not another clear", async () => {
  const { render, getCommandLogs, ids, button, press } = setup();
  let finish!: () => void;
  getCommandLogs.mockReturnValueOnce(new Promise(resolve => {
    finish = () => resolve(commandPage(new URLSearchParams(), 12));
  }));
  await render();
  expect(button(t.refresh).attributes.has("disabled")).toBe(true);
  await render({ clearSignal: 1 });
  expect(button(t.refresh).attributes.has("disabled")).toBe(false);
  await act(async () => finish());
  expect(ids()).toEqual([]);
  getCommandLogs.mockResolvedValueOnce({ ...commandPage(new URLSearchParams(), 1), entries: [logEntry(50)] });
  await press(button(t.refresh));
  for (let seq = 51; seq <= 56; seq++) await render({ clearSignal: 0, liveEntry: logEntry(seq) });
  expect(ids()).toEqual([56, 55, 54, 53, 52, 51, 50].map(seq => "log-row-log-" + seq));
  await render({ clearSignal: 2 });
  expect(ids()).toEqual([]);
});

test("one confirmed local clear blocks a delayed older page and permits a new live row", async () => {
  const { render, clearCommandLogs, getCommandLogs, ids, button, press } = setup(600);
  await render();
  let finish!: () => void;
  getCommandLogs.mockReturnValueOnce(new Promise(resolve => {
    finish = () => resolve(commandPage(new URLSearchParams("before_seq=401"), 600));
  }));
  await press(button("Load older (200/600)"));
  await press(button(t.clearLogs));
  getCommandLogs.mockResolvedValueOnce(commandPage(new URLSearchParams(), 0));
  await press(button(t.confirmClearYes));
  expect(clearCommandLogs).toHaveBeenCalledTimes(1);
  expect(getCommandLogs).toHaveBeenCalledTimes(3);
  await act(async () => finish());
  expect(ids()).toEqual([]);
  await render({ liveEntry: logEntry(601) });
  expect(ids()).toEqual(["log-row-log-601"]);
});

test("source and outcome intersect in both the request and the visible selection", async () => {
  const { render, getCommandLogs, ids, button, press, list } = setup(4);
  const response = commandPage(new URLSearchParams(), 4);
  response.entries = response.entries.map(row => ({
    ...row, source: row.seq > 2 ? "mcp" : "cli", ok: row.seq % 2 === 0,
  }));
  // An unfiltered snapshot also exercises the local filter applied to live entries.
  getCommandLogs.mockResolvedValue(response);
  await render();
  await press(button(t.filterCli));
  expect(ids()).toEqual(["log-row-log-2", "log-row-log-1"]);
  await press(button(t.filterFailed));
  expect(getCommandLogs).toHaveBeenLastCalledWith(expect.objectContaining({ source: "cli", ok: false }));
  expect(ids()).toEqual(["log-row-log-1"]);
  expect(list().getAttribute("aria-activedescendant")).toBe("log-row-log-1");
  for (const label of [t.filterCli, t.filterFailed]) expect(button(label).getAttribute("aria-pressed")).toBe("true");
  await press(button(t.filterMcp));
  expect(ids()).toEqual(["log-row-log-3"]);
  await press(button(t.filterFailed));
  expect(ids()).toEqual(["log-row-log-4", "log-row-log-3"]);
  await press(button(t.filterAll));
  expect(ids()).toHaveLength(4);
  await press(button(t.filterFailed));
  await press(button(t.filterCli));
  expect(ids()).toEqual(["log-row-log-1"]);
  await render({ liveEntry: logEntry(1, { ok: true }) });
  expect(ids()).toEqual([]);
  expect(list().getAttribute("aria-activedescendant")).toBeUndefined();
});

test("paging, refresh and reconnect retain the same source and result", async () => {
  const { render, button, getCommandLogs, ids, press } = setup(600);
  await render();
  await press(button(t.filterOk));
  await press(button(t.filterCli));
  await press(button("Load older (200/600)"));
  expect(getCommandLogs).toHaveBeenLastCalledWith(expect.objectContaining({
    source: "cli", ok: true, before_seq: 401, limit: 200,
  }));
  await press(button(t.refresh));
  expect(getCommandLogs).toHaveBeenLastCalledWith(expect.objectContaining({
    source: "cli", ok: true, before_seq: undefined,
  }));
  await render({ online: false });
  await press(button(t.filterFailed));
  expect(ids()).toEqual([]);
  expect(getCommandLogs).toHaveBeenCalledTimes(5);
  await render();
  expect(getCommandLogs).toHaveBeenLastCalledWith(expect.objectContaining({ source: "cli", ok: false }));
  expect(ids()).toEqual([]);
});

test("prepending above 600 rows compensates the viewport once per distinct new row", async () => {
  const { render, oldest, list, getCommandLogs } = setup(600);
  await oldest();
  const before = list().scrollTop;
  expect(before).toBe(45179);
  await render({ liveEntry: logEntry(601) });
  expect(list().scrollTop).toBe(before + 76);
  await render({ liveEntry: logEntry(601, { output: "updated" }) });
  expect(list().scrollTop).toBe(before + 76);
  expect(list().getAttribute("aria-activedescendant")).toBe("log-row-log-1");
  // A wheel/scroll action can land just before the browser sends its scroll event.
  list().scrollTop = 12345;
  await render({ liveEntry: logEntry(602) });
  expect(list().scrollTop).toBe(12345 + 76);
  expect(getCommandLogs).toHaveBeenCalledTimes(3);
});

test("keyboard daemon round trip retains all pages, the reading row and tab focus", async () => {
  const { oldest, list, ids, button, press, getCommandLogs } = setup(600);
  await oldest();
  const before = list().scrollTop;
  await press(button(t.tabCommands), "ArrowRight");
  expect(document.activeElement).toBe(button(t.tabDaemon));
  await press(button(t.tabDaemon), "ArrowLeft");
  expect(document.activeElement).toBe(button(t.tabCommands));
  expect(list().getAttribute("aria-activedescendant")).toBe("log-row-log-1");
  expect(ids()).toContain("log-row-log-1");
  expect(list().scrollTop).toBe(before);
  expect(getCommandLogs).toHaveBeenCalledTimes(3);
});

test("an offscreen selection does not steal the reading anchor during a tab change", async () => {
  const { oldest, list, ids, render, button, press } = setup(600);
  await oldest();
  const top = 279 * 76 + 17;
  await act(() => list().scrollTo({ top }));
  const windowBefore = ids();
  expect(windowBefore).not.toContain("log-row-log-1");
  await press(button(t.tabDaemon));
  await render({ liveEntry: logEntry(601) });
  await render({ liveEntry: logEntry(602) });
  await press(button(t.tabCommands));
  expect(list().scrollTop).toBe(top + 2 * 76);
  expect(list().getAttribute("aria-activedescendant")).toBe("log-row-log-1");
  expect(ids()).toEqual(windowBefore);
});

test("timeline keeps command selection and old pages when switching views", async () => {
  const { api } = await import("../../../../src/api");
  const { oldest, button, press, list, getCommandLogs } = setup(600);
  const entry = {
    seq: 6, id: "exit", timestamp_ms: 100, source: "process", component: "module",
    level: "ERROR", pid: 123, message: "child exited", exit_code: 7, error: null, correlation: null,
  };
  const read = vi.spyOn(api, "getTimeline").mockResolvedValue({
    cursor: 6, generation: 1, has_more: false, entries: [entry],
  });
  await oldest();
  const before = list().scrollTop;
  await press(button("Timeline"));
  expect(read).toHaveBeenCalledTimes(1);
  expect(list().text()).toContain("child exited");
  await press(button(t.tabCommands));
  expect(list().getAttribute("aria-activedescendant")).toBe("log-row-log-1");
  expect(list().scrollTop).toBe(before);
  expect(getCommandLogs).toHaveBeenCalledTimes(3);
});
