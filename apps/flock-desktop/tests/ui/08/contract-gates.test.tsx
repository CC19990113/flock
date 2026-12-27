import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";
import { fmt, getMessages } from "../../../src/i18n";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { shellMessages } from "../../../src/app/shellMessages";
import { readMessages } from "../../../src/app/messages";
import { uiMessages } from "../../../src/components/ui/messages";
import { RosterPage } from "../../../src/features/roster";
import { settingsMessages } from "../../../src/features/settings";
import { peer } from "../shared/data";
import { assertMessageParity, messageParams } from "../../../src/runtime/locale";
import { AsyncState, DataTable, ProgressBar, Toolbar } from "../../../src/components/ui";

test("all shipped bilingual dictionaries keep identical keys and parameters", () => {
  assertMessageParity(getMessages("zh-CN"), getMessages("en"));
  assertMessageParity(readMessages["zh-CN"], readMessages.en);
  assertMessageParity(shellMessages["zh-CN"], shellMessages.en);
  assertMessageParity(uiMessages["zh-CN"], uiMessages.en);
  assertMessageParity(settingsMessages["zh-CN"], settingsMessages.en);
  expect(messageParams("{count} / {count} {name}")).toEqual(["count", "name"]);
});

test("the public roster entry renders identities from the supplied local snapshot", () => {
  const displayName = "合成节点 " + "Example desktop ".repeat(6).trim();
  const html = renderToStaticMarkup(
    <PreferencesProvider>
      <RosterPage peers={[{ ...peer, display_name: displayName }]}
        onSavePeer={async () => {}} onDeletePeer={async () => {}} />
    </PreferencesProvider>
  );
  expect(html).toContain(displayName);
  expect(html).toContain("@" + peer.id);
});

test("theme layers expose the shared semantic CSS variables", () => {
  const root = resolve("src");
  const tokens = readFileSync(resolve(root, "styles/tokens.css"), "utf8");
  const themes = readFileSync(resolve(root, "styles/themes.css"), "utf8");
  const entry = readFileSync(resolve(root, "styles.css"), "utf8");
  expect(entry).toContain("@layer tokens, themes, base, legacy, primitives;");
  for (const token of [
    "space-4", "space-8", "space-12", "space-16", "space-24",
    "control-height-compact", "control-height-comfortable", "focus-ring",
    "duration-fast", "duration-normal", "duration-reduced",
  ]) expect(tokens + themes).toMatch(new RegExp(`--${token}\\s*:`));
  for (const token of [
    "bg-canvas", "bg-surface", "bg-elevated", "text-primary", "text-secondary",
    "border-subtle", "accent", "accent-primary", "status-success-fg", "status-danger-bg",
  ]) expect(themes).toMatch(new RegExp(`--${token}\\s*:`));
  expect(themes).toContain(":root,");
  for (const style of ["instrument", "ledger"]) {
    for (const theme of ["light", "dark"]) {
      expect(themes).toContain(`[data-ui-style="${style}"][data-theme="${theme}"]`);
    }
  }
});

test("runtime states and common controls expose screen-reader semantics", () => {
  const retry = async () => {};
  const markup = renderToStaticMarkup(
    <PreferencesProvider>
      <Toolbar aria-label="Actions"><button type="button">Retry</button></Toolbar>
      <AsyncState resource={{ status: "error", data: ["kept"], refreshing: false,
          error: new Error("offline"), retry }}>
          {items => <span>{items.join(",")}</span>}
        </AsyncState>
        <ProgressBar aria-label="Sync progress" value={null} />
        <DataTable caption="Peers" columns={[{ id: "id", header: "ID", cell: row => row.id }]}
          rows={[{ id: "observer" }]} rowKey={row => row.id} />
    </PreferencesProvider>
  );
  expect(markup).toContain('role="toolbar"');
  expect(markup).toContain('role="alert"');
  expect(markup).toContain('role="progressbar"');
  expect(markup).not.toContain("aria-valuenow");
  expect(markup).toContain('<table');
  expect(markup).toContain('scope="col"');
  expect(markup).toContain("kept");
  expect(markup).toContain("offline");
});

