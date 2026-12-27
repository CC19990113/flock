import { act } from "react";
import type { Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  MemoryVaultPanel,
  type MemoryVaultPanelProps,
  type MemoryVaultNote,
  type MemoryVaultSnapshot,
} from "../../../../src/components/memory/MemoryVaultPanel";

const url = "/api/v1/sessiongraph/vault";
const sample: MemoryVaultNote = {
  id: "reading list", scope: "global", type: "reference", title: "Reading list",
  content: "sample note content", tags: ["books"], etag: "first", staleness_days: 30, draft: true,
};
function snapshot(fields: Partial<MemoryVaultSnapshot> = {}): MemoryVaultSnapshot {
  return {
    notes: [sample], total: fields.notes?.length ?? 1, etag: "initial",
    indexLines: 40, indexBytes: 2500, memory_md: "# Index", warnings: [],
    stale: false, staleness_days: 30, ...fields,
  };
}

// Same Node-only approach as the logs interaction suite. Drive React DOM's
// delegated events and effects without a browser, timers or a network.
class Host extends EventTarget {
  readonly ownerDocument = document;
  readonly nodeType: number;
  readonly children: Host[] = [];
  readonly attrs = new Map<string, string>();
  readonly style = {};
  nodeValue = "";
  value = "";
  checked = false;
  type = "text";
  selected = false;

  constructor(readonly tagName: string) {
    super();
    this.nodeType = tagName === "#text" ? 3 : 1;
  }
  get nodeName() { return this.tagName; }
  get textContent(): string { return this.nodeValue + this.children.map(n => n.textContent).join(""); }
  set textContent(value: string) { this.nodeValue = value; this.children.length = 0; }
  // React initializes a newly mounted textarea via its default text.
  set defaultValue(value: string) { if (this.tagName === "TEXTAREA") this.textContent = value; }
  get defaultValue() { return this.textContent; }
  get options() { return this.children; }
  setAttribute(name: string, value: string) { this.attrs.set(name, String(value)); }
  getAttribute(name: string) { return this.attrs.get(name); }
  removeAttribute(name: string) { this.attrs.delete(name); }
  appendChild(node: Host) { this.insertBefore(node, null); }
  removeChild(node: Host) { this.children.splice(this.children.indexOf(node), 1); }
  insertBefore(node: Host, before: Host | null) {
    if (this.children.includes(node)) this.removeChild(node);
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, node);
  }
  focus() { Object.assign(document, { activeElement: this }); }
  all(): Host[] { return [this, ...this.children.flatMap(n => n.all())]; }
}

let root: Root | undefined;
async function unmount() {
  await act(() => root?.unmount());
  root = undefined;
}
afterEach(unmount);

type Client = NonNullable<MemoryVaultPanelProps["client"]>;
function mockClient(data = snapshot()) {
  return vi.fn<Client>(async () => Response.json(data));
}

async function mount(client = mockClient(), props: MemoryVaultPanelProps = {}) {
  const createElement = (tag: string) => new Host(tag.toUpperCase());
  const doc = Object.assign(new EventTarget(), {
    nodeType: 9, createElement, oninput: null,
    createElementNS: (_ns: string, tag: string) => createElement(tag),
    createTextNode: (text: string) => Object.assign(new Host("#text"), { nodeValue: text }),
    getElementById: (id: string) => container.all().find(n => n.attrs.get("id") === id),
  });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", Object.assign(new EventTarget(), {
    document: doc, HTMLIFrameElement: class {}, location: { protocol: "http:" }, setTimeout, clearTimeout,
  }));
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const container = createElement("div");
  const { createRoot } = await import("react-dom/client");
  root = createRoot(container as unknown as HTMLElement);
  await act(async () => root!.render(<MemoryVaultPanel client={client} {...props} />));

  const nodes = (tag: string) => container.all().filter(n => n.tagName === tag.toUpperCase());
  const role = (name: string) => container.all().filter(n => n.attrs.get("role") === name);
  const button = (text: string) => nodes("button").find(n => n.textContent === text)!;
  const field = (label: string) => {
    const target = nodes("label").find(n => n.textContent === label)!;
    return doc.getElementById(target.attrs.get("for")!)!;
  };
  const fire = (target: Host, name: string, key?: string) => act(async () => {
    expect(target.attrs.has("disabled")).toBe(false);
    const event = new Event(name, { bubbles: true, cancelable: true });
    Object.defineProperty(event, "target", { value: target });
    container.dispatchEvent(Object.assign(event, { key }));
  });
  const click = (text: string) => fire(button(text), "click");
  const change = (label: string, value: string) => {
    const input = field(label);
    input.value = value;
    return fire(input, input.tagName === "SELECT" ? "change" : "input");
  };
  const submit = () => fire(nodes("form")[0], "submit");
  const tab = (list: number, text: string) => role("tablist")[list].children.find(n => n.textContent === text)!;
  const select = (list: number, text: string) => fire(tab(list, text), "click");
  return { client, nodes, role, button, field, fire, click, change, submit, tab, select,
    text: () => container.textContent };
}

