import { afterEach, expect, it, vi } from "vitest";
import { createElement, type Dispatch, type SetStateAction } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { NAV_TABS, type RouteTarget } from "../../../src/contracts/desktop";
import {
  assertMessageParity, createResourceStore, navigate, subscribeWs, useViewState, WS_EVENT_TYPES,
} from "../../../src/runtime";
import {
  bindNavigation, getScopeId, observeProcess, publishWs, resetScope,
} from "../../../src/runtime/scope";
import { decodeWsEvent } from "../../../src/runtime/decode";
import { readMessages } from "../../../src/app/messages";
import { goal, message, peer, room } from "../shared/data";

afterEach(() => {
  vi.unstubAllEnvs();
  resetScope();
});

it.each([
  { shellFlag: undefined, roomsFlag: undefined, shell: true, rooms: false },
  { shellFlag: "1", roomsFlag: undefined, shell: true, rooms: false },
  { shellFlag: "0", roomsFlag: undefined, shell: false, rooms: false },
  { shellFlag: "invalid", roomsFlag: undefined, shell: false, rooms: false },
  { shellFlag: undefined, roomsFlag: "1", shell: true, rooms: true },
  { shellFlag: undefined, roomsFlag: "0", shell: true, rooms: false },
  { shellFlag: undefined, roomsFlag: "invalid", shell: true, rooms: false },
])("defaults to the grouped shell and global memory for SHELL=$shellFlag ROOMS=$roomsFlag", async ({ shellFlag, roomsFlag, shell, rooms }) => {
  vi.resetModules();
  vi.stubEnv("VITE_FLOCK_UI_SHELL", shellFlag);
  vi.stubEnv("VITE_FLOCK_UI_ROOMS", roomsFlag);
  for (const domain of ["GOALS", "CONNECTIONS", "SESSIONGRAPH", "SYNC_WIZARD", "OPERATIONS"]) {
    vi.stubEnv(`VITE_FLOCK_UI_${domain}`, undefined);
  }
  const { features } = await import("../../../src/app/features");
  expect(features).toEqual({
    shell, rooms, goals: false, connections: false, sessiongraph: true, syncWizard: false, operations: false,
  });
});

it("routes the eleven tabs and optional deep links", () => {
  expect(NAV_TABS).toEqual(["rooms", "goals", "schedules", "sessiongraph", "roster", "federation",
    "harnesses", "webhooks", "mcp", "skills", "logs", "settings"]);
  const handler = vi.fn();
  const unbind = bindNavigation(handler);
  const targets: RouteTarget[] = [
    ...NAV_TABS.map(tab => ({ tab })),
    { tab: "rooms", roomId: "r", messageId: "m" }, { tab: "goals", goalId: "g", taskId: "t" },
    { tab: "schedules", scheduleId: "daily" },
    { tab: "roster", peerId: "p" }, { tab: "federation", hubId: "h", section: "cloud" },
  ];
  targets.forEach(navigate);
  expect(handler.mock.calls.map(([arg]) => arg)).toEqual(targets);
  unbind();
  expect(() => navigate({ tab: "logs" })).toThrow();
});

it("validates nested locale keys and parameter sets independently of order and repetition", () => {
  assertMessageParity(readMessages["zh-CN"], readMessages.en);
  assertMessageParity({ lines: ["{x}{y}{x}"] }, { lines: ["{y} {x}"] });
  expect(() => assertMessageParity({ a: "{x}" }, { a: "{y}" })).toThrow("messages.a");
  expect(() => assertMessageParity({}, { a: "" })).toThrow("messages.a");
  expect(() => assertMessageParity({ a: "" }, {})).toThrow("messages.a");
});

it("rejects damaged and unknown frames before dispatch, including partial snapshots", () => {
  const payload = { rooms: [room], sessions: [], peers: [peer], goals: [goal], paused: false, deliveries: [] };
  const event = { type: "snapshot", payload };
  expect(WS_EVENT_TYPES).toHaveLength(27);
  expect(WS_EVENT_TYPES).toContain("message_updated");
  expect(WS_EVENT_TYPES).toContain("approval_requested");
  expect(WS_EVENT_TYPES).toContain("approval_resolved");
  expect(WS_EVENT_TYPES).toContain("schedule_updated");
  expect(WS_EVENT_TYPES).toContain("schedule_deleted");
  expect(WS_EVENT_TYPES).toContain("schedule_run_recorded");
  expect(decodeWsEvent(event)).toEqual(event);
  const withSchedules = { ...event, payload: { ...payload, schedules: [] } };
  expect(decodeWsEvent(withSchedules)).toEqual(withSchedules);
  expect(decodeWsEvent({ type: "schedule_deleted", payload: { id: "daily" } })).toBeTruthy();
  expect(decodeWsEvent({ type: "message_created", payload: message })).toBeTruthy();
  expect(decodeWsEvent({ type: "message_updated", payload: message })).toBeTruthy();
  expect(decodeWsEvent({ type: "message_updated", payload: { ...message, channel_id: "" } })).toBeNull();
  expect(decodeWsEvent({ type: "command_logs_cleared" })).toBeTruthy();
  for (const frame of [
    null, {}, { type: "__proto__" }, { type: "new_event" },
    { type: "stream_delta", payload: { delta: 1 } },
    { type: "stream_delta", payload: { room_id: room.id, peer_id: "p", session_id: "s", delta: "x", message_id: 1 } },
    { type: "message_created", payload: { ...message, from_session: false } },
    { type: "message_created", payload: { ...message, reply_to: {} } },
    { type: "sessions_batch", payload: { peer_id: "p", sessions: [null] } },
    { type: "message_created", payload: { ...message, attachments: {} } },
    { ...event, payload: { ...payload, sessions: null } },
    { ...event, payload: { ...payload, goals: [{}] } },
    { ...event, payload: { ...payload, schedules: [{}] } },
    { type: "schedule_updated", payload: { id: "daily" } },
    { type: "schedule_deleted", payload: { id: null } },
    { type: "schedule_run_recorded", payload: { id: "run" } },
  ]) expect(decodeWsEvent(frame)).toBeNull();
});

