import { act } from "react";
import { keyboardHost, unmount } from "../../shared/keyboardHost";
import { describe, expect, it, vi } from "vitest";
import {
  MemoryVaultPanel,
  type MemoryVaultPanelProps,
  type MemoryVaultNote,
  type MemoryVaultSnapshot,
} from "../../../../src/components/memory/MemoryVaultPanel";

const url = "/api/v1/sessiongraph/vault";
const sample: MemoryVaultNote = {
  id: "reading list", scope: "global", type: "reference", title: "Reading list",
  content: "sample note content", tags: ["books"], etag: "first", staleness_days: 30, draft: true,
};
function snapshot(fields: Partial<MemoryVaultSnapshot> = {}): MemoryVaultSnapshot {
  return {
    notes: [sample], total: fields.notes?.length ?? 1, etag: "initial",
    indexLines: 40, indexBytes: 2500, memory_md: "# Index", warnings: [],
    stale: false, staleness_days: 30, ...fields,
  };
}

type Client = NonNullable<MemoryVaultPanelProps["client"]>;
function mockClient(data = snapshot()) {
  return vi.fn<Client>(async () => Response.json(data));
}

async function mount(client = mockClient(), props: MemoryVaultPanelProps = {}) {
  const { container, render, nodes, role, button, field, fire, click, change, press } = await keyboardHost();
  await render(<MemoryVaultPanel client={client} {...props} />);
  const submit = () => fire(nodes("form")[0], "submit");
  const tab = (list: number, text: string) => role("tablist")[list].children.find(n => n.textContent === text)!;
  const select = (list: number, text: string) => fire(tab(list, text), "click");
  return { client, press, nodes, role, button, field, fire, click, change, submit, tab, select,
    text: () => container.textContent };
}