// The global parity check cannot detect a key or parameter removed in both locales.
test.each(["en", "zh-CN"] as const)("Memory v2 messages keep their public keys and parameters in %s", locale => {
  const { sessiongraph, wizard } = getMessages(locale);
  const { scope, type, capacity, staleness, consolidate, ...notes } = sessiongraph.vault;
  const { strategy, ...send } = sessiongraph.sendMemory;
  const { report, ...sync } = wizard.sync;

  function check(labels: Record<string, string>, required: string[], params: Record<string, string> = {}) {
    expect(Object.keys(labels)).toEqual(expect.arrayContaining([...required, ...Object.keys(params)]));
    for (const [key, value] of Object.entries(labels)) {
      expect(value, key).toMatch(/\S/);
      expect(value.match(/\{\w+\}/g) ?? [], key).toEqual(params[key] ? [`{${params[key]}}`] : []);
    }
  }

  check(scope, ["all", "global", "workspace", "agent", "shared"]);
  check(type, ["user", "feedback", "project", "reference"]);
  check(notes, [
    "title", "scopeLabel", "typeLabel", "allTypes", "search", "filter", "clearFilters", "refresh",
    "empty", "noMatches", "loading", "retry", "noteTitle", "noteContent", "create", "edit", "save",
    "saving", "saved", "delete", "confirmDelete", "deleted", "cancel", "etagConflict", "concurrentEdit",
    "reload", "overwrite", "overwritePrompt", "rejected", "unavailable", "offline",
  ], { loadError: "error", saveError: "error", deletePrompt: "title", deleteError: "error" });
  check(capacity, ["label", "linesAria", "bytesAria", "warning", "exceeded"], { lines: "lines", bytes: "bytes" });
  check(staleness, ["review", "expired"], { age: "days" });
  check(consolidate, ["title", "dryRun", "dryRunHint", "run", "running", "complete", "report"], {
    wouldMerge: "count", wouldRemove: "count", wouldSkip: "count",
    merged: "count", removed: "count", skipped: "count", error: "error",
  });
  check(sessiongraph.rag, [
    "hybrid", "hybridHint", "bm25", "bm25Hint", "degraded", "modelMismatch", "dimensionMismatch", "vectorUnavailable",
  ]);
  check(sessiongraph.inspector, [
    "title", "rawEvent", "expand", "collapse", "truncated", "anchorMismatch", "earlier", "newer", "loading",
    "copy", "share", "close", "tabsAria", "paginationAria", "copyAria", "shareAria", "closeAria",
  ], { loadError: "error" });
  check(strategy, ["auto", "new", "existing"]);
  check(send, [
    "title", "target", "chooseTarget", "loading", "empty", "retry", "strategyLabel", "workspace", "sessionTitle",
    "sessionId", "overLimit", "send", "sending", "timeout", "cancel", "cancelled", "queued",
  ], { loadError: "error", characters: "chars", bytes: "bytes", sent: "target", error: "error" });
  check(sync, ["partialFailure", "disclosure", "progressAria", "running", "cancelled", "complete"],
    { backoff: "seconds", pollError: "error" });
  check(report, [], { failed: "count", skipped: "count", added: "count", updated: "count", removed: "count" });
});

test.each(["en", "zh-CN"] as const)("vault limits, conflicts and previews are explicit in %s", locale => {
  const { vault } = getMessages(locale).sessiongraph;
  const zh = locale === "zh-CN";
  const { capacity, consolidate } = vault;
  expect(capacity.label).toContain("MEMORY.md");
  expect(fmt(capacity.lines, { lines: 160 })).toContain("160 / 200");
  expect(fmt(capacity.bytes, { bytes: 20480 })).toMatch(/20480.*25\s*KB/);
  expect(capacity.warning).toMatch(zh ? /80%.*以上/ : /80% or more/);
  expect(capacity.exceeded).toMatch(zh ? /超过.*200.*25\s*KB/ : /exceeds.*200.*25\s*KB/);
  expect(vault.etagConflict).toMatch(/412.*ETag/);
  expect(vault.concurrentEdit).toMatch(zh ? /409.*并发.*冲突/ : /409.*edit.*conflict/i);
  expect(vault.rejected).toMatch(zh ? /422.*安全.*未保存/ : /422.*safety.*not saved/i);
  expect(vault.unavailable).toContain("404");
  for (const hint of [vault.unavailable, vault.offline]) {
    expect(hint).toMatch(zh ? /只读召回卡片/ : /recall cards.*read-only/i);
  }
  expect(consolidate.title).toContain("Auto-Dream");
  expect(consolidate.dryRunHint).toMatch(zh ? /dry_run.*不会修改/ : /dry_run.*no notes will be changed/i);
});

test.each(["en", "zh-CN"] as const)("retrieval, sharing and sync feedback stay accurate in %s", locale => {
  const { sessiongraph: { rag, inspector, sendMemory }, wizard: { sync } } = getMessages(locale);
  const zh = locale === "zh-CN";
  expect(rag.hybrid).toBe("Hybrid · 512d RRF");
  expect(rag.hybridHint).toMatch(zh ? /实际使用.*BM25.*512.*向量.*RRF/ : /used BM25.*512.*vector.*RRF/i);
  expect(rag.bm25).toBe("BM25");
  expect(rag.bm25Hint).toMatch(zh ? /词法.*未使用向量/ : /lexical.*no vector/i);
  expect(rag.degraded).toContain("BM25");
  expect(rag.modelMismatch).toMatch(zh ? /模型.*不匹配/ : /model.*differs/i);
  expect(rag.dimensionMismatch).toMatch(zh ? /维度.*不匹配/ : /dimensions.*do not match/i);
  expect(rag.vectorUnavailable).toMatch(zh ? /向量.*不可用/ : /vector.*unavailable/i);
  expect(inspector.anchorMismatch).toMatch(zh ? /锚点.*禁用复制和分享/ : /anchor.*copying and sharing.*disabled/i);
  expect(sendMemory.bytes).toContain("64 KiB");
  expect(sendMemory.overLimit).toContain("64 KiB");
  expect(sendMemory.timeout).toMatch(/30\s*(seconds|秒)/);
  expect(sendMemory.queued).toMatch(zh ? /离线.*排队/ : /offline.*queued/i);
  expect(sync.partialFailure).toMatch(zh ? /部分失败/ : /partial failures/i);
  expect(sync.disclosure).toMatch(zh ? /失败.*跳过/ : /failures.*skipped/i);
  expect(sync.complete).toContain("100%");
});

