import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { SessionGraphView } from "../../../../src/components/SessionGraphView";
import { getMessages } from "../../../../src/i18n";
import { SendMemoryDialog } from "../../../../src/components/memory/SendMemoryDialog";
import {
  isInspectorContinuationStalled,
  mergeInspectorWindow,
} from "../../../../src/features/sessiongraph/query/model/preview";

const { ui, api } = vi.hoisted(() => ({
  ui: {},
  api: {
    sessionGraphStatus: vi.fn(), querySessionGraph: vi.fn(),
    sendRoomMessage: vi.fn(), sendMessage: vi.fn(),
  },
}));
vi.mock("../../../../src/api", () => ({ api, formatDateTime: () => "" }));
vi.mock("../../../../src/PreferencesContext", () => ({
  usePreferences: () => ui.preferences ?? ({ t: { sessiongraph: { sources: {} } } }),
}));
vi.mock("../../../../src/components/memory/MemoryCommandDeck", () => ({
  MemoryCommandDeck(props) { ui.deck = props; return null; },
}));
vi.mock("../../../../src/components/memory/MemoryFeed", () => ({
  MemoryFeed(props) { ui.feed = props; return null; },
}));
vi.mock("../../../../src/components/memory/MemoryDashboard", () => ({
  MemoryDashboard() { ui.inspector = null; return null; },
}));
vi.mock("../../../../src/components/memory/MemoryInspector", () => ({
  MemoryInspector(props) { ui.inspector = props; return ui.Probe ? createElement(ui.Probe, props) : null; },
}));
vi.mock("../../../../src/components/ui/Dialog", () => ({
  ModalDialog(props) { ui.dialog = props; return null; },
}));

// Only the shell's div and aside reach the host. React owns the real hooks,
// effects and batching. Leaf views expose props without a browser or Tauri.
function container() {
  class Element extends EventTarget {
    constructor(tag) {
      super();
      this.nodeType = 1;
      this.tagName = tag.toUpperCase();
      this.ownerDocument = doc;
    }
    setAttribute() {}
    appendChild() {}
    removeChild() {}
  }
  const doc = Object.assign(new EventTarget(), { createElement: tag => new Element(tag) });
  return new Element("div");
}

const session = { sessionId: "s", title: "example", source: "codex" };
const row = (seq, text = "same") => ({ seq, time: 1, kind: "user", text, clipped: false });
function page(entries, prevSeq = null, nextSeq = null) {
  return {
    operation: "session", session, entries, prevSeq, nextSeq, truncated: nextSeq !== null,
    budgetChars: 100, usedChars: entries.length, children: [],
    window: { startSeq: entries[0]?.seq, endSeq: entries.at(-1)?.seq, foldTools: true },
  };
}

let root, read;
const select = () => ui.feed.onSelectRecent(session);
const switchTo = node => ui.deck.onNodeChange(node);
const entries = () => ui.inspector.inspectorData.entries;
const requests = operation => api.querySessionGraph.mock.calls.map(([r]) => r).filter(r => r.operation === operation);

beforeEach(async () => {
  ui.Probe = null;
  ui.preferences = { t: getMessages("en-US"), resolvedLocale: "en-US" };
  vi.resetAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", Object.assign(new EventTarget(), {
    HTMLIFrameElement: class {}, requestAnimationFrame: callback => callback(),
    innerWidth: 960, setTimeout, clearTimeout,
  }));
  read = vi.fn().mockResolvedValue(page([row(5)], 4, 6));
  api.sessionGraphStatus.mockResolvedValue({ indexed: true, schemaVersion: 6, bySource: [] });
  api.querySessionGraph.mockImplementation(async request => {
    switch (request.operation) {
      case "session": return read(request);
      case "workspaces": return { workspaces: [{ workspace: request.node }] };
      case "timeline": return { sessions: [session] };
      case "recall": return { cards: [] };
      case "touched": return { files: [] };
      default: throw new Error("Unexpected query");
    }
  });
  root = createRoot(container());
  await act(async () => root.render(createElement(SessionGraphView, {
    online: true, rooms: [{ id: "room" }], peers: [{ id: "peer", online: true }],
    remoteHubs: [{ id: "A", enabled: true }, { id: "B", enabled: true }],
  })));
});

