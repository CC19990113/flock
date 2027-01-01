import { useEffect, useId, useMemo, useRef, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { ConflictAdvice } from "./MemoryAdvice";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { createVaultApi } from "../../api";
import type { WorkspaceReviewReport, WorkspaceReviewRequest, WorkspaceRevision } from "../../types";

const archivePageSize = 10;

type Props = {
  zh: boolean;
  disabled: boolean;
  review: ReturnType<typeof createVaultApi>["vaultConflicts"];
  setBusy: (value: boolean) => void;
  onChange: () => void;
};

function validReport(plan: WorkspaceReviewReport, workspace: string) {
  const valid = (note: WorkspaceRevision) => note?.scope === "workspace" && note.workspace === workspace
    && note.draft === false && typeof note.id === "string" && !!note.id
    && typeof note.etag === "string" && !!note.etag && typeof note.title === "string"
    && typeof note.content === "string" && typeof note.type === "string";
  return typeof plan?.etag === "string" && !!plan.etag
    && Array.isArray(plan.warnings) && plan.warnings.every(w => typeof w === "string")
    && Array.isArray(plan.archived) && plan.archived.every(valid)
    && Array.isArray(plan.conflicts) && plan.conflicts.every(group =>
      Array.isArray(group) && group.length > 1 && group.every(valid));
}

export function ConflictReview({ zh, disabled, review, setBusy, onChange }: Props) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const [name, setName] = useState("");
  const [plan, setPlan] = useState<WorkspaceReviewReport>();
  const [page, setPage] = useState(0);
  const [selected, setSelected] = useState<WorkspaceRevision>();
  const [error, setError] = useState("");
  const active = useRef<AbortController | null>(null);
  const workspace = name.trim();
  const pages = Math.ceil((plan?.archived.length ?? 0) / archivePageSize);
  const versions = useMemo(() => {
    const counts = new Map<string, number>();
    for (const note of plan?.archived ?? []) counts.set(note.id, (counts.get(note.id) ?? 0) + 1);
    return counts;
  }, [plan]);
  function showPage(index: number) {
    setSelected(undefined);
    setPage(index);
  }
  function reset() {
    setPlan(undefined);
    showPage(0);
    setError("");
  }
  useEffect(() => {
    reset();
    return () => {
      if (active.current) {
        active.current.abort();
        active.current = null;
        setBusy(false);
      }
    };
  }, [review, setBusy]);

  async function run(body: WorkspaceReviewRequest) {
    if (!workspace || active.current || disabled || (body.action !== "preview" && !plan)) return;
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setError("");
    try {
      const result = await review(body, {
        signal: controller.signal,
        ifMatch: body.action === "preview" ? undefined : '"' + plan?.etag + '"',
      });
      if (controller.signal.aborted) return;
      if (!validReport(result, workspace)) throw new Error("Invalid revision report");
      setPlan(result);
      showPage(body.action === "preview" ? 0
        : Math.min(page, Math.max(0, Math.ceil(result.archived.length / archivePageSize) - 1)));
      if (body.action !== "preview") onChange();
    } catch (reason) {
      if (controller.signal.aborted) return;
      reset();
      const status = (reason as { status?: number } | null)?.status;
      setError(status === 412 || status === 409
        ? zh ? "版本已变或笔记 ID 已被占用，请重新比对。" : "Revision changed or ID in use. Compare again."
        : zh ? "无法核对版本，请检查分区名、管理员权限和记忆模块。" : "Check the workspace, administrator access and memory module.");
    } finally {
      if (active.current === controller) {
        active.current = null;
        setBusy(false);
      }
    }
  }

  function card(note: WorkspaceRevision, restore: boolean) {
    const revision = note.etag.replace(/^sha256:/, "").slice(0, 12);
    const versioned = restore && (versions.get(note.id) ?? 0) > 1;
    const updated = typeof note.updated_at === "number" ? new Date(note.updated_at) : null;
    return (
      <article key={note.etag} className="min-w-0 space-y-2 rounded-md bg-muted/40 p-3">
        <p className="break-words font-medium">{note.title}</p>
        <p className="break-all font-mono text-xs text-muted-foreground" title={note.etag}>
          {note.type} · {note.id} · {revision}
        </p>
        {updated && Number.isFinite(updated.getTime()) && (
          <p className="text-xs text-muted-foreground">
            {zh ? "更新于 " : "Updated "}
            <time dateTime={updated.toISOString()}>{updated.toLocaleString(zh ? "zh-CN" : "en-US")}</time>
          </p>
        )}
        <pre dir="auto" className="max-h-44 overflow-auto whitespace-pre-wrap break-words font-sans">{note.content}</pre>
        {selected === note ? (
          <div className="flex flex-wrap items-center gap-2">
            <Button type="button" size="sm" variant="outline" disabled={disabled} onClick={() => setSelected(undefined)}>
              {zh ? "取消" : "Cancel"}
            </Button>
            <Button type="button" size="sm" disabled={disabled}
              onClick={() => run(restore ? { action: "restore", workspace, revision: note.etag }
                : { action: "archive", workspace, id: note.id })}>
              {restore ? zh ? "确认恢复" : "Confirm restore" : zh ? "确认归档" : "Confirm archive"}
            </Button>
          </div>
        ) : (
          <Button type="button" size="sm" variant="outline" className="max-w-full" disabled={disabled}
            onClick={() => setSelected(note)}>
            <span className="truncate">{restore ? zh ? "恢复" : "Restore" : zh ? "归档" : "Archive"} {note.id}{versioned && " · " + revision}</span>
          </Button>
        )}
      </article>
    );
  }
  return (
    <div className="shrink-0 rounded-lg border border-border text-sm">
      <button type="button" className="flex w-full items-center gap-2 px-3 py-2 text-left font-medium hover:bg-muted/50"
        aria-expanded={open} aria-controls={id} disabled={disabled} onClick={() => { setOpen(!open); reset(); }}>
        {open ? <ChevronDown size={15} aria-hidden /> : <ChevronRight size={15} aria-hidden />}
        {zh ? "复核冲突与归档" : "Review conflicts and archives"}
      </button>
      {open && (
        <div id={id} className="space-y-3 border-t border-border p-3">
          <p className="text-xs text-muted-foreground">
            {zh ? "比对同类型同标题的笔记和可能相关的规则。归档后不再召回。恢复会保留当前笔记，请复核是否需要另行归档。"
              : "Compare notes with matching titles and types or possibly related rules. Archiving removes a note from recall. Restoring keeps current notes too. Review which to archive."}
          </p>
          <label htmlFor={id + "-workspace"}>{zh ? "待复核分区" : "Workspace to review"}</label>
          <div className="flex items-center gap-2">
            <Input id={id + "-workspace"} value={name} disabled={disabled} onChange={e => { setName(e.target.value); reset(); }} />
            <Button type="button" variant="outline" disabled={disabled || !workspace} onClick={() => run({ action: "preview", workspace })}>
              {zh ? "比对版本" : "Compare revisions"}
            </Button>
          </div>
          {error && <p role="alert">{error}</p>}
          {plan?.warnings.map(w => <p role="alert" key={w}>{w}</p>)}
          {plan && <p role="status">{zh ? `冲突 ${plan.conflicts.length} 组，归档 ${plan.archived.length} 条`
            : `${plan.conflicts.length} conflicts · ${plan.archived.length} archived`}</p>}
          {plan && <ConflictAdvice zh={zh} report={plan} />}
          {plan?.conflicts.map(group => (
            <div key={group.map(n => n.etag).join(",")} className="grid gap-2 md:grid-cols-2">{group.map(n => card(n, false))}</div>
          ))}
          {plan && plan.archived.length > 0 && <h4>{zh ? "本机归档" : "Local archive"}</h4>}
          {pages > 1 && (
            <div className="flex flex-wrap items-center gap-2">
              <Button type="button" size="sm" variant="outline" disabled={disabled || page === 0}
                onClick={() => showPage(page - 1)}>{zh ? "归档上一页" : "Previous archive page"}</Button>
              <span aria-live="polite">{page + 1} / {pages}</span>
              <Button type="button" size="sm" variant="outline" disabled={disabled || page + 1 >= pages}
                onClick={() => showPage(page + 1)}>{zh ? "归档下一页" : "Next archive page"}</Button>
            </div>
          )}
          {plan?.archived.slice(page * archivePageSize, (page + 1) * archivePageSize).map(n => card(n, true))}
        </div>
      )}
    </div>
  );
}
