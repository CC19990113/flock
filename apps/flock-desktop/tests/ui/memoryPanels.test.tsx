import { renderToStaticMarkup } from "react-dom/server";
import { act } from "react";
import { expect, it, vi } from "vitest";
import { keyboardHost, unmount } from "./shared/keyboardHost";
import { MemoryRefinerPanel } from "../../src/components/memory/MemoryRefinerPanel";
import { MemoryEmbeddingPanel } from "../../src/components/memory/MemoryEmbeddingPanel";
import { TaskError } from "../../src/components/memory/MemoryModelControls";
import type { EmbeddingCatalog, EmbeddingStatus, RefinerConfig } from "../../src/components/memory/memoryModelApi";

it("omits a zero HTTP status and displays an actual failure code", () => {
  const render = (status: number) => renderToStaticMarkup(
    <TaskError locale="en" error={{ action: "save", status }} />
  );
  expect(render(0)).toContain(">Unable to save settings</div>");
  expect(render(500)).toContain("Unable to save settings (HTTP 500)");
});

const refiner: RefinerConfig = {
  mode: "off",
  features: { learn: true, summarize: false, conflicts: true, consolidate: false },
  local_model: { endpoint: "http://localhost:9000/v1/chat/completions", model: "tiny", has_api_key: true, api_key_hint: "placeholder-hint" },
  flock_agent: { peer_id: "B", timeout_secs: 25 },
  available_peers: [
    { id: "A", display_name: "Absent", online: false },
    { id: "B", display_name: "Available", online: true },
  ],
};

it("displays refiner modes and features, keeping offline peers last and secrets out of markup", () => {
  expect(renderToStaticMarkup(<MemoryRefinerPanel />)).toContain("加载中");
  const off = renderToStaticMarkup(<MemoryRefinerPanel initialConfig={refiner} />);
  for (const label of ["关闭", "本地模型", "Flock 智能体", "学习", "摘要", "冲突检测", "整合"]) {
    expect(off).toContain(label);
  }
  expect(off.match(/type="checkbox"/g)).toHaveLength(4);
  expect(off).not.toContain("placeholder-hint");
  const config = {
    ...refiner, mode: "local_model" as const, local_model: { ...refiner.local_model!, api_key: "redacted" },
  };
  const local = renderToStaticMarkup(<MemoryRefinerPanel locale="en" initialConfig={config} />);
  expect(local).toContain("Test connection");
  expect(local).toContain("placeholder-hint");
  expect(local).toContain("Clear saved key");
  expect(local).toMatch(/type="password"[^>]*autocomplete="new-password"/i);
  expect(local).not.toContain("redacted");
  const agent = renderToStaticMarkup(<MemoryRefinerPanel locale="en"
    initialConfig={{ ...refiner, mode: "flock_agent" }} />);
  expect(agent).toContain("Available · Online");
  expect(agent).toContain("Absent · Offline");
  expect(agent.indexOf("Available")).toBeLessThan(agent.indexOf("Absent"));
  expect(agent).toContain('value="25"');
  expect(agent).not.toContain('type="password"');
});

it("runs a read-only refiner test and reports pending, failure and success with latency", async () => {
  const ui = await keyboardHost();
  let finish!: (response: Response) => void;
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json({ ...refiner, mode: "flock_agent" }))
    .mockImplementationOnce(() => new Promise<Response>(resolve => { finish = resolve; }))
    .mockResolvedValueOnce(Response.json({ ok: true, latency_ms: 11, detail: "agent reached" }));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryRefinerPanel locale="en" />);
  await ui.click("Test connection");
  expect(ui.button("Testing…").hasAttribute("disabled")).toBe(true);
  await act(async () => finish(Response.json({ ok: false, latency_ms: 70, detail: "peer offline" })));
  expect(ui.role("alert")[0].textContent).toContain("Connection failed · 70 ms");
  expect(ui.role("alert")[0].textContent).toContain("peer offline");
  await ui.click("Test connection");
  expect(ui.container.textContent).toContain("Connected · 11 ms");
  expect(ui.container.textContent).not.toContain("Refiner unavailable");
  expect(ui.container.textContent).not.toContain("agent reached");
  expect(ui.container.textContent).not.toContain("peer offline");
  expect(fetch.mock.calls.map(([, init]) => init.method)).toEqual(["GET", "POST", "POST"]);
});