afterEach(async () => {
  await act(async () => root.unmount());
});

it("R01 preserves three siblings, including indistinguishable rows at a page boundary", async () => {
  const siblings = [row(5), row(5), row(5, "third")];
  read.mockResolvedValueOnce(page([siblings[0]], 4, 5))
    .mockResolvedValueOnce(page([siblings[1], siblings[2], row(6)]));
  await act(select);
  await act(ui.inspector.onLoadMore);
  expect(entries()).toEqual([...siblings, row(6)]);
});

it("R02 trims only range overlap, keeps both cursors independent and retries a failed page", async () => {
  read.mockResolvedValueOnce(page([row(5), row(6)], 4, 7))
    .mockResolvedValueOnce(page([row(3), row(4), row(4), row(5)], null, 6))
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce(page([row(6), row(7), row(7), row(8)], 5, null));
  await act(select);
  await act(ui.inspector.onLoadEarlier);
  expect(read.mock.calls[1][0].before_seq).toBe(5);
  const before = ui.inspector.inspectorData;
  expect(before.entries.map(e => e.seq)).toEqual([3, 4, 4, 5, 6]);
  await act(ui.inspector.onLoadMore);
  expect(ui.inspector.inspectorData).toBe(before);
  expect(ui.inspector.inspectorError).toBeTruthy();
  await act(ui.inspector.onLoadMore);
  expect(read.mock.calls[3][0].start_seq).toBe(7);
  expect(entries().map(e => e.seq)).toEqual([3, 4, 4, 5, 6, 7, 7, 8]);
  expect(ui.inspector.inspectorData.prevSeq).toBeNull();
  expect(ui.inspector.inspectorError).toBeNull();
});

it("R03 stops equal or regressing cursors even with nonempty pages", async () => {
  read.mockResolvedValueOnce(page([row(5)], 4, 6))
    .mockResolvedValueOnce(page([row(6)], 5, 6))
    .mockResolvedValueOnce(page([row(4)], 5));
  await act(select);
  await act(ui.inspector.onLoadMore);
  await act(ui.inspector.onLoadEarlier);
  expect(ui.inspector.inspectorData).toMatchObject({ nextSeq: null, prevSeq: null, truncated: false });
  await act(ui.inspector.onLoadEarlier);
  await act(ui.inspector.onLoadMore);
  expect(read).toHaveBeenCalledTimes(3);
  expect(entries().map(e => e.seq)).toEqual([4, 5, 6]);
});

it("R04 clears selection, cursors and previous metadata before replacement data arrives", async () => {
  await act(() => switchTo("A"));
  await act(select);
  expect(ui.inspector.inspectorData.nextSeq).toBe(6);
  api.sessionGraphStatus.mockReturnValueOnce(new Promise(() => {}));
  await act(() => switchTo("B"));
  expect(ui.inspector).toBeNull();
  expect(ui.feed.selected).toBeNull();
  expect(ui.feed.recentSessions).toEqual([]);
  expect(ui.deck.status).toBeNull();
  expect(ui.deck.hasWorkspaces).toBe(false);
  expect(api.sessionGraphStatus).toHaveBeenLastCalledWith("B");
});

it("R05 rejects delayed pages and metadata from a previous node", async () => {
  const pending = Promise.withResolvers();
  const metadata = Promise.withResolvers();
  api.sessionGraphStatus.mockReturnValueOnce(metadata.promise);
  await act(() => switchTo("A"));
  await act(select);
  read.mockReturnValueOnce(pending.promise);
  await act(ui.inspector.onLoadMore);
  await act(() => switchTo("B"));
  read.mockResolvedValueOnce(page([row(9)]));
  await act(select);
  await act(async () => {
    pending.resolve(page([row(10)]));
    metadata.resolve({ indexed: true, bySource: [], sessions: 99 });
  });
  expect(entries()).toEqual([row(9)]);
  expect(ui.inspector.selected.node).toBe("B");
  expect(ui.deck.status.sessions).not.toBe(99);
  expect(requests("workspaces").at(-1).node).toBe("B");
});

