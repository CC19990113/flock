import type { ComponentProps, ReactNode } from "react";
import { RetrievalBadge, ScoreBreakdownPill } from "../../src/components/memory/MemoryRetrievalBadges";
import { MemoryFeed } from "../../src/components/memory/MemoryFeed";
import { MemoryVaultPanel } from "../../src/components/memory/MemoryVaultPanel";
import { keyboardHost } from "./shared/keyboardHost";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { readFeedPage } from "../../src/features/sessiongraph/query/model/feed";
import type { SessionGraphRecallResponse, SessionGraphSearchResponse, SessionGraphStatusResponse } from "../../src/types";

vi.mock("../../src/PreferencesContext", () => {
  const sessiongraph = new Proxy({
    quickQueries: [],
    signalBm25: "OLD_BM25",
    signalVec: "OLD_VEC",
    signalExactAnd: "OLD_EXACT",
    signalCoverage: "OLD_COVERAGE",
  }, {
    get: (target, key: string | symbol) => key in target ? target[key as keyof typeof target] : String(key),
  });
  return {
    usePreferences: () => ({
      t: { sessiongraph },
      resolvedLocale: "zh-CN",
      reducedMotion: true,
    }),
  };
});

vi.mock("../../src/components/ui/Tooltip", () => ({
  UiTooltip: ({ children }: { children: ReactNode }) => children,
}));

const retrieval = { mode: "hybrid", provider: "onnx", model_id: "group/model" } as const;
const score = { lexical_rank: 0, semantic_score: 0.84, rrf_score: 0.0321 };
const response: SessionGraphSearchResponse = {
  operation: "search", total: 2, truncated: true, retrieval,
  hits: [{
    source: "local", sessionId: "one", workspace: "project", time: 7, kind: "user",
    seq: 5, snippet: "word", length: 4, score_breakdown: score,
  }],
};

it("carries ranking evidence from search and recall into the feed, including pagination", () => {
  const first = readFeedPage(response, 0);
  expect(first.retrieval).toEqual(retrieval);
  expect(first.hits[0].score_breakdown).toEqual(score);
  const fallback = { ...retrieval, mode: "lexical_fallback" as const, degraded_reason: "offline" };
  const next = readFeedPage({
    ...response, retrieval: fallback, hits: [{ ...response.hits[0], seq: 6 }], truncated: false,
  }, 1, first);
  expect(next.retrieval).toEqual(fallback);
  expect(next.hits).toHaveLength(2);
  const recall = readFeedPage({
    operation: "recall", retrieval, total: 1, truncated: false, totalChars: 8, estimatedTokens: 2,
    cards: [{
      source: "local", sessionId: "one", workspace: "project", time: 7, chunkIdx: 1, startSeq: 1, endSeq: 3,
      digest: "a result", files: [], score: 0.4, matchSignals: { bm25Rank: null, vecScore: null },
      score_breakdown: score,
    }],
  }, 0);
  expect(recall.retrieval).toEqual(retrieval);
  expect(recall.cards[0].score_breakdown).toEqual(score);
});

it("shows provider, fallback reason and only finite scores, including zero", () => {
  const render = renderToStaticMarkup;
  expect(render(<RetrievalBadge />)).toBe("");
  expect(render(<ScoreBreakdownPill />)).toBe("");
  expect(render(<ScoreBreakdownPill score={{}} />)).toBe("");
  expect(render(<ScoreBreakdownPill score={{ semantic_score: NaN }} />)).toBe("");
  const hybrid = render(<RetrievalBadge retrieval={retrieval} />);
  for (const part of ["hybrid", "onnx", "group/model"]) expect(hybrid).toContain(part);
  const fallback = render(<RetrievalBadge retrieval={{
    ...retrieval, mode: "lexical_fallback", degraded_reason: "model unavailable",
  }} />);
  expect(fallback).toContain("lexical_fallback");
  expect(fallback).toContain("model unavailable");
  expect(render(<ScoreBreakdownPill locale="en" score={{ semantic_score: 0, rrf_score: 0 }} />))
    .toContain("Semantic 0 · RRF 0");
  expect(render(<ScoreBreakdownPill score={{ rrf_score: 0 }} />)).toContain("RRF 0");
  const pill = render(<ScoreBreakdownPill score={score} locale="en" />);
  for (const part of ["Lexical #0", "Semantic 0.84", "RRF 0.0321"]) expect(pill).toContain(part);
  expect(render(<ScoreBreakdownPill score={{ semantic_score: 0 }} />)).toContain("语义 0");
  expect(render(<ScoreBreakdownPill score={{ rrf_score: 0.00001 }} />)).toContain("RRF 0.00001");
});

