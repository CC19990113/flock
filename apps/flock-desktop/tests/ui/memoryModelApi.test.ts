import { expect, it, vi } from "vitest";
import { getHttpUrl } from "../../src/api";
import { memoryModelApi as api, type EmbeddingStatus } from "../../src/components/memory/memoryModelApi";

const base = getHttpUrl() + "/api/v1/memory";
const counts = { embedded: 1, total: 3, pending: 2 };
const status: EmbeddingStatus = {
  provider: "hash", model: "hash", dimensions: 512, ready: true, degraded: false,
  vault: counts, history: {
    ...counts, enabled: true, workspaces_mode: "selected", workspaces: [], running: false,
  },
  minimum_cosine: 0.3, context_minimum_cosine: 0.4, background: true,
  has_api_key: true, api_key_hint: "placeholder-hint",
};

it("reads embedding status through the desktop transport without exposing extra credential fields", async () => {
  const fetch = vi.fn(async () => Response.json({ ...status, api_key: "redacted" }));
  vi.stubGlobal("fetch", fetch);
  const signal = new AbortController().signal;
  expect(await api.embeddingStatus(signal)).toEqual(status);
  expect(fetch).toHaveBeenCalledWith(base + "/embedding/status", expect.objectContaining({
    method: "GET", signal, headers: expect.objectContaining({ "Content-Type": "application/json" }),
  }));
});

it("sends the catalog, config, download, encoded delete and backfill contract, including 204 writes", async () => {
  const catalog = { models: [], mirrors: [] };
  const requests: unknown[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    requests.push([init.method, url, init.body && JSON.parse(String(init.body))]);
    return init.method === "GET" ? Response.json(catalog) : new Response(null, { status: 204 });
  });
  const model = "group/模型 v2?#";
  const config = {
    provider: "onnx" as const, model, dimensions: 384, revision: "main",
    minimum_cosine: 0, context_minimum_cosine: 0.85, background: false,
    history_workspaces: ["/repos/project"], all_history_workspaces: false,
    query_prefix: "query", passage_prefix: "passage", local_model_dir: "/models",
    mirror_url: "https://mirror.example",
  };
  const download = { model_id: model, mirror_url: config.mirror_url, local_dir: config.local_model_dir };
  expect(await api.embeddingCatalog()).toEqual(catalog);
  await api.saveEmbedding(config);
  await api.downloadModel(download);
  await api.deleteModel(model);
  for (const target of ["vault", "history", "all"] as const) await api.backfill(target);
  expect(requests).toEqual([
    ["GET", base + "/embedding/catalog", undefined],
    ["PUT", base + "/embedding/config", config],
    ["POST", base + "/embedding/download", download],
    ["DELETE", base + "/embedding/models/group%2F%E6%A8%A1%E5%9E%8B%20v2%3F%23", undefined],
    ...["vault", "history", "all"].map(target => ["POST", base + "/embedding/backfill", { target }]),
  ]);
});

const features = { learn: true, summarize: false, conflicts: false, consolidate: true };
const local = { endpoint: "http://localhost:9000", model: "local" };

it("separates refiner read fields from updates and tests the saved connection without a body", async () => {
  const saved = {
    mode: "local_model", features, local_model: { ...local, has_api_key: true, api_key_hint: "••••" },
    available_peers: [{ id: "peer", display_name: "Agent", online: true }],
  };
  const result = { ok: true, latency_ms: 41, detail: "Connected" };
  const requests: unknown[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    requests.push([init.method, url, init.body && JSON.parse(String(init.body))]);
    if (init.method === "GET") return Response.json({ ...saved, local_model: { ...saved.local_model, api_key: "redacted" } });
    return Response.json(init.method === "POST" ? result : { api_key: "redacted" });
  });
  expect(await api.refinerConfig()).toEqual(saved);
  const update = { mode: "local_model" as const, features, local_model: { ...local, clear_api_key: true } };
  expect(await api.saveRefiner(update)).toBeUndefined();
  expect(await api.testRefiner()).toEqual(result);
  expect(requests).toEqual([
    ["GET", base + "/refiner/config", undefined],
    ["PUT", base + "/refiner/config", update],
    ["POST", base + "/refiner/test", undefined],
  ]);
});

it("omits empty replacements, keeps clears explicit and never resends refiner hints or peers", async () => {
  const bodies: unknown[] = [];
  vi.stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    bodies.push(JSON.parse(String(init.body)));
    return new Response(null, { status: 204 });
  });
  const http = { provider: "http" as const, ...local };
  await api.saveEmbedding({ ...http, api_key: " " });
  await api.saveEmbedding({ ...http, api_key: "redacted", clear_api_key: true });
  await api.saveEmbedding({ ...http, api_key: "redacted" });
  const config = {
    mode: "local_model" as const, features, available_peers: [],
    local_model: { ...local, has_api_key: true, api_key_hint: "••••", api_key: "" },
  };
  await api.saveRefiner(config);
  expect(bodies).toEqual([
    http, { ...http, clear_api_key: true }, { ...http, api_key: "redacted" },
    { mode: "local_model", features, local_model: local },
  ]);
});

