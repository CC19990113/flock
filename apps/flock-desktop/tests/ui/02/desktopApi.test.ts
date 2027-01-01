import { act, createElement } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "../../../src/api";
import * as backend from "../../../src/api";
import { useDesktopController, type Controller } from "../../../src/app/controller";
import { memberKey } from "../../../src/features/rooms/timeline/v2/roomCoord";
import { decodeWsEvent, rows } from "../../../src/runtime/decode";
import { getScopeId, resetScope } from "../../../src/runtime/scope";
import type { CreateWorktreeRequest, Room, SendMessageRequest, WorktreeStatusView } from "../../../src/types";
import { createHost } from "../06/S2/mount";
import { federation, room, status } from "../shared/data";

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  const promise = new Promise<T>((resolvePromise) => {
    resolve = resolvePromise;
  });
  return { promise, resolve };
}

function respondWith(data: unknown) {
  const fetch = vi.fn<typeof globalThis.fetch>().mockResolvedValue(Response.json(data));
  vi.stubGlobal("fetch", fetch);
  return () => new Request(...fetch.mock.calls[0]);
}

const linkedRoom = {
  ...room, members: ["observer"], default_cwd: "/repo", worktree_id: "wt",
  peer_sessions: { observer: "session-a" },
};

it("accepts old rooms and validates optional room metadata on websocket events", () => {
  expect(rows.room(room)).toBe(true);
  expect(rows.room({ ...room, members: [], peer_sessions: {} })).toBe(true);
  expect(rows.room(linkedRoom)).toBe(true);
  for (const invalid of [
    { members: "observer" }, { members: ["observer", 1] },
    { default_cwd: null }, { worktree_id: 1 },
    { peer_sessions: ["session-a"] }, { peer_sessions: { observer: false } },
  ]) {
    const payload = { ...linkedRoom, ...invalid };
    expect(decodeWsEvent({ type: "room_updated", payload })).toBeNull();
  }
});

it("posts the room with its inline worktree and forwards cancellation", async () => {
  const request = respondWith(linkedRoom);
  const controller = new AbortController();
  const body = {
    title: room.title, members: ["observer"], default_cwd: "/repo",
    create_worktree: { repo_root: "/repo", name: "review", artifact_mode: "cow" as const },
  };
  expect(await api.createRoom(body, { signal: controller.signal })).toEqual(linkedRoom);
  const sent = request();
  expect(new URL(sent.url).pathname).toBe("/api/v1/rooms");
  expect(sent.method).toBe("POST");
  expect(await sent.json()).toEqual(body);
  controller.abort();
  expect(sent.signal.aborted).toBe(true);
});

const repo = "/repo A+B";
const worktree: WorktreeStatusView = {
  record: {
    id: "wt/1?", repo_root: repo, name: "review", path: "/work/review",
    branch: "review", base_ref: "main", cow_backend: "apfs_clonefile",
    sparse_paths: [], artifacts: [], created_at: 1, last_used_at: 2,
  },
  exists: true, dirty: false, is_merged: false,
  disk: { logical_bytes: 0, physical_bytes: 0, estimated_saved_bytes: 0 },
};

it("lists both worktree response shapes with optional filters and a signal", async () => {
  const request = respondWith({ worktrees: [worktree] });
  const controller = new AbortController();
  const params = { repo_root: repo, room_id: "a&b", goal_id: "g/1" };
  expect(await api.listWorktrees(params, { signal: controller.signal })).toEqual([worktree]);
  const sent = request();
  expect(sent.method).toBe("GET");
  expect(new URL(sent.url).pathname).toBe("/api/v1/worktrees");
  expect(Object.fromEntries(new URL(sent.url).searchParams)).toEqual(params);
  controller.abort();
  expect(sent.signal.aborted).toBe(true);

  const unfiltered = respondWith([worktree]);
  expect(await api.listWorktrees()).toEqual([worktree]);
  expect(unfiltered().url).toMatch(/\/api\/v1\/worktrees$/);
});

it("rejects the entire worktree list if any record lacks a string id or path", async () => {
  for (const record of [null, { id: 1, path: "/repo" }, { id: "wt" }]) {
    respondWith([worktree, { ...worktree, record }]);
    await expect(api.listWorktrees()).rejects.toThrow("Invalid list response: worktrees");
  }
});

const worktreePath = "/api/v1/worktrees/wt%2F1%3F";
const repoQuery = "?repo_root=%2Frepo+A%2BB";

