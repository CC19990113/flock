import type { Page } from "@playwright/test";
import { expect, test, type Desktop } from "../../shared/desktop";
import { visit } from "../../shared/navigation";
import {
  button, graphPath, kinds, MemoryScenario, policyMarker, scopes,
  type ConsolidateRequest, type MaintenanceRequest, type MemoryVaultKind, type MemoryVaultSaveResponse,
  type MemoryVaultScope, type MemoryVaultSnapshot, type VaultDraft, type VaultOptions,
} from "../../shared/pr7Scenario";

function draft(scope: MemoryVaultScope = "global", kind: MemoryVaultKind = "project", title = "Build guide"): VaultDraft {
  return {
    scope, kind, title, content: "Use the local build directory", tags: ["desktop"],
    ...(scope === "workspace" ? { workspace: "demo" } : {}),
    ...(scope === "agent" ? { agent: "reviewer" } : {}),
  };
}

type Body = VaultDraft | ConsolidateRequest | MaintenanceRequest;

/**
 * HTTP contract coverage. Use same-origin browser fetch so page routes, ETag
 * headers, failed requests and serialized JSON are all exercised. Desktop UI
 * integration is asserted independently below when the Vault panel lands.
 */
async function request<T>(page: Page, path: string, method = "GET", body?: Body, match?: string) {
  const response = await page.evaluate(async args => {
    const headers = new Headers();
    if (args.body) headers.set("Content-Type", "application/json");
    if (args.match) headers.set("If-Match", '"' + args.match + '"');
    const res = await fetch(args.url, { method: args.method, headers, body: JSON.stringify(args.body) });
    return { status: res.status, etag: res.headers.get("ETag"), json: await res.json() as unknown };
  }, { url: graphPath + path, method, body, match });
  return { ...response, json: response.json as T };
}

async function contract(desktop: Desktop, options: VaultOptions = {}) {
  const { page } = desktop;
  const scenario = new MemoryScenario(desktop, "normal", { vault: options });
  await scenario.vault.install();
  // Establish the mock origin without requiring the app bundle or a live hub.
  await page.goto("http://flock.test" + graphPath + "/setup");
  const list = async (query = "") => {
    const res = await request<MemoryVaultSnapshot>(page, "/vault" + query);
    expect(res.status).toBe(200);
    expect(res.etag).toBe('"' + res.json.etag + '"');
    expect(Object.keys(res.json).sort()).toEqual([
      "notes", "total", "etag", "indexLines", "indexBytes", "staleness_days", "stale", "memory_md", "warnings",
    ].sort());
    return res.json;
  };
  const save = async (body: VaultDraft, match?: string) => {
    const res = await request<MemoryVaultSaveResponse>(page, "/vault", "POST", body, match);
    expect(res.status).toBe(200);
    expect(res.etag).toBe('"' + res.json.etag + '"');
    expect(Object.keys(res.json).sort()).toEqual(["note", "etag", "indexLines", "indexBytes", "memory_md", "warnings"].sort());
    return res.json;
  };
  return { list, save, scenario };
}

for (const scope of scopes) {
  for (const kind of kinds) {
    test("Vault create, filter, update and delete " + scope + " / " + kind, async ({ desktop, page }) => {
      const otherScope = scope === "global" ? "shared" : "global";
      const otherKind = kind === "user" ? "feedback" : "user";
      const { list, save, scenario } = await contract(desktop, {
        seed: [draft(scope, otherKind, "Other kind"), draft(otherScope, kind, "Other scope")],
      });
      const initial = await list();
      expect(initial.total).toBe(2);
      const input = draft(scope, kind);
      const created = await save(input);
      expect(created.note).toMatchObject({ ...input, stale: false, draft: false, staleness_days: 30 });
      expect(created.note.id).toBeTruthy();
      expect(created.etag).not.toBe(initial.etag);
      expect(created.memory_md).toContain(input.title);
      expect(created.indexLines).toBe(3);
      expect(created.indexBytes).toBe(Buffer.byteLength(created.memory_md));
      expect((await list("?scope=" + scope)).total).toBe(2);
      expect((await list("?kind=" + kind)).total).toBe(2);
      const query = "?scope=" + scope + "&kind=" + kind;
      expect(await list(query)).toMatchObject({ notes: [created.note], total: 1, etag: created.etag });
      const id = created.note.id;
      const updated = await save({ ...input, id, content: "Revised build steps" }, created.etag);
      expect(updated.note).toMatchObject({ id, content: "Revised build steps" });
      expect(updated.etag).not.toBe(created.etag);
      expect((await list(query)).notes).toEqual([updated.note]);
      const deleted = await request(page, "/vault/" + encodeURIComponent(id), "DELETE", undefined, updated.etag);
      expect(deleted).toMatchObject({ status: 200, json: { id, deleted: true } });
      expect(await list(query)).toMatchObject({ total: 0, notes: [] });
      expect((await list()).notes).toEqual(initial.notes);
      expect(scenario.exchanges.filter(x => x.method !== "GET").map(x => [x.operation, x.ifMatch]))
        .toEqual([["save", undefined], ["save", '"' + created.etag + '"'], ["delete", '"' + updated.etag + '"']]);
    });
  }
}

