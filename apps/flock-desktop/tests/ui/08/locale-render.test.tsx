import { act, createRef, type ReactNode, type ComponentProps } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { api } from "../../../src/api";
import { getMessages } from "../../../src/i18n";
import { DesktopProvider } from "../../../src/runtime";
import { GoalsView } from "../../../src/components/GoalsView";
import { SessionGraphView } from "../../../src/components/SessionGraphView";
import { MemoryCommandDeck } from "../../../src/components/memory/MemoryCommandDeck";
import { MemoryDashboard } from "../../../src/components/memory/MemoryDashboard";
import { MemoryFeed } from "../../../src/components/memory/MemoryFeed";
import { memoryError } from "../../../src/components/memory/memoryMessages";
import { MemoryVaultPanel } from "../../../src/components/memory/MemoryVaultPanel";
import { MemoryInspector } from "../../../src/components/memory/MemoryInspector";
import { RAW_PREVIEW_CHARS } from "../../../src/components/memory/inspectorDecoder";
import { SendMemoryDialog } from "../../../src/components/memory/SendMemoryDialog";
import { readFeedPage } from "../../../src/features/sessiongraph/query/model/feed";
import { SessionGraphWizard } from "../../../src/components/SessionGraphWizard";
import { SyncWizard } from "../../../src/features/sessiongraph/sync/view";
import { syncMessages } from "../../../src/features/sessiongraph/sync/view/messages";
import * as hooks from "../../../src/features/sessiongraph/sync/view/useSyncWizard";
import type { SessionGraphProgressPayload } from "../../../src/types";
import { session, windowPage, raw, recall, search } from "../06/S1/cases";
import { createHost } from "../06/S2/mount";
import { goalDetail, hub, note, noteId, path, peer, progress, sources, status, title, vault } from "./localeFixtures";

let locale: "en" | "zh-CN";
vi.mock("../../../src/PreferencesContext", () => ({
  usePreferences: () => ({ t: getMessages(locale), resolvedLocale: locale, reducedMotion: true }),
}));
// Keep portal content and tooltip text in the rendered tree in the Node suite.
vi.mock("../../../src/components/ui/Dialog", () => {
  const Panel = ({ title, children, footer }: { title: ReactNode; children: ReactNode; footer: ReactNode }) =>
    <div><h2>{title}</h2>{children}{footer}</div>;
  return { Dialog: Panel, ModalDialog: Panel, Drawer: Panel };
});
vi.mock("../../../src/components/ui/Tooltip", () => ({
  UiTooltipProvider: ({ children }: { children: ReactNode }) => children,
  UiTooltip: ({ children, content }: { children: ReactNode; content: ReactNode }) =>
    <>{children}<span role="tooltip">{content}</span></>,
}));

const bareKey = /\b(?:app|nav|sg|sessiongraph|memory|vault|inspector|wizard|sync|goals?|common|errors?|settings?|rooms?|connections?)\.(?!db\b|sqlite\b|md\b|com\b|org\b|net\b)[a-z][\w.-]{2,}/;
const broken = /\b(?:undefined|null|NaN|Infinity|Invalid Date)\b|\[object Object\]|\{\{[^}]*\}\}|\{[a-zA-Z_]\w*\}/;
const singular = /\b1 (?:notes|items|files|days|failures|sessions|entries|workspaces|cards|turns|sources|tasks|results|matches|tokens|characters|chars|bytes)\b/i;
const technical = /\b(?:BM25|RRF|RAG|v7|ETag|SHA-256|MEMORY\.md|UTF-8|JSON|HTTP|API|WS|URL|ID|SQLite|CLI|MCP|DAG|ASCII|UTC|KB|MB|GB|KiB|MD|Markdown|Auto-Dream|Codex|Claude|Ctrl|Esc|Tab|Shift|Enter|Hub|SessionGraph|CG|seq)\b/gi;
const fixture = /\b(?:sample-check|sample-note|sample-error|example-goal|example-room|hub-e|shared|human|created|tool|step-\d+|running|build|east|timeout|South|demo|other)\b/g;

const rawPreview = "x".repeat(RAW_PREVIEW_CHARS);

