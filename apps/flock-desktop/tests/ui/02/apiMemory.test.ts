import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError, api, clearWebSessionToken } from "../../../src/api";

function jsonResponse(value: unknown, status = 200): Response {
  return Response.json(value, { status });
}

const statusResponse = { operation: "status", indexed: true, indexPath: "memory" };

afterEach(() => {
  clearWebSessionToken();
  vi.unstubAllGlobals();
});

describe("SessionGraph request options", () => {
  it.each([
    [undefined, "/api/v1/sessiongraph/status?node=local"],
    ["", "/api/v1/sessiongraph/status?node=local"],
    ["  ", "/api/v1/sessiongraph/status?node=local"],
    ["local", "/api/v1/sessiongraph/status?node=local"],
    ["remote node/1", "/api/v1/sessiongraph/status?node=remote%20node%2F1"],
  ])("uses the explicit local or encoded node query %#", async (node, expected) => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse(statusResponse));
    vi.stubGlobal("fetch", fetchMock);
    await api.sessionGraphStatus(node);
    expect(fetchMock.mock.calls[0][0]).toBe(`http://127.0.0.1:47200${expected}`);
  });

  it.each([0, -1, 1.5, 200_001, Number.NaN, Number.POSITIVE_INFINITY])(
    "rejects an invalid max_chars value %s before fetch",
    async (max_chars) => {
      const fetchMock = vi.fn();
      vi.stubGlobal("fetch", fetchMock);
      await expect(api.querySessionGraph({ operation: "recall", max_chars })).rejects.toThrow(/max_chars/);
      expect(fetchMock).not.toHaveBeenCalled();
    }
  );

  it.each([undefined, 1, 32, 200_000])("keeps a legal max_chars value %s", async (max_chars) => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ ok: true }));
    vi.stubGlobal("fetch", fetchMock);
    await api.querySessionGraph({ operation: "recall", ...(max_chars === undefined ? {} : { max_chars }) });
    const init = fetchMock.mock.calls[0][1] as RequestInit;
    expect(JSON.parse(String(init.body)).max_chars).toBe(max_chars);
  });

  it("passes an external signal through and preserves AbortError", async () => {
    const controller = new AbortController();
    const fetchMock = vi.fn().mockImplementation((_url: string, init: RequestInit) => {
      expect(init.signal).toBe(controller.signal);
      return new Promise((_resolve, reject) => {
        controller.signal.addEventListener("abort", () => reject(controller.signal.reason));
      });
    });
    vi.stubGlobal("fetch", fetchMock);
    const pending = api.sendMessage({ targets: [], content: "cancel me" }, { signal: controller.signal });
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  });

  it("does not turn an abort during error-body parsing into ApiError", async () => {
    const controller = new AbortController();
    const response = {
      ok: false,
      status: 404,
      statusText: "Not Found",
      text: () => new Promise<string>((_resolve, reject) => {
        controller.signal.addEventListener("abort", () => reject(controller.signal.reason));
      }),
    } as unknown as Response;
    const fetchMock = vi.fn().mockResolvedValue(response);
    vi.stubGlobal("fetch", fetchMock);
    const pending = api.vaultList(undefined, { signal: controller.signal });
    controller.abort();
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  });

  it("passes a signal to peer session listing", async () => {
    const controller = new AbortController();
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ sessions: [] }));
    vi.stubGlobal("fetch", fetchMock);
    await api.listPeerSessions("peer one", undefined, { signal: controller.signal });
    expect((fetchMock.mock.calls[0][1] as RequestInit).signal).toBe(controller.signal);
  });
});

