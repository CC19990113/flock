import { useEffect, useId, useRef, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { LearningAdvice } from "./MemoryAdvice";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { createVaultApi } from "../../api";
import type { LearningReport, LearningRequest, RelatedRule } from "../../types";

type Props = {
  zh: boolean;
  disabled: boolean;
  workspaces: readonly string[];
  learn: ReturnType<typeof createVaultApi>["vaultLearn"];
  setBusy: (value: boolean) => void;
  onPublish: () => void;
};

function validGroup(group: RelatedRule[], workspace: string) {
  return Array.isArray(group)
    && group.every(n => n?.scope === "workspace" && n.workspace === workspace && n.draft === false
      && typeof n.id === "string" && !!n.id && typeof n.etag === "string" && !!n.etag
      && typeof n.content === "string" && typeof n.title === "string" && typeof n.stale === "boolean"
      && ["project", "user", "feedback"].includes(n.type)
      && Array.isArray(n.source_refs) && n.source_refs.every(ref => typeof ref === "string"))
    && new Set(group.map(n => n.id)).size === group.length;
}

function validReport(plan: LearningReport, workspace: string) {
  return typeof plan?.etag === "string" && !!plan.etag && Number.isInteger(plan.scanned)
    && (plan.replaced === undefined || (Array.isArray(plan.replaced) && plan.replaced.every(id => typeof id === "string")))
    && (plan.related === undefined || (plan.related !== null && typeof plan.related === "object"
      && !Array.isArray(plan.related) && Object.values(plan.related).every(group => validGroup(group, workspace))))
    && Array.isArray(plan.warnings) && plan.warnings.every(w => typeof w === "string")
    && Array.isArray(plan.candidates) && plan.candidates.every(item =>
      typeof item?.id === "string" && !!item.id && typeof item.content === "string"
      && (item.topic === undefined || typeof item.topic === "string")
      && ["feedback", "project", "user"].includes(item.type)
      && ["full", "partial", "omitted"].includes(item.startup)
      && (item.adaptive_startup === undefined || ["full", "partial", "omitted"].includes(item.adaptive_startup))
      && Array.isArray(item.evidence) && item.evidence.length > 0
      && item.evidence.every(e => typeof e?.session_id === "string"
        && typeof e.source === "string" && Number.isInteger(e.seq)));
}

export function LearningReview({ zh, disabled, workspaces, learn, setBusy, onPublish }: Props) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const [source, setSource] = useState("");
  const [target, setTarget] = useState("");
  const [budget, setBudget] = useState("");
  const [plan, setPlan] = useState<LearningReport>();
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const active = useRef<AbortController | null>(null);
  const workspace = target.trim();
  const validBudget = budget === "" || (/^\d+$/.test(budget) && Number(budget) >= 1 && Number(budget) <= 1000);
  const visibility = zh
    ? { full: "可完整显示", partial: "会截断", omitted: "预算不足，无法显示" }
    : { full: "Full note", partial: "Truncated", omitted: "No space for this note" };
  const locked = disabled || pending;
  const [position, setPosition] = useState(0);
  const [selected, setSelected] = useState<string[]>([]);
  const [confirming, setConfirming] = useState(false);
  const item = plan?.candidates[position];
  const related = item?.topic && plan?.related && Object.hasOwn(plan.related, item.topic)
    ? plan.related[item.topic] : [];

  function showItem(index: number) {
    setPosition(index);
    setSelected([]);
    setConfirming(false);
  }

  useEffect(() => {
    setPlan(undefined);
    setError("");
    setPending(false);
    return () => {
      active.current?.abort();
      active.current = null;
      setBusy(false);
    };
  }, [learn, setBusy]);

  function reset() {
    showItem(0);
    setError("");
    setPlan(undefined);
  }

  async function run(action: LearningRequest["action"]) {
    if (locked || active.current || !source.trim() || !workspace || !validBudget) return;
    const pair = { workspace, source_workspace: source.trim(), max_tokens: budget ? Number(budget) : undefined };
    let body: LearningRequest;
    if (action === "preview") body = { ...pair, action };
    else if (action === "replace") {
      if (!item || !confirming || !selected.length) return;
      body = { ...pair, action, id: item.id, replace_ids: selected };
    } else if (item) body = { ...pair, action, id: item.id };
    else return;
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setPending(true);
    setError("");
    try {
      const result = await learn(body, {
        signal: controller.signal,
        ifMatch: action === "preview" ? undefined : '"' + plan?.etag + '"',
      });
      if (controller.signal.aborted) return;
      const publishing = action === "approve" || action === "replace";
      if (!validReport(result, workspace) || (publishing && result.published !== item?.id)
        || (action === "replace" && (result.replaced?.length !== selected.length
          || !selected.every(id => result.replaced?.includes(id))))) {
        throw new Error("Invalid learning response");
      }
      showItem(0);
      setPlan(result);
      if (publishing) onPublish();
    } catch (reason) {
      if (controller.signal.aborted) return;
      setPlan(undefined);
      const status = (reason as { status?: number } | null)?.status;
      if (status === 412 || status === 409) setError(zh ? "证据或笔记已变化，请重新预览。" : "Evidence or notes changed. Preview again.");
      else if (status === 403) setError(zh ? "需要本机管理员权限。" : "Local administrator access required.");
      else if (status === 400) setError(zh ? "请检查路径和分区名。分区名不能包含斜杠。" : "Check the path and workspace name. Names cannot contain slashes.");
      else setError(zh ? "无法完成操作，请检查本机索引和记忆模块后重新预览。" : "Check the local index and memory module, then preview again.");
    } finally {
      if (active.current === controller) {
        active.current = null;
        setBusy(false);
        setPending(false);
      }
    }
  }

  return (
    <div className="shrink-0 rounded-lg border border-border text-sm">
      <button type="button" className="flex w-full items-center gap-2 px-3 py-2 text-left font-medium hover:bg-muted/50"
        disabled={pending} aria-expanded={open} aria-controls={id}
        onClick={() => { setOpen(!open); reset(); }}>
        {open ? <ChevronDown size={15} aria-hidden /> : <ChevronRight size={15} aria-hidden />}
        {zh ? "从历史会话学习" : "Learn from history"}
      </button>
      {open && (
        <div id={id} className="space-y-3 border-t border-border p-3">
          <p className="text-xs text-muted-foreground">
            {zh ? "仅查看本机索引中的用户消息。建议经你确认后才写入目标分区。" :
              "Uses locally indexed user messages. Only approved suggestions enter the selected workspace."}
          </p>
          <div className="grid items-end gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <label htmlFor={id + "-source"}>{zh ? "索引中的工作区路径" : "Indexed workspace"}</label>
              <Input id={id + "-source"} value={source} list={id + "-paths"} disabled={locked}
                placeholder="/dev/repo" onChange={e => { setSource(e.target.value); reset(); }} />
              <datalist id={id + "-paths"}>
                {[...new Set(workspaces)].map(path => <option key={path} value={path} />)}
              </datalist>
            </div>
            <div className="space-y-1">
              <label htmlFor={id + "-target"}>{zh ? "记忆库分区名" : "Vault workspace"}</label>
              <Input id={id + "-target"} value={target} disabled={locked} placeholder="repo"
                onChange={e => { setTarget(e.target.value); reset(); }} />
            </div>
            <div className="space-y-1">
              <label htmlFor={id + "-budget"}>{zh ? "启动预算（UTF-8 字节）" : "Startup budget (UTF-8 bytes)"}</label>
              <Input id={id + "-budget"} value={budget} inputMode="numeric" placeholder="1000"
                aria-invalid={!validBudget} disabled={locked} onChange={e => { setBudget(e.target.value); reset(); }} />
              {!validBudget && <p role="alert">{zh ? "请输入 1 至 1000 的整数。" : "Enter an integer from 1 to 1000."}</p>}
            </div>
            <Button type="button" variant="outline" disabled={locked || !source.trim() || !workspace || !validBudget}
              onClick={() => void run("preview")}>
              {zh ? "预览建议" : "Preview suggestions"}
            </Button>
          </div>
          {error && <p role="alert" className="text-destructive">{error}</p>}
          <div role="status" className="text-xs text-muted-foreground">
            {pending ? (zh ? "处理中…" : "Working…") : plan && (
              <>
                {plan.published && (zh ? "已发布。 " : "Published. ")}
                {!!plan.replaced?.length && (zh ? `已归档 ${plan.replaced.length} 条，可在「复核冲突与归档」恢复。 ` :
                  `Archived ${plan.replaced.length}. Restore in Review conflicts and archives. `)}
                {zh ? `已检查 ${plan.scanned} 条消息，剩余 ${plan.candidates.length} 条建议` :
                  `${plan.scanned} messages checked · ${plan.candidates.length} suggestions left`}
                {plan.truncated && (zh ? "（仅检查了部分消息）" : " (partial scan)")}
              </>
            )}
          </div>
          {plan?.warnings.map(w => <p key={w} role="alert">{w}</p>)}
          {plan && <LearningAdvice zh={zh} advice={plan.refiner} />}
          {item && (
            <article key={item.id} className="space-y-2 rounded-md bg-muted/40 p-3">
              <span className="text-xs font-medium text-muted-foreground">
                {zh ? { feedback: "纠偏反馈", user: "用户偏好", project: "项目决策" }[item.type] : item.type}
              </span>
              <p dir="auto" className="whitespace-pre-wrap break-words font-medium">{item.content}</p>
              <p className="text-xs text-muted-foreground">
                {zh ? "预计启动上下文（REST / CLI）" : "Estimated startup context (REST / CLI)"}
                <span className="block">{zh ? "默认 · " : "Default · "}{visibility[item.startup]}</span>
                {item.adaptive_startup && (
                  <span className="block">{zh ? "自适应 · " : "Adaptive · "}{visibility[item.adaptive_startup]}</span>
                )}
              </p>
              <details className="text-xs text-muted-foreground">
                <summary className="cursor-pointer">{zh ? `查看 ${item.evidence.length} 个来源会话` : `Review sources (${item.evidence.length})`}</summary>
                <ul className="mt-2 max-h-32 space-y-1 overflow-y-auto font-mono">
                  {item.evidence.map(e => <li key={e.session_id}>{e.source} · {e.session_id} #{e.seq}</li>)}
                </ul>
              </details>
              {related.length > 0 && (
                <section className="space-y-2 border-t border-border pt-2">
                  <h4 className="font-medium">
                    {zh ? "可能相关的已发布规则" : "Possibly related rules"} · {" "}
                    {item.topic === "package_manager" ? (zh ? "包管理器" : "Package manager")
                      : item.topic === "database" ? (zh ? "数据库" : "Database")
                      : item.topic === "reply_language" ? (zh ? "回复语言" : "Reply language")
                      : zh ? "相同操作" : "Same action"}
                  </h4>
                  <p className="text-xs text-muted-foreground">
                    {zh ? "核对原文和来源。只选择需要归档的旧规则，未选中的会保留。"
                      : "Check the wording and sources. Select only rules to archive. Unselected rules stay active."}
                  </p>
                  <div className="max-h-72 space-y-2 overflow-y-auto">
                    {related.map(rule => (
                      <div key={rule.id} className="space-y-1 rounded-md border border-border bg-background p-2">
                        <div className="break-words text-xs text-muted-foreground">
                          {rule.type} · {rule.title || rule.id}{rule.stale && (zh ? " · 已过期" : " · Stale")}
                        </div>
                        <p dir="auto" className="whitespace-pre-wrap break-words">{rule.content}</p>
                        <div className="break-all font-mono text-xs text-muted-foreground">
                          {rule.source_refs.length ? rule.source_refs.join(" · ") : zh ? "无来源记录" : "No recorded sources"}
                        </div>
                        <Button type="button" size="sm" variant="outline" className="max-w-full"
                          disabled={locked || confirming} aria-pressed={selected.includes(rule.id)}
                          onClick={() => setSelected(ids => ids.includes(rule.id)
                            ? ids.filter(id => id !== rule.id) : [...ids, rule.id])}>
                          <span className="truncate">{selected.includes(rule.id)
                            ? zh ? "取消选择 " : "Deselect " : zh ? "选择 " : "Select "}{rule.id}</span>
                        </Button>
                      </div>
                    ))}
                  </div>
                  {confirming && <p role="alert" className="break-words">
                    {zh ? `发布到 ${workspace}，并将以下旧规则原文归档到本机。 ` :
                      `Publish to ${workspace} and archive these rules locally. `}{selected.join(", ")}
                  </p>}
                </section>
              )}
              <div className="flex flex-wrap gap-2">
                {selected.length === 0 ? <Button type="button" size="sm" disabled={locked} className="max-w-full"
                  onClick={() => void run("approve")}>
                  <span className="truncate">{related.length
                    ? zh ? "保留旧规则并发布" : "Keep existing and publish"
                    : zh ? `发布到 ${workspace}` : `Publish to ${workspace}`}</span>
                </Button> : confirming ? <>
                  <Button type="button" size="sm" variant="outline" disabled={locked} onClick={() => setConfirming(false)}>
                    {zh ? "取消替换" : "Cancel replacement"}
                  </Button>
                  <Button type="button" size="sm" disabled={locked} onClick={() => void run("replace")}>
                    {zh ? "确认替换" : "Confirm replacement"}
                  </Button>
                </> : <Button type="button" size="sm" disabled={locked} onClick={() => setConfirming(true)}>
                  {zh ? `核对替换（${selected.length}）` : `Review replacement (${selected.length})`}
                </Button>}
                {!selected.length && <Button type="button" size="sm" variant="outline" disabled={locked}
                  onClick={() => void run("dismiss")}>{zh ? "忽略这条建议" : "Dismiss suggestion"}</Button>}
                {plan && plan.candidates.length > 1 && (
                  <Button type="button" size="sm" variant="ghost" disabled={locked}
                    onClick={() => showItem((position + 1) % plan.candidates.length)}>
                    {zh ? "下一条建议" : "Next suggestion"}
                  </Button>
                )}
              </div>
            </article>
          )}
        </div>
      )}
    </div>
  );
}
