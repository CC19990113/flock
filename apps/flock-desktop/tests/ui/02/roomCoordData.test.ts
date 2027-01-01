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

it("T02 refuses a changed recipient, explicit session or model and malformed workspace confirmations", async () => {
  const route = body.routes![0];
  const invalid = [
    { ...plan, workspaces: { claude: "/R" }, targets: [{ ...route, peer_id: "claude" }] },
    { ...plan, targets: [{ ...route, model: "changed" }] },
    { ...plan, targets: [{ ...route, session_strategy: { kind: "auto" } }] },
    { ...plan, targets: [{ ...route, session_strategy: { kind: "existing", session_id: "C1" } }] },
    { ...plan, targets: [{ ...route, session_strategy: { kind: "existing", session_id: "C2", fallback_to_new: true } }] },
    { ...plan, workspaces: { claude: "/R" } }, { ...plan, workspaces: { codex: 1 } }, { ...plan, channel_id: "" },
  ];
  responses(...invalid, { ...plan, workspaces: { codex: null } },
    { ...result, deliveries: [{ ...receipt, target_peer: "claude" }] });
  for (const _ of invalid) await expect(api.previewHumanMessage(room.id, body)).rejects.toThrow();
  expect((await api.previewHumanMessage(room.id, body)).workspaces).toEqual({ codex: null });
  await expect(api.sendHumanMessage(room.id, body)).rejects.toThrow();
});

it("T02 rejects placeholder sessions before posting and when a preview resolves Auto", async () => {
  for (const session_id of ["__new__", " __new__:pending "]) {
    const route = { peer_id: "codex", session_strategy: { kind: "existing" as const, session_id } };
    const fetch = responses({ ...plan, targets: [route] });
    await expect(api.previewHumanMessage(room.id, { ...body, routes: [route] })).rejects.toThrow();
    await expect(api.sendHumanMessage(room.id, { ...body, routes: [route] })).rejects.toThrow();
    expect(fetch).not.toHaveBeenCalled();
    await expect(api.previewHumanMessage(room.id, { ...body, routes: [] })).rejects.toThrow();
    expect(fetch).toHaveBeenCalledOnce();
  }
});

it("T02 rejects blank or duplicate explicit recipients and routes before either POST", async () => {
  const route = body.routes![0];
  const fetch = responses(plan);
  for (const selection of [
    { targets: [" "] }, { targets: ["codex", "codex"], reply_strategy: "all" as const },
    { targets: ["codex", "claude"] }, { routes: [route, route] }, { routes: [{ ...route, peer_id: "" }] },
  ]) {
    await expect(api.previewHumanMessage(room.id, { ...body, ...selection })).rejects.toThrow();
    await expect(api.sendHumanMessage(room.id, { ...body, ...selection })).rejects.toThrow();
  }
  expect(fetch).not.toHaveBeenCalled();
  // Editing another member's route does not select them as a recipient.
  expect(await api.previewHumanMessage(room.id, { ...body, routes: [route, { ...route, peer_id: "claude" }] })).toEqual(plan);
});

it("T02 T14 requires unique, complete delivery receipts on main and subchannels", async () => {
  const second = { ...receipt, id: "second", target_peer: "claude" };
  for (const channel_id of ["main", channel]) {
    const confirmed = { ...body, reply_strategy: "all" as const, channel_peers: undefined, channel_id,
      targets: ["codex", "claude"], preview_fingerprint: plan.fingerprint };
    const success = { ...result, channel_id, deliveries: [second, receipt] };
    const invalid = [[], [receipt], [receipt, { ...receipt, id: "extra" }],
      [receipt, { ...second, id: receipt.id }], [receipt, { ...second, target_peer: "other" }]];
    responses(...invalid.map(deliveries => ({ ...success, deliveries })), success);
    for (const _ of invalid) await expect(api.sendHumanMessage(room.id, confirmed)).rejects.toThrow();
    expect(await api.sendHumanMessage(room.id, confirmed)).toEqual(success);
  }
});

