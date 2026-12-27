import { createRef, type ComponentProps, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { DesktopProvider, assertMessageParity, type Desktop } from "../../../../src/runtime";
import { MemoryFeed } from "../../../../src/components/memory/MemoryFeed";
import { api } from "../../../../src/api";
import { MemoryCommandDeck } from "../../../../src/components/memory/MemoryCommandDeck";
import { MemoryDashboard } from "../../../../src/components/memory/MemoryDashboard";
import { UiTooltipProvider } from "../../../../src/components/ui/Tooltip";
import { readFeedPage, type FeedResponse } from "../../../../src/features/sessiongraph/query/model/feed";
import { SessionGraphView } from "../../../../src/components/SessionGraphView";
import { SessionGraphPage, SyncWizard, selectProgress } from "../../../../src/features/sessiongraph";
import * as sync from "../../../../src/features/sessiongraph/sync/view";
import { reduceQuery, type QueryState } from "../../../../src/features/sessiongraph/query/model";
import { AnchorInspector, eventText } from "../../../../src/features/sessiongraph/query/view/AnchorInspector";
import { ResultList } from "../../../../src/features/sessiongraph/query/view/ResultList";
import { layoutFor } from "../../../../src/features/sessiongraph/query/view/SessionGraphPage";
import { queryMessages } from "../../../../src/features/sessiongraph/query/view/messages";
import type { Workspace } from "../../../../src/features/sessiongraph/query/view/useQueryWorkspace";
import { filters, raw, recall, search, timeline, untagged, warning, windowPage } from "./cases";

const desktop: Desktop = {
  scopeId: 7, route: { tab: "sessiongraph" }, online: true, paused: false, sleeping: false,
  navigate: vi.fn(), subscribeWs: vi.fn(),
};

function render(content: ReactNode) {
  return renderToStaticMarkup(<PreferencesProvider>
    <DesktopProvider value={desktop}><UiTooltipProvider>{content}</UiTooltipProvider></DesktopProvider>
  </PreferencesProvider>);
}

function listed(response: unknown = recall) {
  const loading = reduceQuery(undefined, { type: "submit", snapshot: filters });
  return reduceQuery(loading, { type: "resolve", ticket: loading.list.pending!, response });
}

function workspace(state: QueryState): Workspace {
  return {
    state, draft: filters, submit: vi.fn(), select: vi.fn(), change: vi.fn(),
    dispatch: vi.fn(), online: true, listRef: createRef<HTMLDivElement>(),
  };
}

function list(state: QueryState) {
  return render(<ResultList workspace={workspace(state)} onOpen={vi.fn()} />);
}

function inspect(state: QueryState) {
  return render(<AnchorInspector workspace={workspace(state)} drawer={false} onClose={vi.fn()} />);
}

function preview(state = listed()) {
  return reduceQuery(state, { type: "openPreview", key: state.list.data!.rows[0].key });
}

describe("SessionGraph view contract", () => {
  it("re-exports exactly S2 and retains both page entries", () => {
    expect(selectProgress).toBe(sync.selectProgress);
    expect(SyncWizard).toBe(sync.SyncWizard);
    expect(SessionGraphView).not.toBe(SessionGraphPage);
    assertMessageParity(queryMessages.en, queryMessages["zh-CN"]);
    const html = render(<SessionGraphPage online onOpenWizard={vi.fn()} />);
    expect(html).toContain('role="search"');
    expect(html).toContain('type="search"');
    expect(html).toContain('role="radiogroup"');
    expect(html).not.toMatch(/data-query-preview|<canvas|<style/);
    expect(render(<SessionGraphView online />)).toContain('class="page-scroll"');
  });

  it.each([[759, "single"], [760, "drawer"], [1099, "drawer"], [1100, "inline"]] as const)(
    "uses the content width at %i", (width, expected) => expect(layoutFor(width)).toBe(expected));

  it("shows the same progress as S2 and leaves unknown totals unmeasured", () => {
    const progress = {
      run_id: "test", phase: "parsing", processed_sessions: 2, total_sessions: 4,
      elapsed_ms: 200, per_source: [], recent_items: [], entries_indexed: 3,
    };
    const html = render(<SessionGraphPage online syncing progress={progress} />);
    expect(html).toContain('aria-valuenow="50"');
    expect(html).toContain("50%");
    const unknown = render(<SessionGraphPage online syncing />);
    expect(unknown).toContain('role="progressbar"');
    expect(unknown).not.toContain("aria-valuenow");
  });

  it("keeps both node identities and makes the ranking signals a keyboard disclosure", () => {
    const html = list(listed());
    expect(html.match(/data-query-row/g)).toHaveLength(2);
    expect(html).toContain("hub-e");
    expect(html).toContain("hub-w");
    expect(html).toMatch(/<summary>[^<]+<\/summary>/);
    expect(html).toMatch(/BM25[^<]*#2/);
    expect(html).toMatch(/Unavailable|暂无数据/);
    expect(html).not.toMatch(/BM25 fallback|已降级/);
  });

  it("announces fallback and partial failures independently, even on an empty page", () => {
    const html = list(listed({
      ...recall, cards: [], total: 0, degraded: true, remoteErrors: [warning], truncated: false,
    }));
    expect(html).toMatch(/BM25 fallback|已降级/);
    expect(html).toContain("South");
    expect(html).toContain("timeout");
    expect(html).not.toContain("data-query-row");
  });

  it("keeps prior rows with a visible warning for a malformed refresh", () => {
    const loading = reduceQuery(listed(), { type: "submit", snapshot: filters });
    const html = list(reduceQuery(loading, {
      type: "resolve", ticket: loading.list.pending!, response: { operation: "recall" },
    }));
    expect(html).toContain('role="alert"');
    expect(html).toContain("hub-e");
    expect(html).toMatch(/last successful read|上次成功读取/);
  });

  it("offers a new query rather than opening an ambiguous legacy anchor", () => {
    const html = inspect(preview(listed({ ...recall, cards: [untagged] })));
    expect(html).toMatch(/single node|单个节点/);
    expect(html).not.toContain('type="checkbox"');
  });

  it("reveals context, folded tool and raw event in order and removes it on collapse", () => {
    const opening = preview();
    expect(inspect(opening)).not.toContain("data-match");
    const ready = reduceQuery(opening, { type: "resolve", ticket: opening.preview!.pending!, response: windowPage });
    const folded = inspect(ready);
    expect(folded).toContain('data-match="true"');
    expect(folded).toContain("running");
    expect(folded).not.toContain("command");
    const request = reduceQuery(ready, { type: "openEvent", seq: 11 });
    const expanded = reduceQuery(request, { type: "resolve", ticket: request.preview!.event!.pending!, response: raw });
    expect(inspect(expanded)).toContain("command");
    expect(inspect(reduceQuery(expanded, { type: "closeEvent" }))).not.toContain("command");
    expect(eventText({ seq: 9, time: 1, type: "test", record: "original" })).toBe("original");
  });
});

describe("memory workbench states", () => {
  // The assertions below exercise English labels, independent of the host locale.
  beforeEach(() => { vi.stubGlobal("navigator", { language: "en-US" }); });
  afterEach(() => { vi.unstubAllGlobals(); });

  const status = {
    operation: "status" as const, indexed: true, entries: 12, sessions: 2,
    indexPath: "", liveSessions: 1, workspaces: 1, bytes: 300,
  };
  it.each([
    [{ schemaVersion: 7 }, "v7"],
    [{ schema_version: 7 }, "v7"],
    [{ schemaVersion: 5 }, "v5"],
    [{}, null],
  ] as const)("renders the reported schema in the command deck for %j", async (version, badge) => {
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue(Response.json({ ...status, ...version })));
    const html = render(<MemoryCommandDeck
      online status={await api.sessionGraphStatus()} query="" searchMode="recall" timeRange="all"
      sourceFilter="" workspaceFilter="" nodeFilter="local" roleFilter="" errorsOnly={false}
      hasActiveFilters={false} hasWorkspaces={false} hasRemoteHubs={false}
      sourceOptions={[]} workspaceOptions={[]} nodeOptions={[]} searchInputRef={createRef<HTMLInputElement>()}
      searching={false} reindexing={false} reindexNotice={null} errorMsg={null}
      onQueryChange={vi.fn()} onClearQuery={vi.fn()} onSubmit={vi.fn()} onModeChange={vi.fn()}
      onSourceChange={vi.fn()} onWorkspaceChange={vi.fn()} onTimeRangeChange={vi.fn()}
      onNodeChange={vi.fn()} onRoleChange={vi.fn()} onErrorsOnlyChange={vi.fn()}
      onResetFilters={vi.fn()} onReindex={vi.fn()} onDismissNotice={vi.fn()} entryKindLabel={kind => kind}
    />);
    const pill = html.match(/<span class="gm-engine-pill mono"[^>]*>([^<]*)<\/span>/);
    expect(pill && pill[1]).toBe(badge);
  });

  function feedHtml(response: FeedResponse, props: Partial<ComponentProps<typeof MemoryFeed>> = {}) {
    const timelineMode = response.operation === "timeline";
    return render(<UiTooltipProvider>
      <MemoryFeed
        online status={status} searchMode={response.operation === "timeline" ? "recall" : response.operation}
        activeQuery={timelineMode ? "" : "build"} sourceFilter="" workspaceFilter=""
        recentSearches={[]} sourceStats={[]} topWorkspaces={[]} totalSourceSessions={0}
        feed={readFeedPage(response, 0)} errorMsg={null} continuationError={null}
        onRetry={vi.fn()} onRetryNode={vi.fn()} searching={false} loadingMoreResults={false}
        selected={null} copiedKey={null} onQuickQuery={vi.fn()} onClearHistory={vi.fn()}
        onSourceChange={vi.fn()} onWorkspaceChange={vi.fn()} onSelectRecent={vi.fn()}
        onSelectRecallCard={vi.fn()} onSelectHit={vi.fn()} onSelectSessionById={vi.fn()}
        onLoadMoreResults={vi.fn()} onTraceFile={vi.fn()} onCopyText={vi.fn()} onShareMemory={vi.fn()}
        sourceLabel={source => source} entryKindLabel={kind => kind} {...props}
      />
    </UiTooltipProvider>);
  }

  it("requires an explicit boolean vector signal and honors snake_case responses", () => {
    for (const response of [
      recall, { ...recall, vectorStatus: "ready", vectorCount: 9 },
      { ...recall, vectorUsed: false, vector_used: true },
      { ...recall, vectorUsed: "true" as unknown as boolean },
    ]) {
      const html = feedHtml(response);
      expect(html).toContain("BM25");
      expect(html).not.toContain("Hybrid · 512d RRF");
    }
    expect(feedHtml({ ...recall, vector_used: true, vector_count: 2 })).toContain("Hybrid · 512d RRF (2)");
    expect(feedHtml({ ...recall, vectorUsed: true })).toContain("Hybrid · 512d RRF");
    expect(feedHtml({ ...recall, vector_used: false, degraded_reason: "offline index" }))
      .toContain("BM25 · offline index");
  });

  it.each([true, false])("refreshes ranking evidence even with no new cards (empty=%s)", empty => {
    const first = readFeedPage({ ...recall, vectorUsed: true, vectorCount: 7 }, 0);
    const page = readFeedPage({
      ...recall, cards: empty ? [] : recall.cards, vector_used: false,
      degraded: true, degraded_reason: "index offline",
    }, first.nextOffset!, first);
    const html = feedHtml(recall, { feed: page });
    expect(html).not.toContain("Hybrid · 512d RRF");
    expect(html).toContain("BM25 · index offline");
    expect(page.vectorCount).toBeUndefined();
    expect(page.totalChars).toBe(first.totalChars);
    expect(page.estimatedTokens).toBe(first.estimatedTokens);
    expect(page.cards).toEqual(first.cards);
  });

  it("renders offline and error states before empty results or stale budgets", () => {
    const empty = { ...recall, cards: [], truncated: false, total: 0 };
    const failed = feedHtml(empty, { errorMsg: "503 unavailable" });
    expect(failed).toContain("503 unavailable");
    expect(failed).not.toMatch(/gm-empty-inline|gm-token-pill|No matching entries/);
    const offline = feedHtml(empty, { online: false, errorMsg: "503 unavailable" });
    expect(offline).toContain("Offline");
    expect(offline).not.toMatch(/503|gm-empty-inline|gm-token-pill/);
    const loading = feedHtml(empty, { searching: true });
    expect(loading).not.toMatch(/gm-empty-inline|gm-token-pill/);
    const dashboard = render(<UiTooltipProvider><SessionGraphView online={false} /></UiTooltipProvider>);
    expect(dashboard).toMatch(/gm-submit-btn" disabled/);
    expect(dashboard).not.toContain("gm-empty-inline");
  });

  it.each([true, false])("shows a stalled cursor outside the row branch (empty=%s) and retains retry errors", empty => {
    const page = readFeedPage({ ...recall, cards: [], total: 10 }, empty ? 0 : 2,
      empty ? undefined : readFeedPage(recall, 0));
    const stalled = feedHtml(recall, { feed: page });
    expect(stalled).toContain("Result cursor stalled");
    expect(stalled).toContain("Retry page");
    expect(stalled.includes("gm-recall-card")).toBe(!empty);
    const failed = feedHtml(recall, { feed: page, continuationError: "503 retry failed" });
    expect(failed).toContain("503 retry failed");
    expect(failed).toContain("Retry page");
    expect(failed).not.toContain("gm-empty-inline");
  });

  it.each<FeedResponse>([
    recall, search, timeline, {
      operation: "touched", total: 1, truncated: false,
      files: [{ path: "main.ts", count: 1, lastAt: 5, sessionIds: ["shared"], tools: [], nodeId: "hub-e" }],
    },
  ])("offers node-specific retries alongside $operation data", response => {
    const html = feedHtml({ ...response, remoteErrors: [warning], degraded: true, degradedReason: "partial read" });
    expect(html).toContain("partial read");
    expect(html).toContain("Retry South");
    expect(html).toContain("timeout");
    expect(html).toContain("data-memory-row");
  });

  it("shows Hub diagnostics and disables retries for non-retryable failures", () => {
    const remoteErrors = [{ ...warning, error: "permission denied", code: "FED_PERMISSION_DENIED",
      status: 403, retryable: false }];
    const html = feedHtml({ ...recall, remoteErrors });
    expect(html).toContain("South: permission denied · 403 · FED_PERMISSION_DENIED");
    expect(html).toMatch(/<button[^>]*title="Retry South"[^>]*disabled/);
  });

  it("announces dashboard failures and degraded nodes even without any cards", () => {
    const html = render(<UiTooltipProvider>
      <MemoryDashboard
        online status={status} sourceStats={[]} totalSourceSessions={0} sourceFilter=""
        warnings={{ degraded: true, remoteErrors: [warning] }} busy={false} errorMsg="503 history"
        onRetry={vi.fn()} onRetryNode={vi.fn()} recentErrors={[]} recentErrorsLoading={false}
        onSourceChange={vi.fn()} onSelectErrorCard={vi.fn()} sourceLabel={source => source}
      />
    </UiTooltipProvider>);
    expect(html).toContain("Retry South");
    expect(html).toContain("503 history");
    expect(html).toContain('role="status"');
  });
});