it("clears a saved local key explicitly without submitting hints, then reloads", async () => {
  const ui = await keyboardHost();
  const config = { ...refiner, mode: "local_model" as const };
  const fetch = vi.fn()
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json({ ...config, local_model: { ...config.local_model, has_api_key: false } }));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryRefinerPanel locale="en" initialConfig={config} />);
  const clear = ui.nodes("label").find(n => n.textContent === "Clear saved key")!.children[0];
  clear.checked = true;
  await ui.fire(clear, "click");
  expect(ui.field("API key").hasAttribute("disabled")).toBe(true);
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(JSON.parse(fetch.mock.calls[0][1].body)).toEqual({
    mode: "local_model", features: refiner.features,
    local_model: { endpoint: refiner.local_model!.endpoint, model: "tiny", timeout_secs: 30, clear_api_key: true },
  });
  expect(ui.container.textContent).toContain("No key saved");
  expect(ui.container.textContent).not.toContain("placeholder-hint");
});

const status: EmbeddingStatus = {
  provider: "onnx", model: "group/model", dimensions: 384, ready: false,
  degraded: true, degraded_reason: "model loading",
  download: { model_id: "group/model", state: "downloading", downloaded_bytes: 512, total_bytes: 1024 },
  vault: { total: 10, embedded: 4, pending: 6 },
  history: {
    total: 90, embedded: 10, pending: 80, enabled: true, workspaces_mode: "selected",
    workspaces: ["/projects/one"], running: true,
  },
  minimum_cosine: 0, context_minimum_cosine: 0.76, background: false, has_api_key: true,
  api_key_hint: "placeholder-hint", mirror_url: "https://mirror.example", local_model_dir: "/models",
};
const model = {
  id: "group/model", name: "Small multilingual", dimensions: 384, size_mb: 98,
  languages: ["zh", "en"], query_prefix: "query", passage_prefix: "passage", recommended: true, installed: false,
};
const catalog: EmbeddingCatalog = {
  models: [model, { ...model, id: "large", name: "Large model", installed: true, recommended: false }],
  mirrors: [{ id: "mirror", label: "hf-mirror", base_url: "https://mirror.example" }],
};

it("renders active provider, degraded state, catalog and independent embedding progress", () => {
  const render = renderToStaticMarkup;
  expect(render(<MemoryEmbeddingPanel />)).toContain("加载中");
  const markup = render(<MemoryEmbeddingPanel initialData={{ status, catalog }} />);
  for (const text of ["Hash 降级", "内置 ONNX", "HTTP API", "model loading", "Small multilingual", "推荐",
    "已安装", "384", "98 MB", "zh · en", "hf-mirror", "/models", "512 B", "1.0 KB", "下载中",
    "4 / 10", "10 / 90", "运行中", "/projects/one", "0.00", "0.76"]) {
    expect(markup).toContain(text);
  }
  expect(markup.match(/role="progressbar"/g)).toHaveLength(3);
  expect(markup).toContain('aria-valuenow="512"');
  expect(markup).not.toContain('type="password"');
  const http = {
    ...status, provider: "http" as const, download: undefined, degraded: false, api_key: "redacted",
    endpoint: "https://models.example",
  };
  const en = render(<MemoryEmbeddingPanel locale="en" initialData={{ status: http, catalog }} />);
  for (const text of ['type="password"', "placeholder-hint", "https://models.example", "Clear saved key", "Backfill"]) {
    expect(en).toContain(text);
  }
  expect(en).not.toContain("model loading");
  expect(en).not.toContain("redacted");
  const hash = render(<MemoryEmbeddingPanel locale="en"
    initialData={{ status: { ...status, provider: "hash", download: undefined }, catalog }} />);
  expect(hash).not.toContain("Small multilingual");
  expect(hash).not.toContain('type="password"');
});