it("posts a worktree and gets it by encoded id with or without a repository", async () => {
  const controller = new AbortController();
  const opts = { signal: controller.signal };
  const body = { repo_root: repo, name: "review", no_artifacts: true };
  const create = respondWith(worktree);
  expect(await api.createWorktree(body, opts)).toEqual(worktree);
  const posted = create();
  expect(posted.method).toBe("POST");
  expect(posted.url.endsWith("/api/v1/worktrees")).toBe(true);
  expect(await posted.json()).toEqual(body);

  const get = respondWith(worktree);
  expect(await api.getWorktree(worktree.record.id, repo, opts)).toEqual(worktree);
  const read = get();
  expect(read.method).toBe("GET");
  expect(read.url.endsWith(worktreePath + repoQuery)).toBe(true);
  controller.abort();
  expect(posted.signal.aborted && read.signal.aborted).toBe(true);

  const byId = respondWith(worktree);
  await api.getWorktree(worktree.record.id);
  expect(byId().url.endsWith(worktreePath)).toBe(true);
});

it("sends merge options in the body and the repository in the query", async () => {
  const body = { into_branch: "main", ff_only: true };
  const result = { id: worktree.record.id, merged: true, into_branch: "main", head_oid: "abc", message: "merged" };
  const merge = respondWith(result);
  expect(await api.mergeWorktree(result.id, body, repo)).toEqual(result);
  const sent = merge();
  expect(sent.method).toBe("POST");
  expect(sent.url.endsWith(worktreePath + "/merge" + repoQuery)).toBe(true);
  expect(await sent.json()).toEqual(body);
});

it("deletes by id, distinguishing omitted flags from explicit false", async () => {
  const remove = respondWith({ deleted: true });
  const opts = { force: false, keep_branch: true, repo_root: repo };
  expect(await api.removeWorktree(worktree.record.id, opts)).toEqual({ deleted: true });
  const sent = remove();
  expect(sent.method).toBe("DELETE");
  const url = new URL(sent.url);
  expect(url.pathname).toBe(worktreePath);
  expect(Object.fromEntries(url.searchParams)).toEqual({ force: "false", keep_branch: "true", repo_root: repo });
  expect(sent.body).toBeNull();

  const byId = respondWith({});
  await api.removeWorktree(worktree.record.id);
  expect(byId().url.endsWith(worktreePath)).toBe(true);
});

it("posts a worktree GC dry run and returns its report", async () => {
  const body = { repo_root: repo, dry_run: true, ttl_secs: 90, merged_only: true };
  const result = { dry_run: true, removed: [], skipped: [], pruned_git_entries: false, freed_estimated_bytes: 0 };
  const gc = respondWith(result);
  expect(await api.gcWorktrees(body)).toEqual(result);
  const sent = gc();
  expect(sent.method).toBe("POST");
  expect(sent.url.endsWith("/api/v1/worktrees/gc")).toBe(true);
  expect(await sent.json()).toEqual(body);
});

vi.mock("../../../src/app/useHubEvents", () => ({ useHubEvents: () => {} }));
vi.mock("../../../src/runtime/notifications", () => ({ useNotifications: () => ({}) }));
vi.mock("../../../src/runtime/updates", () => ({ useUpdates: () => ({}) }));
vi.mock("../../../src/PreferencesContext", () => ({ usePreferences: () => ({ t: {}, resolvedLocale: "en" }) }));

