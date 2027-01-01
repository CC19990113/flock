import { expect, it, vi } from "vitest";
import { api } from "../../../src/api";
import { decodeWsEvent } from "../../../src/runtime/decode";
import { mergeRoomMessage, mergeRoomList } from "../../../src/app/rooms";
import { roomDirection } from "../../../src/features/rooms/timeline/v2/roomCoord";
import type { ChatMessage, DeliveryRecord, HumanMessageRequest, Room } from "../../../src/types";
import { room, message } from "../shared/data";

const channel = "review/a+b";
const request: ChatMessage = {
  ...message, channel_id: channel, actor: "human", from_peer: "human", targets: ["codex"],
  request_id: "req", root_request_id: "root", turn_id: "T2", parent_turn_id: "T1",
  return_channel_id: "main", return_message_id: "source", return_peer: "claude", return_session: "C1",
  round_id: "discussion", request_status: "delivered", request_stopped: true,
  action_required: false, pending_for: [], claimed_now: false, purpose: "question",
};
const receipt: DeliveryRecord = {
  id: "delivery", room_id: room.id, message_id: message.id, from_peer: "human",
  target_peer: "codex", target_session: "C2", session_strategy: { kind: "existing", session_id: "C2" },
  status: "cancelled", attempts: 1, created_at: 1, updated_at: 2,
};
const body: HumanMessageRequest = {
  op_id: "op", content: "Review", reply_strategy: "single", targets: ["codex"],
  channel_peers: ["claude", "codex"], routes: [{
    peer_id: "codex", model: "chosen", session_strategy: { kind: "existing", session_id: "C2" },
  }],
};
const plan = {
  room_id: room.id, op_id: body.op_id, reply_strategy: body.reply_strategy, targets: body.routes,
  channel_id: null, channel_peers: ["codex", "claude"], fingerprint: "confirmed",
  workspaces: { codex: "/R" }, mentioned_peers: [], quoted_peer: null,
};
const result = { room_id: room.id, channel_id: channel, message_id: message.id, deliveries: [receipt] };

function responses(...bodies: unknown[]) {
  const fetch = vi.fn();
  for (const payload of bodies) fetch.mockResolvedValueOnce(Response.json(payload));
  vi.stubGlobal("fetch", fetch);
  return fetch;
}

it("T02 T14 submits the reviewed session, model, draft participants and operation without widening targets", async () => {
  const fetch = responses(plan, result);
  const preview = await api.previewHumanMessage(room.id, body);
  expect(preview).toEqual(plan);
  const accepted = { ...body, preview_fingerprint: preview.fingerprint };
  expect(await api.sendHumanMessage(room.id, accepted)).toEqual(result);
  expect(fetch.mock.calls.map(([, init]) => JSON.parse(init.body))).toEqual([body, accepted]);
});

it("T02 T21 rejects downgraded or misrouted previews and acknowledgments", async () => {
  responses({ ...plan, channel_id: "main" }, { ...plan, channel_peers: ["codex", "pi"] },
    { ...plan, workspaces: undefined }, { ...plan, channel_id: undefined, channel_peers: undefined },
    { ...result, channel_id: "main" }, { ...result, channel_id: "other" });
  for (let i = 0; i < 4; i++) await expect(api.previewHumanMessage(room.id, body)).rejects.toThrow();
  await expect(api.sendHumanMessage(room.id, body)).rejects.toThrow();
  await expect(api.sendHumanMessage(room.id, { ...body, channel_id: channel, channel_peers: undefined })).rejects.toThrow();
});

it("T13 binds supplements to the original request and stop receipts to their actual target", async () => {
  const extra = { ...body, channel_id: channel, channel_peers: undefined, supplement_request_id: "req" };
  const target = { delivery_id: receipt.id, target_peer: "codex", target_session: "C2", status: "cancelled", stop_status: "stopped" };
  const stop = { request_id: "req", stopped: true, deliveries: [receipt], targets: [target] };
  responses({ ...plan, channel_id: channel }, { ...plan, channel_id: channel, supplement_request_id: "req" },
    result, { ...result, supplement_request_id: "req", execution_started: false },
    { ...stop, targets: [{ ...target, target_session: "C1" }] }, stop);
  await expect(api.previewHumanMessage(room.id, extra)).rejects.toThrow();
  expect((await api.previewHumanMessage(room.id, extra)).supplement_request_id).toBe("req");
  await expect(api.sendHumanMessage(room.id, extra)).rejects.toThrow();
  expect((await api.sendHumanMessage(room.id, extra)).execution_started).toBe(false);
  await expect(api.stopRequest("req")).rejects.toThrow();
  expect(await api.stopRequest("req")).toEqual(stop);
});

