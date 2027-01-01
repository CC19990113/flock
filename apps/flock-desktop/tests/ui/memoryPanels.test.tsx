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
  local_model: { endpoint: "http://localhost:9000", model: "tiny", has_api_key: true, api_key_hint: "placeholder-hint" },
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
  expect(ui.container.textContent).toContain("agent reached");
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
    local_model: { endpoint: "http://localhost:9000", model: "tiny", clear_api_key: true },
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
  ...status, download: undefined, history: { ...status.history, running: false },
};

it("maps ONNX edits to download and config fields, confirms deletion and targets backfill", async () => {
  const ui = await keyboardHost();
  const writes: { url: string; body?: unknown }[] = [];
  vi.stubGlobal("fetch", async (url: string, init: RequestInit) => {
    if (init.method === "GET") return Response.json(url.endsWith("/catalog") ? catalog : idle);
    writes.push({ url, body: init.body ? JSON.parse(String(init.body)) : undefined });
    return new Response(null, { status: 204 });
  });
  await ui.render(<MemoryEmbeddingPanel locale="en" />);
  const mirror = ui.nodes("select")[0];
  mirror.value = "custom";
  await ui.fire(mirror, "change");
  await ui.change("Mirror URL", "https://custom.example");
  await ui.change("Local model directory (optional)", "/local models");
  await ui.click("Download");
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
    query_prefix: model.query_prefix, passage_prefix: model.passage_prefix, local_model_dir: "/local models",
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
  await ui.change("Endpoint", "https://models.example");
  await ui.change("Model", "text");
  const all = ui.nodes("label").find(n => n.textContent === "All history workspaces")!.children[0];
  all.checked = true;
  await ui.fire(all, "click");
  expect(ui.nodes("textarea")).toHaveLength(0);
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(JSON.parse(fetch.mock.calls[4][1].body)).toEqual({
    provider: "http", model: "text", endpoint: "https://models.example", minimum_cosine: 0,
    context_minimum_cosine: 0.76, background: false, all_history_workspaces: true,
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
    endpoint: refiner.local_model!.endpoint, model: "updated",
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

const http = { ...idle, provider: "http" as const, endpoint: "https://models.example" };

it("rejects non-positive, fractional and unsafe HTTP dimensions even on direct submit", async () => {
  const ui = await keyboardHost();
  const fetch = vi.fn(async (_url: string, _init: RequestInit) => Response.json({}, { status: 400 }));
  vi.stubGlobal("fetch", fetch);
  await ui.render(<MemoryEmbeddingPanel locale="en" initialData={{ status: http, catalog }} />);
  for (const invalid of ["0", "-2", "1.5", "9007199254740992"]) {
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