describe("Memory vault", () => {
  it("renders both hub and panel note shapes as plain text and shows the collapsible index and warnings", async () => {
    const ui = await mount(mockClient(snapshot({
      notes: [sample, { key: "intro", scope: "shared", kind: "user", body: "<strong>plain</strong>", title: "Intro" }],
      warnings: ["Review the index"], memory_md: "<em>Index</em>",
    })));
    expect(ui.text()).toContain("sample note content");
    expect(ui.nodes("details")[0].attrs.has("open")).toBe(false);
    expect(ui.nodes("summary")[0].textContent).toContain("MEMORY.md");
    expect(ui.nodes("details")[0].textContent).toContain("<em>Index</em>");
    expect(ui.role("status")[0].textContent).toContain("Review the index");
    await ui.fire(ui.nodes("button").find(n => n.textContent.startsWith("Intro"))!, "click");
    expect(ui.nodes("pre").at(-1)?.textContent).toBe("<strong>plain</strong>");
    expect(ui.nodes("strong").some(n => n.textContent === "plain")).toBe(false);
    expect(ui.text()).not.toContain("sample note content");
  });

  it("edits the hub note, preserves metadata and refreshes the snapshot after saving", async () => {
    const ui = await mount();
    await ui.click("Edit");
    await ui.change("Title", "Book list");
    await ui.change("Markdown body", "Revised reading list");
    const saved = { ...sample, content: "Revised reading list", title: "Book list" };
    ui.client.mockResolvedValueOnce(Response.json(saved)).mockResolvedValueOnce(Response.json(snapshot({ notes: [saved] })));
    await ui.submit();
    expect(ui.client).toHaveBeenCalledTimes(3);
    const [path, init] = ui.client.mock.calls[1];
    expect([path, init.method, new Headers(init.headers).get("If-Match")]).toEqual([url, "POST", '"first"']);
    expect(JSON.parse(String(init.body))).toEqual({
      id: sample.id, type: "reference", scope: "global", title: "Book list", content: "Revised reading list",
      tags: ["books"], draft: true, staleness_days: 30,
    });
    expect(ui.nodes("form")).toHaveLength(0);
    expect(ui.text()).toContain("Revised reading list");
    expect(ui.text()).toContain("Note saved");
  });
});