it("R06 invalidates the old share and submit callbacks, including on reset", async () => {
  await act(() => switchTo("A"));
  await act(select);
  const share = ui.inspector.onShareMemory;
  const payload = { source: "codex", title: "sample", digestText: "one" };
  await act(() => share(payload));
  expect(ui.dialog.open).toBe(true);
  const submit = ui.dialog.footer.props.children[1].props.onClick;
  await act(() => switchTo("B"));
  await act(() => { share(payload); submit(); });
  expect(ui.dialog.open).toBe(false);
  expect(api.sendRoomMessage).not.toHaveBeenCalled();
  expect(api.sendMessage).not.toHaveBeenCalled();
  await act(select);
  await act(() => ui.inspector.onShareMemory(payload));
  await act(ui.deck.onResetFilters);
  expect(ui.dialog.open).toBe(false);
  expect(ui.inspector).toBeNull();
});

it("R08 invalidates pending reads and file caches on a batched A to B to A switch", async () => {
  const pending = Promise.withResolvers();
  await act(() => switchTo("A"));
  await act(select);
  await act(() => ui.inspector.onTabChange("files"));
  read.mockReturnValueOnce(pending.promise);
  await act(ui.inspector.onLoadEarlier);
  const count = api.sessionGraphStatus.mock.calls.length;
  await act(() => { switchTo("B"); switchTo("A"); });
  expect(ui.inspector).toBeNull();
  expect(api.sessionGraphStatus).toHaveBeenCalledTimes(count + 1);
  expect(api.sessionGraphStatus).toHaveBeenLastCalledWith("A");
  read.mockResolvedValueOnce(page([row(9)]));
  await act(select);
  await act(() => ui.inspector.onTabChange("files"));
  await act(async () => pending.resolve(page([row(1)])));
  expect(entries()).toEqual([row(9)]);
  expect(requests("touched")).toHaveLength(2);
});

function elements(tree) {
  if (Array.isArray(tree)) return tree.flatMap(elements);
  if (!tree?.props) return [];
  return [tree, ...elements(tree.props.children)];
}

const room = (id, updated_at) => ({ id, title: id, updated_at, archived: false });
const peer = (id) => ({ id, display_name: id, online: true });
const firstRooms = [room("a", 3), room("b", 2)];
const firstPeers = [peer("b"), peer("c")];
const shared = { source: "codex", title: "example", sessionId: "s", digestText: "body" };
const draftProps = {
  open: true, payload: shared, rooms: firstRooms, peers: firstPeers,
  onClose: () => {}, isCurrent: () => true, onSent: () => {},
};
const renderDraft = (props = {}) => act(async () => {
  root.render(createElement(SendMemoryDialog, { ...draftProps, ...props }));
});
const noteField = () => elements(ui.dialog.children).find(e => e.type === "textarea").props;
const roomField = () => elements(ui.dialog.children).find(e => e.props.options).props;
const sendButton = () => elements(ui.dialog.footer).filter(e => e.type === "button").at(-1).props;

async function editDraft() {
  await renderDraft();
  await act(async () => {
    roomField().onChange("b");
    noteField().onChange({ target: { value: "keep my note" } });
  });
}

