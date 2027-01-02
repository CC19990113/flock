// Set FLOCK_MEMORY_TEST_BIN to the built flock-memory binary. Optional
// FLOCK_MEMORY_TEST_E5_DIR enables the same run with a verified local E5 model.
// FLOCK_MEMORY_TEST_HISTORY_FIXTURE points to the retrieval_fixture example.
import { execFileSync, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { expect, test } from "../shared/desktop";
import { openMemorySettings } from "../shared/memorySettings";
import { button, sg } from "../shared/pr7Scenario";

const binary = process.env.FLOCK_MEMORY_TEST_BIN;
const e5 = process.env.FLOCK_MEMORY_TEST_E5_DIR;
const fixture = process.env.FLOCK_MEMORY_TEST_HISTORY_FIXTURE;
const workspace = "/eval/one/api";
const vault = "/api/v1/sessiongraph/vault";
const embeddings = "/api/v1/memory/embedding/";

function startSidecar(executable: string, home: string, token: string) {
  const { SystemRoot, WINDIR, PATHEXT } = process.env;
  const child = spawn(resolve(executable), ["serve", "--port", "0", "--flock-home", home], {
    cwd: home, windowsHide: true,
    env: { SystemRoot, WINDIR, PATHEXT, TEMP: home, TMP: home, TMPDIR: home, FLOCK_MODULE_TOKEN: token },
  });
  // "close" fires even when spawning fails. A missing binary should surface
  // immediately and must not leave teardown waiting for a nonexistent "exit".
  const closed = new Promise<number | null>(done => child.once("close", done));
  child.stderr.resume();
  const lines = createInterface({ input: child.stdout });
  const firstLine = new Promise<string>((done, reject) => {
    child.once("error", reject);
    lines.once("line", done);
    void closed.then(code => reject(new Error("Memory exited before ready (code " + code + ")")));
    const timer = setTimeout(() => reject(new Error("Memory did not announce a port within 45s")), 45_000);
    lines.once("close", () => clearTimeout(timer));
  });
  const origin = firstLine.finally(() => lines.close()).then(line => {
    const ready = JSON.parse(line);
    expect(ready.type).toBe("ready");
    expect(Number.isInteger(ready.port) && ready.port > 0 && ready.port <= 65535).toBe(true);
    return "http://127.0.0.1:" + ready.port;
  });
  async function stop() {
    child.stdin.end();
    const timer = setTimeout(() => child.kill(), 5_000);
    try {
      return await closed;
    } finally {
      clearTimeout(timer);
    }
  }
  return { origin, stop };
}

test("sidecar backfills existing notes and returns real search scores to the desktop", async ({ desktop, page }) => {
  test.skip(!binary, "Provide a built FLOCK_MEMORY_TEST_BIN to exercise the native Memory service.");
  test.setTimeout(180_000);
  const root = await mkdtemp(join(tmpdir(), "flock-memory-browser-"));
  const home = fixture ? join(root, "home") : root;
  const token = randomUUID();
  const term = "Database backups";
  const body = "Back up the local database every Sunday and keep four weekly copies.";
  let sidecar: ReturnType<typeof startSidecar> | undefined;
  try {
    if (fixture) {
      const { SystemRoot, WINDIR, PATHEXT } = process.env;
      execFileSync(resolve(fixture), [home], {
        input: JSON.stringify([["weekly-archive", body]]),
        cwd: root, windowsHide: true, timeout: 30_000,
        env: { SystemRoot, WINDIR, PATHEXT, TEMP: root, TMP: root, TMPDIR: root },
      });
    }
    sidecar = startSidecar(binary!, home, token);
    let origin = await sidecar.origin;
    const headers = { "Content-Type": "application/json", Authorization: "Bearer " + token };
    const seeded = await fetch(origin + vault, {
      method: "POST", headers, redirect: "error",
      body: JSON.stringify({ id: "backups", scope: "global", type: "project", title: term, content: body }),
      signal: AbortSignal.timeout(45_000),
    });
    expect(seeded.ok).toBe(true);
    await seeded.json();

    // Only route selected requests to this child. All other parts of the desktop
    // keep their fixture transports, including agents, rooms and WebSockets.
    const paths = new Set([vault, vault + "-search", ...["status", "catalog", "config", "backfill"].map(p => embeddings + p)]);
    await page.route("http://flock.test/api/v1/**", async route => {
      const request = route.request();
      const url = new URL(request.url());
      if (!paths.has(url.pathname)) return route.fallback();
      const match = request.headers()["if-match"];
      const res = await fetch(origin + url.pathname + url.search, {
        method: request.method(), body: request.postData(), redirect: "error",
        headers: { ...headers, ...(match ? { "If-Match": match } : {}) },
        signal: AbortSignal.timeout(45_000),
      });
      await route.fulfill({ status: res.status, body: await res.text(), contentType: "application/json" });
    });
    await openMemorySettings(desktop);
    const settings = page.getByRole("region", { name: "Embeddings" });
    await page.getByText(sg.embeddingSectionTitle, { exact: true }).click();
    await expect(settings).toContainText("Not configured");
    await expect(button(settings, "Backfill vault")).toBeDisabled();
    const meter = settings.getByRole("progressbar", { name: "Vault" });
    const historyMeter = settings.getByRole("progressbar", { name: "History" });

    for (const provider of e5 ? ["hash", "onnx"] : ["hash"]) {
      if (provider === "onnx") {
        await button(settings, "Built-in ONNX").click();
        await settings.getByLabel("Local model directory (optional)").fill(resolve(e5!));
        await expect(settings.getByLabel("Chinese–English calibration")).toBeChecked();
        await expect(settings.getByRole("slider", { name: "Minimum cosine", exact: true })).toHaveValue("0.36");
      }
      if (fixture) await settings.getByLabel("History workspaces (one per line)").fill(workspace);
      await button(settings, "Save embeddings").click();
      await expect(settings).toContainText("Embedding settings saved", { timeout: 45_000 });
      await expect(settings).toContainText(provider + " · ", { timeout: 45_000 });
      await expect(settings).toContainText("Ready");
      await expect(meter).toHaveAttribute("aria-valuenow", "0");
      if (fixture) await expect(historyMeter).toHaveAttribute("aria-valuetext", "0 / 1");
      await button(settings, fixture ? "Backfill all" : "Backfill vault").click();
      await expect(meter).toHaveAttribute("aria-valuenow", "1", { timeout: 30_000 });
      if (fixture) await expect(historyMeter).toHaveAttribute("aria-valuetext", "1 / 1", { timeout: 30_000 });
      await button(page, "Memory vault").click();
      const panel = page.getByRole("region", { name: "Markdown Memory Vault" });
      const search = panel.getByRole("search");
      await search.getByLabel("Search published notes").fill(term);
      await button(search, "Search").click();
      await expect(search).toContainText(provider + " · ");
      await expect(search).toContainText("hybrid");
      await expect(search).toContainText("Semantic ");
      await search.getByRole("button", { name: /Open note/ }).click();
      await button(panel, "Edit").click();
      await expect(panel.getByLabel("Markdown body")).toHaveValue(body);
      await button(panel, "Discard draft").click();
      await button(panel, "Back to filtered list").click();
      await button(search, "Clear search").click();
      await button(page, "Memory vault").click();
      const enabled = settings.getByLabel("Enable embeddings");
      await enabled.click();
      await expect(enabled).not.toBeChecked();
      await expect(settings).toContainText("Paused");
      await expect(meter).toHaveAttribute("aria-valuenow", "1");
      await expect(meter).toHaveAttribute("aria-valuetext", "1 / 1");
      await expect(button(settings, "Backfill vault")).toBeDisabled();
      if (fixture) {
        await expect(historyMeter).toHaveAttribute("aria-valuetext", "1 / 1");
        await expect(button(settings, "Backfill history")).toBeDisabled();
      }
      await button(page, "Memory vault").click();
      await search.getByLabel("Search published notes").fill(term);
      await button(search, "Search").click();
      await expect(search).toContainText("lexical_fallback");
      await expect(search).not.toContainText("Semantic ");
      if (fixture) {
        await search.getByLabel("Search workspace").fill(workspace);
        await search.getByLabel("Include workspace history").check();
        await search.getByLabel("Search published notes").fill(body);
        await button(search, "Search").click();
        await expect(search).toContainText(/History \(read-only\).*default/);
        await expect(search.getByRole("article")).toContainText("weekly-archive");
      }
      await button(search, "Clear search").click();
      await button(page, "Memory vault").click();
      await enabled.click();
      await expect(enabled).toBeChecked({ timeout: 45_000 });
      await expect(settings).toContainText("Ready");
      await expect(meter).toHaveAttribute("aria-valuenow", "1");
      await expect(settings).toContainText(provider + " · ");

      // Cold start from the same on-disk settings and index with no backfill.
      // E5 must return the English note for a query with no shared keywords.
      expect(await sidecar.stop()).toBe(0);
      sidecar = startSidecar(binary!, home, token);
      origin = await sidecar.origin;
      await button(page, "Memory vault").click();
      await search.getByLabel("Search published notes").fill(provider === "onnx" ? "数据库备份每周哪天做" : term);
      await button(search, "Search").click();
      await expect(search).toContainText("hybrid", { timeout: 45_000 });
      await expect(search).toContainText(provider + " · ");
      const hit = search.getByRole("button", { name: /Open note/ });
      await expect(hit).toContainText(term);
      await expect(hit).toContainText("Semantic ");
      if (provider === "onnx") await expect(hit).not.toContainText("Lexical #");
      if (fixture) {
        const path = search.getByLabel("Search workspace");
        const include = search.getByLabel("Include workspace history");
        await path.fill(workspace);
        await include.check();
        if (provider === "hash") await search.getByLabel("Search published notes").fill(body);
        await button(search, "Search").click();
        await expect(search).toContainText(/History \(read-only\).*hybrid/);
        const card = search.getByRole("article");
        await expect(card).toContainText("weekly-archive");
        await expect(card).toContainText(body);
        await expect(card).toContainText("Semantic ");
        await path.fill("/eval/two/api");
        await expect(include).not.toBeChecked();
        await include.check();
        await button(search, "Search").click();
        await expect(search).toContainText(/History \(read-only\).*0.*default/);
        await expect(card).toHaveCount(0);
        await expect(hit).toContainText(term);
      }
      await button(search, "Clear search").click();
      await button(page, "Memory vault").click();
    }
  } finally {
    try {
      await sidecar?.stop();
    } finally {
      await rm(root, { recursive: true, force: true, maxRetries: 3 });
    }
  }
});