it("polls active work serially, preserves edits, refreshes installed models and stops at idle", async () => {
  vi.useFakeTimers();
  try {
    const ui = await keyboardHost();
    const final = { ...status, download: undefined, history: { ...status.history, running: false } };
    const fetch = vi.fn()
      .mockResolvedValueOnce(Response.json({ ...status, download: { ...status.download, state: "ready" } }))
      .mockResolvedValueOnce(Response.json({ ...catalog, models: [{ ...model, installed: true }] }))
      .mockResolvedValueOnce(Response.json(final));
    vi.stubGlobal("fetch", fetch);
    await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status, catalog }} />);
    await ui.change("Local model directory (optional)", "/my models");
    await act(async () => vi.advanceTimersByTimeAsync(3500));
    expect(ui.field("Local model directory (optional)").value).toBe("/my models");
    expect(ui.button("Download")).toBeUndefined();
    expect(fetch).toHaveBeenCalledTimes(2);
    await act(async () => vi.advanceTimersByTimeAsync(3500));
    expect(ui.container.textContent).not.toContain("History running");
    await act(async () => vi.advanceTimersByTimeAsync(20000));
    expect(fetch).toHaveBeenCalledTimes(3);
    await unmount();
    const again = await keyboardHost();
    await again.render(<MemoryEmbeddingPanel initialData={{ status, catalog }} />);
    await unmount();
    await act(async () => vi.advanceTimersByTimeAsync(10000));
    expect(fetch).toHaveBeenCalledTimes(3);
  } finally {
    vi.useRealTimers();
  }
});

it("separates empty, catalog failure and failed or indeterminate downloads", () => {
  const render = (data: EmbeddingStatus, models: EmbeddingCatalog | null) =>
    renderToStaticMarkup(<MemoryEmbeddingPanel locale="en" initialData={{ status: data, catalog: models }} />);
  const failed = render({ ...status, download: { ...status.download!, state: "failed", error: "no space" } },
    { mirrors: [], models: [] });
  expect(failed).toContain("No preset models");
  expect(failed).toContain("no space");
  const unknown = render({ ...status, download: { ...status.download!, total_bytes: undefined } }, null);
  expect(unknown).toContain("Catalog unavailable");
  expect(unknown).toContain("512 B");
  expect(unknown).not.toContain('aria-valuenow="512"');
  expect(unknown).not.toContain("NaN");
});

const idle: EmbeddingStatus = {
  ...status, download: undefined, history: { ...status.history, running: false }, local_model_dir: null,
  ready: true, degraded: false, degraded_reason: undefined,
};

it("pauses and resumes saved HTTP embeddings without sending the editor draft, key or model requests", async () => {
  const ui = await keyboardHost();
  const saved = { ...idle, provider: "http" as const, endpoint: "https://saved.example/v1/embeddings" };
  const writes: unknown[] = [];
  let finish!: () => void;
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    expect(url).toMatch(/\/api\/v1\/memory\/embedding\/config$/);
    expect(init.method).toBe("PUT");
    const body = JSON.parse(String(init.body));
    writes.push(body);
    if (writes.length > 1) await new Promise<void>(resolve => { finish = resolve; });
    return Response.json(writes.length === 1 ? saved : { ...saved, ...body });
  });
  await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: saved, catalog }} />);
  await ui.change("Endpoint", "https://draft.example/v1/embeddings");
  const toggle = ui.nodes("label").find(n => n.textContent === "Enable embeddings")!.children[0];
  expect(toggle.checked).toBe(true);
  toggle.checked = false;
  await ui.fire(toggle, "click");
  expect(ui.container.textContent).toContain("Could not confirm embedding status");
  expect(toggle.checked).toBe(true);
  toggle.checked = false;
  await ui.fire(toggle, "click");
  expect(ui.container.textContent).toContain("Pausing embeddings…");
  expect(ui.button("Save embeddings").hasAttribute("disabled")).toBe(true);
  await act(async () => finish());
  expect(ui.container.textContent).toContain("Paused");
  expect(ui.container.textContent).toContain("Saved endpoint · " + saved.endpoint);
  expect(ui.button("Backfill vault").hasAttribute("disabled")).toBe(true);
  expect(ui.field("Endpoint").value).toBe("https://draft.example/v1/embeddings");
  toggle.checked = true;
  await ui.fire(toggle, "click");
  expect(ui.container.textContent).toContain("Enabling embeddings…");
  expect(ui.button("Backfill vault").hasAttribute("disabled")).toBe(true);
  await act(async () => finish());
  expect(ui.button("Backfill vault").hasAttribute("disabled")).toBe(false);
  expect(ui.field("Endpoint").value).toBe("https://draft.example/v1/embeddings");
  expect(writes).toEqual([{ enabled: false }, { enabled: false }, { enabled: true }]);
});

const e5 = { ...model, id: "multilingual-e5-small", name: "Multilingual E5" };
const e5Catalog = { ...catalog, models: [e5, catalog.models[1]] };
const calibrationLabel = "Chinese–English calibration";

