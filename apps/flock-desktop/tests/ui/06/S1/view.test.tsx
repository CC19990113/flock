import { createRef, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { DesktopProvider, assertMessageParity, type Desktop } from "../../../../src/runtime";
import { SessionGraphView } from "../../../../src/components/SessionGraphView";
import { UiTooltipProvider } from "../../../../src/components/ui";
import { SessionGraphPage, SharedSessionGraphPage, SyncWizard, selectProgress } from "../../../../src/features/sessiongraph";
import * as sync from "../../../../src/features/sessiongraph/sync/view";
import { reduceQuery, type QueryState } from "../../../../src/features/sessiongraph/query/model";
import { AnchorInspector, eventText } from "../../../../src/features/sessiongraph/query/view/AnchorInspector";
import { ResultList } from "../../../../src/features/sessiongraph/query/view/ResultList";
import { layoutFor } from "../../../../src/features/sessiongraph/query/view/SessionGraphPage";
import { queryMessages } from "../../../../src/features/sessiongraph/query/view/messages";
import type { Workspace } from "../../../../src/features/sessiongraph/query/view/useQueryWorkspace";
import { filters, raw, recall, untagged, warning, windowPage } from "./cases";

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
    const html = render(<SharedSessionGraphPage online onOpenWizard={vi.fn()} />);
    expect(html).toContain('role="search"');
    expect(html).toContain('type="search"');
    expect(html).toContain('role="radiogroup"');
    expect(html).not.toMatch(/data-query-preview|<canvas|<style/);
    const memory = render(<SessionGraphPage online onOpenWizard={vi.fn()} />);
    expect(memory).toContain('class="gm-shell');
    expect(memory).toContain('class="gm-search-input"');
    expect(memory).toContain('class="gm-mode-seg"');
    expect(memory).toContain('class="btn btn-primary gm-submit-btn');
    expect(memory).not.toContain("data-query-layout");
    const standalone = render(<SessionGraphView online />);
    expect(standalone).toContain('class="gm-feed-pane');
    expect(standalone).toContain('class="gm-inspector-pane"');
  });

  it.each([[759, "single"], [760, "drawer"], [1099, "drawer"], [1100, "inline"]] as const)(
    "uses the content width at %i", (width, expected) => expect(layoutFor(width)).toBe(expected));

  it.each([
    ["R17", SessionGraphPage],
    ["R18", SharedSessionGraphPage],
  ] as const)("%s renders known and unknown progress and retires completed runs", (_, Page) => {
    const progress = {
      run_id: "test", phase: "parsing", processed_sessions: 2, total_sessions: 4,
      elapsed_ms: 200, per_source: [], recent_items: [], entries_indexed: 3,
    };
    const html = render(<Page online syncing progress={progress} />);
    expect(html).toContain('aria-valuenow="50"');
    expect(html).toContain("50%");
    const unknown = render(<Page online syncing />);
    expect(unknown).toContain('role="progressbar"');
    expect(unknown).not.toContain("aria-valuenow");
    const discovering = render(<Page online syncing progress={{ ...progress, total_sessions: 0, processed_sessions: 0 }} />);
    expect(discovering).toContain('data-state="indeterminate"');
    expect(discovering).not.toContain("aria-valuenow");
    const writing = render(<Page online syncing progress={{ ...progress, phase: "writing", phase_progress: 50 }} />);
    expect(writing).toContain('aria-valuenow="96"');
    const done = render(<Page online syncing progress={{ ...progress, phase: "done" }} />);
    expect(done).not.toContain('role="progressbar"');
    const failed = render(<Page online progress={{ ...progress, phase: "error", error: "sync failed" }} />);
    expect(failed).toContain('role="alert"');
    expect(failed).toContain("sync failed");
    expect(failed).not.toContain('role="progressbar"');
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