describe("Memory vault", () => {
  it("rejects cross-workspace comparisons and discards a stale replacement", async () => {
    const ui = await mount();
    await ui.click("Learn from history");
    await ui.change("Indexed workspace", "/dev/repo");
    await ui.change("Vault workspace", "repo");
    const plan = (workspace: string) => ({
      etag: "before", scanned: 1, truncated: false, warnings: [], published: null,
      related: { database: [{ workspace, id: "old", title: "DB", content: "Use SQLite", type: "project",
        scope: "workspace", draft: false, stale: false, etag: "prior", source_refs: [] }] },
      candidates: [{ id: "new", type: "project", content: "We decided to use MySQL", topic: "database",
        startup: "full", evidence: [{ source: "codex", session_id: "new", seq: 2 }] }],
    });
    ui.client.mockResolvedValueOnce(Response.json(plan("else")));
    await ui.click("Preview suggestions");
    expect(ui.text()).not.toContain("Use SQLite");
    expect(ui.text()).not.toContain("Keep existing and publish");
    ui.client.mockResolvedValueOnce(Response.json(plan("repo")));
    await ui.click("Preview suggestions");
    await ui.click("Select old");
    await ui.click("Review replacement (1)");
    ui.client.mockResolvedValueOnce(Response.json({ error: "changed" }, { status: 412 }));
    await ui.click("Confirm replacement");
    expect(ui.text()).toContain("Preview again");
    expect(ui.text()).not.toContain("Confirm replacement");
    ui.client.mockResolvedValueOnce(Response.json(plan("repo")));
    await ui.click("Preview suggestions");
    expect(ui.text()).toContain("Select old");
    ui.client.mockResolvedValueOnce(Response.json({ ...plan("repo"), candidates: [], published: "new" }));
    await ui.click("Keep existing and publish");
    expect(JSON.parse(String(ui.client.mock.calls[5][1].body))).toEqual({
      action: "approve", source_workspace: "/dev/repo", workspace: "repo", id: "new",
    });
  });

  it("reviews evidence, resets selection and only replaces explicitly confirmed rules", async () => {
    const ui = await mount();
    await ui.click("Learn from history");
    await ui.change("Indexed workspace", "/dev/repo");
    await ui.change("Vault workspace", "repo");
    const plan = {
      etag: "before", scanned: 2, truncated: false, warnings: [], published: null,
      related: { package_manager: ["npm", "yarn"].map(id => ({
        id, type: "project", title: "Manager", content: "Use " + id, etag: id + "-revision",
        workspace: "repo", scope: "workspace", draft: false, stale: id === "yarn", source_refs: ["dsh:previous#7"],
      })) },
      candidates: ["pnpm", "bun"].map(id => ({
        id, content: "Always use " + id, topic: "package_manager", type: "feedback", startup: "full",
        evidence: [{ source: "codex", session_id: "new", seq: 2 }],
      })),
    };
    ui.client.mockResolvedValueOnce(Response.json(plan));
    await ui.click("Preview suggestions");
    expect(ui.text()).toContain("Use npm");
    expect(ui.text()).toContain("dsh:previous#7");
    expect(ui.text()).toContain("Stale");
    expect(ui.text()).toContain("Keep existing and publish");
    await ui.click("Select npm");
    await ui.click("Review replacement (1)");
    expect(ui.text()).toContain("Confirm replacement");
    await ui.click("Next suggestion");
    expect(ui.text()).not.toContain("Confirm replacement");
    await ui.click("Select yarn");
    await ui.click("Review replacement (1)");
    expect(ui.client).toHaveBeenCalledTimes(2);
    ui.client.mockResolvedValueOnce(Response.json({ ...plan, candidates: [], related: {}, published: "bun", replaced: ["yarn"] }));
    await ui.click("Confirm replacement");
    const init = ui.client.mock.calls[2][1];
    expect(new Headers(init.headers).get("If-Match")).toEqual('"before"');
    expect(JSON.parse(String(init.body))).toEqual({
      action: "replace", source_workspace: "/dev/repo", workspace: "repo", id: "bun", replace_ids: ["yarn"],
    });
    expect(ui.client.mock.calls[3][0]).toBe(url);
    expect(ui.text()).toContain("Archived 1");
    expect(ui.text()).not.toContain("Use yarn");
  });

  it("pages local archives and binds restore to the selected version of a reused ID", async () => {
    const ui = await mount();
    const archived = Array.from({ length: 11 }, (_, i) => ({
      id: "choice", workspace: "repo", scope: "workspace", type: "project",
      title: "Storage", content: "Decision " + (100 + i), draft: false,
      updated_at: 1700000000000 - i, etag: "sha256:revision-" + (100 + i),
    }));
    const plan = { etag: "both", warnings: [], conflicts: [], archived };
    await ui.click("Review conflicts and archives");
    await ui.change("Workspace to review", "repo");
    ui.client.mockResolvedValueOnce(Response.json(plan));
    await ui.click("Compare revisions");
    expect(ui.text()).not.toContain("Decision 110");
    await ui.click("Restore choice · revision-100");
    await ui.click("Next archive page");
    expect(ui.text()).not.toContain("Confirm restore");
    expect(ui.text()).not.toContain("Decision 100");
    expect(ui.text()).toContain("Decision 110");
    expect(ui.client).toHaveBeenCalledTimes(2);
    await ui.click("Restore choice · revision-110");
    ui.client.mockResolvedValueOnce(Response.json({ ...plan, etag: "restored", archived: archived.slice(0, 10) }));
    await ui.click("Confirm restore");
    const init = ui.client.mock.calls[2][1];
    expect(new Headers(init.headers).get("If-Match")).toBe('"both"');
    expect(JSON.parse(String(init.body))).toEqual({
      workspace: "repo", action: "restore", revision: "sha256:revision-110",
    });
    expect(ui.text()).toContain("Decision 100");
    expect(ui.text()).not.toContain("Decision 110");
  });

  it("keeps the original report when optional advice is invalid or unavailable", async () => {
    const ui = await mount();
    const note = (id: string) => ({ id, workspace: "repo", scope: "workspace", type: "project",
      title: "Database", content: "Store in " + id, draft: false, etag: id });
    const plan = { etag: "v", warnings: [], conflicts: [[note("SQLite"), note("Postgres")]], archived: [] };
    const draft = { source: "local_model", advisory_only: true, fallback_reason: null,
      value: { explanation: "Invalid advice", recommendation: "Hide me", keep_ids: ["unknown"] } };
    await ui.click("Review conflicts and archives");
    await ui.change("Workspace to review", "repo");
    for (const refiner of [draft, { ...draft, value: { keep_ids: null } },
      { ...draft, advisory_only: false, value: { ...draft.value, keep_ids: [] } },
      { ...draft, source: "deterministic", fallback_reason: "backend timed out" }]) {
      ui.client.mockResolvedValueOnce(Response.json({ ...plan, refiner }));
      await ui.click("Compare revisions");
      expect(ui.text()).not.toContain("Invalid advice");
      expect(ui.text()).toContain("Store in SQLite");
    }
    expect(ui.text()).toContain("Original report only · backend timed out");
    await ui.change("Workspace to review", "other");
    expect(ui.text()).not.toContain("backend timed out");
  });

  it("compares workspace revisions and requires confirmation before archiving or restoring", async () => {
    const ui = await mount();
    const note = (id: string) => ({ id, workspace: "repo", scope: "workspace", type: "project",
      title: "Storage", content: "use " + id, draft: false, etag: id + "-revision" });
    const plan = { etag: "preview", warnings: [], conflicts: [[note("SQLite"), note("files")]], archived: [] };
    const suggestion = { advisory_only: true, source: "flock_agent", fallback_reason: null,
      value: { explanation: "Two storage choices", recommendation: "Keep database", keep_ids: ["SQLite"] } };
    await ui.click("Review conflicts and archives");
    await ui.change("Workspace to review", "repo");
    ui.client.mockResolvedValueOnce(Response.json({ ...plan, refiner: suggestion }));
    await ui.click("Compare revisions");
    expect(ui.text()).toContain("Two storage choices");
    expect(ui.text()).toContain("Suggested to keep SQLite");
    expect(ui.client.mock.calls[1][0]).toBe("/api/v1/sessiongraph/conflicts");
    expect(ui.text()).toContain("use SQLite");
    expect(ui.text()).toContain("use files");
    await ui.click("Archive files");
    expect(ui.client).toHaveBeenCalledTimes(2);
    ui.client.mockResolvedValueOnce(Response.json({ ...plan, etag: "next", conflicts: [], archived: [note("files")] }));
    await ui.click("Confirm archive");
    const init = ui.client.mock.calls[2][1];
    expect(new Headers(init.headers).get("If-Match")).toBe('"preview"');
    expect(JSON.parse(String(init.body))).toEqual({ workspace: "repo", action: "archive", id: "files" });
    expect(ui.text()).not.toContain("Two storage choices");
    await ui.click("Restore files");
    ui.client.mockResolvedValueOnce(Response.json({error:"changed"}, { status: 412 }));
    await ui.click("Confirm restore");
    const last = ui.client.mock.calls.at(-1)![1];
    expect(new Headers(last.headers).get("If-Match")).toBe('"next"');
    expect(JSON.parse(String(last.body))).toEqual({ workspace: "repo", action: "restore", revision: "files-revision" });
    expect(ui.text()).not.toContain("use files");
    expect(ui.text()).toContain("Compare again");
  });

  it("compares startup policies at the reviewed byte budget and clears stale forecasts", async () => {
    const ui = await mount();
    await ui.click("Learn from history");
    await ui.change("Indexed workspace", "/dev/repo");
    await ui.change("Vault workspace", "repo");
    const label = "Startup budget (UTF-8 bytes)";
    await ui.change(label, "128");
    const plan = {
      etag: "review", scanned: 1, truncated: false, warnings: [], published: null,
      candidates: [{ id: "choice", type: "project", content: "We decided to use SQLite",
        startup: "omitted", adaptive_startup: "full",
        evidence: [{ source: "chatgpt", session_id: "one", seq: 2 }] }],
    };
    ui.client.mockResolvedValueOnce(Response.json(plan));
    await ui.click("Preview suggestions");
    expect(JSON.parse(String(ui.client.mock.calls[1][1].body)).max_tokens).toBe(128);
    expect(ui.text()).toContain("No space for this note");
    expect(ui.text()).toContain("Adaptive · Full note");
    await ui.change(label, "256");
    expect(ui.text()).not.toContain("We decided to use SQLite");
    ui.client.mockResolvedValueOnce(Response.json(plan));
    await ui.click("Preview suggestions");
    ui.client.mockResolvedValueOnce(Response.json({ ...plan, candidates: [], published: "choice" }));
    await ui.click("Publish to repo");
    expect(JSON.parse(String(ui.client.mock.calls[3][1].body))).toMatchObject({ max_tokens: 256, action: "approve" });
  });

  it("lets reviewers skip an item without dismissing it and invalidates stale previews", async () => {
    const client = mockClient();
    const ui = await mount(client);
    await ui.click("Learn from history");
    await ui.change("Indexed workspace", "/a");
    await ui.change("Vault workspace", "a");
    const plan = {
      etag: "before", scanned: 2, truncated: false, warnings: [], published: null,
      candidates: ["first", "second"].map(id => ({
        id, content: id + " suggestion", type: "feedback", startup: "omitted",
        evidence: [{ source: "dsh", session_id: id, seq: 2 }],
      })),
    };
    client.mockResolvedValueOnce(Response.json(plan));
    await ui.click("Preview suggestions");
    expect(ui.text()).toContain("No space for this note");
    await ui.click("Next suggestion");
    expect(ui.text()).toContain("second suggestion");
    expect(client).toHaveBeenCalledTimes(2);
    client.mockResolvedValueOnce(Response.json({ error: "review changed" }, { status: 412 }));
    await ui.click("Dismiss suggestion");
    expect(JSON.parse(String(client.mock.calls[2][1].body))).toMatchObject({ id: "second", action: "dismiss" });
    expect(ui.text()).toContain("Preview again");
    expect(ui.text()).not.toContain("second suggestion");
    client.mockResolvedValueOnce(Response.json(plan));
    await ui.click("Preview suggestions");
    await ui.change("Vault workspace", "b");
    expect(ui.text()).not.toContain("first suggestion");
    expect(ui.text()).not.toContain("second suggestion");
  });

  it("learns only from a reviewed workspace preview and refreshes after publishing", async () => {
    const client = mockClient();
    const plan = {
      etag: "revision", scanned: 3, truncated: false, warnings: [], published: null,
      candidates: [{
        id: "suggestion", type: "feedback", startup: "full", content: "Always use pnpm", evidence: [
          { source: "dsh", session_id: "one", seq: 7 },
          { source: "codex", session_id: "two", seq: 8 },
        ],
      }],
    };
    const ui = await mount(client);
    await ui.click("Learn from history");
    expect(client).toHaveBeenCalledTimes(1);
    await ui.change("Indexed workspace", "/dev/repo");
    await ui.change("Vault workspace", "repo");
    const advice = { advisory_only: true, source: "local_model", fallback_reason: null,
      value: { candidates: [{ type: "project", content: "Package tooling", rationale: "Frequent request" }] } };
    client.mockResolvedValueOnce(Response.json({ ...plan, refiner: advice }));
    await ui.click("Preview suggestions");
    expect(ui.text()).toContain("Package tooling");
    expect(ui.text()).toContain("Frequent request");
    const [path, init] = client.mock.calls[1];
    const pair = { source_workspace: "/dev/repo", workspace: "repo" };
    expect(path).toBe("/api/v1/sessiongraph/learning");
    expect(JSON.parse(String(init.body))).toEqual({ ...pair, action: "preview" });
    expect(ui.text()).toContain("Always use pnpm");
    expect(ui.text()).toContain("two");
    client.mockResolvedValueOnce(Response.json({ ...plan, candidates: [], published: "suggestion" }));
    await ui.click("Publish to repo");
    const decision = client.mock.calls[2][1];
    expect(JSON.parse(String(decision.body))).toEqual({ ...pair, action: "approve", id: "suggestion" });
    expect(new Headers(decision.headers).get("If-Match")).toEqual('"revision"');
    expect(client.mock.calls[3][0]).toBe(url);
    expect(ui.text()).not.toContain("Always use pnpm");
    expect(ui.text()).not.toContain("Package tooling");
  });

  it("roves between notes and keeps modified or composing navigation inside the current control", async () => {
    const ui = await mount(mockClient(snapshot({ notes: [sample, { ...sample, id: "next", title: "Next" }] })));
    const rows = ui.nodes("button").filter(row => row.attrs.has("aria-pressed"));
    const tabs = ui.role("tablist")[0].children;
    for (const flags of [{ defaultPrevented: true }, { keyCode: 229 }, { isComposing: true }, { altKey: true }]) {
      await ui.press(tabs[0], "End", flags);
      await ui.press(rows[0], "ArrowDown", flags);
      expect(tabs[0].attrs.get("aria-selected")).toBe("true");
      expect(rows[0].attrs.get("aria-pressed")).toBe("true");
    }
    for (const [key, next] of [["End", 1], ["ArrowDown", 0], ["ArrowUp", 1], ["Home", 0]] as const) {
      const previous = rows[1 - next];
      expect((await ui.press(previous, key)).defaultPrevented).toBe(true);
      expect(document.activeElement === rows[next]).toBe(true);
      expect(rows[next].attrs.get("tabindex")).toBe("0");
      expect(previous.attrs.get("tabindex")).toBe("-1");
    }
  });

  it("focuses the safe confirmation action, returns on Escape or discard, and describes a blank draft", async () => {
    const ui = await mount();
    await ui.click("Delete");
    expect(document.activeElement === ui.button("Cancel")).toBe(true);
    await ui.press(ui.button("Cancel"), "Escape", { keyCode: 229 });
    expect(ui.button("Confirm delete")).toBeDefined();
    await ui.press(ui.button("Cancel"), "Escape");
    expect(document.activeElement === ui.button("Delete")).toBe(true);
    await ui.click("Edit");
    expect(document.activeElement === ui.field("Title")).toBe(true);
    expect((await ui.press(ui.field("Title"), "Enter", { isComposing: true })).defaultPrevented).toBe(true);
    await ui.change("Markdown body", "  ");
    const body = ui.field("Markdown body");
    expect(body.attrs.get("aria-invalid")).toBe("true");
    expect(body.attrs.get("aria-describedby")).toBe(ui.role("alert")[0].attrs.get("id"));
    await ui.click("Discard draft");
    expect(document.activeElement === ui.button("Edit")).toBe(true);
    expect(ui.client).toHaveBeenCalledTimes(1);
  });

  it("renders both hub and panel note shapes as plain text and shows the collapsible index and warnings", async () => {
    const ui = await mount(mockClient(snapshot({
      notes: [sample, { key: "intro", scope: "shared", kind: "user", body: "<strong>plain</strong>", title: "Intro" }],
      warnings: ["Review the index"], memory_md: "<em>Index</em>",
    })));
    expect(ui.text()).toContain("sample note content");
    expect(ui.nodes("details")[0].attrs.has("open")).toBe(false);
    expect(ui.nodes("summary")[0].textContent).toContain("MEMORY.md");
    expect(ui.nodes("details")[0].textContent).toContain("<em>Index</em>");
    expect(ui.role("status")[0].textContent).toContain("Review the index");
    await ui.fire(ui.nodes("button").find(n => n.textContent.startsWith("Intro"))!, "click");
    expect(ui.nodes("pre").at(-1)?.textContent).toBe("<strong>plain</strong>");
    expect(ui.nodes("strong").some(n => n.textContent === "plain")).toBe(false);
    expect(ui.text()).not.toContain("sample note content");
  });

  it("edits the hub note, preserves metadata and refreshes the snapshot after saving", async () => {
    const ui = await mount();
    await ui.click("Edit");
    await ui.change("Title", "Book list");
    await ui.change("Markdown body", "Revised reading list");
    const saved = { ...sample, content: "Revised reading list", title: "Book list" };
    ui.client.mockResolvedValueOnce(Response.json(saved)).mockResolvedValueOnce(Response.json(snapshot({ notes: [saved] })));
    await ui.submit();
    expect(ui.client).toHaveBeenCalledTimes(3);
    const [path, init] = ui.client.mock.calls[1];
    expect([path, init.method, new Headers(init.headers).get("If-Match")]).toEqual([url, "POST", '"first"']);
    expect(JSON.parse(String(init.body))).toEqual({
      id: sample.id, type: "reference", scope: "global", title: "Book list", content: "Revised reading list",
      tags: ["books"], draft: true, staleness_days: 30,
    });
    expect(ui.nodes("form")).toHaveLength(0);
    expect(ui.text()).toContain("Revised reading list");
    expect(ui.text()).toContain("Note saved");
  });
});