it("R09 keeps the chosen room, peers and note on refresh, locks twice-clicked sends and retries", async () => {
  await editDraft();
  const refreshed = {
    rooms: [room("c", 5), ...firstRooms], peers: [peer("a"), ...firstPeers],
    payload: { ...shared },
  };
  await renderDraft(refreshed);
  expect(roomField().value).toBe("b");
  expect(noteField().value).toBe("keep my note");
  const pending = Promise.withResolvers();
  api.sendRoomMessage.mockReturnValueOnce(pending.promise).mockResolvedValueOnce({ room_id: "b" });
  const submit = sendButton().onClick;
  let first;
  await act(async () => { first = submit(); await submit(); });
  expect(api.sendRoomMessage).toHaveBeenCalledTimes(1);
  await act(async () => { pending.reject(new Error("retry")); await first; });
  expect(noteField().value).toBe("keep my note");
  expect(roomField().value).toBe("b");
  expect(sendButton().disabled).toBe(false);
  await act(async () => { await sendButton().onClick(); });
  expect(api.sendRoomMessage).toHaveBeenCalledTimes(2);
  expect(api.sendRoomMessage).toHaveBeenLastCalledWith("b", expect.objectContaining({
    content: expect.stringContaining("keep my note"),
    targets: [expect.objectContaining({ peer_id: "b" })],
  }));
  await renderDraft({ payload: { ...shared, sessionId: "other" } });
  expect(noteField().value).toBe("");
  expect(roomField().value).toBe("a");
  await act(async () => noteField().onChange({ target: { value: "next draft" } }));
  await renderDraft({ open: false });
  await renderDraft();
  expect(noteField().value).toBe("");
});

it("R10 blocks archived rooms, missing members and retained submit handlers", async () => {
  await editDraft();
  const submit = sendButton().onClick;
  for (const props of [
    { rooms: [room("a", 9), { ...room("b", 2), archived: true }] },
    { rooms: [room("a", 9)] },
    { peers: [peer("c")] },
  ]) {
    await renderDraft(props);
    expect(sendButton().disabled).toBe(true);
    expect(elements(ui.dialog.children).some(e => e.props.role === "alert")).toBe(true);
    expect(noteField().value).toBe("keep my note");
    await act(async () => { await submit(); await sendButton().onClick(); });
  }
  expect(api.sendRoomMessage).not.toHaveBeenCalled();
  expect(api.sendMessage).not.toHaveBeenCalled();
});

function respondTo(operation, handler) {
  const fallback = api.querySessionGraph.getMockImplementation();
  api.querySessionGraph.mockImplementation(request =>
    request.operation === operation && !(operation === "recall" && request.has_errors && request.offset == null)
      ? handler(request) : fallback(request));
}

const card = (nodeId, chunkIdx = 1) => ({ ...session, nodeId, chunkIdx, startSeq: 3, endSeq: 4 });
const recallPage = (cards, extra = {}) => ({ operation: "recall", cards, total: 30, truncated: true, ...extra });
const quick = (mode, query = "query") => act(async () => { ui.feed.onQuickQuery(query, mode); });
const more = () => act(async () => { await ui.feed.onLoadMoreResults(); });

it("R11 preserves node-scoped identities for timeline, recall, search and files", async () => {
  respondTo("timeline", () => ({
    sessions: [{ ...session, nodeId: "a" }, { ...session, nodeId: "b" }], truncated: false,
  }));
  await act(async () => { switchTo("all"); });
  expect(ui.feed.recentSessions.map(s => s.nodeId)).toEqual(["a", "b"]);
  await act(async () => { ui.feed.onSelectRecent(ui.feed.recentSessions[0]); });
  const selected = ui.feed.selected.rowKey;
  await act(async () => { ui.feed.onSelectRecent(ui.feed.recentSessions[1]); });
  expect(ui.feed.selected.rowKey).not.toBe(selected);
  expect(ui.feed.selected.node).toBe("b");

  respondTo("recall", ({ offset }) => recallPage([card(offset ? "b" : "a")]));
  await quick("recall");
  await more();
  expect(ui.feed.recallCards.map(c => c.nodeId)).toEqual(["a", "b"]);
  respondTo("search", ({ offset }) => ({
    hits: [{ ...session, seq: 1, kind: "user", peerPrefix: offset ? "b" : "a" }], truncated: true,
  }));
  await quick("search");
  await more();
  expect(ui.feed.hits.map(h => h.peerPrefix)).toEqual(["a", "b"]);
  respondTo("touched", ({ offset }) => ({
    files: [{ path: "same", nodeId: offset ? "b" : "a" }], truncated: true,
  }));
  await quick("touched");
  await more();
  expect(ui.feed.touchedFiles.map(f => f.nodeId)).toEqual(["a", "b"]);
});

