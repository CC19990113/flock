import { afterEach, expect, it, vi } from "vitest";
import { api, clearWebSessionToken, initDaemonUrls, setWebSessionToken } from "../../../src/api";
import { getScopeId } from "../../../src/runtime/scope";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

afterEach(() => {
  clearWebSessionToken();
  invoke.mockReset();
});

const message = {
  id: "m", room_id: "a/b", from_peer: "p", content: "sample",
  attachments: [], hop_count: 0, created_at: 1,
};

it("accepts either envelope and keeps the original URL unless a limit is supplied", async () => {
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json([message]))
    .mockResolvedValueOnce(Response.json({ messages: [message] }))
    .mockResolvedValueOnce(Response.json({ messages: [] }));
  vi.stubGlobal("fetch", fetch);
  expect(await api.listRoomMessages("a/b")).toEqual([message]);
  expect(await api.listRoomMessages("a/b", 101)).toEqual([message]);
  expect(await api.listRoomMessages("a/b", 501)).toEqual([]);
  expect(fetch.mock.calls.map(([url]) => new URL(url).pathname + new URL(url).search))
    .toEqual(["", "?limit=101", "?limit=500"].map(q => "/api/v1/rooms/a%2Fb/messages" + q));
});

it.each([null, {}, { messages: 0 }, { room: { id: "other" }, messages: [] },
  [null], [{}], [{ ...message, room_id: "other" }]])
  ("rejects a bad or cross-room response %#", async (value) => {
    vi.stubGlobal("fetch", async () => Response.json(value));
    await expect(api.listRoomMessages("a/b")).rejects.toThrow();
  });

it("rejects missing lists and broken status instead of manufacturing empty results", async () => {
  vi.stubGlobal("fetch", async () => Response.json({}));
  for (const read of [api.listRooms, api.listGoals, api.listDeliveries, api.getFederationStatus,
    api.listHarnesses, api.status, () => api.listPeerSessions("p")]) {
    await expect(read()).rejects.toThrow();
  }
});

it("retains Web unlock and rejects late data from a replaced identity", async () => {
  const setItem = vi.fn();
  vi.stubGlobal("window", { sessionStorage: { setItem, removeItem: vi.fn() } });
  const late = Promise.withResolvers<Response>();
  vi.stubGlobal("fetch", vi.fn(() => late.promise));
  setWebSessionToken("synthetic-a");
  const first = getScopeId();
  setWebSessionToken("synthetic-a");
  expect(getScopeId()).toBe(first);
  const read = api.listRooms();
  setWebSessionToken("synthetic-b");
  expect(setItem).toHaveBeenCalledTimes(3);
  expect(getScopeId()).not.toBe(first);
  late.resolve(Response.json([]));
  await expect(read).rejects.toThrow();
});

it.each([401, 403])("refreshes native auth once on %i and retries with the refreshed header", async (status) => {
  vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
  invoke.mockResolvedValueOnce({ authToken: "synthetic-a" })
    .mockResolvedValueOnce({ authToken: "synthetic-b", isAdminToken: true });
  await initDaemonUrls();
  const fetch = vi.fn()
    .mockResolvedValueOnce(new Response("", { status }))
    .mockResolvedValueOnce(Response.json([]));
  vi.stubGlobal("fetch", fetch);
  expect(await api.listRooms()).toEqual([]);
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(fetch.mock.calls[1][1].headers.Authorization).toBe("Bearer synthetic-b");
});

it("shares one Web code exchange, scrubs the URL and preserves the other parameters", async () => {
  const replaceState = vi.fn();
  vi.stubGlobal("window", {
    location: { pathname: "/desktop", search: "?code=synthetic&lang=en", hash: "#start" },
    history: { replaceState },
    sessionStorage: { setItem: vi.fn(), removeItem: vi.fn() },
  });
  const fetch = vi.fn().mockResolvedValueOnce(Response.json({ token: "synthetic", is_admin: true }));
  vi.stubGlobal("fetch", fetch);
  const first = initDaemonUrls();
  expect(initDaemonUrls()).toBe(first);
  expect(replaceState).toHaveBeenCalledWith(null, "", "/desktop?lang=en#start");
  expect((await first).isAdminToken).toBe(true);
  expect(fetch).toHaveBeenCalledTimes(1);
});

