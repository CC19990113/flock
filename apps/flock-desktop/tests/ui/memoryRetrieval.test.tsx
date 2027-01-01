import { RetrievalBadge, ScoreBreakdownPill } from "../../src/components/memory/MemoryRetrievalBadges";
import { MemoryVaultPanel } from "../../src/components/memory/MemoryVaultPanel";
import { keyboardHost } from "./shared/keyboardHost";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it } from "vitest";
import { readFeedPage } from "../../src/features/sessiongraph/query/model/feed";
import type { SessionGraphSearchResponse } from "../../src/types";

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