it("R12 advances by all consumed records, honors an explicit offset and resets on scope changes", async () => {
  const pages = vi.fn()
    .mockResolvedValueOnce(recallPage([card("a"), card("a")]))
    .mockResolvedValueOnce(recallPage([card("a"), card("b")]))
    .mockResolvedValueOnce(recallPage([card("c")], { nextOffset: 12 }))
    .mockResolvedValueOnce(recallPage([card("d")]))
    .mockResolvedValue(recallPage([card("e")]));
  respondTo("recall", pages);
  await quick("recall");
  await more();
  await more();
  await more();
  expect(ui.feed.recallCards.map(c => c.nodeId)).toEqual(["a", "b", "c", "d"]);
  await quick("recall", "another");
  await act(async () => { switchTo("all"); });
  expect(pages.mock.calls.map(([req]) => req.offset)).toEqual([0, 2, 4, 12, 0, 0]);
  expect(ui.feed.recallCards.map(c => c.nodeId)).toEqual(["e"]);
});

it("R13 retries a failed offset, stops repeated and stalled pages, ignores a late response", async () => {
  const late = Promise.withResolvers();
  const pages = vi.fn()
    .mockResolvedValueOnce(recallPage([card("a")]))
    .mockRejectedValueOnce(new Error("retry"))
    .mockResolvedValueOnce(recallPage([card("b")]))
    .mockResolvedValueOnce(recallPage([card("b")]))
    .mockResolvedValueOnce(recallPage([card("c")], { nextOffset: 0 }))
    .mockResolvedValueOnce(recallPage([card("d")]))
    .mockReturnValueOnce(late.promise)
    .mockResolvedValueOnce(recallPage([card("e")]));
  respondTo("recall", pages);
  await quick("recall");
  await more();
  expect(ui.feed.truncated).toBe(true);
  await more();
  await more();
  expect(ui.feed.truncated).toBe(false);
  await more();
  expect(pages.mock.calls.map(([req]) => req.offset)).toEqual([0, 1, 1, 2]);
  expect(ui.feed.recallCards).toHaveLength(2);
  await quick("recall", "stalled");
  expect(ui.feed.truncated).toBe(false);
  await quick("recall", "old");
  await act(async () => { void ui.feed.onLoadMoreResults(); });
  await quick("recall", "new");
  await act(async () => { late.resolve(recallPage([card("old")])); });
  expect(ui.feed.recallCards.map(c => c.nodeId)).toEqual(["e"]);
});

const folded = (seq, text) => ({ ...row(seq, text), folded: true, kind: "tool", eventSeq: seq });
async function captureInspector(entries) {
  const { MemoryInspector } = await vi.importActual("../../../../src/components/memory/MemoryInspector");
  ui.preferences = { t: getMessages("en-US"), resolvedLocale: "en-US" };
  // Capture the actual component's controls while the real parent owns expansion and paging.
  ui.Probe = function InspectorProbe(props) {
    ui.tree = MemoryInspector(props);
    return null;
  };
  respondTo("event", ({ seq }) => ({ event: { seq, type: "tool", data: {} } }));
  read.mockResolvedValueOnce(page(entries, 4, null));
  await act(async () => { select(); });
}

function toggles() {
  const { expandToolBtn, collapseToolBtn } = ui.preferences.t.sessiongraph;
  return elements(ui.tree).filter(e => e.type === "button").flatMap(button => {
    const label = elements(button.props.children).find(e =>
      e.type === "span" && [expandToolBtn, collapseToolBtn].includes(e.props.children));
    return label ? [{ open: label.props.children === collapseToolBtn, click: button.props.onClick }] : [];
  });
}