describe("Ranked Vault search", () => {
  const note: MemoryVaultNote = {
    id: "build #1", scope: "workspace", type: "project", workspace: "project-123",
    title: "Build", content: "Review the release", etag: "workspace-version", draft: false,
  };
  const other = { ...note, workspace: "project-999", title: "Other", content: "Do not edit", etag: "other" };
  const ranked = {
    kind: "vault", total: 12, truncated: true,
    retrieval: { mode: "hybrid", provider: "onnx", model_id: "e5" },
    notes: [{
      id: note.id, scope: note.scope, workspace: note.workspace, title: note.title,
      score_breakdown: { lexical_rank: null, semantic_score: 0.9, rrf_score: 0.0164 },
    }],
  };
  const path = "C:\\demo\\repo A";
  const searchFields = async (ui: Awaited<ReturnType<typeof mount>>) => {
    await ui.change("Search published notes", "  发布 + notes  ");
    await ui.change("Search workspace", path);
    await ui.change("Search agent", "reviewer");
  };
  const historyLabel = "Include workspace history";

  it("submits on demand, shows scores and independent history modes only for opted-in absolute workspaces", async () => {
    const ui = await mount();
    expect(ui.button("Search").attrs.has("disabled")).toBe(true);
    await ui.change("Search workspace", "alias");
    expect(ui.field(historyLabel).attrs.has("disabled")).toBe(true);
    await ui.change("Search workspace", path + "\\");
    expect(ui.field(historyLabel).attrs.has("disabled")).toBe(true);
    await searchFields(ui);
    const field = ui.field("Search published notes");
    await ui.press(field, "Enter", { isComposing: true });
    await ui.press(field, "Enter", { repeat: true });
    expect(ui.client).toHaveBeenCalledTimes(1);
    const history = {
      retrieval: "default", total: 3, truncated: true, cards: [{
        source: "codex", sessionId: "s1", workspace: path, chunkIdx: 0, digest: "Prior decision",
        score: 0.03, matchSignals: { bm25Rank: 2, vecScore: 0.75 },
      }],
    };
    ui.client.mockResolvedValueOnce(Response.json({ ...ranked, history }));
    await ui.press(field, "Enter");
    const [request, init] = ui.client.mock.calls[1];
    const params = new URL(request, "http://flock.test");
    expect(params.pathname).toBe(url + "-search");
    expect(init.method).toBe("GET");
    expect(Object.fromEntries(params.searchParams)).toEqual({ query: "发布 + notes", workspace: path, agent: "reviewer", limit: "10" });
    expect(ui.text()).toContain("Note matches · 1 / 12 · Truncated");
    expect(ui.text()).toContain("onnx · e5");
    expect(ui.text()).toContain("Semantic 0.9 · RRF 0.0164");
    expect(ui.text()).not.toContain("Prior decision");
    ui.field(historyLabel).checked = true;
    await ui.fire(ui.field(historyLabel), "click");
    ui.client.mockResolvedValueOnce(Response.json({ ...ranked, history }));
    await ui.click("Search");
    expect(ui.client.mock.calls[2][0]).toContain("history=true");
    expect(ui.text()).toContain("History (read-only) · 1 / 3 · Truncated · default");
    expect(ui.text()).toContain("Prior decision");
    expect(ui.text()).toContain("Lexical #2 · Semantic 0.75 · RRF 0.03");
    const wrong = { ...history, cards: [{ ...history.cards[0], workspace: "/other/repo A", digest: "Wrong project" }] };
    ui.client.mockResolvedValueOnce(Response.json({ ...ranked, history: wrong }));
    await ui.click("Show more results");
    expect(ui.client.mock.calls[3][0]).toContain("limit=20");
    expect(ui.text()).not.toContain("Wrong project");
    expect(ui.text()).toContain("History unavailable");
    await ui.change("Search workspace", "/different/repo A");
    expect(ui.field(historyLabel).checked).toBe(false);
    expect(ui.text()).not.toContain("Prior decision");
  });

  it("re-reads a hit by exact identity and edits it without disturbing list filters", async () => {
    const ui = await mount(mockClient(snapshot({ notes: [other] })));
    await ui.select(0, "Global");
    await searchFields(ui);
    ui.client.mockResolvedValueOnce(Response.json(ranked));
    await ui.click("Search");
    ui.client.mockResolvedValueOnce(Response.json(snapshot({ notes: [other, note] })));
    await ui.fire(ui.nodes("button").find(n => n.textContent.endsWith("Open note"))!, "click");
    const params = new URL(ui.client.mock.calls.at(-1)![0], "http://flock.test");
    expect(Object.fromEntries(params.searchParams)).toEqual({ id: note.id, scope: "workspace", workspace: note.workspace });
    expect(ui.text()).toContain(note.content);
    expect(ui.text()).not.toContain(other.content);
    expect(ui.button("Preview consolidation")).toBeUndefined();
    await ui.click("Edit");
    expect(ui.button("Search").attrs.has("disabled")).toBe(true);
    await ui.change("Markdown body", "Updated");
    const saved = { ...note, content: "Updated" };
    ui.client.mockResolvedValueOnce(Response.json(saved))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [saved] })));
    await ui.submit();
    const [, init] = ui.client.mock.calls.at(-2)!;
    expect(new Headers(init.headers).get("If-Match")).toBe('"workspace-version"');
    expect(JSON.parse(String(init.body))).toMatchObject({ id: note.id, workspace: note.workspace, content: "Updated" });
    expect(ui.text()).toContain("Updated");
    expect(ui.text()).not.toContain("Note matches");
    await ui.click("Back to filtered list");
    expect(ui.client.mock.calls.at(-1)![0]).toBe(url + "?scope=global");
    expect(ui.tab(0, "Global").attrs.get("aria-selected")).toBe("true");
  });

  it("never edits another partition or a draft when a published hit disappears", async () => {
    const ui = await mount();
    await searchFields(ui);
    ui.client.mockResolvedValueOnce(Response.json(ranked));
    await ui.click("Search");
    ui.client.mockResolvedValueOnce(Response.json(snapshot({ notes: [other, { ...note, draft: true }] })));
    await ui.fire(ui.nodes("button").find(n => n.textContent.endsWith("Open note"))!, "click");
    expect(ui.text()).toContain("Published note not found");
    expect(ui.button("Edit")).toBeUndefined();
    expect(ui.button("Delete")).toBeUndefined();
    expect(ui.text()).not.toContain(other.content);
    expect(ui.text()).not.toContain(note.content);
    await ui.click("Back to filtered list");
    expect(ui.text()).toContain(sample.content);
  });

  it("ignores late results, reports unsupported search locally and keeps published notes when history fails", async () => {
    const ui = await mount();
    await searchFields(ui);
    let finish!: (response: Response) => void;
    ui.client.mockReturnValueOnce(new Promise<Response>(resolve => { finish = resolve; }));
    await ui.click("Search");
    await ui.change("Search published notes", "second");
    expect(ui.client.mock.calls[1][1].signal?.aborted).toBe(true);
    ui.client.mockResolvedValueOnce(new Response("no route", { status: 404 }));
    await ui.click("Search");
    expect(ui.text()).toContain("Search unavailable");
    expect(ui.text()).toContain(sample.content);
    ui.field(historyLabel).checked = true;
    await ui.fire(ui.field(historyLabel), "click");
    ui.client.mockResolvedValueOnce(Response.json({
      ...ranked, retrieval: { mode: "lexical_fallback", provider: "none", model_id: "", degraded_reason: "No model" },
      history: { degraded: true, reason: "Missing index", cards: [] },
    }));
    await ui.click("Search");
    await act(async () => finish(Response.json(ranked)));
    expect(ui.text()).toContain("No model");
    expect(ui.text()).toContain("History unavailable · Missing index");
    expect(ui.text()).toContain("Open note");
    expect(ui.text()).not.toContain("onnx");
  });

  it("keeps selection and conflict recovery tied to the original workspace when IDs collide", async () => {
    const ui = await mount(mockClient(snapshot({ notes: [other, note] })));
    await ui.fire(ui.nodes("button").filter(n => n.attrs.has("aria-pressed"))[1], "click");
    expect(ui.text()).toContain(note.content);
    await ui.click("Edit");
    ui.client.mockResolvedValueOnce(new Response("Changed", { status: 412 }))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [other] })));
    await ui.submit();
    await ui.click("Reload latest version");
    expect(ui.button("Keep draft and continue editing")).toBeUndefined();
    expect(ui.button("Use draft as new note")).toBeDefined();
    expect(ui.text()).not.toContain(other.content);
  });
});

