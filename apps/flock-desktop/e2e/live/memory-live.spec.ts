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
import { expect, graph, indexTranscript, test } from "./hub";
import { pane as inspectorPane, rows, sg, visitMemorySettings } from "../shared/pr7Scenario";
import { filename, keyword, rawMarker, sessionId, title, transcriptPath } from "./transcript";

test.use({ startMemory: true });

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
const mode = (page: Page, name: string) => button(page.locator(".gm-command-deck"), name);

const statusPath = graph + "/status?node=local";

async function openMemory(page: Page) {
  const [status, timeline] = await Promise.all([
    page.waitForResponse(r => r.url().endsWith(statusPath)),
    query(page, "timeline", () => visitMemorySettings(page), { node: "local" }),
  ]);
  expect(status.status()).toBe(200);
  expect(status.request().method()).toBe("GET");
  expect(timeline.sessions).toMatchObject([{ sessionId, source: "claude", title }]);
  await expect(page.locator(".gm-recent-card")).toBeVisible();
  await expect(page.locator(".gm-recent-card")).toContainText(title);
  return await status.json() as SessionGraphStatusResponse;
}

test.describe("First sync", () => {
  test.use({ startIndexed: false });

  test("the open workbench gains its v7 badge when the real index finishes", async ({ page, hub }) => {
    const wizard = page.getByRole("dialog");
    await expect(wizard).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(wizard).toHaveCount(0);
    const [before] = await Promise.all([
      page.waitForResponse(r => r.url().endsWith(statusPath)),
      visitMemorySettings(page),
    ]);
    expect(before.status()).toBe(200);
    expect(await before.json()).toMatchObject({ indexed: false, sessions: 0 });
    await expect(button(page.locator(".gm-feed-pane"), sg.notIndexedCta)).toBeVisible();
    const badge = page.locator(".gm-engine-pill");
    await expect(badge).toHaveCount(0);

    // Observe the live status refresh without navigating or reloading.
    const [after] = await Promise.all([
      page.waitForResponse(async r => r.url().endsWith(statusPath) && r.ok() && (await r.json()).indexed),
      indexTranscript(hub),
    ]);
    const status: SessionGraphStatusResponse = await after.json();
    expect(status).toMatchObject({ indexed: true, schemaVersion: 7, sessions: 1 });
    await expect(badge).toBeVisible();
    await expect(badge).toHaveText(`v${status.schemaVersion}`);
    await expect(page.locator(".gm-recent-card")).toBeVisible();
  });
});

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
  expect(status.indexPath).toBe(join(hub.home, "sessiongraph.db"));
  await expect(page.locator(".gm-engine-pill")).toBeVisible();
  await expect(page.locator(".gm-engine-pill")).toHaveText(`v${status.schemaVersion}`);

  await input(page).fill("inventory");
  const recall = await query(page, "recall", () => input(page).press("Enter"), { query: "inventory" });
  expect(recall.cards).toContainEqual(expect.objectContaining({ sessionId }));
  await expect(page.locator(".gm-recall-card").first()).toBeVisible();
  await expect(page.locator(".gm-recall-card").first()).toContainText(title);

  await input(page).fill(keyword);
  const search = await query(page, "search", () => mode(page, "Exact").click(), { query: keyword });
  expect(search.hits).toMatchObject([{ sessionId, kind: "user" }]);
  await expect(page.locator(".gm-hit-card mark")).toBeVisible();
  await expect(page.locator(".gm-hit-card mark")).toHaveText(keyword);
  const assistant = button(page.locator(".gm-command-deck"), "Assistant");
  const filtered = await query(page, "search", () => assistant.click(), { query: keyword, kinds: ["assistant"] });
  expect(filtered.hits).toEqual([]);
  await expect(page.locator(".gm-feed-pane")).toBeVisible();
  await expect(page.locator(".gm-feed-pane")).toContainText(keyword);
  await expect(page.locator(".gm-hit-card")).toHaveCount(0);
  await query(page, "search", () => button(page.locator(".gm-command-deck"), sg.clearFiltersBtn).click(), { query: keyword });
  await expect(page.locator(".gm-hit-card")).toContainText(keyword);

  await input(page).fill(filename);
  const touched = await query(page, "touched", () => mode(page, "File Trail").click(), { query: filename });
  expect(touched.files).toMatchObject([{ path: expect.stringContaining(filename), sessionIds: [sessionId] }]);
  const file = rows(page, "touched");
  await expect(file).toBeVisible();
  await expect(file).toContainText(filename);
  const missing = "unlisted.ts";
  await input(page).fill(missing);
  const empty = await query(page, "touched", () => input(page).press("Enter"), { query: missing });
  expect(empty.files).toEqual([]);
  await expect(file).toHaveCount(0);
  await expect(page.locator(".gm-feed-pane")).toContainText(sg.touchedEmpty);
  await query(page, "touched", () => button(page, "Clear query").click());
  await expect(file).toBeVisible();
  await query(page, "timeline", () => mode(page, "Recall").click());
  await expect(page.locator(".gm-recent-card")).toBeVisible();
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
  const pane = inspectorPane(page);
  const seq = pane.locator(".gm-msg").getByText(/^#\d+$/);
  const numbers = (window: SessionGraphSessionResponse) => window.entries.map(entry => "#" + entry.seq);
  await expect(seq).toHaveText(numbers(initial));
  await expect(pane.locator(".gm-msg.anchored")).toContainText(keyword);

  const earlier = await query(page, "session", () => pane.locator(".gm-inspector-top-pager button").click(), {
    session_id: sessionId, before_seq: initial.entries[0].seq, max_chars: initial.budgetChars,
  });
  expect(initial.prevSeq).toBe(initial.entries[0].seq);
  expect(earlier.entries.at(-1)?.seq).toBe(initial.entries[0].seq - 1);
  await expect(seq).toHaveText([...numbers(earlier), ...numbers(initial)]);
  const later = await query(page, "session", () => pane.locator(".gm-inspector-footer button").click(), {
    session_id: sessionId, start_seq: initial.nextSeq, end_seq: initial.window.boundedEndSeq,
    max_chars: initial.budgetChars,
  });
  expect(later.entries[0]?.seq).toBe(initial.nextSeq);
  await expect(seq).toHaveText([...numbers(earlier), ...numbers(initial), ...numbers(later)]);

  // Every JSONL record in this fixture has exactly one entry, plus the title at seq 0.
  const merged = [...earlier.entries, ...initial.entries, ...later.entries];
  expect(later.nextSeq).toBeNull();
  expect(merged.at(-1)?.seq).toBe(initial.window.boundedEndSeq);
  expect(merged.map(entry => entry.seq)).toEqual(merged.map((_, i) => i));

  const tool = initial.entries.find(entry => entry.kind === "tool" && entry.folded);
  expect(tool?.eventSeq).toEqual(expect.any(Number));
  await expect(pane.locator(".gm-raw-pre")).toHaveCount(0);
  const { event } = await query(page, "event", () => button(pane, sg.expandToolBtn).click(), {
    session_id: sessionId, seq: tool!.eventSeq,
  });
  const lines = (await readFile(transcriptPath(hub.home), "utf8")).split("\n");
  expect(event.seq).toBe(tool!.eventSeq);
  expect(event.record).toEqual(JSON.parse(lines[event.seq - 1]));
  await expect(pane.locator(".gm-raw-pre")).toBeVisible();
  await expect(pane.locator(".gm-raw-pre")).toContainText(rawMarker);

  const large = await query(page, "session", () => button(pane, "200K").click(), {
    session_id: sessionId, max_chars: 200_000,
  });
  expect(large.budgetChars).toBe(200_000);
  expect(large.truncated).toBe(false);
  expect(numbers(large)).toEqual([...numbers(initial), ...numbers(later)]);
  await expect(seq).toHaveText(numbers(large));
});

