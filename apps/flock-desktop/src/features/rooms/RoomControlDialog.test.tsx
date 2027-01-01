import { act } from "react";
import * as backend from "@/api";
import type { useHubEvents } from "@/app/useHubEvents";
import { useDesktopController, type Controller } from "@/app/controller";
import { getScopeId } from "@/runtime/scope";
import { expect, it, vi } from "vitest";
import { keyboardHost } from "../../../tests/ui/shared/keyboardHost";
import type { ChatMessage, DeliveryRecord, Room } from "@/types";
import { RoomControlDialog } from "./RoomControlDialog";
import { stopAction } from "./timeline/v2/roomCoord";

let connection: Parameters<typeof useHubEvents>[0];
vi.mock("@/app/useHubEvents", () => ({
  useHubEvents: (options: typeof connection) => { connection = options; },
}));
vi.mock("@/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("@/runtime/updates", () => ({ useUpdates: () => ({}) }));
vi.mock("@/PreferencesContext", () => ({ usePreferences: () => ({ t: {}, resolvedLocale: "en" }) }));

const room: Room = { id: "r", title: "Review", created_at: 1, updated_at: 1, members: ["a", "b", "c"] };
const message: ChatMessage = {
  id: "m", room_id: room.id, from_peer: "human", request_id: "q", targets: ["a", "b", "c"],
  content: "Review", created_at: 1, attachments: [], hop_count: 0,
};
const a: DeliveryRecord = {
  id: "a1", room_id: room.id, message_id: message.id, target_peer: "a", session_strategy: { kind: "auto" },
  from_peer: "human", status: "queued", attempts: 0, created_at: 1, updated_at: 1,
};
const b: DeliveryRecord = { ...a, id: "b1", target_peer: "b", status: "dispatched" };

it("S09 never substitutes a message ID for an absent request ID", () => {
  expect(stopAction({ ...message, request_id: null })).toBeUndefined();
  expect(stopAction({ ...message, request_id: " " })).toBeUndefined();
});

it("S09 confirms the request and shows mixed, missing and later receipts independently", async () => {
  const ui = await keyboardHost();
  const stop = vi.fn(async () => ({
    request_id: "q", stopped: true as const,
    deliveries: [{ ...a, status: "cancelled" as const, updated_at: 3 }, b],
  }));
  const action = stopAction(message)!;
  const render = (rows: DeliveryRecord[]) => ui.render(<RoomControlDialog
    action={action} room={room} locale="en" messages={[message]} deliveries={rows}
    onStop={stop} onPause={vi.fn()} onClose={vi.fn()} />);
  await render([a, b, { ...a, id: "other", target_peer: "outsider", message_id: "other" }]);
  expect(ui.container.textContent).not.toContain("outsider");
  expect(ui.container.textContent).toContain("c");
  expect(stop).not.toHaveBeenCalled();
  await ui.click("Confirm stop");
  expect(stop).toHaveBeenCalledWith("r", "q");
  const states = () => ui.nodes("li").map(node => [node.getAttribute("data-peer"), node.getAttribute("data-status")]);
  expect(states()).toEqual([["a", "cancelled"], ["b", "dispatched"], ["c", "unknown"]]);
  const outcomes = () => ui.container.querySelectorAll("[data-stop-status]").map(n => n.getAttribute("data-stop-status"));
  expect(outcomes()).toEqual(["stopped", "unconfirmed", "unconfirmed"]);
  expect(ui.container.textContent).toContain("Stop requested");
  await render([{ ...a, updated_at: 2 }, { ...b, status: "delivered", updated_at: 4 }]);
  expect(states()).toEqual([["a", "cancelled"], ["b", "delivered"], ["c", "unknown"]]);
  expect(outcomes()).toEqual(["stopped", "already_received", "unconfirmed"]);
});

it.each(["pause", "resume"] as const)("S09 %s applies to the reviewed room only and cancel makes no write", async kind => {
  const ui = await keyboardHost();
  const close = vi.fn();
  const pause = vi.fn(async () => {});
  const render = (current: Room) => ui.render(<RoomControlDialog
    action={{ kind }} room={current} locale="en" messages={[message]} deliveries={[a]}
    onStop={vi.fn()} onPause={pause} onClose={close} />);
  await render(room);
  await ui.click("Cancel");
  expect(close).toHaveBeenCalledOnce();
  expect(pause).not.toHaveBeenCalled();
  await ui.render(null);
  await render(room);
  await render({ ...room, members: ["a", "d"] });
  await ui.click("Confirm " + kind);
  expect(pause).not.toHaveBeenCalled();
  expect(ui.container.textContent).toContain("changed");
  await ui.click("Confirm " + kind);
  expect(pause).toHaveBeenCalledWith(room.id, kind === "pause");
  expect(ui.container.textContent).toContain(kind === "pause" ? "Room paused" : "Room resumed");
});

it("S09 includes each turn, ignores foreign rooms and never downgrades a newer result on a late acknowledgment", async () => {
  const ui = await keyboardHost();
  const other = { ...message, id: "m2", targets: ["d"] };
  const d = { ...a, id: "d1", target_peer: "d", message_id: other.id, updated_at: 7, status: "failed" as const };
  const stop = vi.fn(async () => ({ request_id: "q", stopped: true as const, deliveries: [{ ...d, status: "queued" as const, updated_at: 3 }] }));
  await ui.render(<RoomControlDialog action={stopAction(message)!} room={room} locale="en"
    messages={[message, other, { ...other, id: "foreign", room_id: "elsewhere", targets: ["outsider"] }]}
    deliveries={[a, b, d]} onStop={stop} onPause={vi.fn()} onClose={vi.fn()} />);
  await ui.click("Confirm stop");
  expect(ui.container.textContent).not.toContain("outsider");
  expect(ui.nodes("li").find(node => node.getAttribute("data-peer") === "d")?.getAttribute("data-status")).toBe("failed");
});

it("S01/S02 blocks legacy writes and a silent membership change missed by WS in the controller", async () => {
  const ui = await keyboardHost();
  const { api } = backend;
  const old = vi.spyOn(api, "sendRoomMessage");
  const send = vi.spyOn(api, "sendHumanMessage");
  vi.spyOn(backend, "hasAdminToken").mockReturnValue(true);
  vi.spyOn(api, "listRooms").mockResolvedValue([{ ...room, members: ["a", "c"] }]);
  vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
  vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  vi.spyOn(api, "sessionGraphSetup").mockResolvedValue({
    initialized: true, enabled_sources: [], syncing: false, updated_at: 0,
  });
  vi.spyOn(api, "status").mockResolvedValue({
    paused: false, uptime_secs: 1, peers_online: 0, peers: [], queued_deliveries: 0,
  });
  let model!: Controller;
  function Screen() {
    model = useDesktopController(getScopeId());
    return null;
  }
  await ui.render(<Screen />);
  await act(async () => connection.receive({
    type: "snapshot", payload: { rooms: [room], peers: [], sessions: [], deliveries: [], paused: false },
  }));
  const state = model.interactionFor(room.id);
  state.edit({ content: "First message" });
  const draft = state.getSnapshot().draft;
  const signal = new AbortController().signal;
  await expect(model.handleSendRoomMessage(room.id, { content: "First", targets: [] })).rejects.toThrow("Read only");
  await expect(model.handlePreviewHumanMessage(room.id, draft, signal)).rejects.toThrow("Read only");
  state.enable(true);
  await act(async () => {
    await expect(state.send(draft, () => model.handleSendHumanMessage(room.id, { ...draft, targets: ["a"] },
      '["a","b","c"]', signal))).rejects.toThrow("changed");
  });
  expect(state.getSnapshot().draft).toEqual(draft);
  expect(old).not.toHaveBeenCalled();
  expect(send).not.toHaveBeenCalled();
});

it("S09 drops no known receipt when the history window shrinks during stop", async () => {
  const ui = await keyboardHost();
  const action = stopAction(message)!;
  const stop = vi.fn(async () => ({ request_id: "q", stopped: true as const, deliveries: [a] }));
  const render = (deliveries: DeliveryRecord[]) => ui.render(<RoomControlDialog action={action} room={room}
    locale="en" messages={[message]} deliveries={deliveries} onStop={stop} onPause={vi.fn()} onClose={vi.fn()} />);
  await render([{ ...a, status: "delivered", updated_at: 3 }]);
  await ui.click("Confirm stop");
  await render([]);
  expect(ui.nodes("li")[0].getAttribute("data-status")).toBe("delivered");
  await render([{ ...a, status: "cancelled", updated_at: 5 }]);
  await render([]);
  expect(ui.nodes("li")[0].getAttribute("data-status")).toBe("cancelled");
});

it("S09 reports a failed stop without changing a target or claiming success", async () => {
  const ui = await keyboardHost();
  const stop = vi.fn().mockRejectedValue(new Error("Offline"));
  await ui.render(<RoomControlDialog action={stopAction(message)!} room={room} locale="en"
    messages={[message]} deliveries={[b]} onStop={stop} onPause={vi.fn()} onClose={vi.fn()} />);
  await ui.click("Confirm stop");
  expect(ui.container.textContent).toContain("Offline");
  expect(ui.container.textContent).not.toContain("Stop requested");
  expect(ui.nodes("li")[0].getAttribute("data-status")).toBe("dispatched");
});