const scopeNames = ["All", "Global", "Workspace", "Agent", "Shared"] as const;
const kindNames = ["All", "User", "Feedback", "Project", "Reference"] as const;
describe("Vault filters and index", () => {
  it.each(scopeNames)("intersects %s scope with every kind and omits all from the query", async scope => {
    const notes = scopeNames.slice(1).flatMap(s => kindNames.slice(1).map(k => ({
      id: s + k, scope: s.toLowerCase(), kind: k.toLowerCase(), title: s + k, body: "sample note content",
    } as MemoryVaultNote)));
    const ui = await mount(mockClient(snapshot({ notes })));
    expect(ui.role("tablist")).toHaveLength(2);
    expect(ui.role("tab")).toHaveLength(10);
    await ui.select(0, scope);
    for (const kind of [...kindNames, "All"]) {
      await ui.select(1, kind);
      const expected = notes.filter(n => (scope === "All" || n.scope === scope.toLowerCase())
        && (kind === "All" || n.kind === kind.toLowerCase()));
      expect(ui.nodes("button").filter(n => n.attrs.has("aria-pressed")).map(n => n.children[0].textContent))
        .toEqual(expected.map(n => n.title));
      const query = new URLSearchParams(ui.client.mock.calls.at(-1)![0].slice(url.length));
      expect(query.get("scope")).toBe(scope === "All" ? null : scope.toLowerCase());
      expect(query.get("kind")).toBe(kind === "All" ? null : kind.toLowerCase());
      expect(ui.tab(0, scope).attrs.get("aria-selected")).toBe("true");
      expect(ui.tab(1, kind).attrs.get("aria-selected")).toBe("true");
    }
  });

  it("supports tab key navigation, empty results, and a Chinese panel", async () => {
    const ui = await mount(mockClient(), { lang: "zh" });
    await ui.fire(ui.tab(0, "全部"), "keydown", "ArrowLeft");
    expect(document.activeElement).toBe(ui.tab(0, "共享"));
    expect(ui.tab(0, "共享").attrs.get("tabindex")).toBe("0");
    expect(ui.role("status")[0].textContent).toContain("没有符合筛选条件");
    expect(ui.text()).not.toContain("sample note content");
    await ui.fire(ui.tab(0, "共享"), "keydown", "Home");
    expect(ui.text()).toContain("sample note content");
    expect(ui.button("新建笔记")).toBeDefined();
  });

  it.each([
    [159, 19999, "ok", "ok"],
    [160, 0, "warn", "ok"],
    [0, 20000, "ok", "warn"],
    [199, 24999, "warn", "warn"],
    [200, 0, "danger", "ok"],
    [0, 25000, "ok", "danger"],
    [213, 25600, "danger", "danger"],
  ] as const)("measures %i lines and %i UTF-8 bytes independently", async (indexLines, indexBytes, lines, bytes) => {
    const ui = await mount(mockClient(snapshot({ indexLines, indexBytes })));
    const bars = ui.role("progressbar");
    expect(bars).toHaveLength(2);
    for (const [i, value, max, tone] of [[0, indexLines, 200, lines], [1, indexBytes, 25000, bytes]] as const) {
      expect(bars[i].attrs.get("aria-valuemin")).toBe("0");
      expect(bars[i].attrs.get("aria-valuemax")).toBe(String(max));
      expect(bars[i].attrs.get("aria-valuenow")).toBe(String(Math.min(max, value)));
      expect(bars[i].attrs.get("aria-valuetext")).toContain(`${value} / ${max}`);
      expect(bars[i].children[0].attrs.get("class")).toBe("gm-budget-fill " + tone);
    }
    expect(ui.text()).toContain("25 KB");
    expect(ui.role("status")).toHaveLength([lines, bytes].filter(t => t === "warn").length);
    expect(ui.role("alert")).toHaveLength([lines, bytes].filter(t => t === "danger").length);
    for (const warning of ui.role("status")) expect(warning.textContent).toContain("80%");
    for (const alert of ui.role("alert")) expect(alert.textContent).toContain("Limit reached");
  });

  it("distinguishes stale notes and a stale snapshot from positive review thresholds", async () => {
    const ui = await mount(mockClient(snapshot({
      stale: true, staleness_days: 12, notes: [sample, { ...sample, id: "older", stale: true, staleness_days: 8 }],
    })));
    expect(ui.text()).toContain("Stale · Review after 12 days");
    expect(ui.text()).toContain("Stale · Review after 8 days");
    expect(ui.text()).toContain("Review after 30 days");
    expect(ui.text()).not.toContain("Stale · Review after 30 days");
  });
});