it("starts E5 calibrated, keeps separate manual thresholds and omits calibration outside E5", async () => {
  const ui = await keyboardHost();
  const requests: unknown[] = [];
  vi.stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    requests.push(JSON.parse(String(init.body)));
    return new Response(null, { status: 400 });
  });
  const saved = { ...idle, provider: "hash" as const, minimum_cosine: 0.61 };
  await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: saved, catalog: e5Catalog }} />);
  const slider = () => ui.nodes("input").find(n => n.attrs.get("aria-label") === "Minimum cosine")!;
  const flag = () => ui.nodes("label").find(n => n.textContent === calibrationLabel)?.children[0];
  await ui.click("Built-in ONNX");
  expect(flag()?.checked).toBe(true);
  expect(slider().value).toBe("0.36");
  expect(ui.container.textContent).toContain("save and backfill");
  flag()!.checked = false;
  await ui.fire(flag()!, "click");
  expect(slider().value).toBe("0.5");
  slider().value = "0.42";
  await ui.fire(slider(), "input");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(requests[0]).toMatchObject({ model: e5.id, minimum_cosine: 0.42, bilingual_calibration: false });
  flag()!.checked = true;
  await ui.fire(flag()!, "click");
  expect(slider().value).toBe("0.36");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(requests[1]).toMatchObject({ model: e5.id, minimum_cosine: 0.36, bilingual_calibration: true });
  await ui.click("Hash fallback");
  expect(flag()).toBeUndefined();
  expect(slider().value).toBe("0.61");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(requests[2]).not.toHaveProperty("bilingual_calibration");
  await ui.click("Built-in ONNX");
  flag()!.checked = false;
  await ui.fire(flag()!, "click");
  expect(slider().value).toBe("0.42");
});

it.each([undefined, false, true])("preserves a saved E5 threshold and calibration (%s)", async calibration => {
  const ui = await keyboardHost();
  const fetch = vi.fn(async (_url: string, _init: RequestInit) => new Response(null, { status: 400 }));
  vi.stubGlobal("fetch", fetch);
  const saved = { ...idle, model: e5.id, minimum_cosine: 0.66, bilingual_calibration: calibration };
  await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: saved, catalog: e5Catalog }} />);
  const flag = ui.nodes("label").find(n => n.textContent === calibrationLabel)!.children[0];
  expect(flag.checked).toBe(calibration === true);
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(JSON.parse(String(fetch.mock.calls[0][1].body))).toMatchObject({
    model: e5.id, minimum_cosine: 0.66, bilingual_calibration: calibration === true,
  });
});

it("maps ONNX edits to download and config fields, confirms deletion and targets backfill", async () => {
  const ui = await keyboardHost();
  const writes: { url: string; body?: unknown }[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "GET") return Response.json(url.endsWith("/catalog") ? catalog
      : writes.length ? { ...idle, download: { ...status.download, state: "ready" } } : idle);
    writes.push({ url, body: init.body ? JSON.parse(String(init.body)) : undefined });
    return new Response(null, { status: 204 });
  });
  await ui.render(<MemoryEmbeddingPanel locale="en" />);
  const mirror = ui.nodes("select")[0];
  mirror.value = "custom";
  await ui.fire(mirror, "change");
  await ui.change("Mirror URL", "https://custom.example");
  await ui.change("Local model directory (optional)", "/local models");
  await ui.click("Import");
  expect(writes[0].body).toEqual({
    model_id: model.id, mirror_url: "https://custom.example", local_dir: "/local models",
  });
  await ui.click("Delete");
  expect(writes).toHaveLength(1);
  await ui.click("Confirm deletion");
  expect(writes[1].url).toMatch(/\/models\/large$/);
  await ui.click("Backfill history");
  expect(writes[2].body).toEqual({ target: "history" });
  const workspaces = ui.nodes("textarea")[0];
  workspaces.value = "/first\n/second\n\n/first";
  await ui.fire(workspaces, "input");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(writes[3].body).toEqual({
    provider: "onnx", model: model.id, dimensions: 384, minimum_cosine: 0, context_minimum_cosine: 0.76,
    local_model_dir: "/local models",
    mirror_url: "https://custom.example", background: false,
    history_workspaces: ["/first", "/second"], all_history_workspaces: false,
  });
  expect(ui.container.textContent).toContain("Embedding settings saved");
});

