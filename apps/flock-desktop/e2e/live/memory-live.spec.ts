import { readFile, readdir, stat } from "node:fs/promises";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { Locator, Page } from "@playwright/test";
import type {
  MemoryVaultSaveResponse, MemoryVaultSnapshot,
  SessionGraphEventResponse, SessionGraphRecallResponse, SessionGraphSearchResponse,
  SessionGraphSessionResponse, SessionGraphStatusResponse, SessionGraphTimelineResponse,
  SessionGraphTouchedResponse,
} from "../../src/types";
import { expect, graph, test } from "./hub";
import { filename, keyword, rawMarker, sessionId, title, transcriptPath } from "./transcript";

type QueryResult = SessionGraphTimelineResponse | SessionGraphSearchResponse | SessionGraphRecallResponse
  | SessionGraphTouchedResponse | SessionGraphSessionResponse | SessionGraphEventResponse;

async function query<Op extends QueryResult["operation"]>(
  page: Page, operation: Op, trigger: () => Promise<void>, fields: object = {},
): Promise<Extract<QueryResult, { operation: Op }>> {
  const [response] = await Promise.all([
    page.waitForResponse(r => new URL(r.url()).pathname === graph + "/query" &&
      r.request().postDataJSON().operation === operation && !r.request().postDataJSON().has_errors),
    trigger(),
  ]);
  expect(response.request().postDataJSON()).toMatchObject({ operation, ...fields });
  expect(response.status()).toBe(200);
  const data = await response.json();
  expect(data.operation).toBe(operation);
  return data;
}

const input = (page: Page) => page.locator(".gm-search-input");
const button = (parent: Page | Locator, name: string) => parent.getByRole("button", { name, exact: true });
const mode = (page: Page, name: string) => button(page.locator(".gm-mode-seg"), name);

async function openMemory(page: Page) {
  const nav = page.locator("aside, .topbar-nav").getByRole("button", { name: /memory|session ?graph/i });
  const [status, timeline] = await Promise.all([
    page.waitForResponse(r => r.url().endsWith(graph + "/status?node=local")),
    query(page, "timeline", () => nav.click(), { node: "local" }),
  ]);
  expect(status.status()).toBe(200);
  expect(timeline.sessions).toMatchObject([{ sessionId, source: "claude", title }]);
  await expect(page.locator(".gm-recent-card")).toContainText(title);
  return await status.json() as SessionGraphStatusResponse;
}

test("SQLite v7, live badge, recall, search, filters, touched files and timeline", async ({ page, hub }) => {
  const db = new DatabaseSync(join(hub.home, "sessiongraph.db"), { readOnly: true });
  try {
    expect(db.prepare("SELECT value FROM meta WHERE key = 'schema_version'").get()).toMatchObject({ value: "7" });
    expect(db.prepare("SELECT id, source, turns FROM session").all()).toMatchObject([
      { id: sessionId, source: "claude", turns: 15 },
    ]);
  } finally {
    db.close();
  }
  const status = await openMemory(page);
  expect(status).toMatchObject({ schemaVersion: 7, indexed: true, sessions: 1 });
  await expect(page.locator(".gm-engine-pill")).toHaveText(`v${status.schemaVersion}`);

  await input(page).fill("inventory");
  const recall = await query(page, "recall", () => input(page).press("Enter"), { query: "inventory" });
  expect(recall.cards).toContainEqual(expect.objectContaining({ sessionId }));
  await expect(page.locator(".gm-recall-card").first()).toContainText(title);

  await input(page).fill(keyword);
  const search = await query(page, "search", () => mode(page, "Exact").click(), { query: keyword });
  expect(search.hits).toMatchObject([{ sessionId, kind: "user" }]);
  await expect(page.locator(".gm-hit-card mark")).toHaveText(keyword);
  const assistant = button(page.locator(".gm-filter-strip"), "Assistant");
  const filtered = await query(page, "search", () => assistant.click(), { query: keyword, kinds: ["assistant"] });
  expect(filtered.hits).toEqual([]);
  await expect(page.locator(".gm-feed-pane .gm-empty-inline")).toContainText(keyword);
  await expect(page.locator(".gm-hit-card")).toHaveCount(0);
  await query(page, "search", () => page.locator(".gm-reset-btn").click(), { query: keyword });
  await expect(page.locator(".gm-hit-card")).toContainText(keyword);

  await input(page).fill(filename);
  const touched = await query(page, "touched", () => mode(page, "File Trail").click(), { query: filename });
  expect(touched.files).toMatchObject([{ path: expect.stringContaining(filename), sessionIds: [sessionId] }]);
  await expect(page.locator(".gm-file-trail-card")).toContainText(filename);
  await query(page, "touched", () => page.locator(".gm-search-clear").click());
  await query(page, "timeline", () => mode(page, "Recall").click());
  await expect(page.locator(".gm-recent-card")).toContainText(title);
});

