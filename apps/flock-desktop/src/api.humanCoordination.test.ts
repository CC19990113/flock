import { afterEach, expect, it, vi } from "vitest";
import { api } from "./api";

afterEach(() => { vi.unstubAllGlobals(); });

it("S02 uses the same operation on the two human-only routes and checks the preview owner", async () => {
  const body = { op_id: "one", content: "Review", targets: ["a"], reply_strategy: "single" as const };
  const plan = {
    ...body, room_id: "r/a", targets: [{ peer_id: "a", session_strategy: { kind: "auto" } }],
    mentioned_peers: [], quoted_peer: null, fingerprint: "plan",
  };
  const send = vi.fn().mockResolvedValueOnce(Response.json(plan))
    .mockResolvedValueOnce(Response.json({ room_id: "r/a", message_id: "m", deliveries: [] }))
    .mockResolvedValueOnce(Response.json({ ...plan, op_id: "different" }));
  vi.stubGlobal("fetch", send);
  expect(await api.previewHumanMessage("r/a", body)).toEqual(plan);
  expect((await api.sendHumanMessage("r/a", body)).message_id).toBe("m");
  expect(send.mock.calls.map(([url, init]) => [new URL(url).pathname, init.method, JSON.parse(init.body)])).toEqual([
    ["/api/v1/rooms/r%2Fa/human-message/preview", "POST", body],
    ["/api/v1/rooms/r%2Fa/human-message", "POST", body],
  ]);
  await expect(api.previewHumanMessage("r/a", body)).rejects.toThrow();
});

it("S09 encodes request and room ids separately, rejects mismatched acknowledgments", async () => {
  const stop = { request_id: "q/1", stopped: true, deliveries: [] };
  const send = vi.fn().mockResolvedValueOnce(Response.json(stop))
    .mockResolvedValueOnce(Response.json({ room_id: "r/a", paused: true }))
    .mockResolvedValueOnce(Response.json({ room_id: "r/a", paused: false }))
    .mockResolvedValueOnce(Response.json(stop))
    .mockResolvedValueOnce(Response.json({ room_id: "r/a", paused: false }));
  vi.stubGlobal("fetch", send);
  expect(await api.stopRequest("q/1")).toEqual(stop);
  expect((await api.pauseRoom("r/a")).paused).toBe(true);
  expect((await api.resumeRoom("r/a")).paused).toBe(false);
  expect(send.mock.calls.map(([url, init]) => [new URL(url).pathname, init.method])).toEqual([
    ["/api/v1/requests/q%2F1/stop", "POST"],
    ["/api/v1/rooms/r%2Fa/pause", "POST"],
    ["/api/v1/rooms/r%2Fa/resume", "POST"],
  ]);
  await expect(api.stopRequest("another")).rejects.toThrow();
  await expect(api.pauseRoom("r/a")).rejects.toThrow();
});
