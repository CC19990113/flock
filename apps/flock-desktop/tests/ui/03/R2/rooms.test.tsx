import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { api } from "../../../../src/api";
import { RoomsView } from "../../../../src/components/RoomsView";
import {
  RoomsPage, createDeliveryLock, createRoomStore, selectRoomItems, type RoomsPageProps,
} from "../../../../src/features/rooms";
import { groupDeliveries } from "../../../../src/features/rooms/timeline/view/DeliveryGroup";
import { roomMessages } from "../../../../src/features/rooms/timeline/view/messages";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { DesktopProvider, assertMessageParity, type Desktop } from "../../../../src/runtime";
import type { DeliveryRecord } from "../../../../src/types";
import { goal, message, peer, room } from "../../shared/data";

const delivery: DeliveryRecord = {
  id: "d1", room_id: room.id, message_id: message.id, from_peer: peer.id,
  target_peer: "partner", status: "failed", attempts: 2, last_error: "Hub is busy",
  session_strategy: { kind: "auto" }, created_at: 1, updated_at: 2,
};

function render(overrides: Partial<RoomsPageProps> = {}, desktop: Partial<Desktop> = {}, language = "en-US") {
  vi.stubGlobal("navigator", { language });
  const props: RoomsPageProps = {
    rooms: [room], selectedRoomId: room.id, onSelectRoom: vi.fn(), store: createRoomStore(),
    messages: [message], peers: [peer], sessions: [], deliveries: [], approvalAlerts: [], paused: false,
    onUpdateRoom: vi.fn(), onDeleteRoom: vi.fn(), onRetryDelivery: vi.fn(), onCancelDelivery: vi.fn(),
    ...overrides,
  };
  return renderToStaticMarkup(<PreferencesProvider>
    <DesktopProvider value={{
      scopeId: 1, route: { tab: "rooms" }, online: true, paused: false, sleeping: false,
      subscribeWs() { throw new Error("The page cannot own a WebSocket subscription"); },
      navigate: vi.fn(), ...desktop,
    }}>
      <RoomsPage {...props} />
    </DesktopProvider>
  </PreferencesProvider>);
}

describe("R2 rooms assembly", () => {
  it("exports the shell entry and R1 without replacing the fallback or adding a main or composer", () => {
    expect(RoomsPage).not.toBe(RoomsView);
    const store = createRoomStore();
    expect(selectRoomItems(room.id, [message], store.getSnapshot(room.id))).toHaveLength(1);
    const markup = render({ store });
    expect(markup).toContain("data-rooms-page");
    expect(markup).toContain('role="search"');
    expect(markup).toContain('aria-label="Search scope"');
    expect(markup).not.toMatch(/<main|<textarea|contenteditable/i);
  });

  it("renders one live row per request, preserves its key on completion and ignores foreign rooms", () => {
    const store = createRoomStore(() => 100);
    const source = {
      room_id: room.id, peer_id: peer.id, session_id: "same", message_id: "req",
      kind: "thinking" as const, delta: "first thought",
    };
    store.dispatch({ type: "stream_delta", payload: source });
    store.dispatch({ type: "stream_delta", payload: { ...source, message_id: "other", delta: "second thought" } });
    store.dispatch({ type: "stream_delta", payload: { ...source, room_id: "elsewhere", delta: "unrelated" } });
    const live = render({ store, messages: [] });
    expect(live.match(/<article/g)).toHaveLength(2);
    expect(live.match(/Working trace/g)).toHaveLength(2);
    expect(live).toContain("first thought");
    expect(live).toContain("second thought");
    expect(live).not.toContain("unrelated");
    const key = live.match(/data-row-key="([^"]+)"/)?.[1];
    expect(key).toBeTruthy();

    const final = { ...message, reply_to: "req", from_session: "same" };
    store.dispatch({ type: "message_created", payload: final });
    store.dispatch({ type: "message_created", payload: final });
    const received = render({ store, messages: [] });
    const committed = render({ store, messages: [final, final, { ...final, room_id: "elsewhere", content: "foreign" }] });
    for (const html of [received, committed]) {
      expect(html.match(/<article/g)).toHaveLength(2);
      expect(html).toContain('data-row-key="' + key + '" data-message-id="' + message.id + '"');
      expect(html).toContain("Work log");
      expect(html).toContain("1 step");
      expect(html).toContain("second thought");
      expect(html.match(/Ready for review/g)).toHaveLength(1);
      expect(html).not.toContain("foreign");
    }
  });

  it("recovers a matching final from a reconnect snapshot without consuming a second stream", () => {
    const store = createRoomStore(() => 100);
    const delta = { room_id: room.id, peer_id: peer.id, session_id: "s", message_id: "req", delta: "draft response" };
    store.dispatch({ type: "stream_delta", payload: delta });
    store.dispatch({ type: "stream_delta", payload: { ...delta, message_id: "next", delta: "still working" } });
    const final = { ...message, reply_to: "req", from_session: "s" };
    store.reconcile(room.id, [final]);
    const html = render({ store, messages: [final] });
    expect(html).not.toContain("draft response");
    expect(html).toContain("still working");
    expect(html).toContain(final.content);
    expect(html.match(/data-streaming="true"/g)).toHaveLength(1);
  });

  it("shows a loaded deep link once, with lazy records, escaped content and real attachments", () => {
    const read = vi.spyOn(api, "getMessageWorkRecord");
    const expand = vi.spyOn(api, "listRoomMessages");
    const entry = { ...message, from_session: "s", content: "<b>safe</b>", attachments: [{ name: "result.txt" }] };
    const html = render({ messages: [entry] }, { route: { tab: "rooms", roomId: room.id, messageId: entry.id } });
    expect(html).toContain('data-highlighted="true"');
    expect(html).toContain("&lt;b&gt;safe&lt;/b&gt;");
    expect(html).toContain("result.txt");
    expect(html).toContain("Work log");
    expect(html).toContain('aria-expanded="false"');
    expect(read).not.toHaveBeenCalled();
    expect(expand).not.toHaveBeenCalled();
  });

  it("keeps same-room approvals, pause and goal navigation visible without peer leakage", () => {
    const alert = { room_id: room.id, peer_id: peer.id, session_id: "s", reason: "check access" };
    const markup = render({
      paused: true, rooms: [{ ...room, goal_id: goal.goal.id }], goalDetail: goal,
      approvalAlerts: [alert, { ...alert, room_id: "elsewhere", reason: "other action" }],
    });
    expect(markup).toContain("check access");
    expect(markup).not.toContain("other action");
    expect(markup).toContain(goal.goal.title);
    expect(markup).toContain("Kill Switch Active");
  });

  it("keeps existing messages on a failed refresh and exposes retry", () => {
    const markup = render({ messageRead: {
      status: "error", error: new Error("History read failed"), refreshing: false, retry: vi.fn(),
    } });
    expect(markup).toContain("History read failed");
    expect(markup).toContain("out of date");
    expect(markup).toContain("Retry");
    expect(markup).toContain(message.content);
  });

  it("keeps zh-CN and en keys and placeholders aligned", () => {
    assertMessageParity(roomMessages["zh-CN"], roomMessages.en);
    const markup = render({ deliveries: [delivery] }, {}, "zh-CN");
    expect(markup).toContain("搜索范围");
    expect(markup).toContain("交付详情");
    expect(markup).not.toMatch(/\{\w+\}/);
  });
});