it("discards error bodies and parse failures, but preserves status and aborts", async () => {
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json({ error: "redacted" }, { status: 403 }))
    .mockResolvedValueOnce(new Response("redacted"))
    .mockResolvedValueOnce(Response.json({ history: {} }))
    .mockResolvedValueOnce(Response.json({ models: [{}], mirrors: [] }))
    .mockResolvedValueOnce(Response.json({ mode: "unknown" }))
    .mockResolvedValueOnce(Response.json({ ok: false }));
  vi.stubGlobal("fetch", fetch);
  await expect(api.saveEmbedding({ provider: "http" })).rejects.toMatchObject({
    name: "ApiError", status: 403, body: "", message: "HTTP 403 Memory request failed",
  });
  await expect(api.refinerConfig()).rejects.toThrow(/^Memory request failed$/);
  for (const read of [api.embeddingStatus, api.embeddingCatalog, api.refinerConfig, api.testRefiner]) {
    await expect(read()).rejects.toThrow("Invalid memory response");
  }
  await expect(api.embeddingStatus(AbortSignal.abort())).rejects.toMatchObject({ name: "AbortError" });
  expect(fetch).toHaveBeenCalledTimes(6);
});

it("keeps null and inclusive cosine limits distinct and preserves prefix overrides", async () => {
  const saved = { ...status, minimum_cosine: 1, context_minimum_cosine: null, passage_prefix: "", query_prefix: null };
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json(saved))
    .mockResolvedValueOnce(Response.json({ ...saved, minimum_cosine: 0, context_minimum_cosine: 0 }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }));
  vi.stubGlobal("fetch", fetch);
  expect(await api.embeddingStatus()).toEqual(saved);
  expect((await api.embeddingStatus()).context_minimum_cosine).toBe(0);
  await api.saveEmbedding({ provider: "hash", context_minimum_cosine: null });
  expect(JSON.parse(fetch.mock.calls[2][1].body)).toEqual({ provider: "hash", context_minimum_cosine: null });
});

it.each([
  { dimensions: 4097 }, { minimum_cosine: -0.01 }, { context_minimum_cosine: 1.01 }, { context_minimum_cosine: 0.29 },
  { enabled: "true" }, { bilingual_calibration: "false" }, { query_prefix: false },
  { vault: { ...counts, embedded: 4 } }, { vault: { ...counts, running: 1 } },
  { download: { model_id: "m", state: "downloading", downloaded_bytes: -1 } },
])("rejects malformed progress or settings %o", async malformed => {
  vi.stubGlobal("fetch", async () => Response.json({ ...status, ...malformed }));
  await expect(api.embeddingStatus()).rejects.toThrow("Invalid memory response");
});

it("discovers peers explicitly and submits only the chosen text for an advisory summary", async () => {
  const peers = [{ id: "peer-a", display_name: "A", online: true }];
  const refiner = { source: "local_model", advisory_only: true, fallback_reason: null,
    value: { summary: "Summary", key_points: ["A"] } };
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json(peers))
    .mockResolvedValueOnce(Response.json({ refiner }))
    .mockResolvedValueOnce(Response.json({ refiner: { ...refiner, advisory_only: false } }))
    .mockResolvedValueOnce(Response.json({ refiner: { ...refiner, value: { summary: "", key_points: [{}] } } }))
    .mockResolvedValueOnce(Response.json([{ ...peers[0], id: "all" }]));
  vi.stubGlobal("fetch", fetch);
  expect(await api.refinerPeers()).toEqual(peers);
  expect(fetch.mock.calls[0][0]).toBe(base + "/refiner/peers");
  expect(await api.summarize("选中")).toEqual(refiner);
  expect(fetch.mock.calls[1][0]).toBe(base + "/refiner/summarize");
  expect(fetch.mock.calls[1][1]).toMatchObject({ method: "POST", body: JSON.stringify({ text: "选中" }) });
  for (const text of ["   ", "a\0b", "文".repeat(44000)]) {
    await expect(api.summarize(text)).rejects.toThrow("Invalid summary input");
  }
  expect(fetch).toHaveBeenCalledTimes(2);
  await expect(api.summarize("ok")).rejects.toThrow("Invalid memory response");
  await expect(api.summarize("ok")).rejects.toThrow("Invalid memory response");
  await expect(api.refinerPeers()).rejects.toThrow("Invalid memory response");
});