describe("Vault writes", () => {
  it.each(["Workspace", "Agent"])("creates a named %s note and handles the wrapped response", async scope => {
    const ui = await mount(mockClient(snapshot({ notes: [] })));
    await ui.click("New note");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.change("Scope", scope.toLowerCase());
    await ui.change("Kind", "feedback");
    await ui.change("Title", "Notes");
    await ui.change("Markdown body", "sample note content");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.change(scope + " name", "Examples");
    expect(ui.button("Save").attrs.has("disabled")).toBe(false);
    const fields = {
      title: "Notes", content: "sample note content", type: "feedback", scope: scope.toLowerCase(),
      [scope.toLowerCase()]: "Examples",
    };
    const note = { ...fields, id: "created" } as MemoryVaultNote;
    ui.client.mockResolvedValueOnce(Response.json({
      note, etag: "new", indexLines: 2, indexBytes: 20, memory_md: "# Notes", warnings: ["Review title"],
    })).mockResolvedValueOnce(Response.json(snapshot({ notes: [note], memory_md: "# Notes" })));
    await ui.submit();
    const [path, init] = ui.client.mock.calls[1];
    expect([path, init.method]).toEqual([url, "POST"]);
    expect(JSON.parse(String(init.body))).toEqual(fields);
    expect(new Headers(init.headers).has("If-Match")).toBe(false);
    expect(ui.text()).toContain("# Notes");
    expect(ui.text()).toContain("Review title");
    expect(ui.text()).toContain("sample note content");
  });

  it("requires confirmation, encodes the ID and falls back to the snapshot ETag on delete", async () => {
    const ui = await mount(mockClient(snapshot({ notes: [{ ...sample, etag: undefined }] })));
    await ui.click("Delete");
    expect(ui.text()).toContain("Other notes and sessions will be kept");
    await ui.click("Cancel");
    expect(ui.client).toHaveBeenCalledTimes(1);
    await ui.click("Delete");
    ui.client.mockResolvedValueOnce(new Response(null, { status: 204 }))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [] })));
    await ui.click("Confirm delete");
    const [path, init] = ui.client.mock.calls[1];
    expect([path, init.method, new Headers(init.headers).get("If-Match")])
      .toEqual([url + "/reading%20list", "DELETE", '"initial"']);
    expect(ui.text()).toContain("Note deleted");
    expect(ui.text()).toContain("No notes match");
  });

  it("requires fresh confirmation after resolving a deletion conflict", async () => {
    const ui = await mount();
    await ui.click("Delete");
    ui.client.mockResolvedValueOnce(Response.json({ error: "Note changed" }, { status: 412 }))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [{ ...sample, content: "New version", etag: "second" }] })));
    await ui.click("Confirm delete");
    expect(ui.button("Confirm delete").attrs.has("disabled")).toBe(true);
    await ui.click("Reload latest version");
    expect(ui.text()).toContain("New version");
    expect(ui.button("Confirm delete")).toBeUndefined();
    expect(ui.button("Delete")).toBeDefined();
    expect(ui.client.mock.calls.filter(([, init]) => init.method === "DELETE")).toHaveLength(1);
  });

  it.each([409, 412])("keeps drafts on HTTP %i and explicitly rebases a retry on the latest note", async status => {
    const ui = await mount();
    await ui.click("Edit");
    await ui.change("Markdown body", "My draft");
    ui.client.mockResolvedValueOnce(Response.json({ error: "Concurrent edit" }, { status }));
    await ui.submit();
    expect(ui.role("alert")[0].textContent).toContain("Version conflict");
    expect(ui.field("Markdown body").value).toBe("My draft");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    const latest = { ...sample, content: "New version", etag: "second", tags: ["books", "recent"] };
    ui.client.mockResolvedValueOnce(Response.json(snapshot({ notes: [latest] })));
    await ui.click("Reload latest version");
    expect(ui.text()).toContain("New version");
    expect(ui.field("Markdown body").value).toBe("My draft");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.click("Keep draft and continue editing");
    ui.client.mockResolvedValueOnce(Response.json({ ...latest, content: "My draft" }));
    await ui.submit();
    const [, init] = ui.client.mock.calls[3];
    expect(new Headers(init.headers).get("If-Match")).toBe('"second"');
    expect(JSON.parse(String(init.body))).toMatchObject({ content: "My draft", tags: latest.tags });
    expect(ui.text()).toContain("Note saved");
  });

  it("shows the 422 reason without losing a new note or preventing correction", async () => {
    const ui = await mount();
    await ui.click("New note");
    await ui.change("Title", "Planning");
    await ui.change("Markdown body", "sample note content");
    ui.client.mockResolvedValueOnce(Response.json({ error: "Title needs a date" }, { status: 422 }));
    await ui.submit();
    expect(ui.role("alert")[0].textContent).toContain("Write rejected (422) Title needs a date");
    expect(ui.field("Title").value).toBe("Planning");
    expect(ui.field("Markdown body").value).toBe("sample note content");
    expect(ui.button("Save").attrs.has("disabled")).toBe(false);
    await ui.change("Title", "Planning for Monday");
    ui.client.mockResolvedValueOnce(Response.json(sample));
    await ui.submit();
    expect(ui.text()).toContain("Note saved");
  });
});