test("Inspector prepends and appends real windows and expands the original tool event", async ({ page, hub }) => {
  // The wide layout automatically opens the first match. Select it explicitly here.
  await page.setViewportSize({ width: 1000, height: 900 });
  await openMemory(page);
  await input(page).fill(keyword);
  const { hits } = await query(page, "search", () => mode(page, "Exact").click(), { query: keyword });
  expect(hits).toMatchObject([{ sessionId }]);
  const initial = await query(page, "session", () => page.locator(".gm-hit-card").click(), {
    around_seq: hits[0].seq, session_id: sessionId, fold_tools: true, max_chars: 12_000,
  });
  expect(initial.session.sessionId).toBe(sessionId);
  expect(initial.prevSeq).toEqual(expect.any(Number));
  expect(initial.nextSeq).toEqual(expect.any(Number));
  expect(initial.truncated).toBe(true);
  await page.setViewportSize({ width: 1540, height: 960 });
  const pane = page.locator(".gm-inspector-pane");
  const seq = pane.locator(".gm-msg-seq");
  const numbers = (window: SessionGraphSessionResponse) => window.entries.map(entry => "#" + entry.seq);
  await expect(seq).toHaveText(numbers(initial));
  await expect(pane.locator(".gm-msg.anchored")).toContainText(keyword);

  const earlier = await query(page, "session", () => pane.locator(".gm-inspector-top-pager button").click(), {
    session_id: sessionId, before_seq: initial.entries[0].seq, max_chars: initial.budgetChars,
  });
  expect(earlier.entries.at(-1)?.seq).toBe(initial.prevSeq);
  await expect(seq).toHaveText([...numbers(earlier), ...numbers(initial)]);
  const later = await query(page, "session", () => pane.locator(".gm-inspector-footer button").click(), {
    session_id: sessionId, start_seq: initial.nextSeq, end_seq: initial.window.boundedEndSeq,
    max_chars: initial.budgetChars,
  });
  expect(later.entries[0]?.seq).toBe(initial.nextSeq);
  await expect(seq).toHaveText([...numbers(earlier), ...numbers(initial), ...numbers(later)]);

  const tool = initial.entries.find(entry => entry.kind === "tool" && entry.folded);
  expect(tool?.eventSeq).toEqual(expect.any(Number));
  const { event } = await query(page, "event", () => pane.locator(".gm-expand-btn").click(), {
    session_id: sessionId, seq: tool!.eventSeq,
  });
  const lines = (await readFile(transcriptPath(hub.home), "utf8")).split("\n");
  expect(event.seq).toBe(tool!.eventSeq);
  expect(event.record).toEqual(JSON.parse(lines[event.seq - 1]));
  await expect(pane.locator(".gm-raw-pre")).toContainText(rawMarker);

  const large = await query(page, "session", () => button(pane, "200K").click(), {
    session_id: sessionId, max_chars: 200_000,
  });
  expect(large.budgetChars).toBe(200_000);
  await expect(seq).toHaveText(numbers(large));
});

const vault = graph + "/vault";
const note = { scope: "global", type: "project", title: "Library checklist", content: "Review **shelf labels**" };

async function openVault(page: Page) {
  await openMemory(page);
  await page.locator(".gm-command-deck").getByRole("button", { name: /vault/i }).click();
  const panel = page.getByRole("region", { name: "Markdown Memory Vault" });
  await expect(button(panel, "New note")).toBeEnabled();
  return panel;
}

async function vaultAction(
  page: Page, method: string, suffix: string, trigger: Locator, status = 200,
) {
  const [response] = await Promise.all([
    page.waitForResponse(r => r.request().method() === method && new URL(r.url()).pathname === vault + suffix),
    trigger.click(),
  ]);
  expect(response.status()).toBe(status);
  return response;
}

async function diskSnapshot(memory: string) {
  const paths = ["", ...await readdir(memory, { recursive: true })].sort();
  return Promise.all(paths.map(async name => {
    const path = join(memory, name);
    const info = await stat(path, { bigint: true });
    return { name, time: info.mtimeNs, bytes: info.isFile() ? await readFile(path) : null };
  }));
}