it("retries a failed read and does not forward saved fields when switching to HTTP", async () => {
  const ui = await keyboardHost();
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json({ error: "redacted" }, { status: 503 }))
    .mockResolvedValueOnce(Response.json(catalog))
    .mockResolvedValueOnce(Response.json(idle))
    .mockResolvedValueOnce(Response.json(catalog))
    .mockResolvedValueOnce(Response.json({ error: "redacted" }, { status: 400 }));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryEmbeddingPanel locale="en" />);
  expect(ui.container.textContent).toContain("HTTP 503");
  expect(ui.container.textContent).not.toContain("redacted");
  await ui.click("Retry");
  await ui.click("HTTP API");
  await ui.change("Endpoint", "https://models.example/v1/embeddings");
  await ui.change("Model", "text");
  const all = ui.nodes("label").find(n => n.textContent === "All history workspaces")!.children[0];
  all.checked = true;
  await ui.fire(all, "click");
  expect(ui.nodes("textarea")).toHaveLength(0);
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(JSON.parse(fetch.mock.calls[4][1].body)).toEqual({
    provider: "http", model: "text", endpoint: "https://models.example/v1/embeddings", minimum_cosine: 0,
    context_minimum_cosine: 0.76, background: false, all_history_workspaces: true, history_workspaces: [],
  });
  expect(ui.container.textContent).toContain("HTTP 400");
  expect(ui.container.textContent).not.toContain("redacted");
  expect(ui.field("API key").value).toBe("");
});

it("never interprets a disabled password input as a request to clear stored credentials", async () => {
  const ui = await keyboardHost();
  const fetch = vi.fn()
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json(refiner));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryRefinerPanel locale="en" initialConfig={{ ...refiner, mode: "local_model" }} />);
  ui.field("API key").setAttribute("disabled", "");
  await ui.change("Model", "updated");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(JSON.parse(fetch.mock.calls[0][1].body).local_model).toEqual({
    endpoint: refiner.local_model!.endpoint, model: "updated", timeout_secs: 30,
  });
});

it("never overlaps slow progress reads and aborts the outstanding read on unmount", async () => {
  vi.useFakeTimers();
  try {
    const ui = await keyboardHost();
    const fetch = vi.fn((_url: string, init: RequestInit) => new Promise<Response>((_resolve, reject) => {
      init.signal?.addEventListener("abort", () => reject(new Error("cancelled")));
    }));
    vi.stubGlobal("fetch", fetch);
    await ui.render(<MemoryEmbeddingPanel initialData={{ status: { ...idle, download: status.download }, catalog }} />);
    await act(async () => vi.advanceTimersByTimeAsync(15000));
    expect(fetch).toHaveBeenCalledTimes(1);
    const signal = fetch.mock.calls[0][1].signal;
    expect(signal?.aborted).toBe(false);
    await unmount();
    expect(signal?.aborted).toBe(true);
    await act(async () => vi.advanceTimersByTimeAsync(15000));
    expect(fetch).toHaveBeenCalledTimes(1);
  } finally {
    vi.useRealTimers();
  }
});

it("saves the selected online agent and an integer timeout without local model details", async () => {
  const ui = await keyboardHost();
  const fetch = vi.fn()
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json({ ...refiner, mode: "flock_agent" }));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryRefinerPanel locale="en" initialConfig={refiner} />);
  await ui.click("Flock agent");
  expect(ui.button("Test connection").hasAttribute("disabled")).toBe(true);
  await ui.change("Timeout (seconds)", "0");
  expect(ui.button("Save refiner").hasAttribute("disabled")).toBe(true);
  await ui.change("Timeout (seconds)", "12");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(JSON.parse(fetch.mock.calls[0][1].body)).toEqual({
    mode: "flock_agent", features: refiner.features, flock_agent: { peer_id: "B", timeout_secs: 12 },
  });
  expect(ui.button("Test connection").hasAttribute("disabled")).toBe(false);
});

it.each(["A", "missing"])("warns about saved peer %s even if another peer is online", peer_id => {
  const render = (id: string) => renderToStaticMarkup(<MemoryRefinerPanel locale="en" initialConfig={{
    ...refiner, mode: "flock_agent", flock_agent: { peer_id: id, timeout_secs: 10 },
  }} />);
  expect(render(peer_id)).toContain("Selected peer is offline or unavailable");
  expect(render("B")).not.toContain("Selected peer is offline or unavailable");
});