function deferredResponse() {
  let finish!: (data: unknown) => void;
  const promise = new Promise<Response>(resolve => { finish = data => resolve(Response.json(data)); });
  return { promise, finish };
}

describe("Consolidation and connectivity", () => {
  it.each([true, false])("verifies scoped previews before enabling a filtered write (supported=%s)", async supported => {
    const ui = await mount();
    await ui.select(0, "Global");
    await ui.select(1, "Reference");
    const filter = ui.field("Use current filters");
    filter.checked = true;
    await ui.fire(filter, "click");
    const dry = ui.field("Dry run");
    expect(dry.attrs.has("disabled")).toBe(true);
    ui.client.mockResolvedValueOnce(Response.json({ dry_run: true, scanned: supported ? 1 : 2 }))
      .mockResolvedValueOnce(Response.json(snapshot({ total: 2 })));
    await ui.click("Preview consolidation");
    const body = { scope: "global", kind: "reference", dry_run: true };
    expect(JSON.parse(String(ui.client.mock.calls[3][1].body))).toEqual(body);
    expect(dry.attrs.has("disabled")).toBe(!supported);
    if (!supported) {
      expect(ui.text()).toContain("Could not verify the filtered preview");
      expect(ui.client.mock.calls.filter(([, init]) => init.method === "POST")).toHaveLength(1);
      return;
    }
    dry.checked = false;
    await ui.fire(dry, "click");
    ui.client.mockResolvedValueOnce(Response.json({ dry_run: false, scanned: 1 }));
    await ui.click("Apply consolidation");
    expect(JSON.parse(String(ui.client.mock.calls[5][1].body))).toEqual({ ...body, dry_run: false });
  });

  it("previews by default, distinguishes actual consolidation and only reloads after applying", async () => {
    const ui = await mount();
    await ui.select(0, "Global");
    const dryRun = ui.field("Dry run");
    expect(dryRun.checked).toBe(true);
    expect(ui.text()).toContain("entire vault");
    const report = { scanned: 7, duplicates: 3, merged: 3, removed: 3, warnings: ["Review similar topics"] };
    ui.client.mockResolvedValueOnce(Response.json({ ...report, dry_run: true }));
    await ui.click("Preview consolidation");
    expect(ui.client).toHaveBeenCalledTimes(3);
    const [path, init] = ui.client.mock.calls[2];
    expect([path, init.method]).toEqual([url + "/consolidate", "POST"]);
    expect(JSON.parse(String(init.body))).toEqual({ dry_run: true });
    expect(ui.text()).toContain("No changes written");
    expect(ui.text()).toContain("Scanned 7 · Duplicates 3 · Merged 3 · Removed 3");
    expect(ui.text()).toContain("Review similar topics");
    dryRun.checked = false;
    await ui.fire(dryRun, "click");
    ui.client.mockResolvedValueOnce(Response.json({ ...report, dry_run: false, summary: "Combined three notes" }))
      .mockResolvedValueOnce(Response.json(snapshot({ memory_md: "New index" })));
    await ui.click("Apply consolidation");
    expect(ui.client).toHaveBeenCalledTimes(5);
    expect(JSON.parse(String(ui.client.mock.calls[3][1].body))).toEqual({ dry_run: false });
    expect(ui.client.mock.calls[4][0]).toBe(url + "?scope=global");
    expect(ui.text()).toContain("Consolidation applied");
    expect(ui.text()).toContain("Combined three notes");
    expect(ui.text()).not.toContain("No changes written");
    expect(ui.text()).toContain("New index");
    expect(ui.field("Dry run").checked).toBe(true);
  });

  it.each(["404", "503", "504", "offline"])("degrades default fetch to read-only recall on %s, then retries", async problem => {
    const client = mockClient();
    if (problem !== "offline") client.mockResolvedValueOnce(new Response("Unavailable", { status: Number(problem) }));
    else client.mockRejectedValueOnce(new TypeError("Network unavailable"));
    vi.stubGlobal("fetch", client);
    const cards = [{ title: "Meeting", digest: "Check agenda" }];
    const ui = await mount(client, {
      client: undefined, ...(problem === "404" ? { fallbackCards: cards } : { recallCards: cards }),
    });
    expect(ui.role("alert")[0].textContent).toContain(problem === "offline" ? "Offline" : `unavailable (${problem})`);
    expect(ui.text()).toContain("Recall cards (read-only)");
    expect(ui.text()).toContain("Meeting");
    expect(ui.text()).toContain("Check agenda");
    expect(ui.nodes("button").map(n => n.textContent)).toEqual(["Retry connection"]);
    expect(ui.nodes("form")).toHaveLength(0);
    await ui.click("Retry connection");
    expect(client).toHaveBeenCalledTimes(2);
    expect(ui.text()).toContain("sample note content");
    expect(ui.text()).not.toContain("Check agenda");
    expect(ui.button("Edit")).toBeDefined();
  });

  it("restores a draft after losing the connection during a save", async () => {
    const ui = await mount();
    await ui.click("Edit");
    await ui.change("Markdown body", "Draft written offline");
    ui.client.mockRejectedValueOnce(new TypeError("Network unavailable"));
    await ui.submit();
    expect(ui.text()).toContain("Draft preserved");
    expect(ui.text()).toContain("No recall cards available");
    await ui.click("Retry connection");
    expect(ui.field("Markdown body").value).toBe("Draft written offline");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.click("Discard draft");
    expect(ui.nodes("pre").at(-1)?.textContent).toBe("sample note content");
  });

  it("never silently saves over a missing note after a conflict", async () => {
    const ui = await mount();
    await ui.click("Edit");
    await ui.change("Markdown body", "Notes to keep");
    ui.client.mockResolvedValueOnce(new Response("Changed", { status: 412 }))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [] })));
    await ui.submit();
    await ui.click("Reload latest version");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.click("Use draft as new note");
    ui.client.mockResolvedValueOnce(Response.json(sample));
    await ui.submit();
    const init = ui.client.mock.calls[3][1];
    expect(JSON.parse(String(init.body))).not.toHaveProperty("id");
    expect(JSON.parse(String(init.body)).content).toBe("Notes to keep");
    expect(new Headers(init.headers).has("If-Match")).toBe(false);
  });
});

