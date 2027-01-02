import { expect, test } from "../../shared/desktop";
import { button, sg } from "../../shared/pr7Scenario";
import { openMemorySettings } from "../../shared/memorySettings";

for (const width of [760, 1440]) {
  test("Vault search scopes history and opens the exact editable note at width " + width, async ({ desktop, page }) => {
    const workspace = "D:\\Users\\demo project\\a";
    const partition = "project-0123456789abcdef0123456789abcdef";
    const hit = { id: "build", scope: "workspace", workspace: partition, agent: null, title: "Build guide", type: "project" };
    const other = { ...hit, workspace: "project-other", title: "Another guide", content: "Unrelated project", etag: "other" };
    const note = { ...hit, content: "Scoped instructions", etag: "right" };
    const searches: Record<string, string>[] = [];
    const reads: Record<string, string>[] = [];
    desktop.http.set("GET /api/v1/sessiongraph/vault", url => {
      reads.push(Object.fromEntries(url.searchParams));
      return { json: { notes: [other, note], total: 2, etag: "snapshot", indexLines: 3, indexBytes: 55, warnings: [] } };
    });
    desktop.http.set("GET /api/v1/sessiongraph/vault-search", url => {
      searches.push(Object.fromEntries(url.searchParams));
      return { json: {
        kind: "vault", notes: [{ ...hit, score_breakdown: { lexical_rank: 1, semantic_score: 0.89, rrf_score: 0.032 } }],
        total: 1, truncated: false,
        retrieval: { mode: "hybrid", provider: "onnx", model_id: "multilingual-e5-small" },
        history: { cards: [{
          source: "codex", sessionId: "previous-build", digest: "Compiler setup", score: 0.02,
          matchSignals: { bm25Rank: 3, vecScore: null }, workspace, chunkIdx: 0,
        }], total: 1, truncated: false, retrieval: "default" },
      } };
    });
    await openMemorySettings(desktop, width);
    await button(page, "Memory vault").click();
    const panel = page.getByRole("region", { name: "Markdown Memory Vault" });
    const search = panel.getByRole("search");
    const input = search.getByLabel("Search published notes");
    const history = search.getByLabel("Include workspace history");
    await expect(history).toBeDisabled();
    await input.fill("编译 + build");
    await search.getByLabel("Search workspace").fill(workspace);
    await search.getByLabel("Search agent").fill("reviewer");
    await history.check();
    await input.press("Enter");
    await expect(search).toContainText("Compiler setup");
    expect(searches).toEqual([{ query: "编译 + build", workspace, agent: "reviewer", history: "true", limit: "10" }]);
    await expect(search).toContainText("Lexical #1 · Semantic 0.89 · RRF 0.032");
    await expect(search).toContainText("Lexical #3 · RRF 0.02");
    await expect(search).toContainText("hybrid");
    await expect(search).toContainText("default");
    expect(await panel.evaluate(element => element.scrollWidth <= element.clientWidth + 1)).toBe(true);
    await search.getByRole("button", { name: /Open note/ }).click();
    await expect(panel).toContainText("Scoped instructions");
    await expect(panel).not.toContainText("Unrelated project");
    expect(reads.at(-1)).toEqual({ id: "build", scope: "workspace", workspace: partition });
    await button(panel, "Edit").click();
    await expect(panel.getByLabel("Markdown body")).toHaveValue("Scoped instructions");
    await expect(input).toBeDisabled();
    await button(panel, "Discard draft").click();
    await button(panel, "Back to filtered list").click();
    await expect(panel.getByRole("tablist", { name: "Scope" })).toBeVisible();
    await search.getByLabel("Search workspace").fill("other");
    await expect(history).not.toBeChecked();
    await expect(search).not.toContainText("Compiler setup");
  });
}