const http = { ...idle, provider: "http" as const, endpoint: "https://models.example/v1/embeddings" };

it("rejects non-positive, fractional and unsafe HTTP dimensions even on direct submit", async () => {
  const ui = await keyboardHost();
  const fetch = vi.fn(async (_url: string, _init: RequestInit) => Response.json({}, { status: 400 }));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: http, catalog }} />);
  for (const invalid of ["0", "-2", "1.5", "4097", "9007199254740992"]) {
    await ui.change("Dimensions", invalid);
    expect(ui.button("Save embeddings").hasAttribute("disabled")).toBe(true);
    await ui.fire(ui.nodes("form")[0], "submit");
  }
  expect(fetch).not.toHaveBeenCalled();
  for (const valid of ["", "768"]) {
    await ui.change("Dimensions", valid);
    expect(ui.button("Save embeddings").hasAttribute("disabled")).toBe(false);
    await ui.fire(ui.nodes("form")[0], "submit");
  }
  const bodies = fetch.mock.calls.map(([, init]) => JSON.parse(String(init.body)));
  expect(bodies[0]).not.toHaveProperty("dimensions");
  expect(bodies[1].dimensions).toBe(768);
});

it.each(["embedding", "refiner"] as const)("keeps the %s editor after a successful save and failed GET, retrying only the read", async panel => {
  const ui = await keyboardHost();
  const embedding = panel === "embedding";
  const config = { ...refiner, mode: "local_model" as const };
  const updated = embedding ? { ...http, model: "canonical" }
    : { ...config, local_model: { ...refiner.local_model!, model: "canonical" } };
  const writes: unknown[] = [];
  let reads = 0;
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (url.endsWith("/catalog")) return Response.json(catalog);
    if (init.method === "PUT") {
      writes.push(JSON.parse(String(init.body)));
      return new Response(null, { status: 204 });
    }
    return ++reads === 1 ? Response.json({}, { status: 503 }) : Response.json(updated);
  });
  await ui.render(embedding
    ? <MemoryEmbeddingPanel locale="en" initialData={{ status: http, catalog }} />
    : <MemoryRefinerPanel locale="en" initialConfig={config} />);
  await ui.change("Model", "edited");
  const clear = () => ui.nodes("label").find(n => n.textContent === "Clear saved key")!.children[0];
  clear().checked = true;
  await ui.fire(clear(), "click");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(ui.container.textContent).toContain("settings saved");
  expect(ui.container.textContent).toContain("HTTP 503");
  expect(ui.field("Model").value).toBe("edited");
  await ui.click("Retry");
  expect(writes).toHaveLength(1);
  expect(reads).toBe(2);
  expect(ui.container.textContent).not.toContain("HTTP 503");
  expect(ui.field("Model").value).toBe("canonical");
  expect(clear().checked).toBe(false);
  expect(ui.field("API key").value).toBe("");
  expect(ui.field("API key").hasAttribute("disabled")).toBe(false);
});

it.each(["Download", "Backfill history", "Backfill vault"] as const)(
  "follows a delayed %s start and stops after completion or the short idle window", async action => {
    vi.useFakeTimers();
    try {
      const ui = await keyboardHost();
      const active = action === "Download" ? { ...idle, download: status.download }
        : action === "Backfill history" ? { ...idle, history: status.history } : idle;
      const initial = action === "Download"
        ? { ...idle, download: { ...status.download!, state: "idle" as const } } : idle;
      let reads = 0;
      vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
        if (init.method === "POST") return new Response(null, { status: 204 });
        if (url.endsWith("/catalog")) return Response.json(catalog);
        reads++;
        return Response.json(reads === 1 ? initial : reads === 2 ? active : idle);
      });
      await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: idle, catalog }} />);
      await ui.click(action);
      expect(reads).toBe(1);
      if (action === "Backfill vault") expect(ui.container.textContent).toContain("Refresh to check");
      await act(async () => vi.advanceTimersByTimeAsync(3500));
      expect(reads).toBe(2);
      if (action === "Download") expect(ui.container.textContent).toContain("Downloading");
      if (action === "Backfill history") expect(ui.container.textContent).toContain("History running");
      await act(async () => vi.advanceTimersByTimeAsync(3500));
      expect(reads).toBe(3);
      await act(async () => vi.advanceTimersByTimeAsync(30000));
      expect(reads).toBe(3);
    } finally {
      vi.useRealTimers();
    }
  },
);