const scopeNames = ["All", "Global", "Workspace", "Agent", "Shared"] as const;
const kindNames = ["All", "User", "Feedback", "Project", "Reference"] as const;
describe("Vault filters and index", () => {
  it.each(scopeNames)("intersects %s scope with every kind and omits all from the query", async scope => {
    const notes = scopeNames.slice(1).flatMap(s => kindNames.slice(1).map(k => ({
      id: s + k, scope: s.toLowerCase(), kind: k.toLowerCase(), title: s + k, body: "sample note content",
    } as MemoryVaultNote)));
    const ui = await mount(mockClient(snapshot({ notes })));
    expect(ui.role("tablist")).toHaveLength(2);
    expect(ui.role("tab")).toHaveLength(10);
    await ui.select(0, scope);
    for (const kind of [...kindNames, "All"]) {
      await ui.select(1, kind);
      const expected = notes.filter(n => (scope === "All" || n.scope === scope.toLowerCase())
        && (kind === "All" || n.kind === kind.toLowerCase()));
      expect(ui.nodes("button").filter(n => n.attrs.has("aria-pressed")).map(n => n.children[0].textContent))
        .toEqual(expected.map(n => n.title));
      const query = new URLSearchParams(ui.client.mock.calls.at(-1)![0].slice(url.length));
      expect(query.get("scope")).toBe(scope === "All" ? null : scope.toLowerCase());
      expect(query.get("kind")).toBe(kind === "All" ? null : kind.toLowerCase());
      expect(ui.tab(0, scope).attrs.get("aria-selected")).toBe("true");
      expect(ui.tab(1, kind).attrs.get("aria-selected")).toBe("true");
    }
  });

  it("supports tab key navigation, empty results, and a Chinese panel", async () => {
    const ui = await mount(mockClient(), { lang: "zh" });
    ui.client.mockResolvedValueOnce(Response.json(snapshot({ notes: [], total: 0 })));
    await ui.fire(ui.tab(0, "全部"), "keydown", "ArrowLeft");
    expect(ui.client.mock.calls[1][0]).toBe(url + "?scope=shared");
    expect(document.activeElement === ui.tab(0, "共享")).toBe(true);
    expect(ui.tab(0, "共享").attrs.get("tabindex")).toBe("0");
    expect(ui.role("status").some(node => node.textContent.includes("没有符合筛选条件"))).toBe(true);
    expect(ui.text()).not.toContain("sample note content");
    await ui.fire(ui.tab(0, "共享"), "keydown", "Home");
    expect(ui.text()).toContain("sample note content");
    expect(ui.button("新建笔记")).toBeDefined();
  });

  it.each([
    [159, 19999, "ok", "ok"],
    [160, 0, "warn", "ok"],
    [0, 20000, "ok", "warn"],
    [199, 24999, "warn", "warn"],
    [200, 0, "danger", "ok"],
    [0, 25000, "ok", "danger"],
    [213, 25600, "danger", "danger"],
  ] as const)("measures %i lines and %i UTF-8 bytes independently", async (indexLines, indexBytes, lines, bytes) => {
    const ui = await mount(mockClient(snapshot({ indexLines, indexBytes })));
    const bars = ui.role("progressbar");
    expect(bars).toHaveLength(2);
    for (const [i, value, max, tone] of [[0, indexLines, 200, lines], [1, indexBytes, 25000, bytes]] as const) {
      expect(bars[i].attrs.get("aria-valuemin")).toBe("0");
      expect(bars[i].attrs.get("aria-valuemax")).toBe(String(max));
      expect(bars[i].attrs.get("aria-valuenow")).toBe(String(Math.min(max, value)));
      expect(bars[i].attrs.get("aria-valuetext")).toContain(`${value} / ${max}`);
      expect(bars[i].children[0].attrs.get("class")).toBe("gm-budget-fill " + tone);
    }
    expect(ui.text()).toContain("25 KB");
    expect(ui.role("status")).toHaveLength([lines, bytes].filter(t => t === "warn").length);
    expect(ui.role("alert")).toHaveLength([lines, bytes].filter(t => t === "danger").length);
    for (const warning of ui.role("status")) expect(warning.textContent).toContain("80%");
    for (const alert of ui.role("alert")) expect(alert.textContent).toContain("Limit reached");
  });

  it("distinguishes stale notes and a stale snapshot from positive review thresholds", async () => {
    const ui = await mount(mockClient(snapshot({
      stale: true, staleness_days: 12, notes: [sample, { ...sample, id: "older", stale: true, staleness_days: 8 }],
    })));
    expect(ui.text()).toContain("Stale · Review after 12 days");
    expect(ui.text()).toContain("Stale · Review after 8 days");
    expect(ui.text()).toContain("Review after 30 days");
    expect(ui.text()).not.toContain("Stale · Review after 30 days");
  });
});