describe("Vault request lifetime", () => {
  it("aborts stale reads on filter changes and ignores a late response even if the client ignores abort", async () => {
    const old = deferredResponse();
    const client = mockClient().mockReturnValueOnce(old.promise);
    const ui = await mount(client);
    expect(ui.role("tabpanel")[0].attrs.get("aria-busy")).toBe("true");
    const signal = client.mock.calls[0][1].signal!;
    expect(signal.aborted).toBe(false);
    await ui.select(0, "Global");
    expect(signal.aborted).toBe(true);
    expect(ui.text()).toContain("sample note content");
    await act(async () => old.finish(snapshot({ notes: [], memory_md: "Outdated index" })));
    expect(ui.text()).not.toContain("Outdated index");
    expect(ui.text()).toContain("sample note content");
    expect(ui.role("tabpanel")[0].attrs.get("aria-busy")).toBe("false");
  });

  it("aborts pending reads on unmount", async () => {
    const old = deferredResponse();
    const ui = await mount(mockClient().mockReturnValueOnce(old.promise));
    const signal = ui.client.mock.calls[0][1].signal!;
    await unmount();
    expect(signal.aborted).toBe(true);
    await act(async () => old.finish(snapshot()));
    expect(ui.client).toHaveBeenCalledTimes(1);
  });

  it("blocks double submissions and aborts an in-flight save without scheduling another read", async () => {
    const ui = await mount();
    await ui.click("Edit");
    const save = deferredResponse();
    ui.client.mockReturnValueOnce(save.promise);
    await ui.submit();
    expect(ui.button("Saving…").attrs.has("disabled")).toBe(true);
    expect(ui.field("Markdown body").attrs.has("disabled")).toBe(true);
    await ui.submit();
    expect(ui.client).toHaveBeenCalledTimes(2);
    const signal = ui.client.mock.calls[1][1].signal!;
    await unmount();
    expect(signal.aborted).toBe(true);
    await act(async () => save.finish(sample));
    expect(ui.client).toHaveBeenCalledTimes(2);
  });
});

