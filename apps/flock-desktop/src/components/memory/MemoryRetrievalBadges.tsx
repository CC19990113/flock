import { Badge } from "@/components/ui/badge";
import type { MemoryRetrieval, MemoryScoreBreakdown } from "./memoryModelApi";

export function hasRenderableScoreBreakdown(score?: MemoryScoreBreakdown) {
  return Boolean(score && [score.lexical_rank, score.semantic_score, score.rrf_score]
    .some(value => value != null && Number.isFinite(value)));
}

export function RetrievalBadge({ retrieval }: { retrieval?: MemoryRetrieval }) {
  if (!retrieval || !["hybrid", "lexical_fallback"].includes(retrieval.mode)
    || typeof retrieval.provider !== "string" || typeof retrieval.model_id !== "string") return null;
  const reason = typeof retrieval.degraded_reason === "string" && retrieval.degraded_reason;
  return (
    <span className="inline-flex min-w-0 max-w-full flex-wrap items-center gap-1.5 text-[11px]">
      <Badge variant={retrieval.mode === "hybrid" && !reason ? "success" : "warning"}>
        {retrieval.mode}
      </Badge>
      <span className="font-mono wrap-anywhere text-muted-foreground">
        {[retrieval.provider, retrieval.model_id].filter(Boolean).join(" · ")}
      </span>
      {reason && <span className="wrap-anywhere text-amber-800 dark:text-amber-200">{reason}</span>}
    </span>
  );
}

export function ScoreBreakdownPill({ score, locale = "zh" }: {
  score?: MemoryScoreBreakdown;
  locale?: "zh" | "en";
}) {
  if (!score || !hasRenderableScoreBreakdown(score)) return null;
  const { lexical_rank: rank, semantic_score: semantic, rrf_score: rrf } = score;
  const parts = [];
  if (rank != null && Number.isFinite(rank)) parts.push((locale === "zh" ? "词法 #" : "Lexical #") + rank);
  if (semantic != null && Number.isFinite(semantic)) {
    parts.push((locale === "zh" ? "语义 " : "Semantic ") + Number(semantic.toPrecision(4)));
  }
  if (rrf != null && Number.isFinite(rrf)) parts.push("RRF " + Number(rrf.toPrecision(4)));
  return parts.length ? (
    <Badge variant="secondary" className="max-w-full font-mono text-[10px] whitespace-normal tabular-nums">
      {parts.join(" · ")}
    </Badge>
  ) : null;
}