describe("Memory v2 API", () => {
  it("previews consolidation unless the caller explicitly requests a write", async () => {
    const fetchMock = vi.fn().mockImplementation(() => jsonResponse({ warnings: [] }));
    vi.stubGlobal("fetch", fetchMock);
    await api.vaultConsolidate();
    await api.vaultConsolidate({ scope: "global" });
    await api.vaultConsolidate({ dry_run: false });
    expect(fetchMock.mock.calls.map(([, init]) => JSON.parse(init.body))).toEqual([
      { dry_run: true }, { scope: "global", dry_run: true }, { dry_run: false },
    ]);
  });

  it("covers the vault routes, DTO bodies, query parameters and If-Match", async () => {
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(jsonResponse({ notes: [], total: 0, etag: "e", indexLines: 0, indexBytes: 0, staleness_days: 30, stale: false, memory_md: "", warnings: [] }))
      .mockResolvedValueOnce(jsonResponse({ note: { id: "n", scope: "global", kind: "user", title: "T", content: "C" }, etag: "e2", indexLines: 1, indexBytes: 2, memory_md: "", warnings: [] }))
      .mockResolvedValueOnce(jsonResponse({ deleted: true, id: "a/b", etag: "e3" }))
      .mockResolvedValueOnce(jsonResponse({ dry_run: true, warnings: [] }))
      .mockResolvedValueOnce(jsonResponse({ context: "C", note_ids: [], tokens: 1, truncated: false }))
      .mockResolvedValueOnce(jsonResponse({ ok: true, status: "ok", warnings: [] }));
    vi.stubGlobal("fetch", fetchMock);

    await expect(api.vaultList({ scope: "all", kind: "reference", workspace: "repo path", agent: "worker", q: "中文", limit: 4 })).resolves.toMatchObject({ total: 0 });
    await expect(api.vaultSave({ scope: "global", kind: "user", title: "T", content: "C" }, { ifMatch: "etag-a" }))
      .resolves.toMatchObject({ note: { id: "n" }, etag: "e2", indexLines: 1, indexBytes: 2, memory_md: "", warnings: [] });
    await api.vaultDelete("a/b", { scope: "workspace", workspace: "repo" }, { ifMatch: "etag-b" });
    await api.vaultConsolidate({ scope: "agent", kind: "project", dry_run: true }, { ifMatch: "etag-c" });
    await api.memoryContext({ workspace: "repo", agent: "worker", max_tokens: 2_000 });
    await api.memoryMaintenance({ action: "quick_check", dry_run: true, days: 7, max_mb: 25 });

    const calls = fetchMock.mock.calls as Array<[string, RequestInit]>;
    expect(new URL(calls[0][0]).pathname + new URL(calls[0][0]).search).toBe("/api/v1/sessiongraph/vault?kind=reference&workspace=repo+path&agent=worker&query=%E4%B8%AD%E6%96%87&limit=4");
    expect(calls[1][0]).toContain("/api/v1/sessiongraph/vault");
    expect(calls[1][1].method).toBe("POST");
    expect(JSON.parse(String(calls[1][1].body))).toMatchObject({ scope: "global", kind: "user", title: "T", content: "C" });
    expect(new Headers(calls[1][1].headers).get("if-match")).toBe("etag-a");
    expect(calls[2][0]).toContain("/api/v1/sessiongraph/vault/a%2Fb?scope=workspace&workspace=repo");
    expect(calls[2][1].method).toBe("DELETE");
    expect(new Headers(calls[2][1].headers).get("if-match")).toBe("etag-b");
    expect(calls[3][0]).toContain("/api/v1/sessiongraph/vault/consolidate");
    expect(JSON.parse(String(calls[3][1].body))).toEqual({ scope: "agent", kind: "project", dry_run: true });
    expect(new Headers(calls[3][1].headers).get("if-match")).toBe("etag-c");
    expect(calls[4][0]).toBe("http://127.0.0.1:47200/api/v1/sessiongraph/context?workspace=repo&agent=worker&max_tokens=1000");
    expect(JSON.parse(String(calls[5][1].body))).toEqual({ action: "quick_check", dry_run: true, days: 7, max_mb: 25 });
  });

  it("clamps context tokens to the safe range", async () => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ context: "", note_ids: [], tokens: 0, truncated: false }));
    vi.stubGlobal("fetch", fetchMock);
    await api.memoryContext({ max_tokens: 0 });
    expect(new URL(fetchMock.mock.calls[0][0]).searchParams.get("max_tokens")).toBe("1");
  });

  it.each([404, 409, 412, 422])("preserves ApiError status and body for %i", async (status) => {
    const fetchMock = vi.fn().mockResolvedValue(jsonResponse({ error: "kept" }, status));
    vi.stubGlobal("fetch", fetchMock);
    await expect(api.vaultList()).rejects.toMatchObject({
      name: "ApiError",
      status,
      body: expect.stringContaining("kept"),
    } satisfies Partial<ApiError>);
  });
});