describe("Vault note compatibility", () => {
  it("lets readers select summary-only notes without an ID but never targets them for writes", async () => {
    const ui = await mount(mockClient(snapshot({ notes: [
      { scope: "shared", kind: "user", title: "First", summary: "First summary" },
      { scope: "shared", kind: "user", title: "Second", summary: "Second summary" },
    ] })));
    expect(ui.nodes("pre").at(-1)?.textContent).toBe("First summary");
    await ui.fire(ui.nodes("button").find(n => n.textContent.startsWith("Second"))!, "click");
    expect(ui.nodes("pre").at(-1)?.textContent).toBe("Second summary");
    expect(ui.button("Edit").attrs.has("disabled")).toBe(true);
    expect(ui.button("Delete").attrs.has("disabled")).toBe(true);
  });

  it("retains the workspace of an agent note and the quoted ETag during an edit", async () => {
    const agent: MemoryVaultNote = {
      scope: "agent", key: "reading", kind: "project", title: "Reading", body: "sample note content",
      agent: "Reader", workspace: "Library", etag: '"third"',
    };
    const ui = await mount(mockClient(snapshot({ notes: [agent] })));
    await ui.click("Edit");
    await ui.change("Markdown body", "Updated content");
    ui.client.mockResolvedValueOnce(Response.json(agent));
    await ui.submit();
    const [, init] = ui.client.mock.calls[1];
    expect(new Headers(init.headers).get("If-Match")).toBe('"third"');
    expect(JSON.parse(String(init.body))).toMatchObject({
      id: "reading", scope: "agent", type: "project", content: "Updated content", workspace: "Library", agent: "Reader",
    });
  });
});