it("hides legacy match signal pills when a finite score breakdown is rendered", () => {
  const response: SessionGraphRecallResponse = {
    operation: "recall", total: 1, truncated: false, totalChars: 8, estimatedTokens: 2,
    cards: [{
      source: "local", sessionId: "one", workspace: "project", time: 7, chunkIdx: 1,
      startSeq: 1, endSeq: 3, digest: "a result", files: [], score: 0.4,
      matchSignals: { bm25Rank: 1, vecScore: 0.87, exactAnd: false, termCoverage: 0.5 },
      score_breakdown: { lexical_rank: 1, semantic_score: 0.87 },
    }],
  };
  const props: ComponentProps<typeof MemoryFeed> = {
    online: true,
    status: { indexed: true } as SessionGraphStatusResponse,
    searchMode: "recall",
    activeQuery: "result",
    sourceFilter: "",
    workspaceFilter: "",
    recentSearches: [],
    sourceStats: [],
    totalSourceSessions: 1,
    topWorkspaces: [],
    errorMsg: null,
    continuationError: null,
    onRetry: () => {},
    onRetryNode: () => {},
    searching: false,
    loadingMoreResults: false,
    selected: null,
    copiedKey: null,
    onQuickQuery: () => {},
    onClearHistory: () => {},
    onSourceChange: () => {},
    onWorkspaceChange: () => {},
    onSelectRecent: () => {},
    onSelectRecallCard: () => {},
    onSelectHit: () => {},
    onSelectSessionById: () => {},
    onLoadMoreResults: () => {},
    onTraceFile: () => {},
    onCopyText: () => {},
    onShareMemory: () => {},
    sourceLabel: source => source,
    entryKindLabel: kind => kind,
  };

  const withBreakdown = renderToStaticMarkup(
    <MemoryFeed {...props} feed={readFeedPage(response, 0)} />
  );
  expect(withBreakdown).toContain("词法 #1");
  expect(withBreakdown).not.toContain("OLD_BM25");
  expect(withBreakdown).not.toContain("OLD_VEC");

  const withoutBreakdown = renderToStaticMarkup(
    <MemoryFeed {...props} feed={readFeedPage({
      ...response,
      cards: [{ ...response.cards[0], score_breakdown: { lexical_rank: NaN, semantic_score: undefined } }],
    }, 0)} />
  );
  expect(renderToStaticMarkup(
    <ScoreBreakdownPill score={{ lexical_rank: NaN, semantic_score: undefined }} />
  )).toBe("");
  expect(withoutBreakdown).toContain("OLD_BM25 #1");
  expect(withoutBreakdown).toContain("OLD_VEC 0.87");
});

it("binds Vault badges to its own notes and switches to recall evidence offline", async () => {
  const ui = await keyboardHost();
  const client = async () => Response.json({
    notes: [{ scope: "global", title: "Note", score_breakdown: score }],
    retrieval, indexBytes: 0, indexLines: 0,
  });
  await ui.render(<MemoryVaultPanel client={client} />);
  expect(ui.container.textContent).toContain("group/model");
  expect(ui.container.textContent).toContain("Semantic 0.84");
  await ui.render(<MemoryVaultPanel client={client} online={false}
    fallbackRetrieval={{ ...retrieval, mode: "lexical_fallback", degraded_reason: "missing index" }}
    fallbackCards={[{ digest: "Recall", score_breakdown: { lexical_rank: 2 } }]} />);
  expect(ui.container.textContent).toContain("missing index");
  expect(ui.container.textContent).toContain("Lexical #2");
  expect(ui.container.textContent).not.toContain("Semantic");
});
