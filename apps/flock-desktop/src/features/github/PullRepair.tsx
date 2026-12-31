import { useId, useState } from "react";
import { Wrench } from "lucide-react";
import type { Locale } from "../projects/messages";
import type { Assignment } from "./PullAssignment";
import { blocksRepair, explain, type Observation, type QueueAction, type Repair } from "./intake";

interface Props {
  row: Observation; locale: Locale; repair?: Repair; assignment?: Assignment;
  disabled: boolean; paused: boolean; command(action: QueueAction): void;
}

export function PullRepair({row, locale, repair, assignment, disabled, paused, command}: Props) {
  const id = useId();
  const zh = locale === "zh-CN";
  const [agent, setAgent] = useState("");
  const peers = assignment?.peers.filter(p => p.endpoint.kind === "local" && p.permissions.can_be_called && p.permissions.allow_new_session);
  const fact = row.snapshot;
  const failure = !row.fault && !row.pending && Date.now() - row.checked_at <= 300_000 && fact?.failure;
  const eligible = failure && failure.kind === "code" && fact?.state === "OPEN" && fact.rollup === "FAILURE" && !fact.draft && fact.source && !fact.outcome &&
    fact.mergeable === "MERGEABLE" && fact.blockers.every(b => ["failed", "rules", "review", "changes"].includes(b)) &&
    fact.checks.every(c => c.state !== "failed" || (c.run === failure.run && c.attempt === failure.attempt && c.conclusion?.toLowerCase() === "failure"));
  const phase = repair?.phase;
  const status = phase === "passed" ? (zh ? "新提交检查已通过" : "New commit passed CI")
    : phase === "running" ? (zh ? "本地修复中" : "Local repair in progress")
    : phase === "stopped" ? (zh ? "自动修复已停止" : "Auto-repair stopped")
    : explain(phase === "exhausted" ? "repair_limit" : phase === "waiting" ? "repair_waiting" : "repair_manual", locale);
  if (!failure && !repair) return null;
  return <fieldset disabled={disabled} className="min-w-0 space-y-2 rounded-lg border border-border p-3 text-xs [overflow-wrap:anywhere]">
    <legend className="flex items-center gap-1 px-1 font-medium"><Wrench size={14} aria-hidden/>CI · #{row.number}</legend>
    {failure && <div className="space-y-1">
      <strong>{failure.job} · {failure.step}</strong> · #{failure.run}/{failure.attempt}
      {failure.path && <p><code>{failure.path}:{failure.line}</code> {failure.reason}</p>}
      {failure.kind === "infrastructure" && <p>{zh ? "请排查运行环境" : "Check the runner environment"}</p>}
    </div>}
    {repair ? <>
      <p role="status">@{repair.agent} · {repair.attempts.length}/2 · {status}</p>
      {repair.attempts.map((a,i) => <div key={i} className="space-y-1 border-l-2 border-border pl-2">
        {a.goal && assignment && <button type="button" className="font-medium text-primary hover:underline" onClick={() => assignment.openGoal(a.goal!)}>
          {zh ? "查看修复" : "View repair"} {i+1}</button>}
        <p>{a.failure.job} · {a.failure.step} · <code>{a.head.slice(0,9)}</code></p>
        {a.fix && <code>{a.fix}</code>}
      </div>)}
      {blocksRepair(repair) && <button type="button" className="rounded-md border border-border px-2 py-1.5" onClick={() => command({kind:"stop_repair", number:row.number})}>
        {zh ? "停止自动修复" : "Stop auto-repair"}</button>}
      {phase === "running" && <p>{zh ? "停止后不再派发。已创建的任务需在目标中心取消。" : "Stopping prevents new work. Cancel existing tasks in Goals."}</p>}
    </> : eligible && !!peers?.length && <>
      <p className="text-muted-foreground">{zh ? "仅限此 PR，最多两次。AI 在本地修复，由你核对并发布。Hub 会定期核验新提交，CI 仍失败时才派发下一次。" : "Up to two local fixes for this PR. You review and publish. The Hub checks the new commit periodically and retries only if CI still fails."}</p>
      <div className="flex flex-wrap items-center gap-2">
        <label htmlFor={id}>{zh ? "CI 修复执行者" : "CI repair agent"}</label>
        <select id={id} className="min-h-8 rounded-lg border border-border bg-background px-2" value={agent} onChange={e => setAgent(e.target.value)}>
          <option value="">{zh ? "选择本机 AI" : "Choose local AI"}</option>
          {peers.map(p => <option value={p.id} key={p.id}>@{p.id}</option>)}
        </select>
        <button type="button" className="min-h-8 rounded-lg bg-primary px-3 font-medium text-primary-foreground disabled:opacity-50" disabled={paused || !peers.some(p => p.id === agent)}
          onClick={() => command({kind:"repair",number:row.number,revision:row.revision,agent})}>{zh ? "开启本地自动修复" : "Enable local auto-repair"}</button>
      </div>
    </>}
  </fieldset>;
}
