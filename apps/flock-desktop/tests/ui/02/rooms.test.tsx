import { renderToStaticMarkup } from "react-dom/server";
import { act } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { api } from "../../../src/api";
import * as backend from "../../../src/api";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import { bindRoomStore } from "../../../src/app/rooms";
import { AppShell } from "../../../src/app/AppShell";
import { features } from "../../../src/app/features";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { useHubEvents } from "../../../src/app/useHubEvents";
import { getScopeId, publishWs, resetScope } from "../../../src/runtime/scope";
import type { DeliveryRecord, WsUiEvent } from "../../../src/types";
import { federation, message, peer, room, status } from "../shared/data";
import { keyboardHost } from "../shared/keyboardHost";

vi.mock("../../../src/app/useHubEvents", () => ({ useHubEvents: vi.fn() }));

afterEach(() => {
  resetScope();
  vi.mocked(useHubEvents).mockReset();
});

function controller() {
  let model!: Controller;
  let receive!: (event: WsUiEvent) => void;
  const scope = getScopeId();
  vi.mocked(useHubEvents).mockImplementationOnce(options => {
    options.setOnline(true);
    receive = options.receive;
  });
  function Probe() {
    model = useDesktopController(scope);
    return null;
  }
  renderToStaticMarkup(<PreferencesProvider><Probe /></PreferencesProvider>);
  return { model, send(event: WsUiEvent) {
    publishWs(scope, event);
    receive(event);
  } };
}

const delta = { room_id: room.id, peer_id: peer.id, session_id: "same", message_id: "first", delta: "live" };
const delivery: DeliveryRecord = {
  id: "d1", room_id: room.id, message_id: message.id, from_peer: peer.id,
  target_peer: "partner", status: "failed", attempts: 1, session_strategy: { kind: "auto" },
  created_at: 1, updated_at: 2,
};

it("routes only the requested room view and shares the controller's stream and lock with it", async () => {
  vi.stubGlobal("navigator", { language: "en-US" });
  const { model, send } = controller();
  const stop = bindRoomStore(model.roomStore);
  // A stream follows its source's channel. An unresolved source must wait.
  send({ type: "stream_delta", payload: { ...delta, message_id: message.id } });
  send({ type: "stream_delta", payload: { ...delta, delta: "unresolved source" } });
  send({ type: "stream_delta", payload: { ...delta, room_id: "other", delta: "elsewhere" } });
  send({ type: "stream_delta", payload: { ...delta, message_id: "second", delta: "last fragment" } });
  send({ type: "message_created", payload: {
    ...message, id: "final", reply_to: "second", from_session: "same", content: "just completed",
  } });
  model.messageReads.replace(room.id, { before: new Set(), items: [message] });
  let release!: () => void;
  const pending = model.deliveryLock.run(delivery.id, () => new Promise<void>(resolve => { release = resolve; }));
  try {
    const markup = renderToStaticMarkup(<PreferencesProvider>
      <AppShell workspace={features.shell} model={{ ...model, rooms: [room], selectedRoomId: room.id,
        messages: [message], peers: [peer], deliveries: [delivery], roomDeliveries: [delivery],
        roomRead: { ...model.roomRead, status: "ready" } }} />
    </PreferencesProvider>);
    expect(markup).toContain("data-rooms-workspace");
    // Room opens on cyclic session-collapsed Flow Board by default with top-left Board/Chat switcher.
    expect(markup).toContain('data-room-flow-board=""');
    expect(markup).toContain('data-timeline-view-switch=""');
    expect(markup).toContain("data-flow-node-id=");
    expect(markup).toContain(`data-message-ids="final,${message.id}"`);
    expect(markup).toContain("Failed");
    expect(markup).toContain("Running");
    expect(markup).not.toContain("elsewhere");
    expect(markup).not.toContain("unresolved source");
    expect(markup).toContain('data-streaming="true"');
  } finally {
    release();
    await pending;
    stop();
  }
});

