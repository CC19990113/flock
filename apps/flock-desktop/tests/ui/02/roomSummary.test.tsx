import { act, type ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { toast } from "sonner";
import { ApiError, api, formatDateTime } from "../../../src/api";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import type { useHubEvents } from "../../../src/app/useHubEvents";
import { getRoomSummaryMessages, RoomSummaryPanel, type RoomSummaryPanelProps } from "../../../src/features/rooms/summary";
import { createRoomStore } from "../../../src/features/rooms/stream/view";
import { createDeliveryLock } from "../../../src/features/rooms/timeline/model";
import { TimelineV2 } from "../../../src/features/rooms/timeline/v2/TimelineV2";
import { decodeWsEvent, rows } from "../../../src/runtime/decode";
import { getScopeId } from "../../../src/runtime/scope";
import type { Room, RoomSummary } from "../../../src/types";
import { message, room as emptyRoom } from "../shared/data";
import { keyboardHost } from "../shared/keyboardHost";

// Use the controller's real models without bootstrapping unrelated page views
// (which would initialize React DOM's input plugin before keyboardHost).
vi.mock("../../../src/features/rooms", async () => ({
  createRoomStore: (await import("../../../src/features/rooms/stream/view")).createRoomStore,
  createDeliveryLock: (await import("../../../src/features/rooms/timeline/model")).createDeliveryLock,
}));
vi.mock("../../../src/features/federation", () => import("../../../src/features/federation/pair/model"));
let connection: Parameters<typeof useHubEvents>[0];
vi.mock("../../../src/app/useHubEvents", () => ({
  useHubEvents: (options: typeof connection) => { connection = options; },
}));
vi.mock("../../../src/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("../../../src/runtime/updates", () => ({ useUpdates: () => ({}) }));
vi.mock("../../../src/PreferencesContext", () => ({ usePreferences: () => ({ t: { rooms: {} }, resolvedLocale: "en" }) }));

// Keep the actual route, message selection, reading bridge and scroll logic;
// substitute presentation-only dependencies not available in the Node host.
let route: { tab: "rooms"; roomId: string; messageId?: string };
vi.mock("../../../src/runtime", async importOriginal => ({
  ...await importOriginal<typeof import("../../../src/runtime")>(),
  useDesktop: () => ({ route, online: true, sleeping: false }),
  useViewState: () => [null, saveView],
}));
vi.mock("@heroui/react", () => ({ Button: () => null }));
vi.mock("../../../src/components/ai-elements", () => {
  const pass = ({ children }: { children: ReactNode }) => <>{children}</>;
  return {
    Conversation: pass, ConversationContent: pass, ConversationScrollButton: () => null,
    useStickToBottomContext: () => ({
      scrollRef: { current: document.body }, contentRef: { current: document.body }, stopScroll: vi.fn(),
    }),
  };
});
vi.mock("../../../src/components/ui/Dialog", () => ({
  DialogRoot: () => null, DialogContent: () => null, DialogHeader: () => null, DialogTitle: () => null, DialogFooter: () => null,
}));
vi.mock("../../../src/features/rooms/approvals", () => ({ RoomApprovalList: () => null }));
vi.mock("../../../src/features/rooms/timeline/view/DeliveryGroup", () => ({ groupDeliveries: () => new Map() }));
vi.mock("../../../src/features/rooms/timeline/view/session", () => ({ openSession: vi.fn() }));
vi.mock("../../../src/features/rooms/timeline/v2/SearchOverlay", () => ({ SearchOverlay: () => null }));
vi.mock("../../../src/features/rooms/timeline/v2/RoomFlowBoard", () => ({ RoomFlowBoard: () => <div data-board="" /> }));
vi.mock("../../../src/features/rooms/timeline/v2/MessageV2", () => ({
  MessageV2: ({ item, highlighted }: { item: { key: string }; highlighted: boolean }) => (
    <div data-row-key={item.key} data-highlighted={highlighted} />
  ),
}));

const saveView = vi.fn();
const summary: RoomSummary = {
  content: "The release plan is ready.",
  conclusion: "Proceed after QA.",
  completed: ["Plan drafted"],
  open_issues: ["Disagreement on release date"],
  next_steps: ["Run QA"],
  updated_by: "editor",
  updated_at: message.created_at,
  source_message_id: message.id,
  rev: 4,
};
const room: Room = { ...emptyRoom, summary };
const other: Room = { ...emptyRoom, id: "room-b", title: "Other room", summary: null };
const en = getRoomSummaryMessages("en");

async function panelHost() {
  const ui = await keyboardHost();
  const confirm = vi.fn(() => true);
  Object.assign(window, { confirm });
  const icon = (name: string) => ui.nodes("button").find(node => node.getAttribute("aria-label") === name)!;
  const clickIcon = (name: string) => ui.fire(icon(name), "click");
  const submit = () => ui.fire(ui.nodes("form")[0], "submit");
  return { ...ui, icon, clickIcon, submit, confirm };
}

async function mountPanel(options: Partial<RoomSummaryPanelProps> = {}) {
  const ui = await panelHost();
  const onSave = vi.fn(async () => {});
  const onDelete = vi.fn(async () => {});
  const onJumpToMessage = vi.fn();
  const props = { room, messages: [], locale: "en", onSave, onDelete, onJumpToMessage, ...options };
  const render = (next: Partial<RoomSummaryPanelProps> = {}) => ui.render(<RoomSummaryPanel {...props} {...next} />);
  await render();
  return { ...ui, render, onSave, onDelete, onJumpToMessage };
}

describe("RoomSummaryPanel", () => {
  it("creates from an empty or cleared room without guessing its hidden revision", async () => {
    const ui = await mountPanel({ room: other });
    expect(ui.container.textContent).toContain("No summary yet");
    await ui.click("Add summary");
    await ui.change(en.content, " \uFEFF \n\t");
    await ui.submit();
    expect(ui.role("alert")[0].textContent).toBe(en.requiredContent);
    expect(ui.onSave).not.toHaveBeenCalled();
    await ui.change(en.content, "\uFEFF  New plan  \uFEFF");
    await ui.submit();
    expect(ui.onSave).toHaveBeenCalledExactlyOnceWith(other.id, {
      content: "New plan", conclusion: null, completed: [], open_issues: [], next_steps: [], source_message_id: null,
    });
    expect(ui.nodes("form")).toHaveLength(0);
  });

  it.each([
    ["U+0085", "\u0085"], ["U+200B", "\u200B"], ["U+FEFF", "\uFEFF"], ["U+00A0", "\u00A0"],
    ["mixed controls and format marks", " \u0007\u0085\u200D\u2060\n"],
  ])("rejects invisible-only content (%s) without closing the editor", async (_, value) => {
    const ui = await mountPanel({ room: other });
    await ui.click(en.add);
    await ui.change(en.content, value);
    await ui.submit();
    expect(ui.onSave).not.toHaveBeenCalled();
    expect(ui.role("alert")[0].textContent).toBe(en.requiredContent);
    expect(ui.field(en.content).value).toBe(value);
  });

  it("trims invisible edges without removing internal formatting or emoji joiners", async () => {
    const ui = await mountPanel();
    await ui.clickIcon(en.edit);
    const content = "Plan\n\nReview 👩\u200D💻";
    await ui.change(en.content, `\u0085 \u200B${content}\uFEFF\u0007\u00A0`);
    await ui.submit();
    expect(ui.onSave).toHaveBeenCalledExactlyOnceWith(room.id, expect.objectContaining({ content }));
  });

  it("shows the structured summary, author, normalized time and revision", async () => {
    const ui = await mountPanel();
    for (const text of [summary.content, summary.conclusion, ...summary.completed, ...summary.open_issues,
      ...summary.next_steps, "Updated by editor", `Updated ${formatDateTime(summary.updated_at * 1000, "en")}`, "v4"]) {
      expect(ui.container.textContent).toContain(text);
    }
  });

  it("collapses and expands without losing a draft", async () => {
    const ui = await mountPanel();
    await ui.clickIcon(en.edit);
    await ui.change(en.content, "Draft");
    await ui.clickIcon(en.collapse);
    expect(ui.icon(en.expand).getAttribute("aria-expanded")).toBe("false");
    expect(ui.nodes("form")).toHaveLength(0);
    await ui.clickIcon(en.expand);
    expect(ui.icon(en.collapse).getAttribute("aria-expanded")).toBe("true");
    expect(ui.field(en.content).value).toBe("Draft");
  });

  it("jumps to the exact source message and hides the action when no source exists", async () => {
    const ui = await mountPanel();
    await ui.click(en.jumpToSource);
    expect(ui.onJumpToMessage).toHaveBeenCalledExactlyOnceWith(message.id);
    await ui.render({ room: { ...room, summary: { ...summary, source_message_id: null } } });
    expect(ui.button(en.jumpToSource)).toBeUndefined();
  });

  it("compares only this room's messages, strictly after the summary, across seconds and milliseconds", async () => {
    const newer = { ...message, created_at: summary.updated_at * 1000 + 1 };
    const ui = await mountPanel({ messages: [message, { ...newer, room_id: other.id }] });
    expect(ui.container.textContent).not.toContain(en.stale);
    const noSource = { ...room, summary: { ...summary, source_message_id: null } };
    await ui.render({ messages: [newer, message], room: noSource });
    expect(ui.container.textContent).toContain("has newer messages since summary");
    await ui.render({ messages: [newer], room: { ...room, summary: { ...summary, updated_at: newer.created_at } } });
    expect(ui.container.textContent).not.toContain(en.stale);
  });

  it("sends all edited fields to the encoded PUT route with the original draft revision", async () => {
    const fetch = vi.fn().mockResolvedValue(Response.json(room));
    vi.stubGlobal("fetch", fetch);
    const edited = { ...room, id: "team/a b" };
    const ui = await mountPanel({ room: edited, onSave: api.putRoomSummary });
    await ui.clickIcon(en.edit);
    expect(ui.field(en.content).value).toBe(summary.content);
    await ui.change(en.content, "Changed");
    await ui.change(en.conclusion, "Ready");
    await ui.change(en.completed, "one\n\n two ");
    await ui.change(en.openIssues, "three");
    await ui.change(en.nextSteps, "four");
    await ui.change(en.sourceMessageId, "  message-new ");
    await ui.render({ room: { ...edited, summary: { ...summary, rev: 5 } } });
    await ui.submit();
    const [url, init] = fetch.mock.calls[0];
    expect(url).toMatch(/\/api\/v1\/rooms\/team%2Fa%20b\/summary$/);
    expect(init.method).toBe("PUT");
    expect(JSON.parse(init.body)).toEqual({
      content: "Changed", conclusion: "Ready", completed: ["one", "two"], open_issues: ["three"],
      next_steps: ["four"], source_message_id: "message-new", base_rev: 4,
    });
  });

  it("confirms clearing and uses the editor's base_rev in the DELETE query", async () => {
    const fetch = vi.fn().mockResolvedValue(Response.json(emptyRoom));
    vi.stubGlobal("fetch", fetch);
    const ui = await mountPanel({ onDelete: api.deleteRoomSummary });
    await ui.clickIcon(en.edit);
    ui.confirm.mockReturnValueOnce(false);
    await ui.click(en.clear);
    expect(fetch).not.toHaveBeenCalled();
    await ui.render({ room: { ...room, summary: { ...summary, rev: 6 } } });
    await ui.click(en.clear);
    expect(fetch).toHaveBeenCalledExactlyOnceWith(expect.stringMatching(/\/rooms\/room-a\/summary\?base_rev=4$/),
      expect.objectContaining({ method: "DELETE" }));
    expect(ui.nodes("form")).toHaveLength(0);
  });

  it.each([
    ["save", 409, "Version mismatch"],
    ["delete", 409, "Version mismatch"],
    ["save", 400, "summary_rev conflict"],
    ["delete", 400, "Conflict: authority_epoch"],
  ] as const)("shows a conflict toast on %s (%i) and preserves the draft", async (action, status, body) => {
    const notify = vi.spyOn(toast, "error").mockReturnValue("notice");
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response(body, { status })));
    const ui = await mountPanel({ onSave: api.putRoomSummary, onDelete: api.deleteRoomSummary });
    await ui.clickIcon(en.edit);
    await ui.change(en.content, "Unsaved work");
    if (action === "save") await ui.submit();
    else await ui.click(en.clear);
    expect(notify).toHaveBeenCalledExactlyOnceWith(en.conflict, expect.any(Object));
    expect(ui.role("alert")[0].textContent).toBe(en.conflict);
    expect(ui.field(en.content).value).toBe("Unsaved work");
    expect(ui.button(en.save).hasAttribute("disabled")).toBe(false);
  });

  it("pins a known initial revision of zero even if a later clear arrives during creation", async () => {
    const ui = await mountPanel({ room: { ...other, summary_rev: 0 } });
    await ui.click(en.add);
    await ui.change(en.content, "Original draft");
    await ui.render({ room: { ...other, summary_rev: 2 } });
    await ui.submit();
    expect(ui.onSave).toHaveBeenCalledExactlyOnceWith(other.id, expect.objectContaining({ base_rev: 0 }));
  });

  it.each([undefined, 0, 5])("does not overwrite a summary that appeared during creation (base %s)", async summary_rev => {
    const notify = vi.spyOn(toast, "error").mockReturnValue("notice");
    const ui = await mountPanel({ room: { ...emptyRoom, summary_rev } });
    await ui.click(en.add);
    await ui.change(en.content, "New draft");
    await ui.render({ room: { ...room, summary: { ...summary, rev: 6 } } });
    expect(ui.button(en.clear)).toBeUndefined();
    await ui.submit();
    expect(ui.onSave).not.toHaveBeenCalled();
    expect(notify).toHaveBeenCalledOnce();
    expect(ui.field(en.content).value).toBe("New draft");
  });

  it.each(["save", "delete"])("ignores a late %s after switching rooms", async action => {
    const pending = Promise.withResolvers<Room>();
    const start = vi.fn(() => pending.promise);
    const notify = vi.spyOn(toast, "error").mockReturnValue("notice");
    const ui = await mountPanel({ onSave: start, onDelete: start });
    if (action === "save") {
      await ui.clickIcon(en.edit);
      await ui.submit();
    } else {
      await ui.clickIcon(en.remove);
    }
    expect(start).toHaveBeenCalledOnce();
    await ui.render({ room: other });
    await ui.click(en.add);
    await ui.change(en.content, "Other draft");
    await act(async () => {
      if (action === "save") pending.resolve(room);
      else pending.reject(new ApiError(409, "conflict", ""));
    });
    expect(ui.field(en.content).value).toBe("Other draft");
    expect(ui.role("alert")).toHaveLength(0);
    expect(notify).not.toHaveBeenCalled();
  });

  it("blocks a write after going offline without discarding text", async () => {
    const ui = await mountPanel();
    await ui.clickIcon(en.edit);
    await ui.change(en.content, "Keep this");
    await ui.render({ disabled: true });
    expect(ui.button(en.save).hasAttribute("disabled")).toBe(true);
    expect(ui.button(en.clear).hasAttribute("disabled")).toBe(true);
    await ui.submit();
    expect(ui.onSave).not.toHaveBeenCalled();
    await ui.render();
    expect(ui.field(en.content).value).toBe("Keep this");
  });

  it("switches existing English UI to Chinese for details, stale badge, editor and empty state", async () => {
    const ui = await mountPanel({ messages: [{ ...message, created_at: message.created_at + 1 }] });
    expect(ui.container.textContent).toContain("Room summary");
    await ui.render({ locale: "zh-CN" });
    for (const text of ["房间摘要", "有比摘要更新的消息", "待解决问题与分歧", "更新者：editor"]) {
      expect(ui.container.textContent).toContain(text);
    }
    await ui.clickIcon("编辑摘要");
    expect(ui.field("摘要").value).toBe(summary.content);
    await ui.render({ locale: "zh-CN", room: other });
    expect(ui.container.textContent).toContain("暂无摘要");
    expect(ui.button("添加摘要")).toBeDefined();
  });
});