describe("Vault writes", () => {
  it.each(["Workspace", "Agent"])("creates a named %s note and handles the wrapped response", async scope => {
    const ui = await mount(mockClient(snapshot({ notes: [] })));
    await ui.click("New note");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.change("Scope", scope.toLowerCase());
    await ui.change("Kind", "feedback");
    await ui.change("Title", "Notes");
    await ui.change("Markdown body", "sample note content");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.change(scope + " name", "Examples");
    expect(ui.button("Save").attrs.has("disabled")).toBe(false);
    const fields = {
      title: "Notes", content: "sample note content", type: "feedback", scope: scope.toLowerCase(),
      [scope.toLowerCase()]: "Examples",
    };
    const note = { ...fields, id: "created" } as MemoryVaultNote;
    ui.client.mockResolvedValueOnce(Response.json({
      note, etag: "new", indexLines: 2, indexBytes: 20, memory_md: "# Notes", warnings: ["Review title"],
    })).mockResolvedValueOnce(Response.json(snapshot({ notes: [note], memory_md: "# Notes" })));
    await ui.submit();
    const [path, init] = ui.client.mock.calls[1];
    expect([path, init.method]).toEqual([url, "POST"]);
    expect(JSON.parse(String(init.body))).toEqual(fields);
    expect(new Headers(init.headers).has("If-Match")).toBe(false);
    expect(ui.text()).toContain("# Notes");
    expect(ui.text()).toContain("Review title");
    expect(ui.text()).toContain("sample note content");
  });

  it("requires confirmation, encodes the ID and falls back to the snapshot ETag on delete", async () => {
    const ui = await mount(mockClient(snapshot({ notes: [{ ...sample, etag: undefined }] })));
    await ui.click("Delete");
    expect(ui.text()).toContain("Other notes and sessions will be kept");
    await ui.click("Cancel");
    expect(ui.client).toHaveBeenCalledTimes(1);
    await ui.click("Delete");
    const deleted = { deleted: true, id: sample.id, etag: "after-delete" };
    ui.client.mockResolvedValueOnce(Response.json(deleted))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [], etag: deleted.etag })));
    await ui.click("Confirm delete");
    const [path, init] = ui.client.mock.calls[1];
    expect([path, init.method, new Headers(init.headers).get("If-Match")])
      .toEqual([url + "/reading%20list?scope=global", "DELETE", '"initial"']);
    expect(ui.text()).toContain("Note deleted");
    expect(document.activeElement === ui.button("New note")).toBe(true);
    expect(ui.text()).toContain("No notes match");
  });

  it("requires fresh confirmation after resolving a deletion conflict", async () => {
    const ui = await mount();
    await ui.click("Delete");
    ui.client.mockResolvedValueOnce(Response.json({ error: "Note changed" }, { status: 412 }))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [{ ...sample, content: "New version", etag: "second" }] })));
    await ui.click("Confirm delete");
    expect(ui.button("Confirm delete").attrs.has("disabled")).toBe(true);
    await ui.click("Reload latest version");
    expect(ui.text()).toContain("New version");
    expect(ui.button("Confirm delete")).toBeUndefined();
    expect(ui.button("Delete")).toBeDefined();
    expect(ui.client.mock.calls.filter(([, init]) => init.method === "DELETE")).toHaveLength(1);
  });

  it.each([409, 412])("keeps drafts on HTTP %i and explicitly rebases a retry on the latest note", async status => {
    const ui = await mount();
    await ui.click("Edit");
    await ui.change("Markdown body", "My draft");
    ui.client.mockResolvedValueOnce(Response.json({ error: "Concurrent edit" }, { status }));
    await ui.submit();
    expect(ui.role("alert")[0].textContent).toContain("Version conflict");
    expect(ui.field("Markdown body").value).toBe("My draft");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    const latest = { ...sample, content: "New version", etag: "second", tags: ["books", "recent"] };
    ui.client.mockResolvedValueOnce(Response.json(snapshot({ notes: [latest] })));
    await ui.click("Reload latest version");
    expect(ui.text()).toContain("New version");
    expect(ui.field("Markdown body").value).toBe("My draft");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.click("Keep draft and continue editing");
    ui.client.mockResolvedValueOnce(Response.json({ ...latest, content: "My draft" }));
    await ui.submit();
    const [, init] = ui.client.mock.calls[3];
    expect(new Headers(init.headers).get("If-Match")).toBe('"second"');
    expect(JSON.parse(String(init.body))).toMatchObject({ content: "My draft", tags: latest.tags });
    expect(ui.text()).toContain("Note saved");
  });

  it("shows the 422 reason without losing a new note or preventing correction", async () => {
    const ui = await mount();
    await ui.click("New note");
    await ui.change("Title", "Planning");
    await ui.change("Markdown body", "sample note content");
    ui.client.mockResolvedValueOnce(Response.json({ error: "Title needs a date" }, { status: 422 }));
    await ui.submit();
    expect(ui.role("alert")[0].textContent).toContain("Write rejected (422) Title needs a date");
    expect(ui.field("Title").value).toBe("Planning");
    expect(ui.field("Markdown body").value).toBe("sample note content");
    expect(ui.button("Save").attrs.has("disabled")).toBe(false);
    await ui.change("Title", "Planning for Monday");
    ui.client.mockResolvedValueOnce(Response.json(sample));
    await ui.submit();
    expect(ui.text()).toContain("Note saved");
  });
});