test("Vault filters, rejects a stale edit, recovers the draft and deletes the Markdown file", async ({ page, hub }) => {
  const panel = await openVault(page);
  const memory = join(hub.home, "memory");
  const index = () => readFile(join(memory, "MEMORY.md"), "utf8");
  const list = () => hub.request<MemoryVaultSnapshot>(vault);
  const cards = panel.locator("button.gm-card .gm-card-title");
  const body = panel.getByLabel("Markdown body");
  const save = button(panel, "Save");
  await button(panel, "New note").click();
  await panel.getByLabel("Title", { exact: true }).fill(note.title);
  await panel.getByRole("combobox", { name: "Kind", exact: true }).selectOption(note.type);
  await body.fill(note.content);
  const create = await vaultAction(page, "POST", "", save);
  expect(create.request().headers()["if-match"]).toBeUndefined();
  const saved: MemoryVaultSaveResponse = await create.json();
  expect(saved.note).toMatchObject({ ...note, id: expect.any(String), etag: expect.any(String) });
  expect(create.headers().etag).toBe(`"${saved.etag}"`);
  const id = saved.note.id!;
  expect(id).toMatch(/^[0-9a-f-]+$/);
  const path = join(memory, "global", "project", id + ".md");
  await expect(cards).toHaveText([note.title]);
  expect(await readFile(path, "utf8")).toContain(note.content);
  expect(await index()).toBe(saved.memory_md);
  expect(saved.memory_md).toContain(`global/project/${id}.md`);
  expect(await list()).toMatchObject({ total: 1, notes: [saved.note], etag: saved.etag });

  const tab = (name: string) => panel.getByRole("tab", { name, exact: true });
  await tab("Shared").click();
  await expect(panel.getByText("No notes match these filters")).toBeVisible();
  await tab("Global").click();
  await expect(cards).toHaveText([note.title]);
  await tab("Feedback").click();
  await expect(panel.getByText("No notes match these filters")).toBeVisible();
  const filtered = await vaultAction(page, "GET", "", tab("Project"));
  expect(Object.fromEntries(new URL(filtered.url()).searchParams)).toEqual({ scope: "global", kind: "project" });
  expect(await filtered.json()).toMatchObject({ total: 1, notes: [saved.note] });
  await expect(cards).toHaveText([note.title]);

  await button(panel, "Edit").click();
  const draft = "Check labels and record missing books";
  await body.fill(draft);
  const oldTag = `"${saved.note.etag}"`;
  const other = await hub.request<MemoryVaultSaveResponse>(vault, {
    ...note, id, content: "Review the new arrivals",
  }, oldTag);
  expect(other.note.etag).not.toBe(saved.note.etag);
  expect(await readFile(path, "utf8")).toContain(other.note.content!);
  const beforeConflict = await diskSnapshot(memory);
  const stale = await vaultAction(page, "POST", "", save, 412);
  expect(stale.request().headers()["if-match"]).toBe(oldTag);
  await expect(panel.getByRole("alert")).toContainText("Version conflict");
  await expect(body).toHaveValue(draft);
  expect(await diskSnapshot(memory)).toEqual(beforeConflict);
  expect((await list()).notes).toEqual([other.note]);

  await button(panel, "Reload latest version").click();
  await expect(panel.getByText(other.note.content!, { exact: true })).toBeVisible();
  await button(panel, "Keep draft and continue editing").click();
  await expect(body).toHaveValue(draft);
  const edit = await vaultAction(page, "POST", "", save);
  expect(edit.request().headers()["if-match"]).toBe(`"${other.note.etag}"`);
  const updated: MemoryVaultSaveResponse = await edit.json();
  expect(updated.note).toMatchObject({ id, content: draft });
  expect(updated.note.etag).not.toBe(other.note.etag);
  await expect(panel.getByText(draft, { exact: true })).toBeVisible();
  expect(await readFile(path, "utf8")).toContain(draft);
  expect((await list()).notes).toEqual([updated.note]);

  await button(panel, "Delete").click();
  await expect(panel.getByRole("group", { name: "Confirm deletion" })).toBeVisible();
  expect(await readFile(path, "utf8")).toContain(draft);
  const deleted = await vaultAction(page, "DELETE", "/" + id, button(panel, "Confirm delete"));
  expect(deleted.request().headers()["if-match"]).toBe(`"${updated.note.etag}"`);
  expect(await deleted.json()).toMatchObject({ id, deleted: true });
  await expect(panel.getByText("No notes match these filters")).toBeVisible();
  await expect(stat(path)).rejects.toMatchObject({ code: "ENOENT" });
  expect(await index()).not.toContain(id);
  expect(await readFile(join(memory, "global", "MEMORY.md"), "utf8")).not.toContain(id);
  expect(await list()).toMatchObject({ total: 0, notes: [] });
});

test("Vault preview plans a real merge without changing files or timestamps", async ({ page, hub }) => {
  await hub.request(vault, note);
  await hub.request(vault, { ...note, content: "Revised checklist", tags: ["revised"] });
  const panel = await openVault(page);
  await expect(panel.locator("button.gm-card")).toHaveCount(2);
  await expect(panel.getByLabel("Dry run")).toBeChecked();
  const memory = join(hub.home, "memory");
  const snapshot = await hub.request<MemoryVaultSnapshot>(vault);
  const before = await diskSnapshot(memory);
  const preview = await vaultAction(page, "POST", "/consolidate", button(panel, "Preview consolidation"));
  expect(preview.request().postDataJSON()).toMatchObject({ dry_run: true });
  expect(await preview.json()).toMatchObject({
    dry_run: true, scanned: 2, duplicates: 1, merged: 1, removed: 1, etag: snapshot.etag,
  });
  await expect(panel.getByText("Preview only · No changes written")).toBeVisible();
  expect(await diskSnapshot(memory)).toEqual(before);
  expect(await hub.request(vault)).toEqual(snapshot);
});