for (const rejectPolicy of [400, 422] as const) {
  test("policy rejection " + rejectPolicy + " leaves both index and note unchanged", async ({ desktop, page }) => {
    const { list } = await contract(desktop, { rejectPolicy, seed: [draft()] });
    const before = await list();
    const response = await request(page, "/vault", "POST", {
      ...draft(), id: before.notes[0].id, content: policyMarker,
    }, before.etag);
    expect(response).toMatchObject({ status: rejectPolicy, json: { error: "Vault policy rejected note" } });
    expect(await list()).toEqual(before);
  });
}

for (const conflict of [412, 409] as const) {
  test("stale If-Match " + conflict + " prevents lost updates until a fresh read", async ({ desktop, page }) => {
    const { list, save, scenario } = await contract(desktop, { conflict });
    const original = await save(draft());
    const edit = { ...draft(), id: original.note.id };
    const other = await save({ ...edit, content: "First editor" }, original.etag);
    const stale = await request(page, "/vault", "POST", { ...edit, content: "Second editor" }, original.etag);
    expect(stale.status).toBe(conflict);
    expect(scenario.exchanges.at(-1)).toMatchObject({ ifMatch: '"' + original.etag + '"', response: { status: conflict } });
    const latest = await list();
    expect(latest.notes).toEqual([other.note]);
    const merged = await save({ ...edit, content: "Combined edits" }, latest.etag);
    expect((await list()).notes).toEqual([merged.note]);
  });
}

test("MEMORY.md warns near 200 lines and rejects line 201 atomically", async ({ desktop, page }) => {
  const seed = Array.from({ length: 199 }, (_, i) => draft("global", "user", "Preference " + i));
  const { list, save } = await contract(desktop, { seed });
  const full = await save(draft());
  expect(full.indexLines).toBe(200);
  expect(full.memory_md.trim().split("\n")).toHaveLength(200);
  expect(full.warnings).toEqual([expect.stringContaining("80%")]);
  const before = await list();
  expect((await request(page, "/vault", "POST", draft())).status).toBe(413);
  expect(await list()).toEqual(before);
});

test("25,000 byte index uses UTF-8 bytes and warns before rejecting overflow", async ({ desktop, page }) => {
  const { list, save } = await contract(desktop);
  const initial = await save(draft());
  expect(initial.warnings).toEqual([]);
  const note = { ...draft(), id: initial.note.id };
  const remaining = 25_000 - initial.indexBytes;
  const title = note.title + "文".repeat(Math.floor(remaining / 3)) + ".".repeat(remaining % 3);
  const atLimit = await save({ ...note, title });
  expect(atLimit.indexBytes).toBe(25_000);
  expect(Buffer.byteLength(atLimit.memory_md)).toBe(25_000);
  expect(atLimit.warnings).toHaveLength(1);
  const overflow = await request(page, "/vault", "POST", { ...note, title: title + "." });
  expect(overflow.status).toBe(413);
  expect((await list()).etag).toBe(atLimit.etag);
});

test("staleness_days overrides do not persist and stale_only respects per-note age", async ({ desktop }) => {
  const { save, list, scenario } = await contract(desktop);
  const old = await save({ ...draft(), staleness_days: 7 });
  scenario.vault.advanceDays(7);
  expect((await list()).stale).toBe(false);
  scenario.vault.advanceDays(1);
  await save(draft("global", "reference", "New guide"));
  expect(await list("?stale_only=true")).toMatchObject({
    stale: true, staleness_days: 7, total: 1, notes: [{ id: old.note.id, stale: true }],
  });
  expect(await list("?staleness_days=10")).toMatchObject({ stale: false, staleness_days: 10, total: 2 });
  expect((await list()).stale).toBe(true);
});

