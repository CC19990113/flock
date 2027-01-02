import type { ReactNode } from "react";
import type { LearningReport, MemoryVaultConsolidateResponse, RefinerAdvice, WorkspaceReviewReport } from "../../types";
import { refinerMessage } from "./refinerMessages";

const text = (s: unknown, limit: number): s is string =>
  typeof s === "string" && !!s.trim() && s.length <= limit && !s.includes("\0");

function ids(list: string[]) {
  return Array.isArray(list) && list.length <= 128 && list.every(id => text(id, 256))
    && new Set(list).size === list.length;
}

// Optional advice must never invalidate the ordinary report or supply an action.
function Advice<T>({ zh, advice, render }: {
  zh: boolean;
  advice?: RefinerAdvice<T>;
  render: (value: T) => ReactNode;
}) {
  if (advice?.advisory_only !== true) return null;
  if (advice.source === "deterministic" && typeof advice.fallback_reason === "string") {
    return <p className="text-xs text-muted-foreground" role="status">
      {zh ? "仅显示原始报告 · " : "Original report only · "}
      {refinerMessage(advice.fallback_reason, zh ? "zh" : "en")}
    </p>;
  }
  if (advice.fallback_reason !== null || (advice.source !== "local_model" && advice.source !== "flock_agent")
    || !advice.value) return null;
  const content = render(advice.value);
  if (!content) return null;
  return (
    <aside className="min-w-0 space-y-2 rounded-lg border border-border bg-muted/30 p-3 text-xs wrap-anywhere">
      <strong>{zh ? "精炼建议" : "Refiner suggestions"} · {advice.source === "flock_agent"
        ? zh ? "Flock 智能体" : "Flock agent" : zh ? "模型服务" : "Model service"}</strong>
      <p className="text-muted-foreground">
        {zh ? "仅供参考。下方操作只使用原始报告。" : "For review only. Actions use the original report."}
      </p>
      <div className="max-h-52 space-y-2 overflow-auto whitespace-pre-wrap">{content}</div>
    </aside>
  );
}

export function LearningAdvice({ zh, advice }: { zh: boolean; advice: LearningReport["refiner"] }) {
  return <Advice zh={zh} advice={advice} render={({ candidates }) => {
    if (!Array.isArray(candidates) || !candidates.length || candidates.length > 32
      || !candidates.every(c => text(c?.content, 8192) && ["user", "project", "feedback", "reference"].includes(c.type)
        && (c.topic === undefined || text(c.topic, 256)) && (c.rationale === undefined || text(c.rationale, 2048)))) return null;
    return candidates.map((c, index) => <div key={index} dir="auto" className="space-y-1">
      <span className="font-medium">{zh
        ? { user: "用户偏好", project: "项目决策", feedback: "纠偏反馈", reference: "参考资料" }[c.type]
        : c.type}{c.topic && " · " + c.topic}</span>
      <p>{c.content}</p>
      {c.rationale && <p className="text-muted-foreground">{c.rationale}</p>}
    </div>);
  }} />;
}

export function ConflictAdvice({ zh, report }: { zh: boolean; report: WorkspaceReviewReport }) {
  return <Advice zh={zh} advice={report.refiner} render={({ explanation, recommendation, keep_ids }) => {
    const known = new Set(report.conflicts.flatMap(group => group.map(n => n.id)));
    if (!text(explanation, 4096) || !text(recommendation, 4096)
      || !ids(keep_ids) || !keep_ids.every(id => known.has(id))) return null;
    return <>
      <p dir="auto">{explanation}</p>
      <p dir="auto">{recommendation}</p>
      {!!keep_ids.length && <p>{zh ? "建议保留 " : "Suggested to keep "}<bdi>{keep_ids.join(" · ")}</bdi></p>}
    </>;
  }} />;
}

export function ConsolidationAdvice({ zh, advice }: { zh: boolean; advice: MemoryVaultConsolidateResponse["refiner"] }) {
  return <Advice zh={zh} advice={advice} render={({ groups }) => {
    if (!Array.isArray(groups) || !groups.length || groups.length > 64
      || !groups.every(g => text(g?.title, 256) && text(g.summary, 8192)
        && ids(g.note_ids) && g.note_ids.length >= 2)
      || !ids(groups.flatMap(g => g.note_ids))) return null;
    return groups.map(group => <div key={group.note_ids[0]} dir="auto" className="space-y-1">
      <strong>{group.title}</strong>
      <p>{group.summary}</p>
      <p className="font-mono text-muted-foreground">{group.note_ids.join(" · ")}</p>
    </div>);
  }} />;
}