describe("summary source navigation in TimelineV2", () => {
  it.each(["loaded", "outside", "missing"])("leaves the board and only jumps to a mounted row (%s)", async source => {
    const ui = await keyboardHost();
    const create = ui.doc.createElement;
    ui.doc.createElement = tag => {
      const node = create(tag);
      Object.assign(node.style, { removeProperty: vi.fn() });
      Object.assign(node, { getBoundingClientRect: () => ({ top: 200, height: 20 }) });
      return node;
    };
    const select = ui.container.querySelector.bind(ui.container);
    // The small Host selector parser splits JSON row keys at commas/brackets.
    ui.container.querySelector = selector => selector.startsWith('[data-row-key="')
      ? ui.container.all().find(node => node.getAttribute("data-row-key") === selector.slice(15, -2)) ?? null
      : select(selector);
    const scrollTo = vi.fn();
    Object.assign(ui.container, {
      scrollTo, scrollTop: 0, clientHeight: 100, scrollHeight: 500, getBoundingClientRect: () => ({ top: 0 }),
    });
    vi.stubGlobal("CSS", { escape: (key: string) => key });
    const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue(source === "outside" ? [message] : []);
    route = { tab: "rooms", roomId: room.id };
    const store = createRoomStore();
    const history = source === "loaded" ? [message] : [];
    const actions = { lock: createDeliveryLock(), onCancelDelivery: vi.fn(), onRetryDelivery: vi.fn() };
    const render = () => ui.render(<>
      <RoomSummaryPanel room={room} locale="en" messages={history} onSave={vi.fn()} onDelete={vi.fn()}
        onJumpToMessage={messageId => { route = { ...route, messageId }; }} />
      <TimelineV2 store={store} room={room} messages={history} peers={[]} sessions={[]} deliveries={[]}
        actions={actions} hideSearchOverlay />
    </>);
    await render();
    expect(Boolean(ui.container.querySelector("[data-board]"))).toBe(true);
    await ui.click(en.jumpToSource);
    await render();
    expect(Boolean(ui.container.querySelector("[data-board]"))).toBe(false);
    if (source !== "loaded") expect(read).toHaveBeenCalledWith(room.id, 500);
    const target = ui.container.querySelector('[data-highlighted="true"]');
    expect(Boolean(target)).toBe(source !== "missing");
    const positions = scrollTo.mock.calls.map(([options]) => options.top);
    if (source === "missing") {
      expect(positions).not.toContain(200);
    } else {
      expect(positions).toContain(200);
      expect(document.activeElement === (target as unknown as Element)).toBe(true);
    }
  });
});