function deferredResponse() {
  let finish!: (data: unknown) => void;
  const promise = new Promise<Response>(resolve => { finish = data => resolve(Response.json(data)); });
  return { promise, finish };
}

describe("Consolidation and connectivity", () => {
  it.each([true, false])("verifies scoped previews before enabling a filtered write (supported=%s)", async supported => {
    const ui = await mount();
    await ui.select(0, "Global");
    await ui.select(1, "Reference");
    const filter = ui.field("Use current filters");
    filter.checked = true;
    await ui.fire(filter, "click");
    const dry = ui.field("Dry run");
    expect(dry.attrs.has("disabled")).toBe(true);
    ui.client.mockResolvedValueOnce(Response.json({ dry_run: true, scanned: supported ? 1 : 2 }))
      .mockResolvedValueOnce(Response.json(snapshot({ total: 2 })));
    await ui.click("Preview consolidation");
    const body = { scope: "global", kind: "reference", dry_run: true };
    expect(JSON.parse(String(ui.client.mock.calls[3][1].body))).toEqual(body);
    expect(dry.attrs.has("disabled")).toBe(!supported);
    if (!supported) {
      expect(ui.text()).toContain("Could not verify the filtered preview");
      expect(ui.client.mock.calls.filter(([, init]) => init.method === "POST")).toHaveLength(1);
      return;
    }
    dry.checked = false;
    await ui.fire(dry, "click");
    ui.client.mockResolvedValueOnce(Response.json({ dry_run: false, scanned: 1 }));
    await ui.click("Apply consolidation");
    expect(JSON.parse(String(ui.client.mock.calls[5][1].body))).toEqual({ ...body, dry_run: false });
  });

  it("previews by default, distinguishes actual consolidation and only reloads after applying", async () => {
    const ui = await mount();
    await ui.select(0, "Global");
    const dryRun = ui.field("Dry run");
    expect(dryRun.checked).toBe(true);
    expect(ui.text()).toContain("entire vault");
    const report = { etag: "plan", scanned: 7, duplicates: 3, merged: 3, removed: 3, warnings: ["Review similar topics"] };
    const refiner = { advisory_only: true, source: "local_model", fallback_reason: null,
      value: { groups: [{ title: "Infrastructure", note_ids: ["a", "b"], summary: "Two related rules" }] } };
    ui.client.mockResolvedValueOnce(Response.json({ ...report, dry_run: true, refiner }));
    await ui.click("Preview consolidation");
    expect(ui.text()).toContain("Two related rules");
    expect(ui.text()).toContain("a · b");
    expect(ui.client).toHaveBeenCalledTimes(3);
    const [path, init] = ui.client.mock.calls[2];
    expect([path, init.method]).toEqual([url + "/consolidate", "POST"]);
    expect(JSON.parse(String(init.body))).toEqual({ dry_run: true });
    expect(ui.text()).toContain("No changes written");
    expect(ui.text()).toContain("Scanned 7 · Duplicates 3 · Merged 3 · Removed 3");
    expect(ui.text()).toContain("Review similar topics");
    dryRun.checked = false;
    await ui.fire(dryRun, "click");
    ui.client.mockResolvedValueOnce(Response.json({ ...report, dry_run: false, summary: "Combined three notes" }))
      .mockResolvedValueOnce(Response.json(snapshot({ memory_md: "New index" })));
    await ui.click("Apply consolidation");
    expect(ui.client).toHaveBeenCalledTimes(5);
    expect(JSON.parse(String(ui.client.mock.calls[3][1].body))).toEqual({ dry_run: false });
    expect(new Headers(ui.client.mock.calls[3][1].headers).get("If-Match")).toBe('"plan"');
    expect(ui.client.mock.calls[4][0]).toBe(url + "?scope=global");
    expect(ui.text()).toContain("Consolidation applied");
    expect(ui.text()).toContain("Combined three notes");
    expect(ui.text()).not.toContain("Two related rules");
    expect(ui.text()).not.toContain("No changes written");
    expect(ui.text()).toContain("New index");
    expect(ui.field("Dry run").checked).toBe(true);
  });

  it.each(["404", "503", "504", "offline"])("degrades default fetch to read-only recall on %s, then retries", async problem => {
    const client = mockClient();
    if (problem !== "offline") client.mockResolvedValueOnce(new Response("Unavailable", { status: Number(problem) }));
    else client.mockRejectedValueOnce(new TypeError("Network unavailable"));
    vi.stubGlobal("fetch", client);
    const cards = [{ title: "Meeting", digest: "Check agenda" }];
    const ui = await mount(client, {
      client: undefined, ...(problem === "404" ? { fallbackCards: cards } : { recallCards: cards }),
    });
    expect(ui.role("alert")[0].textContent).toContain(problem === "offline" ? "Offline" : `unavailable (${problem})`);
    expect(ui.text()).toContain("Recall cards (read-only)");
    expect(ui.text()).toContain("Meeting");
    expect(ui.text()).toContain("Check agenda");
    expect(ui.nodes("button").map(n => n.textContent)).toEqual(["Retry connection"]);
    expect(ui.nodes("form")).toHaveLength(0);
    await ui.click("Retry connection");
    expect(client).toHaveBeenCalledTimes(2);
    expect(ui.text()).toContain("sample note content");
    expect(ui.text()).not.toContain("Check agenda");
    expect(ui.button("Edit")).toBeDefined();
  });

  it("restores a draft after losing the connection during a save", async () => {
    const ui = await mount();
    await ui.click("Edit");
    await ui.change("Markdown body", "Draft written offline");
    ui.client.mockRejectedValueOnce(new TypeError("Network unavailable"));
    await ui.submit();
    expect(ui.text()).toContain("Draft preserved");
    expect(ui.text()).toContain("No recall cards available");
    await ui.click("Retry connection");
    expect(ui.field("Markdown body").value).toBe("Draft written offline");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.click("Discard draft");
    expect(ui.nodes("pre").at(-1)?.textContent).toBe("sample note content");
  });

  it("never silently saves over a missing note after a conflict", async () => {
    const ui = await mount();
    await ui.click("Edit");
    await ui.change("Markdown body", "Notes to keep");
    ui.client.mockResolvedValueOnce(new Response("Changed", { status: 412 }))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [] })));
    await ui.submit();
    await ui.click("Reload latest version");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    await ui.click("Use draft as new note");
    ui.client.mockResolvedValueOnce(Response.json(sample));
    await ui.submit();
    const init = ui.client.mock.calls[3][1];
    expect(JSON.parse(String(init.body))).not.toHaveProperty("id");
    expect(JSON.parse(String(init.body)).content).toBe("Notes to keep");
    expect(new Headers(init.headers).has("If-Match")).toBe(false);
  });
});

