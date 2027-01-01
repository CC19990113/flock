import { act } from "react";
import { afterEach, expect, it, vi } from "vitest";
import * as backend from "../../../src/api";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import * as conversation from "../../../src/components/ai-elements/conversation";
import { UiTooltipProvider } from "../../../src/components/ui/Tooltip";
import { ConnectedRoomsWorkspace } from "../../../src/features/rooms/ConnectedRoomsWorkspace";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { DesktopProvider } from "../../../src/runtime";
import { getScopeId, resetScope } from "../../../src/runtime/scope";
import type { ChatMessage, DeliveryRecord, WsUiEvent } from "../../../src/types";
import { federation, message, peer, room, status } from "../shared/data";
import { keyboardHost } from "../shared/keyboardHost";

vi.mock("../../../src/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("../../../src/runtime/updates", () => ({ useUpdates: () => ({}) }));
vi.mock("../../../src/app/SettingsCenter", () => ({ useSettingsCenter: () => ({ openSettings: vi.fn() }) }));

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

const { api } = backend;
const other = { ...room, id: "room-b", title: "Room B" };
const rooms = [room, other];
const request: ChatMessage = { ...message, channel_id: "main", from_peer: "human", content: "First request" };
const incoming = { ...request, id: "incoming", created_at: request.created_at + 1, content: "Follow-up" };
const inB = { ...request, room_id: other.id, id: "in-b", content: "Only in B" };
const queued: DeliveryRecord = {
  id: "delivery-a", room_id: room.id, message_id: request.id, from_peer: request.from_peer,
  target_peer: "reviewer", session_strategy: { kind: "auto" }, status: "queued",
  attempts: 0, created_at: request.created_at, updated_at: request.created_at,
};
const delivered: DeliveryRecord = {
  ...queued, status: "delivered", attempts: 1, updated_at: queued.updated_at + 1,
};

class Socket {
  onopen!: () => void;
  onclose!: () => void;
  onmessage!: (frame: { data: string }) => void;
  close = vi.fn();
  private seq = 0;

  async frame(event: WsUiEvent) {
    await act(async () => this.onmessage({ data: JSON.stringify({ ...event, seq: ++this.seq }) }));
  }

  snapshot(deliveries: DeliveryRecord[]) {
    return this.frame({ type: "snapshot", payload: { paused: false, peers: [], sessions: [], rooms, deliveries } });
  }
}

const writes = [
  "sendMessage", "sendRoomMessage", "retryDelivery", "cancelDelivery", "resolveApproval",
  "createRoom", "updateRoom", "deleteRoom",
] as const;

afterEach(async () => {
  await act(async () => { resetScope(); });
  vi.useRealTimers();
  for (const key of writes) expect(vi.mocked(api[key]).mock.calls.length, key).toBe(0);
  expect(vi.mocked(fetch).mock.calls.map(([url]) => new URL(String(url)).pathname), "unmocked HTTP calls").toEqual([]);
});

async function mount(firstHistory: Promise<ChatMessage[]> = Promise.resolve([request])) {
  vi.useFakeTimers();
  invoke.mockReset();
  const ui = await keyboardHost();
  // React Aria checks the window's element types. The board treats zero size as unmeasured.
  Object.assign(window, { HTMLElement: ui.container.constructor });
  vi.stubGlobal("SVGElement", class {});
  Object.assign(ui.container.constructor.prototype, { offsetWidth: 0, offsetHeight: 0 });
  const sockets: Socket[] = [];
  vi.stubGlobal("WebSocket", class extends Socket {
    constructor() { super(); sockets.push(this); }
  });
  vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new Error("Unexpected network request")));
  for (const key of writes) vi.spyOn(api, key).mockRejectedValue(new Error("Read-only room"));
  vi.spyOn(backend, "isTauriEnv").mockReturnValue(true);
  vi.spyOn(api, "healthz").mockResolvedValue({ ok: true, version: "test", paused: false, pid: 1 });
  vi.spyOn(api, "status").mockResolvedValue({ ...status, peers: [] });
  // Start the first history read from the WS baseline, never from bootstrap.
  vi.spyOn(api, "listRooms").mockResolvedValue([]);
  vi.spyOn(api, "listRoomChannels").mockResolvedValue([]);
  const list = vi.spyOn(api, "listDeliveries").mockResolvedValue([]);
  vi.spyOn(api, "listGoals").mockResolvedValue([]);
  vi.spyOn(api, "listSchedules").mockResolvedValue([]);
  vi.spyOn(api, "listModules").mockResolvedValue([]);
  vi.spyOn(api, "listPendingApprovals").mockResolvedValue([]);
  vi.spyOn(api, "getFederationStatus").mockResolvedValue(federation);
  vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
  vi.spyOn(api, "sessionGraphSetup").mockResolvedValue({
    initialized: true, enabled_sources: [], syncing: false, updated_at: 0,
  });
  vi.spyOn(api, "getRoomUsage").mockRejectedValue(new Error("Usage unavailable"));
  const read = vi.spyOn(api, "listRoomMessages")
    .mockReturnValueOnce(firstHistory)
    .mockImplementation(async id => id === room.id ? [request] : [inB]);

  let model!: Controller;
  function Screen() {
    model = useDesktopController(getScopeId());
    return (
      <DesktopProvider value={model.desktop}>
        <ConnectedRoomsWorkspace model={model} />
      </DesktopProvider>
    );
  }
  await ui.render(<PreferencesProvider><UiTooltipProvider><Screen /></UiTooltipProvider></PreferencesProvider>);
  expect(sockets).toHaveLength(1);
  const [first] = sockets;
  await act(async () => first.onopen());
  vi.mocked(api.listRooms).mockResolvedValue(rooms);
  await first.snapshot([queued]);
  list.mockClear().mockResolvedValue([queued]);
  expect(read.mock.calls.map(([id]) => id)).toEqual([room.id]);

  // A board node can collect several messages from the same sender.
  const nodes = () => ui.nodes("button").filter(node => node.hasAttribute("data-flow-node-id"));
  const visibleIds = () => nodes().flatMap(node => node.getAttribute("data-message-ids")?.split(",") ?? [])
    .filter(Boolean).sort();
  async function select(id: string) {
    const row = ui.nodes("button").find(node => node.getAttribute("data-room-id") === id);
    expect(row, "selectable room " + id).toBeDefined();
    await ui.fire(row!, "click");
    expect(model.selectedRoomId).toBe(id);
  }
  function deliveryState() {
    return {
      records: model.deliveries.map(({ id, target_peer, status, updated_at }) =>
        ({ id, target_peer, status, updated_at })),
      board: nodes().map(node => node.getAttribute("data-status")).sort(),
    };
  }
  const orderedIds = () => nodes().flatMap(node => node.getAttribute("data-message-ids")?.split(",") ?? [])
    .filter(Boolean);
  return { get model() { return model; }, ui, sockets, first, read, list, select, deliveryState, visibleIds, orderedIds };
}