it("T13 binds supplements to the original request and stop receipts to their actual target", async () => {
  const extra = { ...body, channel_id: channel, channel_peers: undefined, supplement_request_id: "req" };
  const target = { delivery_id: receipt.id, target_peer: "codex", target_session: "C2", status: "cancelled", stop_status: "stopped" };
  const stop = { request_id: "req", stopped: true, deliveries: [receipt], targets: [target] };
  responses({ ...plan, channel_id: channel }, { ...plan, channel_id: channel, supplement_request_id: "req" },
    result, { ...result, supplement_request_id: "req", request_id: "other" },
    { ...result, supplement_request_id: "req", execution_started: "unknown" },
    { ...result, supplement_request_id: "req", execution_started: false },
    { ...stop, targets: [{ ...target, target_session: "C1" }] }, stop);
  await expect(api.previewHumanMessage(room.id, extra)).rejects.toThrow();
  expect((await api.previewHumanMessage(room.id, extra)).supplement_request_id).toBe("req");
  await expect(api.sendHumanMessage(room.id, extra)).rejects.toThrow();
  await expect(api.sendHumanMessage(room.id, extra)).rejects.toThrow();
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

it("T10 accepts omitted legacy attachments, rejects invalid collections and preserves late metadata", () => {
  const { attachments: _, ...legacy } = { ...request, purpose: "answer" as const };
  const frame = { type: "message_created", payload: legacy };
  expect(decodeWsEvent(frame)).toEqual({ ...frame, payload: { ...legacy, attachments: [] } });
  for (const attachments of [null, false, {}, [null], [{ name: 42 }]]) {
    expect(decodeWsEvent({ ...frame, payload: { ...legacy, attachments } })).toBeNull();
  }
  const updated = { ...legacy, purpose: "final" as const, attachments: [{ name: "proof" }],
    token_usage: { input_tokens: 1, output_tokens: 2, cache_read_tokens: 0, cache_write_tokens: 0, total_tokens: 3 } };
  expect(mergeRoomMessage(legacy as ChatMessage, updated)).toEqual(updated);
  expect(mergeRoomMessage(updated, legacy as ChatMessage)).toEqual(updated);
  expect(mergeRoomMessage(updated, { ...updated, purpose: "message", attachments: [],
    token_usage: { ...updated.token_usage, total_tokens: 0, input_tokens: 0, output_tokens: 0 } })).toEqual(updated);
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

it("keeps request and root status revisions atomic across a failed target retry", () => {
  const failed: ChatMessage = {
    ...request, request_stopped: false, turn_id: null, request_status: "partial_success", request_status_rev: 0,
    root_request_status: "pending_summary", root_request_status_rev: 5,
  };
  const retry: ChatMessage = {
    ...failed, request_status: "pending_answer", request_status_rev: 1,
    root_request_status: "failed", root_request_status_rev: 4,
  };
  const expected = { ...failed, request_status: "pending_answer", request_status_rev: 1 };
  expect(mergeRoomMessage(failed, retry)).toEqual(expected);
  expect(mergeRoomMessage(retry, failed)).toEqual(expected);
  expect(mergeRoomMessage(failed, { ...failed, request_status: "delivered", request_status_rev: null })).toEqual(failed);
  expect(mergeRoomMessage(failed, { ...failed, request_status: "delivered" })).toEqual(failed);
  expect(mergeRoomMessage(failed, { ...retry, root_request_id: "wrong" })).toEqual(failed);
  expect(mergeRoomMessage(failed, { ...retry, room_id: "elsewhere" })).toEqual(failed);
});

it("ignores invalid request revisions and does not infer final delivery from a receipt or reply", () => {
  const single = { ...request, request_stopped: false };
  for (const rev of [-1, 1.5, Number.MAX_SAFE_INTEGER + 1, "3"]) {
    const invalid = { ...single, request_status_rev: rev };
    expect(decodeWsEvent({ type: "message_created", payload: invalid })).toBeNull();
    expect(decodeWsEvent({ type: "delivery_updated", payload: { ...receipt, root_request_status_rev: rev } })).toBeNull();
  }
  expect(roomDirection({ ...single, request_status: null, reply_to: "other" },
    [{ ...receipt, status: "delivered" }]).stage).toBe("unknown");
  expect(roomDirection({ ...single, request_id: null, request_status_rev: 1 }, []).stage).toBe("unknown");
});

it("does not reuse a status or revision supplied without its request identity", () => {
  const bare = { ...message, request_id: "q" };
  const orphan: ChatMessage = { ...message, request_status: "delivered", request_status_rev: 19 };
  for (const merged of [mergeRoomMessage(bare, orphan), mergeRoomMessage(orphan, bare)]) {
    expect(roomDirection(merged, []).stage).toBe("unknown");
    expect(merged.request_status_rev).toBeUndefined();
  }
  const old: ChatMessage = { ...bare, request_status: "pending_answer", turn_id: "t" };
  const incomplete: ChatMessage = { ...bare, request_status_rev: 12 };
  expect(mergeRoomMessage(old, incomplete).request_status_rev).toBeUndefined();
  expect(mergeRoomMessage(incomplete, old).request_status_rev).toBeUndefined();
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