test("Auto-Dream dry run previews merges without mutating tags, notes or revision", async ({ desktop, page }) => {
  const { list } = await contract(desktop, { seed: [
    { ...draft(), tags: ["old"] }, { ...draft(), content: "Current revision", tags: ["current"] },
    draft("shared"), draft("shared"), draft("global", "reference"), draft("global", "reference"),
  ] });
  const before = await list();
  const run = (dry_run: boolean) => request(page, "/vault/consolidate", "POST", { scope: "global", kind: "project", dry_run });
  expect(await run(true)).toMatchObject({
    status: 200, json: { dry_run: true, scanned: 2, duplicates: 1, merged: 1, removed: 1 },
  });
  expect(await list()).toEqual(before);
  expect(await run(false)).toMatchObject({ status: 200, json: { dry_run: false, merged: 1 } });
  const after = await list();
  expect(after.total).toBe(5);
  expect(after.etag).not.toBe(before.etag);
  expect((await list("?scope=global&kind=project")).notes).toMatchObject([
    { content: "Current revision", tags: ["current", "old"] },
  ]);
  expect((await list("?scope=shared")).total).toBe(2);
  expect((await list("?kind=reference")).total).toBe(2);
  expect(await run(false)).toMatchObject({ json: { merged: 0, removed: 0 } });
  expect(await list()).toEqual(after);
});

for (const [max, budget] of [[undefined, 1000], [5000, 1000], [80, 80]] as const) {
  test("context enforces the UTF-8 budget for " + (max ?? "default") + " and excludes drafts", async ({ desktop, page }) => {
    const { save } = await contract(desktop);
    const included = await save({ ...draft(), content: "中文构建笔记".repeat(300) });
    await save({ ...draft(), draft: true, content: "Unpublished notes" });
    await save(draft("agent"));
    const path = "/context" + (max == null ? "" : "?max_tokens=" + max);
    const result = await request<{ tokens: number; context: string; note_ids: string[]; truncated: boolean }>(page, path);
    expect(result.status).toBe(200);
    expect(result.json.note_ids).toEqual([included.note.id]);
    expect(result.json.context).toContain("中文构建笔记");
    expect(result.json.context).not.toContain("�");
    expect(result.json.truncated).toBe(true);
    expect(result.json.tokens).toBe(Buffer.byteLength(result.json.context));
    expect(result.json.tokens).toBeGreaterThanOrEqual(budget - 2);
    expect(result.json.tokens).toBeLessThanOrEqual(budget);
  });
}

for (const action of ["quick_check", "vacuum", "prune"] as const) {
  test("maintenance " + action + " keeps published notes and respects dry_run", async ({ desktop, page }) => {
    const { list, scenario } = await contract(desktop, { seed: [draft(), { ...draft(), draft: true }] });
    scenario.vault.advanceDays(40);
    const before = await list();
    for (const dry_run of [true, false]) {
      const body: MaintenanceRequest = action === "prune" ? { action, dry_run, days: 30, max_mb: 32 } : { action, dry_run };
      const result = await request(page, "/maintenance", "POST", body);
      expect(result).toMatchObject({ status: 200, json: { ok: true, ...body, warnings: [] } });
      expect(scenario.exchanges.at(-1)?.body).toEqual(body);
      const after = await list();
      if (!dry_run && action === "prune") expect(after.notes).toEqual(before.notes.filter(n => !n.draft));
      else expect(after).toEqual(before);
    }
  });
}

for (const failure of ["missing", "offline"] as const) {
  test("Vault " + failure + " blocks reads and writes without losing state", async ({ desktop, page }) => {
    const { list, scenario } = await contract(desktop, { seed: [draft()] });
    const before = await list();
    scenario.vault.options[failure] = true;
    const requests: [string, string, Body?][] = [
      ["/vault", "GET"], ["/context", "GET"], ["/vault/consolidate", "POST", { dry_run: false }],
      ["/maintenance", "POST", { action: "quick_check" }], ["/vault/" + before.notes[0].id, "DELETE"],
      ["/vault", "POST", draft()],
    ];
    for (const [path, method, body] of requests) {
      const result = request(page, path, method, body);
      if (failure === "missing") expect((await result).status).toBe(404);
      else await expect(result).rejects.toThrow(/Failed to fetch/);
      expect(scenario.exchanges.at(-1)?.response?.status).toBe(failure === "missing" ? 404 : 0);
    }
    scenario.vault.options[failure] = false;
    expect(await list()).toEqual(before);
  });
}

async function openVault(desktop: Desktop, options: VaultOptions) {
  const { page } = desktop;
  const scenario = new MemoryScenario(desktop, "normal", { vault: options });
  await scenario.vault.install();
  await desktop.open();
  await visit(page, "sessiongraph");
  const main = page.getByRole("main");
  // The panel can be embedded in the dashboard or reached by a workbench control.
  const panel = main.getByRole("region", { name: "Markdown Memory Vault" });
  const entry = main.getByRole("tab", { name: /vault/i }).or(main.getByRole("button", { name: /vault/i }));
  await expect(panel.or(entry).first()).toBeVisible();
  if (!await panel.isVisible()) await entry.click();
  await expect(panel).toBeVisible();
  await expect.poll(() => scenario.exchanges.filter(x => x.operation === "vault" && x.response).length).toBeGreaterThan(0);
  return { scenario, panel };
}