it("fans out once, tolerates listener errors and discards retired sockets and subscriptions", () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  const listener = vi.fn();
  const first = getScopeId();
  observeProcess(42);
  subscribeWs(() => { throw new Error("subscriber"); });
  const unsubscribe = subscribeWs(listener);
  const event = { type: "federation_updated" } as const;
  observeProcess(42);
  publishWs(first, event);
  expect(listener).toHaveBeenCalledTimes(1);
  observeProcess(43);
  publishWs(getScopeId(), event);
  const detach = subscribeWs(listener);
  unsubscribe();
  publishWs(first, event);
  expect(listener).toHaveBeenCalledTimes(1);
  publishWs(getScopeId(), event);
  detach();
  publishWs(getScopeId(), event);
  expect(listener).toHaveBeenCalledTimes(2);
});

it("keeps resource snapshots stable, retries without data loss, and isolates keys", async () => {
  const read = vi.fn().mockResolvedValueOnce(["ok"])
    .mockRejectedValueOnce(new Error("bad list")).mockResolvedValueOnce([]);
  const store = createResourceStore<string[]>(read);
  const initial = store.getSnapshot("a");
  expect(initial).toMatchObject({ status: "loading", refreshing: false, data: null });
  const b = vi.fn();
  store.subscribe("b", b);
  const flight = initial.retry();
  expect(store.refresh("a")).toBe(flight);
  await flight;
  const ready = store.getSnapshot("a");
  expect(ready).toBe(store.getSnapshot("a"));
  expect(ready).toMatchObject({ status: "ready", data: ["ok"] });
  const failed = ready.retry();
  expect(store.getSnapshot("a")).toMatchObject({ data: ["ok"], refreshing: true });
  await failed;
  expect(store.getSnapshot("a")).toMatchObject({
    status: "error", refreshing: false, data: ["ok"], error: new Error("bad list"),
  });
  await store.getSnapshot("a").retry();
  expect(store.getSnapshot("a")).toMatchObject({ status: "empty", error: null, data: [] });
  expect(b).not.toHaveBeenCalled();
  expect(read).toHaveBeenCalledTimes(3);
  store.dispose();
});

it("rejects stale completions after a newer push or connection change", async () => {
  const first = Promise.withResolvers<string[]>();
  const second = Promise.withResolvers<string[]>();
  const read = vi.fn().mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  const store = createResourceStore<string[]>(read);
  const listener = vi.fn();
  store.subscribe("a", listener);
  const a = store.refresh("a");
  await Promise.resolve();
  store.replace("a", ["new"]);
  expect(store.refresh("a")).toBe(a);
  first.resolve(["old"]);
  await a;
  expect(store.getSnapshot("a").data).toEqual(["new"]);
  const b = store.refresh("a");
  await Promise.resolve();
  const retry = store.getSnapshot("a").retry;
  resetScope();
  listener.mockClear();
  second.resolve(["retired"]);
  await b;
  await retry();
  expect(listener).not.toHaveBeenCalled();
  expect(read).toHaveBeenCalledTimes(2);
});

it("restores UI state on remount per tab/resource and ignores old-scope setters", () => {
  let set!: Dispatch<SetStateAction<number>>;
  function Probe({ tab, id }: { tab: "rooms" | "goals"; id: string }) {
    const [index, update] = useViewState(tab, ["anchor", id], () => 0);
    set = update;
    return String(index);
  }
  const view = (tab: "rooms" | "goals", id: string) =>
    renderToStaticMarkup(createElement(Probe, { tab, id }));
  expect(view("rooms", "a")).toBe("0");
  set(x => x + 1);
  expect(view("rooms", "b")).toBe("0");
  expect(view("goals", "a")).toBe("0");
  expect(view("rooms", "a")).toBe("1");
  const late = set;
  resetScope();
  late(7);
  expect(view("rooms", "a")).toBe("0");
});

it("does not retain structured credentials or raw frames in view state", () => {
  function Probe({ value }: { value: unknown }) {
    useViewState("rooms", "filters", value);
    return null;
  }
  for (const value of [
    { config: { apiKey: "synthetic" } }, { auth_token: "synthetic" },
    { type: "message_created", payload: message },
  ]) expect(() => renderToStaticMarkup(createElement(Probe, { value }))).toThrow();
});