describe("Vault request lifetime", () => {
  it("aborts stale reads on filter changes and ignores a late response even if the client ignores abort", async () => {
    const old = deferredResponse();
    const client = mockClient().mockReturnValueOnce(old.promise);
    const ui = await mount(client);
    expect(ui.role("tabpanel")[0].attrs.get("aria-busy")).toBe("true");
    const signal = client.mock.calls[0][1].signal!;
    expect(signal.aborted).toBe(false);
    await ui.select(0, "Global");
    expect(signal.aborted).toBe(true);
    expect(ui.text()).toContain("sample note content");
    await act(async () => old.finish(snapshot({ notes: [], memory_md: "Outdated index" })));
    expect(ui.text()).not.toContain("Outdated index");
    expect(ui.text()).toContain("sample note content");
    expect(ui.role("tabpanel")[0].attrs.get("aria-busy")).toBe("false");
  });

  it("aborts pending reads on unmount", async () => {
    const old = deferredResponse();
    const ui = await mount(mockClient().mockReturnValueOnce(old.promise));
    const signal = ui.client.mock.calls[0][1].signal!;
    await unmount();
    expect(signal.aborted).toBe(true);
    await act(async () => old.finish(snapshot()));
    expect(ui.client).toHaveBeenCalledTimes(1);
  });

  it("blocks double submissions and aborts an in-flight save without scheduling another read", async () => {
    const ui = await mount();
    await ui.click("Edit");
    const save = deferredResponse();
    ui.client.mockReturnValueOnce(save.promise);
    await ui.submit();
    expect(ui.button("Saving…").attrs.has("disabled")).toBe(true);
    expect(ui.field("Markdown body").attrs.has("disabled")).toBe(true);
    await ui.submit();
    expect(ui.client).toHaveBeenCalledTimes(2);
    const signal = ui.client.mock.calls[1][1].signal!;
    await unmount();
    expect(signal.aborted).toBe(true);
    await act(async () => save.finish(sample));
    expect(ui.client).toHaveBeenCalledTimes(2);
  });
});

describe("Vault note compatibility", () => {
  it("lets readers select summary-only notes without an ID but never targets them for writes", async () => {
    const ui = await mount(mockClient(snapshot({ notes: [
      { scope: "shared", kind: "user", title: "First", summary: "First summary" },
      { scope: "shared", kind: "user", title: "Second", summary: "Second summary" },
    ] })));
    expect(ui.nodes("pre").at(-1)?.textContent).toBe("First summary");
    await ui.fire(ui.nodes("button").find(n => n.textContent.startsWith("Second"))!, "click");
    expect(ui.nodes("pre").at(-1)?.textContent).toBe("Second summary");
    expect(ui.button("Edit").attrs.has("disabled")).toBe(true);
    expect(ui.button("Delete").attrs.has("disabled")).toBe(true);
  });

  it("retains the workspace of an agent note and the quoted ETag during an edit", async () => {
    const agent: MemoryVaultNote = {
      scope: "agent", key: "reading", kind: "project", title: "Reading", body: "sample note content",
      agent: "Reader", workspace: "Library", etag: '"third"',
    };
    const ui = await mount(mockClient(snapshot({ notes: [agent] })));
    await ui.click("Edit");
    await ui.change("Markdown body", "Updated content");
    ui.client.mockResolvedValueOnce(Response.json(agent));
    await ui.submit();
    const [, init] = ui.client.mock.calls[1];
    expect(new Headers(init.headers).get("If-Match")).toBe('"third"');
    expect(JSON.parse(String(init.body))).toMatchObject({
      id: "reading", scope: "agent", type: "project", content: "Updated content", workspace: "Library", agent: "Reader",
    });
  });
});