it.each(["ready", "failed"] as const)("stops waiting at terminal download state %s", async state => {
  vi.useFakeTimers();
  try {
    const ui = await keyboardHost();
    const fetch = vi.fn(async (url: string, init: RequestInit) => {
      if (init.method === "POST") return new Response(null, { status: 204 });
      return Response.json(url.endsWith("/catalog") ? catalog : { ...idle, download: { ...status.download, state } });
    });
    vi.stubGlobal("fetch", fetch);
    await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: idle, catalog }} />);
    await ui.click("Download");
    await act(async () => vi.advanceTimersByTimeAsync(15000));
    expect(fetch).toHaveBeenCalledTimes(3);
  } finally {
    vi.useRealTimers();
  }
});

it.each(["embedding", "refiner"])("retains the %s draft and key on failed writes and clears the key only after success", async panel => {
  const ui = await keyboardHost();
  const embedding = panel === "embedding";
  const config = { ...refiner, mode: "local_model" as const };
  const fetch = vi.fn()
    .mockResolvedValueOnce(Response.json({ error: "private detail" }, { status: 400 }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json(embedding ? http : config))
    .mockResolvedValueOnce(Response.json(catalog));
  vi.stubGlobal("fetch", fetch);
  await ui.render(embedding ? <MemoryEmbeddingPanel locale="en" initialData={{ status: http, catalog }} />
    : <MemoryRefinerPanel locale="en" initialConfig={config} />);
  await ui.change("Model", "org/model:v3");
  await ui.change("API key", "replacement-key");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(ui.container.textContent).toContain("HTTP 400");
  expect(ui.container.textContent).not.toContain("private detail");
  expect(ui.container.textContent).not.toContain("replacement-key");
  expect(ui.field("Model").value).toBe("org/model:v3");
  expect(ui.field("API key").value).toBe("replacement-key");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(fetch.mock.calls[1][1].body).toBe(fetch.mock.calls[0][1].body);
  expect(ui.field("API key").value).toBe("");
});

it.each(["embedding", "refiner"])("checks %s URL path and authority before direct submissions", async panel => {
  const ui = await keyboardHost();
  const fetch = vi.fn();
  vi.stubGlobal("fetch", fetch);
  const embedding = panel === "embedding";
  const path = embedding ? "/v1/embeddings" : "/v1/chat/completions";
  await ui.render(embedding ? <MemoryEmbeddingPanel locale="en" initialData={{ status: http, catalog }} />
    : <MemoryRefinerPanel locale="en" initialConfig={{ ...refiner, mode: "local_model" }} />);
  const submit = () => ui.button(embedding ? "Save embeddings" : "Save refiner");
  for (const url of ["https://example.com", "http://example.com" + path, "https://host:0" + path,
    "http://127.1" + path, "https://host" + path + "?q", "https://a@host" + path, "https://host/.." + path]) {
    await ui.change("Endpoint", url);
    expect(submit().hasAttribute("disabled")).toBe(true);
    await ui.fire(ui.nodes("form")[0], "submit");
  }
  expect(fetch).not.toHaveBeenCalled();
  for (const base of ["https://example.com", "http://[::1]:11434", "http://127.0.0.1"]) {
    await ui.change("Endpoint", base + path);
    expect(submit().hasAttribute("disabled")).toBe(false);
  }
});

it("switches all and selected history explicitly and keeps zero context distinct from disabled", async () => {
  const ui = await keyboardHost();
  const saved = { ...idle, query_prefix: "", passage_prefix: "custom ", minimum_cosine: 0, context_minimum_cosine: 0,
    history: { ...idle.history, workspaces_mode: "all" as const } };
  const fetch = vi.fn(async (_url: string, _init: RequestInit) => Response.json({}, { status: 400 }));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: saved, catalog }} />);
  const toggle = async (label: string, checked: boolean) => {
    const input = ui.nodes("label").find(n => n.textContent === label)!.children[0];
    input.checked = checked;
    await ui.fire(input, "click");
  };
  await toggle("All history workspaces", false);
  const paths = ui.nodes("textarea")[0];
  expect(paths.value).toBe("");
  paths.value = "relative";
  await ui.fire(paths, "input");
  expect(ui.button("Save embeddings").hasAttribute("disabled")).toBe(true);
  paths.value = "C:\\project\n/one";
  await ui.fire(paths, "input");
  await toggle("All history workspaces", true);
  await toggle("All history workspaces", false);
  expect(ui.nodes("textarea")[0].value).toBe("C:\\project\n/one");
  await ui.fire(ui.nodes("form")[0], "submit");
  const first = JSON.parse(String(fetch.mock.calls[0][1].body));
  expect(first).toMatchObject({ minimum_cosine: 0, context_minimum_cosine: 0,
    all_history_workspaces: false, history_workspaces: ["C:\\project", "/one"] });
  expect(first).not.toHaveProperty("query_prefix");
  expect(first).not.toHaveProperty("passage_prefix");
  await toggle("Enable semantic context retrieval", false);
  expect(ui.container.textContent).not.toContain("Context minimum cosine");
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(JSON.parse(String(fetch.mock.calls[1][1].body)).context_minimum_cosine).toBeNull();
});