describe("desktop room actions", () => {
  let model: Controller;
  function Screen() {
    model = useDesktopController(getScopeId());
    return null;
  }

  async function mount() {
    vi.spyOn(api, "healthz").mockResolvedValue({ ok: true, version: "test", paused: false, pid: 1 });
    vi.spyOn(api, "status").mockResolvedValue({ ...status, peers: [] });
    vi.spyOn(api, "getFederationStatus").mockResolvedValue(federation);
    vi.spyOn(api, "listGoals").mockResolvedValue([]);
    vi.spyOn(api, "listDeliveries").mockResolvedValue([]);
    vi.spyOn(api, "listHarnesses").mockResolvedValue([]);
    vi.spyOn(api, "sessionGraphSetup").mockResolvedValue({
      initialized: true, enabled_sources: [], syncing: false, updated_at: 0,
    });
    vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
    await createHost().render(createElement(Screen));
  }
  afterEach(() => resetScope());

  it("selects the new room immediately and keeps it through an overlapping older list", async () => {
    const pending = deferred<Room[]>();
    vi.spyOn(api, "listRooms").mockReturnValue(pending.promise);
    vi.spyOn(api, "createRoom").mockResolvedValue(linkedRoom);
    await mount();
    await act(async () => {
      void model.refreshAll();
      expect(await model.handleCreateRoom({ title: room.title })).toEqual(linkedRoom);
    });
    expect(model.selectedRoomId).toBe(room.id);
    expect(model.desktop.route).toEqual({ tab: "rooms", roomId: room.id });
    const other = { ...room, id: "other" };
    await act(async () => pending.resolve([other]));
    expect(model.rooms).toEqual([other, linkedRoom]);
    expect(model.selectedRoomId).toBe(room.id);
  });

  it("returns a confirmed create even when its background refresh fails", async () => {
    vi.spyOn(api, "listRooms").mockRejectedValue(new Error("offline"));
    vi.spyOn(api, "createRoom").mockResolvedValue(linkedRoom);
    await mount();
    await act(async () => {
      expect(await model.handleCreateRoom({})).toEqual(linkedRoom);
    });
    expect(api.listRooms).toHaveBeenCalledOnce();
    expect(model.rooms).toEqual([linkedRoom]);
  });

  it("refreshes after a confirmed room message and rethrows send failures without a legacy bypass", async () => {
    vi.spyOn(backend, "hasAdminToken").mockReturnValue(true);
    const list = vi.spyOn(api, "listRooms").mockResolvedValue([linkedRoom]);
    const body: SendMessageRequest = { room_id: room.id, targets: [], content: "hello" };
    const response = { message_id: "m1", room_id: room.id, channel_id: "main", deliveries: [] };
    const legacy = vi.spyOn(api, "sendRoomMessage").mockResolvedValue(response);
    const send = vi.spyOn(api, "sendHumanMessage").mockResolvedValue(response);
    await mount();
    await act(async () => model.refreshAll());
    list.mockClear();
    const state = model.interactionFor(room.id);
    state.enable(true);
    await expect(model.handleSendRoomMessage(room.id, body)).rejects.toThrow("Read only");
    expect(legacy).not.toHaveBeenCalled();

    function submit(content: string) {
      state.edit({ content, targets: ["observer"] });
      const draft = state.getSnapshot().draft;
      const confirmed = { ...draft, preview_fingerprint: "plan" };
      return state.send(draft, async () => {
        const result = await model.handleSendHumanMessage(
          room.id, confirmed, memberKey(linkedRoom), new AbortController().signal,
        );
        expect(result).toEqual(response);
        expect(send).toHaveBeenCalledWith(room.id, confirmed);
      });
    }
    await act(async () => {
      await submit(body.content);
    });
    expect(send).toHaveBeenCalledOnce();
    // The first read rechecks membership, the second refreshes after the ACK.
    expect(list).toHaveBeenCalledTimes(2);
    expect(list.mock.invocationCallOrder[0]).toBeLessThan(send.mock.invocationCallOrder[0]);
    expect(list.mock.invocationCallOrder[1]).toBeGreaterThan(send.mock.invocationCallOrder[0]);

    const error = new Error("send failed");
    send.mockRejectedValueOnce(error);
    await expect(submit("retry")).rejects.toBe(error);
    expect(state.getSnapshot().draft.content).toBe("retry");
    expect(send).toHaveBeenCalledTimes(2);
    expect(legacy).not.toHaveBeenCalled();
  });

  it("delegates worktree creation without changing room state", async () => {
    const created = { ...worktree, record: { ...worktree.record, id: "new-wt" } };
    const body: CreateWorktreeRequest = { repo_root: repo, name: "review" };
    const create = vi.spyOn(api, "createWorktree").mockResolvedValue(created);
    await mount();
    await expect(model.handleCreateWorktree(body)).resolves.toEqual(created);
    expect(create).toHaveBeenCalledWith(body);
    expect(model.rooms).toEqual([]);
  });

  it("ignores late room creation after a scope change", async () => {
    const pending = deferred<Room>();
    vi.spyOn(api, "createRoom").mockReturnValue(pending.promise);
    await mount();
    await act(async () => {
      const created = model.handleCreateRoom({});
      resetScope();
      pending.resolve(linkedRoom);
      await created;
    });
    expect(model.rooms).toEqual([]);
    expect(model.selectedRoomId).toBe("");
    expect(api.healthz).not.toHaveBeenCalled();
  });
});