/** Wave-3 fail-first: require a mounted MemoryVaultPanel and real filter, edit and delete controls. */
test("Vault UI filters notes, edits with If-Match and deletes only after confirmation", async ({ desktop }) => {
  const note = draft("shared", "project", "Desktop handoff checklist");
  const { panel, scenario } = await openVault(desktop, { seed: [draft(), note] });
  await expect(panel.locator("button.gm-card .gm-card-title")).toHaveCount(2);
  await panel.getByRole("tablist", { name: "Scope" }).getByRole("tab", { name: "Shared" }).click();
  await panel.getByRole("tablist", { name: "Kind" }).getByRole("tab", { name: "Project" }).click();
  await expect(panel.locator("button.gm-card .gm-card-title")).toHaveText([note.title]);
  const read = scenario.exchanges.filter(x => x.operation === "vault").at(-1)!;
  expect(Object.fromEntries(new URL(read.url).searchParams)).toMatchObject({ scope: "shared", kind: "project" });
  const [stored] = (read.response!.json as MemoryVaultSnapshot).notes;
  await button(panel, "Edit").click();
  await panel.getByLabel("Markdown body").fill("Updated checklist");
  await button(panel, "Save").click();
  await expect(panel.getByText("Note saved", { exact: true })).toBeVisible();
  await expect(panel.getByText("Updated checklist", { exact: true })).toBeVisible();
  expect(scenario.exchanges.find(x => x.operation === "save")).toMatchObject({
    ifMatch: '"' + stored.etag + '"', body: { id: stored.id, content: "Updated checklist" }, response: { status: 200 },
  });
  await button(panel, "Delete").click();
  await expect(panel.getByRole("group", { name: "Confirm deletion" })).toBeVisible();
  expect(scenario.exchanges.filter(x => x.operation === "delete")).toHaveLength(0);
  await button(panel, "Confirm delete").click();
  await expect(panel.getByText("No notes match these filters")).toBeVisible();
  expect(scenario.exchanges.filter(x => x.operation === "delete")).toHaveLength(1);
});

/** Wave-3 fail-first: a rejected note must stay editable and never enter the index. */
test("Vault UI keeps a rejected draft and saves its correction", async ({ desktop }) => {
  const { panel, scenario } = await openVault(desktop, { rejectPolicy: 422 });
  await button(panel, "New note").click();
  await panel.getByLabel("Title", { exact: true }).fill("New checklist");
  const body = panel.getByLabel("Markdown body");
  await body.fill(policyMarker);
  await button(panel, "Save").click();
  await expect(panel.getByRole("alert")).toContainText("Write rejected");
  await expect(body).toHaveValue(policyMarker);
  await expect(panel.locator("button.gm-card")).toHaveCount(0);
  await body.fill("Use the checklist");
  await button(panel, "Save").click();
  await expect(panel.locator("button.gm-card .gm-card-title")).toHaveText(["New checklist"]);
  expect(scenario.exchanges.filter(x => x.operation === "save").map(x => x.response?.status)).toEqual([422, 200]);
});

for (const failure of ["missing", "offline"] as const) {
  /** Wave-3 fail-first: require the panel's read-only fallback and explicit reconnection. */
  test("Vault UI degrades gracefully when " + failure, async ({ desktop }) => {
    const { panel, scenario } = await openVault(desktop, { [failure]: true, seed: [draft()] });
    await expect(panel.getByRole("alert")).toContainText(failure === "missing"
      ? "Vault endpoint unavailable (404)" : "Offline or unable to reach the vault");
    await expect(panel.getByText("Recall cards (read-only)", { exact: true })).toBeVisible();
    await expect(button(panel, "New note")).toHaveCount(0);
    expect(scenario.exchanges.find(x => x.operation === "vault")?.response?.status).toBe(failure === "missing" ? 404 : 0);
    scenario.vault.options[failure] = false;
    await button(panel, "Retry connection").click();
    await expect(panel.locator("button.gm-card .gm-card-title")).toHaveText(["Build guide"]);
    await expect(button(panel, "New note")).toBeEnabled();
    expect(scenario.exchanges.filter(x => ["save", "delete", "maintenance", "consolidate"].includes(x.operation))).toEqual([]);
  });
}