const vault = graph + "/vault";
const filterTab = (panel: Locator, name: string) => panel.getByRole("tab", { name, exact: true });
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
  const cards = panel.locator("button[aria-pressed][id*=\"note\"] > span:first-child");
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

  const shared = await vaultAction(page, "GET", "", filterTab(panel, "Shared"));
  expect(await shared.json()).toMatchObject({ total: 0, notes: [] });
  await expect(panel.getByText("No notes match these filters")).toBeVisible();
  await filterTab(panel, "Global").click();
  await expect(cards).toHaveText([note.title]);
  const feedback = await vaultAction(page, "GET", "", filterTab(panel, "Feedback"));
  expect(await feedback.json()).toMatchObject({ total: 0, notes: [] });
  await expect(panel.getByText("No notes match these filters")).toBeVisible();
  const filtered = await vaultAction(page, "GET", "", filterTab(panel, "Project"));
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
  expect(stale.request().postDataJSON()).toMatchObject({ id, content: draft });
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
  expect(edit.headers().etag).toBe(`"${updated.etag}"`);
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
  const first = await hub.request<MemoryVaultSaveResponse>(vault, note);
  const second = await hub.request<MemoryVaultSaveResponse>(vault, {
    ...note, content: "Revised checklist", tags: ["revised"],
  });
  // Each control matches one filter so ignoring either changes the result.
  await hub.request(vault, { ...note, scope: "shared", title: "Shared list" });
  await hub.request(vault, { ...note, type: "feedback", title: "Review comments" });
  const panel = await openVault(page);
  const cards = panel.locator("button[aria-pressed][id*=\"note\"] > span:first-child");
  await expect(cards).toHaveCount(4);
  await filterTab(panel, "Global").click();
  await expect(cards).toHaveCount(3);
  const filtered = await vaultAction(page, "GET", "", filterTab(panel, "Project"));
  expect(await filtered.json()).toMatchObject({
    total: 2, notes: expect.arrayContaining([first.note, second.note]),
  });
  await expect(cards).toHaveText([note.title, note.title]);
  await panel.getByLabel("Use current filters").check();
  await expect(panel.getByLabel("Dry run")).toBeChecked();
  const memory = join(hub.home, "memory");
  const snapshot = await hub.request<MemoryVaultSnapshot>(vault);
  const before = await diskSnapshot(memory);
  const preview = await vaultAction(page, "POST", "/consolidate", button(panel, "Preview consolidation"));
  expect(preview.request().postDataJSON()).toEqual({ dry_run: true, scope: "global", kind: "project" });
  const report = await preview.json();
  expect(report).toMatchObject({
    dry_run: true, scanned: 2, duplicates: 1, merged: 1, removed: 0, stale_removed: 0, snapshot_etag: snapshot.etag,
  });
  expect(report.etag).toMatch(/^sha256:[a-f0-9]{64}$/);
  expect(report.etag).not.toBe(snapshot.etag);
  // The public API separates proposed paths from actual deletions.
  expect(report.would_remove).toHaveLength(1);
  expect([first, second].map(({ note }) => join("global", "project", note.id + ".md")))
    .toContain(report.would_remove[0]);
  await expect(panel.getByText("Preview only · No changes written")).toBeVisible();
  await expect(panel.getByText(/Scanned 2.*Duplicates 1.*Merged 1.*Removed 0/)).toBeVisible();
  expect(await diskSnapshot(memory)).toEqual(before);
  expect(await hub.request(vault)).toEqual(snapshot);
});