describe("delivery group", () => {
  it("uses the newest row per delivery ID and never joins by message ID alone", () => {
    const other = { ...delivery, id: "other", room_id: "other-room", last_error: "unrelated failure" };
    const older = { ...delivery, status: "queued" as const, updated_at: 1 };
    const second = { ...delivery, id: "d2", status: "waiting_idle" as const, wait_reason: "pending capacity" };
    const deliveries = [other, delivery, older, second];
    expect(groupDeliveries(room.id, deliveries).get(message.id)).toEqual([delivery, second]);
    const html = render({ deliveries });
    expect(html.match(/Retry delivery/g)).toHaveLength(1);
    expect(html.match(/Cancel queued delivery/g)).toHaveLength(1);
    expect(html).toContain("pending capacity");
    expect(html).not.toContain("unrelated failure");
  });

  it("publishes busy snapshots through completion, suppresses duplicate writes and unsubscribes", async () => {
    const lock = createDeliveryLock();
    const events: string[][] = [];
    const unsubscribe = lock.subscribe(() => events.push([...lock.getSnapshot()]));
    const action = vi.fn(async () => {});
    const first = lock.run("d1", action);
    const busy = lock.getSnapshot();
    const duplicate = lock.run("d1", action);
    expect(busy).toBe(lock.getSnapshot());
    expect(render({ deliveries: [delivery], deliveryLock: lock })).toContain('aria-busy="true"');
    await expect(duplicate).resolves.toBe(false);
    await expect(first).resolves.toBe(true);
    expect(action).toHaveBeenCalledTimes(1);
    unsubscribe();
    await lock.run("d2", action);
    expect(events).toEqual([["d1"], []]);
    expect([...busy]).toEqual(["d1"]);
  });
});

it("keeps a usable delivery over an undated duplicate and tolerates incomplete message fields", () => {
  const broken = { ...delivery, status: "queued" as const, updated_at: NaN };
  expect(groupDeliveries(room.id, [broken, delivery]).get(message.id)).toEqual([delivery]);
  const entry = { ...message, from_session: 7, attachments: null } as unknown as typeof message;
  expect(render({ messages: [entry] })).toContain(message.content);
});