it.each(["HTTP first", "WS first"])("RC-14 merges one history page and duplicate pushes once (%s)", async order => {
  const history = Promise.withResolvers<ChatMessage[]>();
  const app = await mount(history.promise);
  const finish = () => act(async () => history.resolve([request]));
  if (order === "HTTP first") await finish();
  await app.first.frame({ type: "message_created", payload: incoming });
  await app.first.frame({ type: "message_created", payload: incoming });
  if (order === "WS first") {
    expect(app.visibleIds()).toEqual([incoming.id]);
    await finish();
  }
  expect(app.visibleIds()).toEqual([request.id, incoming.id].sort());
  expect(app.model.messages).toEqual([request, incoming]);
});

it("RC-14 isolates the active room when A finishes after selecting B", async () => {
  const late = Promise.withResolvers<ChatMessage[]>();
  const app = await mount(late.promise);
  await app.select(other.id);
  expect(app.read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  expect(app.visibleIds()).toEqual([inB.id]);
  await app.first.frame({ type: "message_created", payload: incoming });
  await act(async () => late.resolve([{ ...request, id: "obsolete" }]));
  expect(app.model.selectedRoomId).toBe(other.id);
  expect(app.visibleIds()).toEqual([inB.id]);
  expect(app.model.messages.map(m => m.id).sort()).toEqual([inB.id, incoming.id].sort());

  app.read.mockResolvedValueOnce([request, incoming]);
  await app.select(room.id);
  expect(app.read.mock.calls.map(([id]) => id)).toEqual([room.id, other.id, room.id]);
  expect(app.visibleIds()).toEqual([request.id, incoming.id].sort());
});

it.each(["rejected", "stale"])("RC-14 retains WS messages across a %s history refresh", async outcome => {
  const app = await mount();
  const history = Promise.withResolvers<ChatMessage[]>();
  app.read.mockReturnValueOnce(history.promise);
  await app.first.frame({ type: "message_created", payload: incoming });
  expect(app.visibleIds()).toEqual([request.id, incoming.id].sort());
  await act(async () => app.model.refreshAll());
  expect(app.read).toHaveBeenCalledTimes(2);
  const newer = { ...incoming, id: "newer", content: "One more", created_at: incoming.created_at + 1 };
  await app.first.frame({ type: "message_created", payload: newer });
  const ids = [request.id, incoming.id, newer.id].sort();
  expect(app.visibleIds()).toEqual(ids);
  await act(async () => {
    if (outcome === "rejected") history.reject(new Error("History unavailable"));
    else history.resolve([request]);
  });
  expect(app.model.failedReads.includes("messages")).toBe(outcome === "rejected");
  expect({
    board: app.visibleIds(),
    controller: app.model.messages.map(m => m.id).sort(),
  }).toEqual({ board: ids, controller: ids });
});

type Mounted = Awaited<ReturnType<typeof mount>>;

async function completeDelivery(app: Mounted) {
  expect(app.model.deliveries).toEqual([queued]);
  expect(app.deliveryState().board).toContain("delivering");
  await app.first.frame({ type: "delivery_updated", payload: delivered });
  expect(app.model.deliveries).toEqual([delivered]);
  expect(app.deliveryState().board).toEqual(["completed", "sent"]);
  return app.deliveryState();
}

it("RC-14 ignores an older in-flight delivery list and replay after a newer WS update", async () => {
  const app = await mount();
  const list = Promise.withResolvers<DeliveryRecord[]>();
  app.list.mockReturnValueOnce(list.promise);
  let refresh!: Promise<void>;
  await act(async () => { refresh = app.model.refreshAll(); });
  expect(app.list).toHaveBeenCalledOnce();
  const completed = await completeDelivery(app);
  await act(async () => {
    list.resolve([queued]);
    await refresh;
  });
  expect(app.deliveryState()).toEqual(completed);
  await app.first.frame({ type: "delivery_updated", payload: queued });
  expect(app.deliveryState()).toEqual(completed);
});

it("RC-14 rejects a stale delivery version on a later HTTP refresh", async () => {
  const app = await mount();
  const completed = await completeDelivery(app);
  await act(async () => app.model.refreshAll());
  expect(app.list).toHaveBeenCalledOnce();
  expect(app.deliveryState()).toEqual(completed);
});

it.each(["current", "stale"])("RC-14 keeps the latest delivery across a %s reconnect snapshot", async version => {
  const app = await mount();
  const completed = await completeDelivery(app);
  await act(async () => app.first.onclose());
  expect(app.model.reconnecting).toBe(true);
  await act(async () => vi.advanceTimersByTimeAsync(1000));
  expect(app.sockets).toHaveLength(2);
  const second = app.sockets[1];
  // Hold the recovery poll so the only possible rollback here is the WS snapshot.
  const recovery = Promise.withResolvers<DeliveryRecord[]>();
  app.list.mockReturnValueOnce(recovery.promise);
  await act(async () => second.onopen());
  expect(app.list).toHaveBeenCalledOnce();
  expect(app.deliveryState()).toEqual(completed);
  app.read.mockResolvedValueOnce([request, incoming]);
  await second.snapshot([version === "current" ? delivered : queued]);
  const atSnapshot = app.deliveryState();
  expect(app.model.online).toBe(true);
  expect(app.model.reconnecting).toBe(false);
  expect(app.read).toHaveBeenCalledTimes(2);
  expect(app.visibleIds()).toEqual([request.id, incoming.id].sort());
  await act(async () => recovery.resolve([queued]));
  expect(app.deliveryState()).toEqual(atSnapshot);
  expect(atSnapshot).toEqual(completed);
});

const page = (messages: ChatMessage[], has_more: boolean) => Object.assign([...messages], { has_more });

it("keeps the Hub's tied order across older pages, a reconnect gap and a concurrent duplicate push", async () => {
  const rows = Array.from({ length: 506 }, (_, i) => ({ ...request, id: String(999 - i) }));
  const app = await mount(Promise.resolve(page(rows.slice(2, 5), true)));
  expect(app.orderedIds()).toEqual(["997", "996", "995"]);
  app.read.mockResolvedValueOnce(page(rows.slice(0, 2), false));
  await act(async () => { await app.model.roomHistory?.loadOlder(); });
  expect(app.read.mock.calls[1][2]?.before_message_id).toBe("997");
  expect(app.orderedIds()).toEqual(rows.slice(0, 5).map(m => m.id));

  await app.first.frame({ type: "message_created", payload: rows[505] });
  const delayed = Promise.withResolvers<ChatMessage[]>();
  app.read.mockReturnValueOnce(delayed.promise);
  for (let i = 105; i < rows.length; i += 100) {
    app.read.mockResolvedValueOnce(page(rows.slice(i, i + 100), i + 100 < rows.length));
  }
  await app.first.snapshot([queued]);
  await app.first.frame({ type: "message_created", payload: rows[105] });
  await act(async () => delayed.resolve(page(rows.slice(5, 105), true)));
  expect(app.read.mock.calls.slice(2).map(args => args[2]?.after_message_id))
    .toEqual([4, 104, 204, 304, 404, 504].map(i => rows[i].id));
  expect(app.model.messages.map(m => m.id)).toEqual(rows.map(m => m.id));
  expect(app.orderedIds()).toEqual(rows.map(m => m.id));
});

it("aborts an older page on a room change, even if transport resolves afterwards", async () => {
  const app = await mount(Promise.resolve(page([request], true)));
  const delayed = Promise.withResolvers<ChatMessage[]>();
  app.read.mockReturnValueOnce(delayed.promise);
  await act(async () => { void app.model.roomHistory?.loadOlder(); });
  await app.select(other.id);
  expect(app.read.mock.calls[1][2]?.signal?.aborted).toBe(true);
  await act(async () => delayed.resolve(page([incoming], false)));
  expect(app.visibleIds()).toEqual([inB.id]);
  expect(app.model.messages).not.toContainEqual(incoming);
});

it("stops a looping cursor, keeps committed pages and retries the last confirmed anchor", async () => {
  const app = await mount(Promise.resolve(page([request], false)));
  app.read.mockResolvedValueOnce(page([incoming], true)).mockResolvedValueOnce(page([incoming], true));
  await app.first.snapshot([queued]);
  expect(app.model.failedReads).toContain("messages");
  expect(app.orderedIds()).toEqual([request.id, incoming.id]);
  app.read.mockResolvedValueOnce(page([], false));
  await act(async () => app.model.refreshAll());
  expect(app.read.mock.calls.at(-1)?.[2]?.after_message_id).toBe(incoming.id);
  expect(app.model.failedReads).not.toContain("messages");
});

it("uses a single bounded expansion on a legacy Hub", async () => {
  const rows = Array.from({ length: 500 }, (_, i) => ({ ...request, id: String(i) }));
  const app = await mount(Promise.resolve(rows.slice(-100)));
  app.read.mockResolvedValueOnce(rows);
  await act(async () => { await app.model.roomHistory?.loadOlder(); });
  expect(app.read.mock.calls.map(args => args[1])).toEqual([undefined, 500]);
  expect(app.model.roomHistory).toMatchObject({ hasOlder: false, legacyLimit: 500 });
  expect(app.orderedIds()).toEqual(rows.map(m => m.id));
});

it("keeps a terminal receipt through tied events and a truncated list but honors a real retry", async () => {
  const app = await mount();
  await completeDelivery(app);
  const replay = { ...queued, updated_at: delivered.updated_at, attempts: delivered.attempts };
  await app.first.frame({ type: "delivery_updated", payload: replay });
  expect(app.model.deliveries).toEqual([delivered]);
  await app.first.snapshot([]);
  expect(app.model.deliveries).toEqual([]);
  expect(app.deliveryState().board).toEqual(["completed", "sent"]);
  await app.first.snapshot([replay]);
  expect(app.deliveryState().board).toEqual(["completed", "sent"]);
  await app.first.frame({ type: "delivery_updated", payload: { ...queued, updated_at: delivered.updated_at + 1 } });
  expect(app.deliveryState().board).toContain("delivering");
});

async function openChat(app: Mounted) {
  Object.assign(app.ui.container.querySelector("[data-timeline-v2]")!.style, { removeProperty: vi.fn() });
  const chat = app.ui.nodes("button").find(b => b.getAttribute("data-view-mode") === "chat")!;
  await app.ui.fire(chat, "click");
}

it.each(["final", "message"] as const)("T10 reprojects an answer as %s without another unread message", async purpose => {
  const estimated = { input_tokens: 0, output_tokens: 8, cache_read_tokens: 0, cache_write_tokens: 0,
    total_tokens: 8, estimated: true };
  const answer: ChatMessage = { ...incoming, from_peer: peer.id, reply_to: request.id, content: "Initial result",
    purpose: "answer", request_id: request.id, turn_id: "turn", token_usage: estimated };
  const revised: ChatMessage = { ...answer, purpose, attachments: [{ name: "proof.txt", text: "checked" }],
    token_usage: { ...estimated, estimated: false, output_tokens: 73, total_tokens: 73 } };
  const follow = vi.spyOn(conversation, "ConversationScrollButton");
  const app = await mount(Promise.resolve(page([request], false)));
  await openChat(app);
  const viewport = app.ui.container.querySelector("[data-room-timeline]")!;
  for (const el of viewport.all()) Object.assign(el.children, { item: (i: number) => el.children[i] ?? null });
  Object.assign(viewport, { scrollTop: 50, clientHeight: 200, scrollHeight: 600 });
  await act(async () => {
    const frames = vi.mocked(requestAnimationFrame).mockClear();
    viewport.dispatchEvent(new Event("scroll"));
    for (const [frame] of frames.mock.calls.slice()) frame(1);
  });
  const push = (payload: ChatMessage) => app.first.frame({ type: "message_created", payload });
  const amend = (payload: ChatMessage) => app.first.frame({ type: "message_updated", payload });
  await push({ ...answer, attachments: undefined } as unknown as ChatMessage);
  expect(app.model.messages.at(-1)?.attachments).toEqual([]);
  const row = () => app.ui.container.querySelector('[data-message-id="incoming"]')!;
  const key = row().getAttribute("data-row-key");
  await app.ui.fire(row().querySelector("[data-ai-card-toggle]")!, "click");
  expect(row().querySelector("[data-token-usage]")?.getAttribute("data-estimated")).toBe("true");
  expect(follow.mock.calls.at(-1)?.[0].unreadCount).toBe(1);
  const late = Promise.withResolvers<ChatMessage[]>();
  app.read.mockReturnValueOnce(late.promise);
  await act(async () => { void app.model.refreshAll(); });
  const usage = vi.mocked(api.getRoomUsage).mockClear();
  invoke.mockClear();
  // A live correction and a historical correction must both survive replay
  // of the initial answer, retaining the same expanded card and row key.
  expect(app.read.mock.calls.at(-1)?.[2]?.after_message_id).toBe(request.id);
  if (purpose === "final") {
    await amend({ ...answer, purpose });
    await amend({ ...answer, token_usage: revised.token_usage });
    await amend({ ...answer, attachments: revised.attachments });
    await amend(revised);
    expect(app.model.messages).toEqual([request, revised]);
  }
  await act(async () => late.resolve(page([purpose === "message" ? revised : answer], false)));
  expect(app.model.messages).toEqual([request, revised]);
  await push(answer);
  await push(revised);
  await push({ ...answer, attachments: undefined } as unknown as ChatMessage);
  expect(app.model.messages).toEqual([request, revised]);
  expect(app.ui.container.querySelectorAll('[data-message-id="incoming"]')).toHaveLength(1);
  expect(row().getAttribute("data-row-key")).toBe(key);
  expect(row().querySelector("[data-room-direction]")?.textContent).toContain(purpose === "final" ? "Final result" : "Message");
  expect(row().textContent).toContain("Initial result");
  expect(row().textContent).toContain("proof.txt");
  expect(row().querySelector("[data-token-usage]")?.getAttribute("data-estimated")).toBe("false");
  expect(row().querySelector("[data-token-usage]")?.textContent).toContain("73");
  expect(usage).toHaveBeenCalledOnce();
  expect(follow.mock.calls.at(-1)?.[0].unreadCount).toBe(1);
  expect(invoke).not.toHaveBeenCalled();
  expect(app.ui.role("alert")).toHaveLength(0);
  if (purpose === "message") {
    const explicit: ChatMessage = { ...answer, id: "distinct", purpose: "final", content: "Different final",
      created_at: answer.created_at + 1 };
    await push(explicit);
    await push(answer);
    await push(explicit);
    expect(app.model.messages).toEqual([request, revised, explicit]);
    expect(app.ui.container.querySelectorAll("[data-message-id]").map(node => node.getAttribute("data-message-id")))
      .toEqual([request.id, answer.id, explicit.id]);
    expect(row().textContent).toContain("Initial result");
    expect(follow.mock.calls.at(-1)?.[0].unreadCount).toBe(2);
  }
  // Resume following so this reader's saved offset cannot affect another visit.
  await act(async () => follow.mock.calls.at(-1)?.[0].onPress?.());
  expect(follow.mock.calls.at(-1)?.[0].unreadCount).toBe(0);
});

it("shows explicit RC-07 direction, separate receipts and unknown legacy values in chat without consuming", async () => {
  const directed = {
    ...request, actor: "author", targets: ["reviewer", "writer"], expected_reply_to: "lead",
    requires_action_for: [], action_required: false,
  };
  const app = await mount(Promise.resolve([directed, { ...incoming, content: "@writer" }]));
  app.read.mockResolvedValueOnce([directed, { ...incoming, content: "@writer" }]);
  await app.first.snapshot([delivered, { ...delivered, id: "second", target_peer: "writer", status: "failed" }]);
  await openChat(app);
  const panels = app.ui.container.querySelectorAll("[data-room-direction]");
  expect(panels).toHaveLength(2);
  expect(panels[0].textContent).toContain("author");
  expect(panels[0].textContent).toContain("lead");
  expect(panels[0].getAttribute("data-action-required")).toBe("false");
  expect(panels[0].getAttribute("data-request-stage")).toBe("unknown");
  expect(panels[0].querySelectorAll("[data-target-status]").map(n => n.getAttribute("data-target-status")))
    .toEqual(["delivered", "failed"]);
  expect(panels[1].getAttribute("data-action-required")).toBe("unknown");
  expect(panels[1].textContent).not.toContain("writer");
});

it("offers bounded history in chat and loads the older page on the scroll surface", async () => {
  const app = await mount(Promise.resolve(page([incoming], true)));
  app.read.mockResolvedValueOnce(page([request], false));
  await openChat(app);
  const viewport = app.ui.container.querySelector("[data-room-timeline]")!;
  // keyboardHost uses arrays instead of a browser's HTMLCollection.
  for (const el of viewport.all()) Object.assign(el.children, { item: (i: number) => el.children[i] ?? null });
  const anchor = viewport.querySelector("[data-message-id]")!;
  vi.spyOn(anchor, "getBoundingClientRect").mockImplementation(() => ({
    height: 80, top: viewport.querySelectorAll("[data-message-id]").indexOf(anchor) * 80,
  }));
  Object.assign(viewport, { scrollTop: 0, clientHeight: 200, scrollHeight: 600 });
  await act(async () => { viewport.dispatchEvent(new Event("scroll")); });
  expect(app.read.mock.calls[1]?.[2]?.before_message_id).toBe(incoming.id);
  expect(viewport.scrollTop).toBe(80);
  expect(app.ui.container.querySelectorAll("[data-message-id]").map(n => n.getAttribute("data-message-id")))
    .toEqual([request.id, incoming.id]);
});

it("keeps stop results on the board after an older queue snapshot", async () => {
  const stopped = {
    ...request, request_id: "stop-id", turn_id: "stop-turn", request_stopped: true,
    deliveries: [
      { ...queued, status: "cancelled" as const, updated_at: queued.updated_at + 2 },
      { ...queued, id: "remote", target_peer: "writer", status: "remote_waiting" as const },
    ],
  };
  const app = await mount(Promise.resolve(page([stopped], false)));
  app.read.mockResolvedValueOnce(page([], false));
  await app.first.snapshot([queued]);
  expect(app.deliveryState().board).toEqual(["stopped", "stopped", "unconfirmed"]);
  expect(app.ui.container.querySelector('[data-flow-status-pill="unconfirmed"]')?.textContent).toContain("Stop unconfirmed");
  expect(app.ui.container.querySelector("[data-flow-node-id]")?.getAttribute("data-request-stage")).toBe("stopped");
});

it("retains a stop for an ID lookup outside the page without advancing the channel cursor", async () => {
  vi.stubGlobal("CSS", { escape: (key: string) => key });
  vi.spyOn(backend, "hasAdminToken").mockReturnValue(true);
  const older = { ...request, request_id: "old-request", turn_id: "old-turn", targets: ["reviewer"] };
  const app = await mount(Promise.resolve(page([incoming], true)));
  app.read.mockResolvedValueOnce([older]).mockResolvedValue(page([], false));
  await openChat(app);
  await act(async () => { app.model.navigate({ tab: "rooms", roomId: room.id, messageId: older.id }); });
  expect(app.read.mock.calls[1][2]?.message_id).toBe(older.id);
  expect(app.model.messages.map(m => m.id)).toEqual([older.id, incoming.id]);
  vi.spyOn(api, "stopRequest").mockResolvedValue({
    request_id: older.request_id, stopped: true, deliveries: [{ ...queued, status: "cancelled", updated_at: queued.updated_at + 2 }],
  });
  await act(async () => { app.model.interactionFor(room.id).enable(true); });
  await act(async () => { await app.model.handleStopRequest(room.id, older.request_id); });
  await app.first.snapshot([queued]);
  const row = app.ui.container.querySelector(`[data-message-id="${older.id}"]`)!;
  expect(row.querySelector("[data-room-direction]")?.getAttribute("data-request-stage")).toBe("stopped");
  expect(row.querySelector("[data-stop-status]")?.getAttribute("data-stop-status")).toBe("stopped");
  await act(async () => { await app.model.roomHistory?.loadOlder(); });
  expect(app.read.mock.calls.at(-1)?.[2]?.before_message_id).toBe(incoming.id);
});

const group: ChatMessage = {
  ...request, targets: ["reviewer", "writer"], request_id: request.id, turn_id: null,
  request_status: "pending_answer", request_status_rev: 0,
};

it("shows multi-target request progress on the human message in both the board and chat", async () => {
  const app = await mount(Promise.resolve(page([group], false)));
  const board = () => app.ui.container.querySelector("[data-flow-node-id]")!;
  expect(board().getAttribute("data-request-stage")).toBe("pending_answer");
  expect(board().textContent).toContain("Awaiting answer");
  await app.first.frame({ type: "delivery_updated", payload: delivered });
  expect(board().getAttribute("data-request-stage")).toBe("pending_answer");
  const failed: DeliveryRecord = {
    ...delivered, id: "writer", target_peer: "writer", status: "failed",
    request_id: group.id, request_status: "partial_success", request_status_rev: 1,
  };
  await app.first.frame({ type: "delivery_updated", payload: failed });
  expect(board().getAttribute("data-request-stage")).toBe("partial_success");
  expect(board().textContent).toContain("Request partially delivered");
  await openChat(app);
  const panel = () => app.ui.container.querySelector("[data-room-direction]")!;
  expect(panel().getAttribute("data-request-stage")).toBe("partial_success");
  expect(panel().textContent).toContain("Request partially delivered");
  expect(panel().querySelectorAll("[data-target-status]").map(node => node.getAttribute("data-target-status")).sort())
    .toEqual(["delivered", "failed"]);
  const retry: DeliveryRecord = { ...failed, attempts: 2, status: "queued", updated_at: failed.updated_at + 1,
    request_status: "pending_answer", request_status_rev: 2 };
  await app.first.frame({ type: "delivery_updated", payload: retry });
  app.read.mockResolvedValue(page([], false));
  await app.first.snapshot([delivered, failed]);
  await app.first.frame({ type: "message_updated", payload: group });
  expect(panel().getAttribute("data-request-stage")).toBe("pending_answer");
  await app.first.snapshot([{ ...failed, request_status: "unconfirmed", request_status_rev: 3 }]);
  expect(panel().getAttribute("data-request-stage")).toBe("unconfirmed");
  await app.first.frame({ type: "delivery_updated", payload: {
    ...retry, request_status: "stopped", request_status_rev: 4,
  } });
  expect(panel().getAttribute("data-request-stage")).toBe("stopped");
  expect(panel().querySelectorAll("[data-stop-status]").map(node => node.getAttribute("data-stop-status")))
    .toContain("unconfirmed");
});

it("updates all messages for the same request, isolating child and other-room projections", async () => {
  const progress: ChatMessage = { ...incoming, from_peer: "reviewer", request_id: group.id, turn_id: "turn",
    request_status: "pending_summary", request_status_rev: 1 };
  const child: ChatMessage = { ...progress, id: "child", request_id: "sub", request_status: "failed",
    root_request_id: group.id, root_request_status: "partial_success", root_request_status_rev: 2 };
  const app = await mount(Promise.resolve(page([group], false)));
  await app.first.frame({ type: "message_created", payload: progress });
  expect(app.model.messages[0].request_status).toBe("pending_summary");
  await app.first.frame({ type: "message_created", payload: child });
  await app.first.frame({ type: "message_updated", payload: { ...group, room_id: other.id, id: inB.id,
    request_status: "stopped", request_status_rev: 99 } });
  const states = () => app.model.messages.filter(m => m.room_id === room.id).map(m => m.request_status);
  expect(states()).toEqual(["partial_success", "partial_success", "failed"]);
  await app.first.frame({ type: "delivery_updated", payload: {
    ...delivered, message_id: child.id, id: "child-delivery", request_id: "sub",
    request_status: "pending_answer", request_status_rev: 2,
    root_request_id: group.id, root_request_status: "delivered", root_request_status_rev: 3,
  } });
  await app.first.frame({ type: "message_updated", payload: child });
  expect(states()).toEqual(["delivered", "delivered", "pending_answer"]);
  await openChat(app);
  const panel = app.ui.container.querySelector('[data-message-id="child"]')!.querySelector("[data-room-direction]")!;
  expect(panel.getAttribute("data-request-stage")).toBe("pending_answer");
  expect(panel.getAttribute("data-root-request-stage")).toBe("delivered");
  expect(panel.textContent).toContain("Request delivered");
});

it("keeps known request outcomes on conflicting equal revisions and propagates legacy stops", async () => {
  const progress = { ...incoming, request_id: group.id, turn_id: "turn" };
  const app = await mount(Promise.resolve(page([group, progress], false)));
  await app.first.frame({ type: "delivery_updated", payload: { ...delivered,
    request_id: group.id, request_status: "delivered", request_status_rev: 0 } });
  expect(app.model.messages.map(row => row.request_status)).toEqual(["pending_answer", "pending_answer"]);
  await app.first.frame({ type: "message_updated", payload: { ...progress, request_stopped: true } });
  await app.first.frame({ type: "message_updated", payload: group });
  await openChat(app);
  expect(app.ui.container.querySelectorAll("[data-room-direction]").map(node => node.getAttribute("data-request-stage")))
    .toEqual(["stopped", "stopped"]);
});

it("keeps a request update received before the first historical page", async () => {
  const history = Promise.withResolvers<ChatMessage[]>();
  const app = await mount(history.promise);
  await app.first.frame({ type: "delivery_updated", payload: { ...delivered,
    request_id: group.id, request_status: "failed", request_status_rev: 5 } });
  await app.first.frame({ type: "delivery_updated", payload: { ...delivered, updated_at: delivered.updated_at + 1 } });
  await act(async () => history.resolve(page([group], false)));
  expect(app.model.messages[0]).toMatchObject({ request_status: "failed", request_status_rev: 5 });
});

it("only labels request stages backed by explicit request identity", async () => {
  const stages = ["pending_answer", "pending_summary", "delivered"] as const;
  const rows = stages.map((request_status, i) => ({
    ...request, id: "stage-" + i, request_id: "req-" + i, turn_id: "turn-" + i, request_status,
  }));
  const malformed = { ...incoming, actor: {}, targets: [42], action_required: "false",
    request_status: "delivered", reply_to: request.id } as unknown as ChatMessage;
  const app = await mount(Promise.resolve([...rows, malformed]));
  expect(app.ui.container.querySelector("[data-flow-node-id]")?.getAttribute("data-request-stage"))
    .toBe("unknown");
  await openChat(app);
  const panels = app.ui.container.querySelectorAll("[data-room-direction]");
  expect(panels.map(p => p.getAttribute("data-request-stage"))).toEqual([...stages, "unknown"]);
  expect(panels[3].getAttribute("data-action-required")).toBe("unknown");
  expect(panels[3].textContent).not.toContain("42");
});

it("never reshuffles confirmed ties during a pending stream handoff", async () => {
  const confirmed = ["z", "b", "a"].map(id => ({ ...request, id }));
  const app = await mount(Promise.resolve(page(confirmed, false)));
  const { orderedRoomMessages } = await import("../../../src/features/rooms/stream/view");
  const pending = { ...incoming, id: "aa" };
  expect(orderedRoomMessages(room.id, app.model.messages, [pending]).map(m => m.id)).toEqual(["z", "b", "a", "aa"]);
  expect(orderedRoomMessages(room.id, confirmed, [confirmed[1]])).toEqual(confirmed);
});

it("rejects a cyclic older page and resumes from the same cursor after retry", async () => {
  const middle = { ...request, id: "middle" };
  const app = await mount(Promise.resolve(page([incoming], true)));
  app.read.mockResolvedValueOnce(page([middle], true))
    .mockResolvedValueOnce(page([incoming], true)).mockResolvedValueOnce(page([request], false));
  await act(async () => { await app.model.roomHistory?.loadOlder(); });
  await act(async () => { await app.model.roomHistory?.loadOlder(); });
  expect(app.model.roomHistory?.olderError).toBeInstanceOf(Error);
  expect(app.orderedIds()).toEqual([middle.id, incoming.id]);
  await act(async () => { await app.model.roomHistory?.loadOlder(); });
  expect(app.read.mock.calls.at(-1)?.[2]?.before_message_id).toBe(middle.id);
  expect(app.orderedIds()).toEqual([request.id, middle.id, incoming.id]);
});

it("keeps an expanded legacy window if a slower short poll completes afterwards", async () => {
  const rows = Array.from({ length: 500 }, (_, i) => ({ ...request, id: "row-" + i }));
  const app = await mount(Promise.resolve(rows.slice(-100)));
  const delayed = Promise.withResolvers<ChatMessage[]>();
  app.read.mockReturnValueOnce(delayed.promise).mockResolvedValueOnce(rows);
  await act(async () => { void app.model.refreshAll(); });
  await act(async () => { await app.model.roomHistory?.loadOlder(); });
  await act(async () => delayed.resolve(rows.slice(-100)));
  expect(app.model.roomHistory).toMatchObject({ hasOlder: false, legacyLimit: 500 });
  expect(app.ui.container.querySelector("[data-history-limit]")?.textContent).toContain("500");
  expect(app.orderedIds()).toEqual(rows.map(m => m.id));
});

it("widens a legacy reconnect once when the previous tail fell outside the latest 100", async () => {
  const app = await mount();
  const missed = Array.from({ length: 125 }, (_, i) => ({ ...request, id: "missed-" + i }));
  app.read.mockResolvedValueOnce(missed.slice(-100)).mockResolvedValueOnce([request, ...missed]);
  await app.first.snapshot([queued]);
  expect(app.read.mock.calls.map(call => call[1])).toEqual([undefined, undefined, 500]);
  expect(app.orderedIds()).toEqual([request, ...missed].map(m => m.id));
});

it("keeps a second target from a slow list when WS advanced another target", async () => {
  const app = await mount();
  const slow = Promise.withResolvers<DeliveryRecord[]>();
  app.list.mockReturnValueOnce(slow.promise);
  let refreshing!: Promise<void>;
  await act(async () => { refreshing = app.model.refreshAll(); });
  await completeDelivery(app);
  const second = { ...queued, id: "other-delivery", target_peer: "writer", status: "failed" as const };
  await act(async () => {
    slow.resolve([queued, second]);
    await refreshing;
  });
  expect(app.model.roomDeliveries).toHaveLength(2);
  expect(app.model.roomDeliveries).toEqual(expect.arrayContaining([delivered, second]));
  expect(app.deliveryState().board).toContain("failed");
});

it("only invokes the bound native session after an explicit message action", async () => {
  const session = { peer_id: peer.id, session_id: "bound", run_state: "idle" as const, updated_at: 1 };
  const app = await mount(Promise.resolve([
    { ...message, from_session: session.session_id }, { ...message, id: "unbound" },
  ]));
  invoke.mockResolvedValue({ mode: "terminal_session", target: "Terminal" });
  vi.spyOn(api, "getPeerModels").mockRejectedValue(new Error("No models available"));
  await app.first.frame({ type: "peer_updated", payload: peer });
  await app.first.frame({ type: "session_updated", payload: session });
  await openChat(app);
  for (const toggle of app.ui.container.querySelectorAll("[data-ai-card-toggle]")) {
    await app.ui.fire(toggle, "click");
  }
  const buttons = app.ui.nodes("button").filter(b => ["Open in app", "打开原端"].includes(b.getAttribute("aria-label")!));
  expect(buttons).toHaveLength(1);
  expect(invoke.mock.calls.some(([command]) => command === "open_in_harness")).toBe(false);
  invoke.mockClear();
  const click = Object.assign(new Event("click", { bubbles: true, cancelable: true }), { detail: 0, button: 0 });
  Object.defineProperty(click, "target", { value: buttons[0] });
  await act(async () => {
    app.ui.container.dispatchEvent(click);
    // openSession loads the Tauri bridge lazily on the first click.
    await vi.dynamicImportSettled();
  });
  expect(invoke.mock.calls).toEqual([["open_in_harness", {
    harnessKind: peer.harness_kind, sessionId: session.session_id, workspacePath: null, dispatchPreference: null,
  }]]);
});