it("reduces each event once across effect reattachment, room changes, replay and scope retirement", () => {
  const { model: { roomStore }, send } = controller();
  const dispatch = vi.spyOn(roomStore, "dispatch");
  bindRoomStore(roomStore)();
  const stop = bindRoomStore(roomStore);
  const changed = vi.fn();
  const leave = roomStore.subscribe(room.id, changed);
  send({ type: "stream_delta", payload: delta });
  leave();
  send({ type: "stream_delta", payload: { ...delta, delta: " tail" } });
  send({ type: "stream_delta", payload: { ...delta, message_id: "second", delta: "parallel" } });
  send({ type: "stream_delta", payload: { ...delta, room_id: "other", delta: "other" } });
  expect(dispatch).toHaveBeenCalledTimes(4);
  expect(changed).toHaveBeenCalledTimes(1);
  const live = () => Object.values(roomStore.getSnapshot(room.id).liveStreams);
  expect(live().map(s => s.text)).toEqual(["live tail", "parallel"]);
  const first = live()[0].rowKey;
  const final = { ...message, from_session: "same", reply_to: "first" };
  send({ type: "message_created", payload: final });
  send({ type: "message_created", payload: final });
  expect(roomStore.getSnapshot(room.id).messageKeys[message.id]).toBe(first);
  expect(live().map(s => s.text)).toEqual(["parallel"]);
  send({ type: "room_deleted", payload: { id: room.id } });
  expect(live()).toEqual([]);
  expect(Object.values(roomStore.getSnapshot("other").liveStreams)[0].text).toBe("other");
  resetScope();
  expect(roomStore.getSnapshot("other").roomId).toBeNull();
  publishWs(getScopeId(), { type: "stream_delta", payload: delta });
  expect(dispatch).toHaveBeenCalledTimes(7);
  stop();
});

it("allows a second delivery while suppressing duplicate retry/cancel across entry points", async () => {
  vi.stubGlobal("navigator", { language: "en-US" });
  vi.spyOn(backend, "hasAdminToken").mockReturnValue(true);
  let model!: Controller;
  function Probe() {
    model = useDesktopController(getScopeId());
    return null;
  }
  let finish!: (result: DeliveryRecord) => void;
  const wait = new Promise<DeliveryRecord>(resolve => { finish = resolve; });
  const retry = vi.spyOn(api, "retryDelivery").mockReturnValueOnce(wait)
    .mockRejectedValueOnce(new Error("second failed"));
  const cancel = vi.spyOn(api, "cancelDelivery").mockResolvedValue({ ...delivery, id: "d2", status: "cancelled" });
  vi.spyOn(api, "healthz").mockResolvedValue({ ok: true, version: "test", paused: false, pid: 1 });
  vi.spyOn(api, "status").mockResolvedValue({ ...status, peers: [] });
  vi.spyOn(api, "listRooms").mockResolvedValue([room]);
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([message]);
  vi.spyOn(api, "listDeliveries").mockResolvedValue([delivery, { ...delivery, id: "d2" }]);
  vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
  vi.spyOn(api, "sessionGraphSetup").mockResolvedValue({
    initialized: true, enabled_sources: [], syncing: false, updated_at: 0,
  });
  vi.spyOn(api, "listGoals").mockResolvedValue([]);
  vi.spyOn(api, "getFederationStatus").mockResolvedValue(federation);
  const host = await keyboardHost();
  await host.render(<PreferencesProvider><Probe /></PreferencesProvider>);
  await act(async () => model.refreshAll());
  const { deliveryLock: lock, handleRetryDelivery, handleCancelDelivery } = model;
  await expect(lock.run("d1", handleRetryDelivery)).rejects.toThrow("Read only");
  await expect(lock.run("d2", handleCancelDelivery)).rejects.toThrow("Read only");
  expect(retry).not.toHaveBeenCalled();
  expect(cancel).not.toHaveBeenCalled();
  model.interactionFor(room.id).enable(true);
  const first = lock.run("d1", handleRetryDelivery);
  await expect(lock.run("d1", handleCancelDelivery)).resolves.toBe(false);
  await expect(lock.run("d1", handleRetryDelivery)).resolves.toBe(false);
  expect(cancel).not.toHaveBeenCalled();
  await expect(lock.run("d2", handleRetryDelivery)).rejects.toThrow("second failed");
  expect(retry.mock.calls).toEqual([["d1"], ["d2"]]);
  expect([...lock.getSnapshot()]).toEqual(["d1"]);
  await act(async () => { await expect(lock.run("d2", handleCancelDelivery)).resolves.toBe(true); });
  expect(cancel.mock.calls).toEqual([["d2"]]);
  await act(async () => {
    finish(delivery);
    await expect(first).resolves.toBe(true);
  });
  expect(lock.getSnapshot().size).toBe(0);
  resetScope();
  await lock.run("d1", handleRetryDelivery);
  expect(retry).toHaveBeenCalledTimes(2);
});