test("the single-pane layout exposes model settings and keeps drafts when returning to results", async ({ desktop, page }) => {
  desktop.http.set("GET /api/v1/memory/refiner/config", () => ({ json: {
    mode: "off", features: { summarize: false, learn: false, conflicts: false, consolidate: false },
  } }));
  await openMemorySettings(desktop, 760);
  const overview = button(page, "Overview and model settings");
  const summary = page.getByText(sg.refinerSectionTitle, { exact: true });
  await expect(summary).toBeHidden();
  await overview.press("Enter");
  await expect(page.getByText(sg.embeddingSectionTitle, { exact: true })).toBeVisible();
  await summary.click();
  const text = page.getByLabel("Text to summarize");
  await text.fill("Draft");
  await expect(text).toBeInViewport();
  const panel = page.getByRole("region", { name: "Memory refiner" });
  expect(await panel.evaluate(el => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
  await button(page, "Back to memories").click();
  await expect(text).toBeHidden();
  await overview.click();
  await expect(text).toHaveValue("Draft");
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(button(page, "Back to memories")).toBeHidden();
  await expect(text).toBeVisible();
});

test("pausing a model clears the old ranking and preserves search input without resending it", async ({ desktop, page }) => {
  const counts = { total: 1, embedded: 1, pending: 0, running: false };
  const status = {
    configured: true, enabled: true, provider: "hash", model: "hash", dimensions: 384,
    has_api_key: false, ready: true, degraded: false, minimum_cosine: 0.5, context_minimum_cosine: null, background: false,
    vault: counts, history: { ...counts, enabled: false, workspaces_mode: "selected", workspaces: [] },
  };
  const queries: string[] = [];
  desktop.http.set("GET /api/v1/memory/embedding/catalog", () => ({ json: { models: [], mirrors: [] } }));
  desktop.http.set("GET /api/v1/memory/embedding/status", () => ({ json: status }));
  desktop.http.set("PUT /api/v1/memory/embedding/config", (_, body) => {
    status.ready = status.enabled = JSON.parse(body!).enabled;
    return { json: status };
  });
  desktop.http.set("GET /api/v1/sessiongraph/vault", () => ({ json: { notes: [], total: 0 } }));
  desktop.http.set("GET /api/v1/sessiongraph/vault-search", url => {
    queries.push(url.search);
    return { json: {
      kind: "vault", notes: [], total: 0, truncated: false,
      retrieval: { mode: status.enabled ? "hybrid" : "lexical_fallback", provider: "hash", model_id: "hash" },
    } };
  });
  await openMemorySettings(desktop);
  await button(page, "Memory vault").click();
  const search = page.getByRole("search", { name: "Search published notes" });
  const input = search.getByLabel("Search published notes");
  await input.fill("private query");
  await input.press("Enter");
  await expect(search).toContainText("hybrid");
  await button(page, "Memory vault").click();
  await page.getByText(sg.embeddingSectionTitle, { exact: true }).click();
  const settings = page.getByRole("region", { name: "Embeddings" });
  await settings.getByLabel("Enable embeddings").click();
  await expect(settings.getByLabel("Enable embeddings")).not.toBeChecked();
  await expect(settings).toContainText("Paused");
  await button(page, "Memory vault").click();
  await expect(input).toHaveValue("private query");
  await expect(search).not.toContainText("hybrid");
  expect(queries).toHaveLength(1);
  await input.press("Enter");
  await expect(search).toContainText("lexical_fallback");
  expect(queries).toHaveLength(2);
});

test("embeddings save explicit scope and follow vault backfill through completion", async ({ desktop, page }) => {
  const counts = { total: 4, embedded: 2, pending: 2, running: false };
  const status = {
    provider: "hash", model: "hash", dimensions: 512, has_api_key: false, ready: true, degraded: false,
    minimum_cosine: 0.25, context_minimum_cosine: null as number | null, background: false, vault: counts,
    history: { ...counts, enabled: false, workspaces_mode: "selected", workspaces: [] },
  };
  const writes: unknown[] = [];
  let running = false;
  desktop.http.set("GET /api/v1/memory/embedding/catalog", () => ({ json: { models: [], mirrors: [] } }));
  desktop.http.set("GET /api/v1/memory/embedding/status", () => {
    if (!running) return { json: status };
    running = false;
    status.vault = { total: 4, embedded: 4, pending: 0, running: false };
    return { json: { ...status, vault: { ...counts, running: true } } };
  });
  desktop.http.set("PUT /api/v1/memory/embedding/config", (_, body) => {
    const update = JSON.parse(body!);
    writes.push(update);
    status.context_minimum_cosine = update.context_minimum_cosine;
    status.history = { ...status.history, enabled: true, workspaces: update.history_workspaces };
    return { json: status };
  });
  desktop.http.set("POST /api/v1/memory/embedding/backfill", (_, body) => {
    writes.push(JSON.parse(body!));
    running = true;
    return { json: { queued: true } };
  });
  await openMemorySettings(desktop);
  await page.getByText(sg.embeddingSectionTitle, { exact: true }).click();
  const panel = page.getByRole("region", { name: "Embeddings" });
  await expect(button(panel, "Backfill history")).toBeDisabled();
  await panel.getByLabel("Enable semantic context retrieval").check();
  const threshold = panel.getByRole("slider", { name: "Context minimum cosine" });
  await threshold.press("Home");
  await expect(button(panel, "Save embeddings")).toBeDisabled();
  await threshold.press("End");
  await panel.getByRole("textbox", { name: /History workspaces/ }).fill("/demo\n/demo");
  await button(panel, "Save embeddings").click();
  await expect(panel).toContainText("Embedding settings saved");
  expect(writes[0]).toMatchObject({ context_minimum_cosine: 1, history_workspaces: ["/demo"], all_history_workspaces: false });
  await button(panel, "Backfill vault").click();
  await expect(panel).toContainText("Vault running");
  await expect(panel.getByRole("progressbar", { name: "Vault" })).toHaveAttribute("aria-valuenow", "4", { timeout: 8000 });
  expect(writes[1]).toEqual({ target: "vault" });
  expect(await panel.evaluate(el => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
});

test("refiner sends only the selected text, reports fallback and never writes a vault note", async ({ desktop, page }) => {
  const requests: unknown[] = [];
  desktop.http.set("GET /api/v1/memory/refiner/config", () => ({ json: {
    mode: "local_model", features: { summarize: true, learn: false, conflicts: false, consolidate: false },
    local_model: { endpoint: "http://localhost:11434/v1/chat/completions", model: "example", timeout_secs: 45, has_api_key: false },
  } }));
  desktop.http.set("POST /api/v1/memory/refiner/summarize", (_, body) => {
    requests.push(JSON.parse(body!));
    return { json: { refiner: { source: "deterministic", advisory_only: true, fallback_reason: "backend timed out",
      value: { summary: "Selected passage", key_points: ["Preview only"] } } } };
  });
  await openMemorySettings(desktop);
  await page.getByText(sg.refinerSectionTitle, { exact: true }).click();
  const panel = page.getByRole("region", { name: "Memory refiner" });
  await expect(panel.getByLabel("Timeout (seconds)")).toHaveValue("45");
  const text = panel.getByLabel("Text to summarize");
  await text.fill("Private. Selected passage");
  await text.press("End");
  await text.press("Control+Shift+ArrowLeft");
  await text.press("Control+Shift+ArrowLeft");
  expect(requests).toHaveLength(0);
  await button(panel, "Summarize selection").click();
  await expect(panel).toContainText("Local extract");
  await expect(panel).toContainText("backend timed out");
  expect(requests).toEqual([{ text: "Selected passage" }]);
  expect(desktop.requests.some(key => key.startsWith("POST /api/v1/memory/vault"))).toBe(false);
  expect(await panel.evaluate(el => el.scrollWidth <= el.clientWidth + 1)).toBe(true);
});