function audit(parts: string[]) {
  const issues = new Set<string>();
  for (const part of parts) {
    const text = part.trim();
    if (!text) continue;
    if (bareKey.test(text) || broken.test(text) || (locale === "en" && singular.test(text))) issues.add(text);
    // Only remove known user data. A Chinese UI label next to a fixture must still fail in English.
    const ui = text.replaceAll(rawPreview, "").replaceAll("example-hub-re…", "")
      .replaceAll(path, "").replaceAll(path.split("\\").at(-1)!, "").replaceAll(title, "").replaceAll(hub, "").replaceAll(noteId, "");
    if (locale === "en" && /\p{Script=Han}/u.test(ui)) issues.add(ui);
    if (locale === "zh-CN" && !/\p{Script=Han}/u.test(ui) &&
        /[a-zA-Z]{2,}/.test(ui.replace(technical, "").replace(fixture, ""))) issues.add(ui);
  }
  expect.soft([...issues].map(issue => issue.slice(0, 145))).toEqual([]);
}

function show(node: ReactNode) {
  const html = renderToStaticMarkup(node);
  const text = html.split(/<[^>]+>/g).map(part => part.replaceAll("&amp;", "&").replaceAll("&#x27;", "\u0027"));
  const attrs = Array.from(html.matchAll(/\s(?:aria-label|aria-valuetext|title|placeholder|alt)="([^"]*)"/g), m => m[1]);
  audit([...text, ...attrs]);
  return { html, text: text.join(" ").replace(/\s+/g, " ") };
}

const noop = () => {};
const identity = (label: string) => label;
const shared = {
  online: true, status, sourceFilter: "", sourceStats: status.bySource!, totalSourceSessions: 1,
  onSourceChange: noop, sourceLabel: identity, onRetry: noop, onRetryNode: noop,
};
const dashboard = { ...shared, busy: false, recentErrors: [], recentErrorsLoading: false, onSelectErrorCard: noop };
const feed = {
  ...shared, searchMode: "recall", activeQuery: "", workspaceFilter: "", recentSearches: [], topWorkspaces: [],
  errorMsg: null, continuationError: null, searching: false, loadingMoreResults: false, selected: null, copiedKey: null,
  onQuickQuery: noop, onClearHistory: noop, onWorkspaceChange: noop, onSelectRecent: noop, onSelectRecallCard: noop,
  onSelectHit: noop, onSelectSessionById: noop, onLoadMoreResults: noop, onTraceFile: noop, onCopyText: noop,
  onShareMemory: noop, entryKindLabel: (kind: string) => (getMessages(locale).sessiongraph.entryKinds as Record<string, string>)[kind] ?? kind, onOpenWizard: noop,
} satisfies ComponentProps<typeof MemoryFeed>;
const deck = {
  ...feed, query: "sample-note", timeRange: "all", nodeFilter: "local", roleFilter: "", errorsOnly: false,
  hasActiveFilters: true, hasWorkspaces: true, hasRemoteHubs: true, sourceOptions: [], workspaceOptions: [],
  nodeOptions: [{ value: "local", label: hub }], reindexing: false, reindexNotice: null, searchInputRef: createRef<HTMLInputElement>(),
  onQueryChange: noop, onClearQuery: noop, onSubmit: noop, onModeChange: noop, onTimeRangeChange: noop,
  onNodeChange: noop, onRoleChange: noop, onErrorsOnlyChange: noop, onResetFilters: noop, onReindex: noop, onDismissNotice: noop,
} satisfies ComponentProps<typeof MemoryCommandDeck>;