it("does not replay a request against a different backend during native refresh", async () => {
  vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
  invoke.mockResolvedValueOnce({ httpUrl: "http://one.test", authToken: "synthetic-a" })
    .mockResolvedValueOnce({ httpUrl: "http://two.test", authToken: "synthetic-b" });
  await initDaemonUrls();
  const fetch = vi.fn().mockResolvedValueOnce(new Response("", { status: 403 }));
  vi.stubGlobal("fetch", fetch);
  await expect(api.pause()).rejects.toThrow();
  expect(fetch).toHaveBeenCalledTimes(1);
});

it("reads exclusive room cursors without losing page flags, order or cancellation", async () => {
  const rows = [{ ...message, id: "z" }, { ...message, id: "a" }];
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json({ messages: rows, has_more: true }))
    .mockResolvedValueOnce(Response.json({ messages: [], has_more: false }))
    .mockResolvedValueOnce(Response.json(rows))
    .mockResolvedValueOnce(Response.json({ messages: [], has_more: "false" }));
  vi.stubGlobal("fetch", fetch);
  const signal = new AbortController().signal;
  const page = await api.listRoomMessages("a/b", 100, { after_message_id: "x+y /", signal });
  expect(page.has_more).toBe(true);
  expect(page.map(m => m.id)).toEqual(["z", "a"]);
  expect(new URL(fetch.mock.calls[0][0]).searchParams.get("after_message_id")).toBe("x+y /");
  expect(fetch.mock.calls[0][1].signal).toBe(signal);
  expect((await api.listRoomMessages("a/b", 100, { before_message_id: "z" })).has_more).toBe(false);
  expect(new URL(fetch.mock.calls[1][0]).search).toBe("?limit=100&before_message_id=z");
  expect((await api.listRoomMessages("a/b")).has_more).toBeUndefined();
  await expect(api.listRoomMessages("a/b")).rejects.toThrow();
  await expect(api.listRoomMessages("a/b", 100, { after_message_id: "x", before_message_id: "y" })).rejects.toThrow();
  expect(fetch).toHaveBeenCalledTimes(4);
});

it("only opens an exact local peer/session and never passes an instruction", async () => {
  const { peer } = await import("../shared/data");
  const { openSession } = await import("../../../src/features/rooms/timeline/view/session");
  const labels = { openFailedToast: "Unavailable", openedTerminalToast: "{target}" } as Parameters<typeof openSession>[4];
  const session = { peer_id: peer.id, session_id: "thread", run_state: "idle" as const, updated_at: 1 };
  const sessions = [{ ...session, session_id: "other", workspace_path: "/wrong" }, session];
  vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
  vi.stubGlobal("fetch", vi.fn());
  invoke.mockResolvedValue({ mode: "terminal_session", target: "Terminal" });
  for (const id of [null, "", "  ", "absent"]) {
    expect(await openSession(peer.id, id, [peer], sessions, labels, "")).toBe("Unavailable");
  }
  await openSession(peer.id, session.session_id, [], sessions, labels, "");
  await openSession(peer.id, session.session_id, [peer], [{ ...session, peer_id: "other" }], labels, "");
  await openSession(peer.id, session.session_id, [{ ...peer, endpoint: { kind: "remote", url: "" } }], sessions, labels, "");
  expect(invoke).not.toHaveBeenCalled();
  await openSession(peer.id, session.session_id, [peer], sessions, labels, "");
  expect(invoke.mock.calls).toEqual([["open_in_harness", {
    harnessKind: peer.harness_kind, sessionId: session.session_id, workspacePath: null, dispatchPreference: null,
  }]]);
  expect(fetch).not.toHaveBeenCalled();
});