describe("Vault response and deletion boundaries", () => {
  it("never transfers a pending delete to the first note when a filter is reselected", async () => {
    const second = { ...sample, id: "second", title: "Second", content: "Second note" };
    const ui = await mount(mockClient(snapshot({ notes: [sample, second] })));
    const rows = () => ui.nodes("button").filter(n => n.attrs.has("aria-pressed"));
    await ui.fire(rows()[1], "click");
    await ui.click("Delete");
    expect(ui.button("Confirm delete")).toBeDefined();
    await ui.select(0, "All");
    expect(ui.button("Confirm delete")).toBeUndefined();
    await ui.fire(rows()[1], "click");
    await ui.click("Delete");
    await ui.fire(rows()[0], "click");
    expect(ui.button("Confirm delete")).toBeUndefined();
    await ui.click("Delete");
    await ui.select(1, "Reference");
    expect(ui.button("Confirm delete")).toBeUndefined();
    expect(ui.client.mock.calls.every(([, init]) => init.method === "GET")).toBe(true);
  });

  it.each([{ warnings: "notice" }, { warnings: [null, {}, "notice"] }, { memory_md: {}, total: {} }])(
    "keeps valid notes readable with malformed display fields %#", async fields => {
      const ui = await mount(mockClient().mockResolvedValueOnce(Response.json({ ...snapshot(), ...fields })));
      expect(ui.text()).toContain("sample note content");
      expect(ui.text()).toContain("Notes · 1 / 1");
    });

  it.each([{ notes: null }, { notes: {} }, { notes: [null] }, { notes: [{ ...sample, tags: {} }] }])(
    "offers retry for an invalid note list %#", async ({ notes }) => {
      const client = mockClient().mockResolvedValueOnce(Response.json({ ...snapshot(), notes }));
      const ui = await mount(client);
      expect(ui.role("alert")).toHaveLength(1);
      expect(ui.button("Delete")).toBeUndefined();
      await ui.click("Reload latest version");
      expect(ui.text()).toContain("sample note content");
    });

  it("keeps progress and age values valid for incomplete or nonnumeric metadata", async () => {
    const client = mockClient().mockResolvedValueOnce(Response.json({
      notes: [sample], indexLines: -4, indexBytes: "NaN", stale: "false", staleness_days: -2,
      memory_md: null, total: null, etag: null, warnings: null,
    }));
    const ui = await mount(client);
    expect(ui.text()).not.toMatch(/NaN|Stale|-2 days|undefined/);
    expect(ui.role("progressbar").map(n => n.attrs.get("aria-valuenow"))).toEqual(["0", "0"]);
    expect(ui.text()).toContain("Notes · 1 / 1");
  });

  it.each([{}, { note: null }, { note: { ...sample, id: "other" } }])(
    "keeps a draft when HTTP 200 does not identify the saved note %#", async response => {
      const ui = await mount();
      await ui.click("Edit");
      await ui.change("Markdown body", "Unconfirmed changes");
      ui.client.mockResolvedValueOnce(Response.json(response));
      await ui.submit();
      expect(ui.text()).not.toContain("Note saved");
      expect(ui.field("Markdown body").value).toBe("Unconfirmed changes");
      expect(ui.role("alert")).toHaveLength(1);
    });

  it.each([412, 422, 502])("handles non-JSON %i responses during both save and delete", async status => {
    const ui = await mount();
    const text = status === 502 ? "<h1>Gateway unavailable</h1>" : "Review this note";
    const failure = () => new Response(text, { status });
    await ui.click("Edit");
    await ui.change("Markdown body", "Retain this draft");
    ui.client.mockResolvedValueOnce(failure());
    await ui.submit();
    expect(ui.role("alert")[0].textContent).toContain(`(${status}) ${text}`);
    expect(ui.nodes("h1")).toHaveLength(0);
    expect(ui.field("Markdown body").value).toBe("Retain this draft");
    await ui.click("Discard draft");
    await ui.click("Delete");
    ui.client.mockResolvedValueOnce(failure());
    await ui.click("Confirm delete");
    expect(ui.role("alert")[0].textContent).toContain(`(${status}) ${text}`);
    expect(ui.nodes("h1")).toHaveLength(0);
    expect(ui.text()).toContain("sample note content");
    expect(ui.text()).not.toContain("Note deleted");
  });

  it("clears conflict comparison on discard and deletion confirmation on unmount", async () => {
    const ui = await mount();
    await ui.click("Edit");
    ui.client.mockResolvedValueOnce(new Response("Changed", { status: 412 }))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [
        { ...sample, content: "Latest text" }, { ...sample, id: "another", title: "Other" },
      ] })));
    await ui.submit();
    await ui.click("Reload latest version");
    expect(ui.text()).toContain("Latest server version");
    await ui.click("Discard draft");
    await ui.fire(ui.nodes("button").find(n => n.textContent.startsWith("Other"))!, "click");
    expect(ui.text()).not.toMatch(/Latest server version|Latest text/);
    await ui.click("Delete");
    await unmount();
    const fresh = await mount();
    expect(fresh.button("Confirm delete")).toBeUndefined();
  });

  it.each(["404", "offline"])("recovers with explicitly empty recall cards after %s", async problem => {
    const client = mockClient();
    if (problem === "404") client.mockResolvedValueOnce(new Response(null, { status: 404 }));
    else client.mockRejectedValueOnce(new TypeError("Network unavailable"));
    const ui = await mount(client, problem === "404" ? { fallbackCards: [] } : { recallCards: [] });
    expect(ui.text()).toContain("No recall cards available");
    await ui.click("Retry connection");
    expect(ui.text()).toContain("sample note content");
    expect(ui.role("alert")).toHaveLength(0);
  });

  it("preserves long Markdown as inert text without turning link syntax into navigation", async () => {
    const content = "sample note content ".repeat(65536) + "[Index](MEMORY.md)";
    const ui = await mount(mockClient(snapshot({ notes: [{ ...sample, content }] })));
    expect(ui.nodes("pre").at(-1)?.textContent.length).toBe(content.length);
    expect(ui.nodes("a")).toHaveLength(0);
  });

  it("blocks an update without a usable note or snapshot ETag", async () => {
    const client = mockClient().mockResolvedValueOnce(Response.json({
      notes: [{ ...sample, etag: null }], etag: {}, indexBytes: null,
    }));
    const ui = await mount(client);
    expect(ui.role("progressbar").every(bar => bar.attrs.get("aria-valuenow") === "0")).toBe(true);
    await ui.click("Edit");
    await ui.submit();
    expect(client).toHaveBeenCalledTimes(1);
    expect(ui.text()).toContain("Draft preserved");
    expect(ui.button("Reload latest version")).toBeDefined();
  });
});