describe("Vault response and deletion boundaries", () => {
  it("never transfers a pending delete to the first note when a filter is reselected", async () => {
    const second = { ...sample, id: "second", title: "Second", content: "Second note" };
    const ui = await mount(mockClient(snapshot({ notes: [sample, second] })));
    const rows = () => ui.nodes("button").filter(n => n.attrs.has("aria-pressed"));
    await ui.fire(rows()[1], "click");
    await ui.click("Delete");
    expect(ui.button("Confirm delete")).toBeDefined();
    await ui.select(0, "All");
    expect(ui.button("Confirm delete")).toBeUndefined();
    await ui.fire(rows()[1], "click");
    await ui.click("Delete");
    await ui.fire(rows()[0], "click");
    expect(ui.button("Confirm delete")).toBeUndefined();
    await ui.click("Delete");
    await ui.select(1, "Reference");
    expect(ui.button("Confirm delete")).toBeUndefined();
    expect(ui.client.mock.calls.every(([, init]) => init.method === "GET")).toBe(true);
  });

  it.each([{ warnings: "notice" }, { warnings: [null, {}, "notice"] }, { memory_md: {}, total: {} }])(
    "keeps valid notes readable with malformed display fields %#", async fields => {
      const ui = await mount(mockClient().mockResolvedValueOnce(Response.json({ ...snapshot(), ...fields })));
      expect(ui.text()).toContain("sample note content");
      expect(ui.text()).toContain("Notes · 1 / 1");
    });

  it.each([{ notes: null }, { notes: {} }, { notes: [null] }, { notes: [{ ...sample, tags: {} }] }])(
    "offers retry for an invalid note list %#", async ({ notes }) => {
      const client = mockClient().mockResolvedValueOnce(Response.json({ ...snapshot(), notes }));
      const ui = await mount(client);
      expect(ui.role("alert")).toHaveLength(1);
      expect(ui.button("Delete")).toBeUndefined();
      await ui.click("Reload latest version");
      expect(ui.text()).toContain("sample note content");
    });

  it("keeps progress and age values valid for incomplete or nonnumeric metadata", async () => {
    const client = mockClient().mockResolvedValueOnce(Response.json({
      notes: [sample], indexLines: -4, indexBytes: "NaN", stale: "false", staleness_days: -2,
      memory_md: null, total: null, etag: null, warnings: null,
    }));
    const ui = await mount(client);
    expect(ui.text()).not.toMatch(/NaN|Stale|-2 days|undefined/);
    expect(ui.role("progressbar").map(n => n.attrs.get("aria-valuenow"))).toEqual(["0", "0"]);
    expect(ui.text()).toContain("Notes · 1 / 1");
  });

  it.each([{}, { note: null }, { note: { ...sample, id: "other" } }])(
    "keeps a draft when HTTP 200 does not identify the saved note %#", async response => {
      const ui = await mount();
      await ui.click("Edit");
      await ui.change("Markdown body", "Unconfirmed changes");
      ui.client.mockResolvedValueOnce(Response.json(response));
      await ui.submit();
      expect(ui.text()).not.toContain("Note saved");
      expect(ui.field("Markdown body").value).toBe("Unconfirmed changes");
      expect(ui.role("alert")).toHaveLength(1);
    });

  it.each([412, 422, 502])("handles non-JSON %i responses during both save and delete", async status => {
    const ui = await mount();
    const text = status === 502 ? "<h1>Gateway unavailable</h1>" : "Review this note";
    const failure = () => new Response(text, { status });
    await ui.click("Edit");
    await ui.change("Markdown body", "Retain this draft");
    ui.client.mockResolvedValueOnce(failure());
    await ui.submit();
    expect(ui.role("alert")[0].textContent).toContain(`(${status}) ${text}`);
    expect(ui.nodes("h1")).toHaveLength(0);
    expect(ui.field("Markdown body").value).toBe("Retain this draft");
    await ui.click("Discard draft");
    await ui.click("Delete");
    ui.client.mockResolvedValueOnce(failure());
    await ui.click("Confirm delete");
    expect(ui.role("alert")[0].textContent).toContain(`(${status}) ${text}`);
    expect(ui.nodes("h1")).toHaveLength(0);
    expect(ui.text()).toContain("sample note content");
    expect(ui.text()).not.toContain("Note deleted");
  });

  it("clears conflict comparison on discard and deletion confirmation on unmount", async () => {
    const ui = await mount();
    await ui.click("Edit");
    ui.client.mockResolvedValueOnce(new Response("Changed", { status: 412 }))
      .mockResolvedValueOnce(Response.json(snapshot({ notes: [
        { ...sample, content: "Latest text" }, { ...sample, id: "another", title: "Other" },
      ] })));
    await ui.submit();
    await ui.click("Reload latest version");
    expect(ui.text()).toContain("Latest server version");
    await ui.click("Discard draft");
    await ui.fire(ui.nodes("button").find(n => n.textContent.startsWith("Other"))!, "click");
    expect(ui.text()).not.toMatch(/Latest server version|Latest text/);
    await ui.click("Delete");
    await unmount();
    const fresh = await mount();
    expect(fresh.button("Confirm delete")).toBeUndefined();
  });

  it.each(["404", "offline"])("recovers with explicitly empty recall cards after %s", async problem => {
    const client = mockClient();
    if (problem === "404") client.mockResolvedValueOnce(new Response(null, { status: 404 }));
    else client.mockRejectedValueOnce(new TypeError("Network unavailable"));
    const ui = await mount(client, problem === "404" ? { fallbackCards: [] } : { recallCards: [] });
    expect(ui.text()).toContain("No recall cards available");
    await ui.click("Retry connection");
    expect(ui.text()).toContain("sample note content");
    expect(ui.role("alert")).toHaveLength(0);
  });

  it("preserves long Markdown as inert text without turning link syntax into navigation", async () => {
    const content = "sample note content ".repeat(65536) + "[Index](MEMORY.md)";
    const ui = await mount(mockClient(snapshot({ notes: [{ ...sample, content }] })));
    expect(ui.nodes("pre").at(-1)?.textContent.length).toBe(content.length);
    expect(ui.nodes("a")).toHaveLength(0);
  });

  it("blocks an update without a usable note or snapshot ETag", async () => {
    const client = mockClient().mockResolvedValueOnce(Response.json({
      notes: [{ ...sample, etag: null }], etag: {}, indexBytes: null,
    }));
    const ui = await mount(client);
    expect(ui.role("progressbar").every(bar => bar.attrs.get("aria-valuenow") === "0")).toBe(true);
    await ui.click("Edit");
    await ui.submit();
    expect(client).toHaveBeenCalledTimes(1);
    expect(ui.text()).toContain("Draft preserved");
    expect(ui.button("Reload latest version")).toBeDefined();
  });
});