describe.each(["en", "zh-CN"] as const)("%s rendered surfaces", lang => {
  const zh = lang === "zh-CN";
  beforeEach(() => { locale = lang; });

  it.each([true, false])("mounts the full workbench (online=%s)", online => {
    const { html, text } = show(<SessionGraphView online={online} onOpenWizard={noop} />);
    for (const section of ["gm-command-deck", "gm-feed-pane", "gm-dashboard"]) expect(html).toContain(section);
    expect(text).toContain(online ? getMessages(lang).sessiongraph.searching : zh ? "离线" : "Offline");
  });

  it("offers a local rebuild only for an old index and disables it during sync", () => {
    const old = { ...status, indexed: false, needsRebuild: true, schemaVersion: 3 };
    const messages = getMessages(lang).sessiongraph;
    const local = show(<MemoryFeed {...feed} status={old} onReindex={noop} />);
    expect(local.text).toContain(messages.rebuildHint);
    expect(local.text).toContain(messages.reindexBtn);
    const busy = show(<MemoryFeed {...feed} status={old} onReindex={noop} indexBusy />);
    expect(busy.html).toMatch(/<button[^>]+disabled/);
    expect(busy.text).toContain(messages.reindexing);
    const remote = show(<MemoryFeed {...feed} status={old} />);
    expect(remote.text).toContain(messages.rebuildRemoteHint);
    expect(remote.html).not.toContain("<button");
  });

  it("shows Hub error details while keeping plain-text diagnostics readable", () => {
    expect(memoryError('{"error":"Invalid index status","retryable":false}', lang))
      .toBe(zh ? "索引状态无效" : "Invalid index status");
    expect(memoryError('{"message":"Disk full"}', lang)).toBe("Disk full");
    expect(memoryError('{"error":{},"code":"SESSIONGRAPH_IO"}', lang)).toBe("SESSIONGRAPH_IO");
    expect(memoryError("{unparsed", lang)).toBe("{unparsed");
    expect(memoryError(null, lang)).toBeNull();
  });

  it("localizes query controls, empty, error, partial and populated feeds", () => {
    for (const mode of ["recall", "search", "touched"] as const) {
      expect(show(<MemoryCommandDeck {...deck} searchMode={mode} />).html)
        .toContain(zh ? "清空查询" : "Clear query");
    }
    const error = show(<><MemoryFeed {...feed} errorMsg="sample-error" />
      <MemoryDashboard {...dashboard} errorMsg="sample-error" /></>);
    expect(error.text).toContain(zh ? "无法加载记忆" : "Unable to load memory");
    expect(show(<MemoryFeed {...feed} status={{ ...status, indexed: false }} />).text)
      .toContain(getMessages(lang).sessiongraph.notIndexedCta);
    for (const response of [recall, { ...recall, cards: recall.cards.slice(0, 1), vectorUsed: true, estimatedTokens: 1, totalChars: 1 }, search]) {
      const page = readFeedPage(response, 0);
      const { html } = show(<MemoryFeed {...feed} searchMode={response.operation} activeQuery="build"
        feed={{ ...page, remoteErrors: [{ hubId: hub, displayName: hub, error: "sample-error" }] }} />);
      expect(html).toContain(hub);
      expect(html).toContain('role="alert"');
    }
    const page = readFeedPage({ operation: "timeline", truncated: false,
      sessions: [{ ...session, title, workspace: path, turns: 1, entries: 1 }] }, 0);
    expect(show(<MemoryFeed {...feed} feed={page} />).html).toContain(path);
    show(<MemoryFeed {...feed} feed={{ ...page, sessions: [] }} />);
    show(<MemoryFeed {...feed} searchMode="touched" feed={{ ...page,
      files: [{ path, count: 1, lastAt: 1, tools: [], sessionIds: ["shared"] }] }} />);
  });

  it.each([
    [-1, "0 B"], [-0, "0 B"], [0, "0 B"], [NaN, "0 B"], [Infinity, "0 B"],
    [1.5, "1.5 B"], [512, "512 B"], [1023, "1023 B"], [1024, "1.0 KB"], [1025, "1.0 KB"],
    [25000, "24.4 KB"], [1048524, "1023.9 KB"], [1048525, "1.0 MB"],
    [1048575, "1.0 MB"], [1048576, "1.0 MB"], [1572864, "1.5 MB"],
    [1073741823, "1.00 GB"], [1073741824, "1.00 GB"], [Number.MAX_SAFE_INTEGER, "8388608.00 GB"],
  ] as const)("formats %s bytes and carries rounded units", (bytes, label) => {
    const { html } = show(<MemoryDashboard {...dashboard} status={{ ...status, bytes }} />);
    expect(html.includes(">" + label + "</span>"), label).toBe(true);
  });

  it.each([-0, 0, 1, 1.5, 2, 1000, Number.MAX_SAFE_INTEGER])("formats %s indexed records and digests", count => {
    const { text } = show(<MemoryCommandDeck {...deck} status={{ ...status, sessions: count, entries: count,
      digests: count, workspaces: count }} />);
    expect(text).toContain(zh ? count + " 个会话" : count + (count === 1 ? " session" : " sessions"));
    expect(text).toContain(zh ? count + " 卡" : count + (count === 1 ? " card" : " cards"));
  });


  it.each([-1, NaN, Infinity])("does not interpolate invalid index counts (%s)", count => {
    const invalid = { ...status, sessions: count, entries: count, digests: count, workspaces: count };
    const { text } = show(<MemoryCommandDeck {...deck} status={invalid} />);
    expect(text).toContain(zh ? "— 个会话" : "— sessions");
    expect(text).not.toContain("-1");
    const { html } = show(<MemoryDashboard {...dashboard} status={invalid} />);
    expect(html.match(/class="gm-kpi-val mono">—</g)).toHaveLength(3);
  });

  const vaultLang = zh ? "zh" : "en";
  it.each([-1, 0, 1, 2])("keeps the selected note's review threshold local (%i)", async days => {
    const ui = await mount(<MemoryVaultPanel lang={vaultLang} client={async () => Response.json({
      ...vault, total: 1, notes: [{ ...note, staleness_days: days }],
    })} />);
    const selected = ui.nodes().find(node => node.attrs?.get("aria-pressed") === "true")!;
    const text = ui.content(selected);
    if (days < 0) expect(text).not.toMatch(/Review after|过期阈值|-1/);
    else expect(text).toContain(zh ? "过期阈值 " + days + " 天" : "Review after " + days + (days === 1 ? " day" : " days"));
    ui.audit();
  });
  it("intersects all four scopes and kinds and shows localized capacity and stale thresholds", async () => {
    const scopes = ["global", "workspace", "agent", "shared"];
    const kinds = ["user", "feedback", "project", "reference"];
    const notes = scopes.flatMap(scope => kinds.map((type, i) => ({
      ...note, scope, type, id: scope + type, staleness_days: [0, 1, 2, 1000][i],
    })));
    const ui = await mount(<MemoryVaultPanel lang={vaultLang}
      client={async () => Response.json({ ...vault, notes, total: notes.length })} />);
    expect(ui.text()).toContain(zh ? "已达到或超过上限" : "Limit reached or exceeded");
    expect(ui.text()).toContain("80%");
    expect(ui.role("progressbar")[1].attrs.get("aria-valuetext")).toContain("25001 / 25000");
    expect(ui.role("progressbar").map(n => n.attrs.get("aria-valuenow"))).toEqual(["160", "25000"]);
    for (const n of [0, 1, 2, 1000]) {
      expect(ui.text()).toContain(zh ? "过期阈值 " + n + " 天" : "Review after " + n + (n === 1 ? " day" : " days"));
    }
    const tabs = ui.role("tab");
    expect(tabs.map(ui.content)).toEqual(zh
      ? ["全部", "全局", "工作区", "智能体", "共享", "全部", "用户", "反馈", "项目", "参考"]
      : ["All", "Global", "Workspace", "Agent", "Shared", "All", "User", "Feedback", "Project", "Reference"]);
    for (const scope of tabs.slice(1, 5)) {
      await ui.fire(scope);
      for (const kind of tabs.slice(6)) {
        await ui.fire(kind);
        const cards = ui.nodes().filter(n => n.attrs?.get("aria-pressed") === "true");
        expect(ui.nodes().filter(n => n.attrs?.has("aria-pressed"))).toHaveLength(1);
        expect(cards).toHaveLength(1);
        expect(ui.content(cards[0])).toContain(ui.content(scope) + ui.content(kind));
      }
    }
    ui.audit();
  });

  it.each([412, 422])("keeps the draft and translates HTTP %i", async code => {
    const client = vi.fn(async (_url: string, init: RequestInit) => init.method === "POST"
      ? Response.json({ error: "sample-error" }, { status: code }) : Response.json(vault));
    const ui = await mount(<MemoryVaultPanel lang={vaultLang} client={client} />);
    expect(ui.text()).toContain(noteId);
    await ui.click(zh ? "编辑" : "Edit");
    ui.audit();
    await ui.fire(ui.tags("form")[0], "submit");
    expect(new Headers(client.mock.calls[1][1].headers).get("If-Match")).toBe('"first"');
    expect(ui.text()).toContain(code === 412 ? zh ? "版本冲突" : "Version conflict" : zh ? "拒绝写入" : "Write rejected");
    expect(ui.text()).toContain(zh ? "草稿已保留" : "Draft preserved");
    expect(ui.tags("textarea")).toHaveLength(1);
    ui.audit();
  });

  it("renders loading, a dry run, an empty vault and the 404 fallback", async () => {
    expect(show(<MemoryVaultPanel lang={vaultLang} />).text).toContain(zh ? "正在加载记忆库" : "Loading vault");
    const client = vi.fn(async (_url: string, init: RequestInit) => init.method === "POST"
      ? Response.json({ dry_run: true, scanned: 1, duplicates: 0 }) : Response.json({ ...vault, notes: [], total: 0 }));
    const ui = await mount(<MemoryVaultPanel lang={vaultLang} client={client} />);
    expect(ui.text()).toContain(zh ? "没有符合筛选条件" : "No notes match");
    await ui.click(zh ? "预演整合" : "Preview consolidation");
    expect(JSON.parse(String(client.mock.calls[1][1].body))).toMatchObject({ dry_run: true });
    expect(ui.text()).toContain(zh ? "预演预览，未落盘" : "Preview only");
    ui.audit();
    await ui.render(<MemoryVaultPanel key="fallback" lang={vaultLang} client={async () => new Response(null, { status: 404 })} />);
    expect(ui.text()).toContain("404");
    expect(ui.text()).toContain(zh ? "只读" : "read-only");
    ui.audit();
  });

  const inspector = {
    online: true, selected: { ...session, node: "hub-e", title, workspace: path, rowKey: "example",
      aroundSeq: 12, anchorStartSeq: 10, anchorEndSeq: 14 },
    activeQuery: "", inspectorTab: "context", windowTurns: 4, budgetChars: 12000, inspectorFoldTools: true,
    inspectorLoading: false, inspectorLoadingMore: false, inspectorLoadingEarlier: false, inspectorError: null,
    inspectorData: { ...windowPage, prevSeq: 7, entries: [
      { ...windowPage.entries[0], text: "**" + title + "**\n\n```\n" + path + "\n```" },
      windowPage.entries[1],
    ] }, expandedEvents: {}, sessionFiles: null, sessionFilesLoading: false, sessionTrace: null,
    sessionTraceLoading: false, copiedKey: null, inspectorScrollRef: createRef<HTMLDivElement>(),
    onTabChange: noop, onClose: noop, onRefetch: noop, onLoadEarlier: noop, onLoadMore: noop,
    onJumpToAnchor: noop, onToggleRawEvent: noop, onCopyText: noop, onTraceFile: noop, onSelectSessionById: noop,
    onShareMemory: noop, sourceLabel: identity, entryKindLabel: feed.entryKindLabel,
  } satisfies ComponentProps<typeof MemoryInspector>;

  it("renders Markdown, both pagers, truncation, a bounded budget and copy feedback", () => {
    const key = "example:10:1";
    const event = { ...raw.event, data: rawPreview + "tail" };
    const open = { open: true, loading: false, event, error: null };
    const { html, text } = show(<MemoryInspector {...inspector} budgetChars={0} copiedKey={"ev:" + key}
      expandedEvents={{ [key]: open }} />);
    for (const marker of ["gm-inspector-top-pager", "gm-inspector-footer", "gm-md-code-copy",
      "gm-raw-pre", "200K", String(event.data.length), rawPreview]) expect(html.includes(marker), marker.slice(0, 32)).toBe(true);
    expect(html.includes("xtail")).toBe(false);
    expect(text).toContain(getMessages(lang).sessiongraph.copiedBadge);
    expect(text).toContain(getMessages(lang).sessiongraph.budgetTruncatedBadge);
    expect(text).toContain(zh ? "展开全文" : "Show full event");
    expect(show(<MemoryInspector {...inspector} expandedEvents={{ [key]: { ...open, event: null } }} />).html)
      .toContain('role="alert"');
  });

  it("covers Inspector loading, paging, offline, invalid data, files and lineage", () => {
    for (const change of [{ inspectorLoading: true }, { inspectorLoadingEarlier: true }, { inspectorLoadingMore: true }]) {
      expect(show(<MemoryInspector {...inspector} {...change} />).html).toContain('role="status"');
    }
    for (const change of [{ online: false, inspectorData: null, inspectorError: "sample-error" },
      { inspectorData: { ...windowPage, entries: [null] } as unknown as typeof windowPage }]) {
      expect(show(<MemoryInspector {...inspector} {...change} />).html).toContain('role="alert"');
    }
    const files = [{ path, count: 1, lastAt: 1, tools: [], sessionIds: ["shared"] }];
    expect(show(<MemoryInspector {...inspector} inspectorTab="files" sessionFiles={files} />).html).toContain(path);
    show(<MemoryInspector {...inspector} inspectorTab="lineage" />);
  });

  it("renders send strategies, queue and load errors, offline and byte limits", () => {
    const payload = { source: "codex", sessionId: "shared", title, digestText: path, markdownText: title };
    const props = { open: true, payload, rooms: [], peers: [], onClose: noop, onSent: noop };
    const labels = getMessages(lang).sessiongraph.sendMemory;
    const { text } = show(<SendMemoryDialog {...props} online={false} />);
    for (const strategy of Object.values(labels.strategy)) expect(text).toContain(strategy);
    expect(text).toContain(labels.offline);
    expect(show(<SendMemoryDialog {...props} peersLoading />).text).toContain(labels.loading);
    expect(show(<SendMemoryDialog {...props} peersError="sample-error" />).html).toContain('role="alert"');
    expect(show(<SendMemoryDialog {...props} payload={{ ...payload, digestText: title.repeat(120) }} />).text)
      .toContain(labels.overLimit);
  });


  it("switches send strategy, displays the queue hint and recovers from a session load error", async () => {
    const labels = getMessages(lang).sessiongraph.sendMemory;
    const list = vi.spyOn(api, "listPeerSessions").mockRejectedValueOnce({}).mockResolvedValueOnce([]);
    const ui = await mount(<SendMemoryDialog open rooms={[]} peers={[peer]} onClose={noop} onSent={noop}
      payload={{ source: "codex", sessionId: "shared", title, digestText: path }} />);
    expect(ui.text()).toContain(labels.queued);
    await ui.click(labels.strategy.new);
    ui.audit();
    await ui.click(labels.strategy.existing);
    expect(ui.role("alert").map(ui.content).join("")).toContain(labels.sessionError);
    ui.audit();
    await ui.click(labels.retry);
    expect(list).toHaveBeenCalledTimes(2);
    expect(ui.text()).toContain(labels.emptySessions);
    await ui.click(labels.strategy.auto);
    ui.audit();
  });

  it("renders a missing time, stale window and invalid numeric match scores without placeholders", () => {
    const card = { ...recall.cards[0], score: NaN, matchSignals: { bm25Rank: Infinity, vecScore: NaN } };
    expect(() => readFeedPage({ ...recall, cards: [card] }, 0)).toThrow("Invalid memory response");
    // Exercise the view's fallback independently of the wire decoder.
    const page = readFeedPage({ ...recall, cards: [recall.cards[0]] }, 0);
    const rendered = show(<MemoryFeed {...feed} feed={{ ...page, cards: [card] }} activeQuery="build" />);
    expect(rendered.html).toContain('class="gm-score-pill mono">—</span>');
    expect(rendered.html).not.toMatch(/gm-sig-chip (?:bm25|vec) mono/);
    show(<MemoryDashboard {...dashboard} status={{ ...status, indexedAt: undefined }} />);
    expect(show(<MemoryInspector {...inspector} selected={{ ...inspector.selected, sessionId: "other" }} />).html)
      .toContain('role="alert"');
  });

  describe.each([["classic", SessionGraphWizard], ["modern", SyncWizard]] as const)("%s wizard", (name, Wizard) => {
    function wizard(frame: SessionGraphProgressPayload | null, online = true) {
      return show(<DesktopProvider value={{ scopeId: 1, online, paused: false, sleeping: false,
        route: { tab: "rooms" }, navigate: vi.fn(), subscribeWs: vi.fn() }}>
        <Wizard isOpen initialSetup={null} syncing={!!frame} progress={frame} expectedRunId={frame?.run_id ?? null}
          setupError={online ? null : "sample-error"} pollError={online ? null : "sample-error"}
          onRetrySetup={noop} onSyncPending={noop} onSyncStarted={noop} onClose={noop} onOpenSearch={noop} />
      </DesktopProvider>);
    }

    it("renders discovery, empty and selection including a single session", () => {
      expect(wizard(null).text).toContain(getMessages(lang).wizard.discoveringTitle);
      const useReal = hooks.useSyncWizard;
      for (const discovered of [[], sources.slice(0, 1), sources]) {
        vi.spyOn(hooks, "useSyncWizard").mockImplementation(props => ({
          ...useReal(props), stage: "select", scanning: false, discovered, selectedSources: discovered.map(row => row.source),
          selectedSummary: { count: discovered.length, sessions: discovered.reduce((n, row) => n + row.session_count, 0),
            bytes: discovered.length * 1024 },
        }));
        const { html, text } = wizard(null);
        expect(text).toContain(getMessages(lang).wizard.selectTitle);
        if (discovered.length) expect(html).toContain(path);
        if (discovered.length === 1) expect(text).toContain(zh ? "1 个会话" : "1 session");
      }
    });

    it("renders 15 sources, offline polling/setup errors and terminal states", () => {
      const { html } = wizard(progress);
      expect(html).toContain('aria-valuenow="50"');
      if (name === "classic") {
        expect(html.match(/<ellipse /g)).toHaveLength(2);
        expect(html).toContain("<title>" + sources[14].source + " · 2/4</title>");
        expect(html.match(/<text\b[^>]*>[^<]*/g)?.every(node => !node.includes(hub))).toBe(true);
      }
      expect(wizard(progress, false).html.match(/role="alert"/g)).toHaveLength(3);
      expect(wizard({ ...progress, phase: "error", error: "sample-error" }).html).toContain('role="alert"');
      expect(wizard({ ...progress, phase: "idle" }).text).toContain(syncMessages[lang].stopped);
      expect(wizard({ ...progress, phase: "cancelled" }).text).toContain(syncMessages[lang].cancelled);
    });

    it("keeps missing and non-finite telemetry indeterminate", () => {
      const frame = { ...progress, processed_sessions: NaN, entries_indexed: Infinity, elapsed_ms: Infinity };
      expect(wizard(frame).html).not.toContain('aria-valuenow="NaN"');
      const { text } = wizard({ ...progress, processed_sessions: undefined } as unknown as SessionGraphProgressPayload);
      expect(text).toContain("—");
      wizard({ ...frame, phase: "done" });
    });

    it.each([
      [3, 2000, "2.0s", "1.5"], [1, 1000, "1.0s", "1.0"], [-0, 1000, "1.0s", "0.0"],
      [1, 200, "0.2s", "—"], [1, 1.5, "0.0s", "—"], [1, -1, "—", "—"],
      [1, Infinity, "—", "—"], [NaN, 1000, "1.0s", "—"],
      [Number.MAX_VALUE, 300, "0.3s", "—"],
      [Number.MAX_SAFE_INTEGER, Number.MAX_SAFE_INTEGER, "9007199254741.0s", "1000.0"],
    ] as const)("bounds throughput for %s sessions over %s ms", (count, elapsed, duration, rate) => {
      const { html } = wizard({ ...progress, processed_sessions: count, entries_indexed: count, elapsed_ms: elapsed });
      const values = Array.from(html.matchAll(/(?:<dd>|<span class="sg-telemetry-val mono">)([^<]*)</g), match => match[1]);
      expect(values).toHaveLength(4);
      expect(values[3]).toBe(duration);
      expect(values[2].split(" ")[0]).toBe(rate);
      expect(values[1]).not.toBe("-0");
    });

    it.each([0, 1, 2, 1000])("checks completed totals and partial failures for %i sessions", count => {
      const report = {
        indexPath: path, sessions: count, entries: count, workspaces: count, elapsedMs: 1500, bytes: 1024,
        added: 1, updated: 0, removed: 0, skipped: 0, discovered: count, failed: [],
      };
      const noun = count === 1 ? "session" : "sessions";
      const done = wizard({ ...progress, phase: "done", report });
      expect(done.text).toContain("1.5s");
      expect(done.text).toContain(zh ? count + " 个会话" : count + " " + noun);
      const failed = Array.from({ length: count === 1 ? 1 : 2 }, () => ({ path, reason: "sample-error" }));
      const partial = wizard({ ...progress, phase: "done", report: { ...report, failed } });
      expect(partial.text).toContain(zh ? count + " 个会话" : count + " " + noun);
      expect(partial.text).toContain(zh ? "同步部分失败（" + failed.length + " 个会话）"
        : failed.length === 1 ? "Sync completed with 1 failure" : "Sync completed with failures (2)");
      expect(partial.html.match(/<li>/g)).toHaveLength(failed.length);
      expect(partial.html).toContain("<summary>" + (zh ? failed.length + " 个会话未能建立索引" :
        failed.length + " " + (failed.length === 1 ? "session" : "sessions") + " could not be indexed"));
    });
  });

  it("renders empty goals, approval, answer, review, failure, retry, pause, resume and cancel actions", () => {
    const t = getMessages(lang).goals;
    const goals = (detail?: ReturnType<typeof goalDetail>) => show(<GoalsView goals={detail ? [detail] : []}
      selectedGoalId={detail?.goal.id ?? ""} peers={[]} onSelectGoal={noop} onOpenRoom={noop}
      onControlGoal={vi.fn()} onDeleteGoal={vi.fn()} />);
    expect(goals().text).toContain(t.emptyList);
    expect(goals(goalDetail("pending_approval", ["pending"])).text).toContain(t.approveGoalBtn);
    const active = goals(goalDetail("active", ["needs_input", "needs_review", "failed"]));
    for (const label of [t.answerPlaceholder, t.answerBtn, t.approveTaskBtn, t.retryTaskBtn, t.pauseBtn, t.cancelBtn, path]) {
      expect(active.html.replaceAll("&amp;", "&").includes(label), label.slice(0, 32)).toBe(true);
    }
    expect(goals(goalDetail("paused", ["pending"])).text).toContain(t.resumeBtn);
    expect(goals(goalDetail("failed", ["failed"])).text).toContain(t.deleteBtn);
  });

  it("falls back for missing event dates and renders the newly created goal", () => {
    const detail = goalDetail("pending_approval", []);
    detail.recent_events[0].created_at = undefined as unknown as number;
    const { text } = show(<GoalsView goals={[detail]} selectedGoalId={detail.goal.id} peers={[]}
      onSelectGoal={noop} onOpenRoom={noop} onControlGoal={vi.fn()} onDeleteGoal={vi.fn()} />);
    expect(text).toContain("[created]");
    expect(text).toContain("—");
    expect(text).toContain(getMessages(lang).goals.approveGoalBtn);
  });

  // Keep the expected instant independent of the production unit heuristic.
  it.each([
    [-1, null], [-0, null], [0, null], [NaN, null], [Infinity, null], [1e18, null],
    [1, 1000], [946684800, Date.UTC(2000, 0, 1)], [946684800000, Date.UTC(2000, 0, 1)],
    [999999999999, 999999999999], [1000000000000, 1000000000000],
    [1700000000, 1700000000000], [1700000000000, 1700000000000],
    [4102444800, Date.UTC(2100, 0, 1)], [9_999_999_999, 9_999_999_999_000], [10_000_000_000, 10_000_000_000],
  ] as const)("formats event time %s safely", (time, expectedMs) => {
    const detail = goalDetail("active", [], time);
    const { text } = show(<GoalsView goals={[detail]} selectedGoalId={detail.goal.id} peers={[]}
      onSelectGoal={noop} onOpenRoom={noop} onControlGoal={vi.fn()} onDeleteGoal={vi.fn()} />);
    const formatted = expectedMs == null ? "—" : new Date(expectedMs).toLocaleString(lang, {
      month: "short", day: "numeric", hour: "2-digit", minute: "2-digit",
    });
    expect(text.includes("[created] " + path + " " + formatted.replace(/\s+/g, " ")), formatted).toBe(true);
    if (expectedMs == null) expect(text).not.toMatch(/1970|Invalid Date/);
  });
});