describe("room summary wire and controller boundaries", () => {
  it("keeps legacy rooms and rejects malformed summary or authority data in room events", () => {
    expect(rows.room(emptyRoom)).toBe(true);
    expect(rows.room({ ...other, authority_hub_id: null })).toBe(true);
    const event = { type: "room_updated", payload: { ...room, authority_hub_id: "hub", authority_epoch: 4 } };
    expect(decodeWsEvent(event)).toEqual(event);
    for (const invalid of [{ rev: -1 }, { updated_at: "yesterday" }, { next_steps: [false] }, { source_message_id: 1 }]) {
      expect(decodeWsEvent({ ...event, payload: { ...room, summary: { ...summary, ...invalid } } })).toBeNull();
    }
    expect(rows.room({ ...room, summary: { content: "incomplete" } })).toBe(false);
    expect(rows.room({ ...room, summary_rev: -1 })).toBe(false);
    expect(rows.room({ ...room, summary_rev: "5" })).toBe(false);
    expect(rows.room({ ...room, authority_epoch: -1 })).toBe(false);
    expect(rows.room({ ...room, authority_hub_id: 0 })).toBe(false);
  });

  const pushRoom = (payload: Room) => connection.receive({ type: "room_updated", payload });
  const snapshot = (initial: Room) => connection.receive({
    type: "snapshot", payload: { rooms: [initial, other], paused: false, peers: [], sessions: [], deliveries: [] },
  });

  async function mountController(initial: Room = room, panel?: Awaited<ReturnType<typeof keyboardHost>>) {
    vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
    vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
    vi.spyOn(api, "sessionGraphSetup").mockResolvedValue({ initialized: true, enabled_sources: [], syncing: false, updated_at: 0 });
    const ui = panel ?? await keyboardHost();
    let model: Controller;
    function Screen() {
      model = useDesktopController(getScopeId());
      const current = panel && model.rooms.find(r => r.id === model.selectedRoomId);
      return current ? (
        <RoomSummaryPanel room={current} locale="en" messages={[]} onJumpToMessage={vi.fn()}
          onSave={model.handlePutRoomSummary} onDelete={model.handleDeleteRoomSummary} />
      ) : null;
    }
    await ui.render(<Screen />);
    await act(async () => snapshot(initial));
    return () => model;
  }

  it.each(["put", "delete"])("keeps the draft and surfaces a %s conflict after a newer WS update", async action => {
    const ui = await panelHost();
    const model = await mountController(room, ui);
    const notify = vi.spyOn(toast, "error").mockReturnValue("notice");
    const pending = Promise.withResolvers<Room>();
    const put = vi.spyOn(api, "putRoomSummary").mockReturnValueOnce(pending.promise);
    const remove = vi.spyOn(api, "deleteRoomSummary").mockReturnValueOnce(pending.promise);
    await ui.clickIcon(en.edit);
    await ui.change(en.content, "Local draft");
    if (action === "put") {
      await ui.submit();
      expect(put).toHaveBeenCalledWith(room.id, expect.objectContaining({ base_rev: 4 }));
    } else {
      await ui.click(en.clear);
      expect(remove).toHaveBeenCalledWith(room.id, 4);
    }
    const remote = { ...room, summary: { ...summary, rev: 5, content: "Remote edit" }, summary_rev: 5 };
    await act(async () => pushRoom(remote));
    expect(ui.field(en.content).value).toBe("Local draft");
    await act(async () => pending.reject(new ApiError(409, "Version mismatch", "")));
    expect(notify).toHaveBeenCalledExactlyOnceWith(en.conflict, expect.any(Object));
    expect(ui.role("alert")[0].textContent).toBe(en.conflict);
    expect(ui.field(en.content).value).toBe("Local draft");
    expect(ui.button(en.save).hasAttribute("disabled")).toBe(false);
    expect(model().rooms[0]).toEqual(remote);
    await ui.click(en.cancel);
    expect(ui.container.textContent).toContain("Remote edit");
  });

  it("uses the confirmed clear revision when recreating a summary", async () => {
    const ui = await panelHost();
    const model = await mountController(room, ui);
    const cleared = { ...emptyRoom, summary: null, summary_rev: 5 };
    const recreated = { ...room, summary: { ...summary, rev: 6, content: "New plan" }, summary_rev: 6 };
    const remove = vi.spyOn(api, "deleteRoomSummary").mockResolvedValueOnce(cleared);
    const put = vi.spyOn(api, "putRoomSummary").mockResolvedValueOnce(recreated);
    await ui.clickIcon(en.remove);
    expect(remove).toHaveBeenCalledWith(room.id, 4);
    expect(model().rooms[0]).toEqual(cleared);
    await ui.click(en.add);
    await ui.change(en.content, "New plan");
    await ui.submit();
    expect(put).toHaveBeenCalledExactlyOnceWith(room.id, expect.objectContaining({ content: "New plan", base_rev: 5 }));
    expect(model().rooms[0]).toEqual(recreated);
  });

  it.each(["room_updated", "legacy snapshot"])("does not resurrect a WS-cleared summary on late PUT (%s)", async source => {
    const model = await mountController(emptyRoom);
    const pending = Promise.withResolvers<Room>();
    vi.spyOn(api, "putRoomSummary").mockReturnValueOnce(pending.promise);
    const write = model().handlePutRoomSummary(room.id, { content: summary.content });
    const created = { ...room, summary: { ...summary, rev: 5 } };
    // A legacy reconnect can return exactly the same revision-less state we started with.
    const cleared = source === "room_updated" ? { ...emptyRoom, summary: null, summary_rev: 6 } : emptyRoom;
    await act(async () => pushRoom(created));
    expect(model().rooms[0].summary?.rev).toBe(5);
    await act(async () => source === "room_updated" ? pushRoom(cleared) : snapshot(cleared));
    expect(model().rooms[0]).toEqual(cleared);
    await act(async () => {
      pending.resolve(created);
      await write;
    });
    expect(model().rooms[0]).toEqual(cleared);
  });

  it("orders WS summaries by epoch then revision, independently of room metadata", async () => {
    const model = await mountController();
    const v6 = { ...room, summary: { ...summary, rev: 6 }, summary_rev: 6, authority_epoch: 2, authority_hub_id: "hub-2" };
    await act(async () => pushRoom(v6));
    for (const [index, stale] of [
      { summary: { ...summary, rev: 5 }, summary_rev: 5 },
      { summary: { ...summary, rev: 5 }, summary_rev: undefined },
      { summary: { ...summary, rev: 6, content: "Older copy" } },
      { summary: null, summary_rev: 6 },
      { summary: null, summary_rev: undefined },
      { summary: { ...summary, rev: 8 }, summary_rev: 8, authority_epoch: 1, authority_hub_id: "hub-1" },
    ].entries()) {
      const metadata = { title: `Renamed ${index}`, updated_at: room.updated_at + 10 + index };
      await act(async () => pushRoom({ ...v6, ...stale, ...metadata }));
      expect(model().rooms[0]).toEqual({ ...v6, ...metadata });
    }
    const transferred = { ...room, summary: { ...summary, rev: 1 }, authority_epoch: 3, authority_hub_id: "hub-3" };
    await act(async () => pushRoom(transferred));
    expect(model().rooms[0]).toEqual(transferred);
  });

  it("retains the clear revision when WS omits summary and an older or equal version follows", async () => {
    const model = await mountController();
    const cleared = { ...emptyRoom, summary_rev: 6 };
    await act(async () => pushRoom(cleared));
    expect(model().rooms[0]).toEqual(cleared);
    for (const rev of [5, 6]) {
      await act(async () => pushRoom({ ...room, summary: { ...summary, rev } }));
      expect(model().rooms[0]).toEqual(cleared);
    }
    const recreated = { ...room, summary: { ...summary, rev: 7 } };
    await act(async () => pushRoom(recreated));
    expect(model().rooms[0]).toEqual(recreated);
  });

  it("ignores a pending DELETE after an epoch change even when the visible revision repeats", async () => {
    const model = await mountController(room);
    const pending = Promise.withResolvers<Room>();
    vi.spyOn(api, "deleteRoomSummary").mockReturnValueOnce(pending.promise);
    const write = model().handleDeleteRoomSummary(room.id, 4);
    const transferred = { ...room, summary: { ...summary, content: "New authority" }, authority_epoch: 1 };
    await act(async () => {
      pushRoom(transferred);
      pending.resolve({ ...emptyRoom, summary_rev: 5, authority_epoch: 1 });
      await write;
    });
    expect(model().rooms[0]).toEqual(transferred);
  });

  it("keeps a pending write valid across metadata updates and another room's WS changes", async () => {
    const model = await mountController();
    const pending = Promise.withResolvers<Room>();
    vi.spyOn(api, "putRoomSummary").mockReturnValueOnce(pending.promise);
    const write = model().handlePutRoomSummary(room.id, { content: "Saved", base_rev: 4 });
    const renamed = { ...room, title: "Renamed", updated_at: room.updated_at + 1 };
    const saved = { ...room, summary: { ...summary, content: "Saved", rev: 5 }, summary_rev: 5 };
    await act(async () => {
      pushRoom({ ...renamed, summary: { ...summary } });
      pushRoom({ ...other, summary });
      pending.resolve(saved);
      await write;
    });
    expect(model().rooms[0]).toEqual({ ...renamed, summary: saved.summary, summary_rev: 5 });
  });

  it("applies confirmed PUT and DELETE responses but rejects a mismatched room", async () => {
    const model = await mountController();
    const saved = { ...room, summary: { ...summary, rev: 5, content: "Changed" } };
    vi.spyOn(api, "putRoomSummary").mockResolvedValueOnce(saved);
    vi.spyOn(api, "deleteRoomSummary").mockResolvedValueOnce(other).mockResolvedValueOnce(emptyRoom);
    await act(async () => model().handlePutRoomSummary(room.id, { content: "Changed", base_rev: 4 }));
    expect(model().rooms).toEqual([saved, other]);
    await expect(model().handleDeleteRoomSummary(room.id, 5)).rejects.toThrow(en.notConfirmed);
    expect(model().rooms).toEqual([saved, other]);
    await act(async () => model().handleDeleteRoomSummary(room.id, 5));
    expect(model().rooms).toEqual([emptyRoom, other]);
  });

  it("does not retire a newer PUT when the earlier one returns first", async () => {
    const model = await mountController();
    const first = Promise.withResolvers<Room>();
    const second = Promise.withResolvers<Room>();
    vi.spyOn(api, "putRoomSummary").mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    const older = model().handlePutRoomSummary(room.id, { content: "Earlier", base_rev: 4 });
    const newer = model().handlePutRoomSummary(room.id, { content: "Latest", base_rev: 5 });
    await act(async () => {
      first.resolve({ ...room, summary: { ...summary, content: "Earlier", rev: 5 } });
      await older;
    });
    expect(model().rooms[0]).toEqual(room);
    const latest = { ...room, summary: { ...summary, content: "Latest", rev: 6 } };
    await act(async () => {
      second.resolve(latest);
      await newer;
    });
    expect(model().rooms[0]).toEqual(latest);
  });

  it("keeps the second same-room write when the first acknowledgement arrives last", async () => {
    const model = await mountController();
    const first = Promise.withResolvers<Room>();
    const second = { ...room, summary: { ...summary, content: "Latest", rev: 6 } };
    vi.spyOn(api, "putRoomSummary").mockReturnValueOnce(first.promise).mockResolvedValueOnce(second);
    const older = model().handlePutRoomSummary(room.id, { content: "Earlier", base_rev: 4 });
    await act(async () => model().handlePutRoomSummary(room.id, { content: "Latest", base_rev: 5 }));
    await act(async () => {
      first.resolve({ ...room, summary: { ...summary, content: "Earlier", rev: 5 } });
      await older;
    });
    expect(model().rooms).toEqual([second, other]);
  });

  it("does not let a late DELETE erase a newer summary received over the room stream", async () => {
    const model = await mountController();
    const pending = Promise.withResolvers<Room>();
    vi.spyOn(api, "deleteRoomSummary").mockReturnValueOnce(pending.promise);
    const write = model().handleDeleteRoomSummary(room.id, 4);
    const newer = { ...room, summary: { ...summary, content: "Recreated", rev: 6 } };
    await act(async () => {
      connection.receive({ type: "room_updated", payload: newer });
      pending.resolve(emptyRoom);
      await write;
    });
    expect(model().rooms).toEqual([newer, other]);
  });

  it.each(["put", "delete"])("retires a pending %s across batched A → B → A navigation", async action => {
    const model = await mountController();
    const pending = Promise.withResolvers<Room>();
    vi.spyOn(api, "putRoomSummary").mockReturnValue(pending.promise);
    vi.spyOn(api, "deleteRoomSummary").mockReturnValue(pending.promise);
    const write = action === "put" ? model().handlePutRoomSummary(room.id, { content: "Old", base_rev: 4 })
      : model().handleDeleteRoomSummary(room.id, 4);
    await act(async () => {
      model().navigate({ tab: "rooms", roomId: other.id });
      model().navigate({ tab: "rooms", roomId: room.id });
      pending.resolve(action === "put" ? { ...room, summary: { ...summary, content: "Old", rev: 5 } } : emptyRoom);
      await write;
    });
    expect(model().selectedRoomId).toBe(room.id);
    expect(model().rooms).toEqual([room, other]);
  });
});