it("discovers peers from Off without auto-selecting one and bounds saved timeouts", async () => {
  const ui = await keyboardHost();
  const fetch = vi.fn().mockResolvedValueOnce(Response.json(refiner.available_peers));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryRefinerPanel locale="en" initialConfig={{ ...refiner, available_peers: [],
    flock_agent: { peer_id: "", timeout_secs: 30 } }} />);
  await ui.click("Flock agent");
  expect(fetch).not.toHaveBeenCalled();
  await ui.click("Refresh peers");
  expect(ui.container.textContent).toContain("Select a peer");
  expect(ui.button("Save refiner").hasAttribute("disabled")).toBe(true);
  const select = ui.nodes("select")[0];
  select.value = "B";
  await ui.fire(select, "change");
  await ui.change("Timeout (seconds)", "121");
  expect(ui.button("Save refiner").hasAttribute("disabled")).toBe(true);
  await ui.change("Timeout (seconds)", "120");
  expect(ui.button("Save refiner").hasAttribute("disabled")).toBe(false);
});

it("submits only the selected text on request, shows a local fallback, and blocks use of unsaved settings", async () => {
  const ui = await keyboardHost();
  const fetch = vi.fn().mockResolvedValueOnce(Response.json({ refiner: {
    source: "deterministic", advisory_only: true, fallback_reason: "backend timed out",
    value: { summary: "Local summary", key_points: ["Excerpt"] },
  } }));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryRefinerPanel locale="en" initialConfig={{ ...refiner, mode: "local_model",
    features: { ...refiner.features, summarize: true } }} />);
  await ui.change("Text to summarize", "omit chosen omit");
  const field = ui.field("Text to summarize");
  Object.assign(field, { selectionStart: 5, selectionEnd: 11 });
  await ui.fire(field, "focusout");
  expect(fetch).not.toHaveBeenCalled();
  await ui.click("Summarize selection");
  expect(JSON.parse(fetch.mock.calls[0][1].body)).toEqual({ text: "chosen" });
  for (const label of ["Local extract", "backend timed out", "Local summary", "Excerpt"]) {
    expect(ui.container.textContent).toContain(label);
  }
  await ui.change("Text to summarize", "new text");
  expect(ui.container.textContent).not.toContain("Local summary");
  await ui.change("Model", "new model");
  expect(ui.button("Summarize text").hasAttribute("disabled")).toBe(true);
  expect(ui.button("Test connection").hasAttribute("disabled")).toBe(true);
});

it("supports keyboard mode switching and Escape restores focus after deletion confirmation", async () => {
  const ui = await keyboardHost();
  await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: idle, catalog }} />);
  expect((await ui.press(ui.button("Built-in ONNX"), "Enter", { repeat: true })).defaultPrevented).toBe(true);
  await ui.press(ui.button("Built-in ONNX"), "ArrowRight");
  expect(document.activeElement).toBe(ui.button("HTTP API"));
  expect((await ui.press(ui.field("Endpoint"), "Enter", { isComposing: true })).defaultPrevented).toBe(true);
  await ui.press(ui.button("HTTP API"), "ArrowLeft");
  await ui.click("Delete");
  expect(document.activeElement).toBe(ui.button("Cancel"));
  await ui.press(ui.button("Cancel"), "Escape");
  expect(ui.button("Confirm deletion")).toBeUndefined();
  expect(document.activeElement).toBe(ui.button("Delete"));
});