// Extend the existing Node host only with native select options and event delegation.
async function mount(element: ReactNode) {
  const { container, doc, render } = createHost();
  type Node = typeof container & { textContent?: string; nodeValue?: string };
  const create = doc.createElement;
  doc.createElement = tag => {
    const node = Object.assign(create(tag.toUpperCase()), { focus: noop });
    let text = "";
    Object.defineProperty(node, "textContent", {
      get: () => text,
      set: value => { node.children.length = 0; text = String(value); },
    });
    node.setAttribute = (key, value) => { node.attrs.set(key, String(value)); };
    if (tag === "select") Object.defineProperty(node, "options", { get: () => node.children });
    return node;
  };
  const walk = (node: Node): Node[] => [node, ...(node.children ?? []).flatMap(walk)];
  const nodes = () => walk(container);
  const content = (node: Node): string => (node.nodeValue ?? node.textContent ?? "") + (node.children ?? []).map(content).join("");
  const tags = (tag: string) => nodes().filter(n => n.tagName === tag.toUpperCase());
  const role = (name: string) => nodes().filter(n => n.attrs?.get("role") === name);
  const fire = (target: Node, type = "click") => act(async () => {
    expect(target).toBeDefined();
    expect(target.attrs.has("disabled")).toBe(false);
    const event = new Event(type, { bubbles: true, cancelable: true });
    Object.defineProperty(event, "target", { value: target });
    container.dispatchEvent(event);
  });
  const click = (label: string) => fire(tags("button").find(n => content(n) === label)!);
  await render(element);
  return { nodes, render, tags, role, fire, click, content, text: () => content(container),
    audit: () => audit(nodes().flatMap(n => [n.nodeValue ?? n.textContent ?? "", ...["title", "aria-label", "aria-valuetext", "placeholder"]
      .map(key => n.attrs?.get(key) ?? "")])) };
}