function memoryStyles() {
  const legacy = readFileSync(resolve("src/styles/legacy.css"), "utf8");
  const start = legacy.indexOf("/* Memory v2");
  expect(start).toBeGreaterThan(0);
  return legacy.slice(start);
}

test("Memory v2 styles expose distinct capacity, retrieval, delivery and sync states", () => {
  const css = memoryStyles();
  const states = {
    neutral: ['.gm-rag-badge[data-mode="bm25"]', '.sg-sync-progress[data-state="cancelled"]'],
    info: [
      '.gm-vault-banner[data-status="404"]', '.gm-vault-banner[data-status="offline"]',
      '.gm-send-status[data-state="queued"]', '.sg-sync-progress[data-state="running"]',
    ],
    warning: [
      '.gm-vault-banner[data-status="412"]', '.gm-vault-banner[data-status="409"]',
      '.gm-vault-capacity[data-state="warning"]', '.gm-vault-staleness[data-state="review"]',
      '.gm-rag-badge[data-mode="degraded"]', '.gm-inspector-truncated', '.gm-send-status[data-state="timeout"]',
      '.sg-sync-disclosure', '.sg-sync-progress[data-state="backoff"]',
    ],
    danger: [
      '.gm-vault-banner[data-status="422"]', '.gm-vault-capacity[data-state="exceeded"]',
      '.gm-vault-staleness[data-state="expired"]', '.gm-send-bytes[data-state="exceeded"]',
      '.gm-send-status[data-state="error"]', '.sg-sync-progress[data-state="error"]',
    ],
    success: [
      '.gm-rag-badge[data-mode="hybrid"]', '.gm-send-status[data-state="sent"]', '.sg-sync-progress[data-state="complete"]',
    ],
  };
  const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)];
  for (const [tone, selectors] of Object.entries(states)) {
    for (const selector of selectors) {
      expect(rules.some(([, names, body]) =>
        names.split(",").some(name => name.trim() === selector) &&
        body.includes(`var(--status-${tone}-bg)`) && body.includes(`var(--status-${tone}-fg)`)
      ), `${selector} should use the ${tone} colors`).toBe(true);
    }
  }
});

test("Memory v2 controls support narrow screens, keyboard focus and reduced motion", () => {
  const css = memoryStyles();
  for (const selector of [
    ".gm-vault-filters", ".gm-vault-scope", ".gm-vault-type", ".gm-vault-note", ".gm-vault-editor textarea",
    ".gm-vault-capacity progress", '.gm-vault-dream[data-mode="dry_run"]', ".gm-inspector-drawer",
    '.gm-inspector-tabs [aria-selected="true"]', ".gm-inspector-raw > summary", ".gm-inspector-raw[open] pre",
    ".gm-inspector-pager", ".gm-send-dialog", '.gm-send-strategy [aria-checked="true"]', ".gm-send-counts",
    ".sg-sync-report", ".sg-sync-progress progress", ".gm-dropdown-trigger", ".gm-dropdown-menu",
    '.gm-dropdown-option[aria-selected="true"]', ".gm-markdown-lite pre", ".gm-markdown-lite code",
    ".gm-markdown-lite :is(ul, ol)", ".gm-markdown-lite table", ".gm-markdown-lite a",
  ]) expect(css).toContain(selector);
  expect(css).toMatch(/\.gm-inspector-drawer[^{}]*:focus-visible\s*\{[^}]*outline:\s*var\(--focus-ring\)/);
  const narrow = css.match(/@media\s*\(max-width:[^)]+\)\s*\{([\s\S]*?)\n\}/)?.[1];
  expect(narrow).toMatch(/\.gm-vault-body\s*\{[^}]*grid-template-columns:\s*minmax\(0, 1fr\)/);
  expect(narrow).toMatch(/\.gm-send-strategy[^{}]*\{[^}]*flex-basis:\s*100%/);
  expect(css).toMatch(/@media\s*\(prefers-reduced-motion: reduce\)\s*\{[^{}]*\.gm-inspector-tabs[^{}]*\{[^}]*transition:\s*none/);
});