it("T13 T15 validates ownership across WS, history, exact source lookup and channel search", async () => {
  const projected = { ...request, message_id: message.id, deliveries: [receipt] };
  const event = { type: "message_created", payload: projected };
  expect(decodeWsEvent(event)).toEqual(event);
  for (const invalid of [
    { request_id: 42 }, { request_stopped: "yes" }, { message_id: "other" }, { targets: [false] },
    { deliveries: [{ ...receipt, room_id: "S" }] }, { deliveries: [{ ...receipt, message_id: "other" }] },
  ]) expect(decodeWsEvent({ ...event, payload: { ...projected, ...invalid } })).toBeNull();
  const page = { room, messages: [projected], has_more: false };
  const hit = { message: projected, snippet: "Review" };
  const fetch = responses(page, page, [hit], page, page, [hit]);
  expect(await api.listRoomMessages(room.id, 100, { channel_id: channel, before_message_id: "x +/" })).toEqual([projected]);
  expect(await api.listRoomMessages(room.id, 1, { message_id: message.id })).toEqual([projected]);
  expect(await api.searchMessages("review", room.id, 10, { channel_id: channel })).toEqual([hit]);
  expect(fetch.mock.calls.map(([url]) => Object.fromEntries(new URL(url).searchParams))).toEqual([
    { limit: "100", channel_id: channel, before_message_id: "x +/" }, { limit: "1", message_id: message.id },
    { q: "review", room_id: room.id, limit: "10", channel_id: channel },
  ]);
  await expect(api.listRoomMessages(room.id, 1, { message_id: "other" })).rejects.toThrow();
  await expect(api.listRoomMessages(room.id, 100, { channel_id: "main" })).rejects.toThrow();
  await expect(api.searchMessages("review", room.id, 10, { channel_id: "main" })).rejects.toThrow();
  await expect(api.listRoomMessages(room.id, 1, { message_id: "m", after_message_id: "a" })).rejects.toThrow();
  expect(fetch).toHaveBeenCalledTimes(6);
});

it("T12 T13 keeps pending recipients and a fresh claim separate as receipt snapshots arrive out of order", () => {
  const queued: DeliveryRecord = { ...receipt, status: "queued", updated_at: 1 };
  const second: DeliveryRecord = { ...queued, id: "second", target_peer: "claude", status: "waiting_idle" };
  const initial = { ...request, targets: ["codex", "claude", "pi"], deliveries: [queued, second],
    pending_for: ["codex", "claude"], requires_action_for: ["codex", "claude"] };
  const merged = mergeRoomMessage(initial, { ...request, deliveries: [receipt] });
  expect(merged.deliveries).toEqual([receipt, second]);
  const view = roomDirection(mergeRoomMessage(merged, initial), [
    queued, { ...receipt, room_id: "S", updated_at: 3 },
    { ...receipt, id: "second", message_id: "other", updated_at: 3 },
  ]);
  expect(view).toMatchObject({ receipts: [receipt, second], missing: ["pi"], pendingFor: ["claude"],
    actionFor: ["claude"], required: false, claimedNow: false });
  const claimed = { ...merged, claimed_now: true, action_required: true };
  const claimedView = roomDirection(claimed, [{ ...second, status: "delivered", updated_at: 3 }]);
  expect(claimedView).toMatchObject({ pendingFor: [], required: true, claimedNow: true });
  expect(roomDirection(message, [queued])).toMatchObject({
    pendingFor: undefined, claimedNow: undefined, required: undefined,
  });
});

it("T13 T15 preserves request and final outcome across older, duplicate and conflicting projections", () => {
  const old: ChatMessage = {
    ...request, turn_id: null, request_id: null, targets: [], request_stopped: false,
    request_status: "pending_answer", purpose: null,
  };
  expect(mergeRoomMessage(request, old)).toEqual(request);
  expect(mergeRoomMessage(old, request)).toEqual(request);
  expect(mergeRoomMessage(request, { ...request, request_id: "wrong" })).toEqual(request);
  expect(mergeRoomMessage(request, { ...request, channel_id: "main" })).toEqual(request);
});

it("T18 keeps newer summary and clear revisions through old lists, including concurrent activity", () => {
  const summary = {
    rev: 7, updated_at: 5, updated_by: "human", content: "newer", next_steps: [], completed: [], open_issues: [],
  };
  const current: Room = { ...room, summary, summary_rev: 7, authority_epoch: 2 };
  const old: Room = { ...room, summary: { ...summary, rev: 6 }, summary_rev: 6, authority_epoch: 2 };
  const cleared = { ...room, summary_rev: 8, authority_epoch: 2 };
  expect(mergeRoomList([old], [current], new Map())).toEqual([current]);
  expect(mergeRoomList([current], [cleared], new Map([[room.id, "activity"]]))).toEqual([cleared]);
  expect(mergeRoomList([room], [cleared], new Map())).toEqual([cleared]);
  const transferred = { ...old, authority_epoch: 3 };
  expect(mergeRoomList([transferred], [cleared], new Map())).toEqual([transferred]);
});

it("T19 includes the chosen originating request only on the room Goal submission", async () => {
  const fetch = responses({});
  const input = { title: "Ship", description: "Check release", workspace_path: "/R", tasks: [], request_id: "req" };
  await api.createRoomGoal("R/a", input);
  const [url, init] = fetch.mock.calls[0];
  expect(new URL(url).pathname).toBe("/api/v1/rooms/R%2Fa/goals");
  expect(JSON.parse(init.body)).toEqual({ ...input, from_peer: "human" });
});