it("R14 keeps the original expanded row when history is prepended", async () => {
  await captureInspector([folded(5, "original")]);
  await act(async () => { await toggles()[0].click(); });
  expect(toggles().map(t => t.open)).toEqual([true]);
  read.mockResolvedValueOnce(page([folded(4, "history")]));
  await act(async () => { await ui.inspector.onLoadEarlier(); });
  expect(toggles().map(t => t.open)).toEqual([false, true]);
  await act(async () => { await toggles()[1].click(); });
  expect(toggles().map(t => t.open)).toEqual([false, false]);
});

it("R15 gives identical same-sequence siblings independent expansion state", async () => {
  await captureInspector([folded(5, "same"), folded(5, "same")]);
  await act(async () => { await toggles()[1].click(); });
  expect(toggles().map(t => t.open)).toEqual([false, true]);
  await act(async () => { await toggles()[0].click(); });
  expect(toggles().map(t => t.open)).toEqual([true, true]);
  await act(async () => { await toggles()[1].click(); });
  expect(toggles().map(t => t.open)).toEqual([true, false]);
});

it("R16 rejects proven replay in both directions without inferring identity from equal fields", () => {
  const retained = folded(5, "same");
  const sibling = folded(5, "other");
  const ambiguous = { ...retained };
  const current = page([retained], 5, 5);
  const incoming = page([retained, sibling, ambiguous]);
  for (const direction of ["earlier", "more"]) {
    const merged = mergeInspectorWindow(current, incoming, direction, 5, 500);
    expect(merged.entries).toHaveLength(3);
    const expected = direction === "earlier" ? [sibling, ambiguous, retained] : [retained, sibling, ambiguous];
    expected.forEach((entry, i) => expect(merged.entries[i]).toBe(entry));
    expect(mergeInspectorWindow(merged, incoming, direction, 5, 500)).toBe(merged);
  }
});

it("F10A pauses a stalled continuation, preserves ambiguous rows, and reloads the window", async () => {
  const first = [row(10, "Opening context"), row(11, "Window context"), row(12, "Local anchor")];
  const stalled = page([row(12, "Local anchor"), row(12, "Unambiguous sibling")], null, 12);
  expect(isInspectorContinuationStalled(stalled, 12, undefined)).toBe(true);
  read.mockResolvedValueOnce(page(first, 9, 12))
    .mockResolvedValueOnce(stalled)
    .mockResolvedValueOnce(page([row(10, "Reloaded")], null, null));

  await act(select);
  await act(ui.inspector.onLoadMore);
  expect(entries().map(entry => entry.seq)).toEqual([10, 11, 12, 12, 12]);
  expect(ui.inspector.inspectorData.truncated).toBe(false);
  expect(ui.inspector.inspectorData.nextSeq).toBeNull();
  expect(ui.inspector.inspectorContinuationError).toMatch(/replay|ambiguous|overlap|cursor|continuation|cannot continue/i);
  expect(read).toHaveBeenCalledTimes(2);

  await act(ui.inspector.onLoadMore);
  expect(read).toHaveBeenCalledTimes(2);
  await act(ui.inspector.onReloadWindow);
  expect(read).toHaveBeenCalledTimes(3);
  expect(ui.inspector.inspectorContinuationError).toBeNull();
});

it("F10B ends a non-truncated continuation without an inspector warning", async () => {
  const complete = page([row(13, "Later context"), row(14, "Later sibling")], null, null);
  expect(isInspectorContinuationStalled(complete, 13, undefined)).toBe(false);
  read.mockResolvedValueOnce(page([row(10), row(11), row(12)], 9, 13))
    .mockResolvedValueOnce(complete);

  await act(select);
  await act(ui.inspector.onLoadMore);
  expect(entries().map(entry => entry.seq)).toEqual([10, 11, 12, 13, 14]);
  expect(ui.inspector.inspectorData.truncated).toBe(false);
  expect(ui.inspector.inspectorData.nextSeq).toBeNull();
  expect(ui.inspector.inspectorContinuationError).toBeNull();
  expect(ui.inspector.inspectorError).toBeNull();
});
