import { useId, useLayoutEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight, Workflow } from "lucide-react";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { WorkflowEditor } from "./WorkflowEditor";
import { workflowMessage } from "./messages";
import { deleteWorkflow, readWorkflows, saveWorkflow } from "./storage";
import {
  instantiateWorkflow, roleNames, roles, starterWorkflow,
  type Overrides, type Role, type WorkflowTemplate,
} from "./model";

interface PickerProps {
  zh: boolean;
  disabled: boolean;
  peerListId: string;
  confirmReplace: boolean;
  onApply: (draft: ReturnType<typeof instantiateWorkflow>) => void;
}

function Preview({ template, zh }: { template: WorkflowTemplate; zh: boolean }) {
  const names = roleNames(zh);
  return (
    <div className="grid gap-2">
      <ol className="grid gap-2">
        {template.steps.map(step => (
          <li key={step.key} className="grid gap-1 rounded-lg bg-secondary/45 p-2.5 wrap-anywhere">
            <div className="flex flex-wrap items-baseline gap-x-2">
              <span className="font-mono font-semibold text-primary">{step.key}</span>
              <span className="font-medium">{step.title}</span>
              <span className="ml-auto text-muted-foreground">{names[step.role]}</span>
            </div>
            {!!step.blocked_by.length && (
              <span className="text-muted-foreground">
                {zh ? "依赖" : "After"} {step.blocked_by.join(", ")}
              </span>
            )}
            <span>{step.acceptance}</span>
          </li>
        ))}
      </ol>
      <p className="wrap-anywhere"><strong>{zh ? "目标验收" : "Goal acceptance"}</strong> · {template.acceptance}</p>
    </div>
  );
}

function UseWorkflow({ zh, template, peerListId, confirmReplace, onApply }:
  Omit<PickerProps, "disabled"> & { template: WorkflowTemplate }) {
  const [confirming, setConfirming] = useState(false);
  const [overrides, setOverrides] = useState<Overrides>({});
  const names = roleNames(zh);

  function apply() {
    if (confirmReplace && !confirming) {
      setConfirming(true);
      return;
    }
    onApply(instantiateWorkflow(template, overrides, zh));
  }

  function setOverride(role: Role, field: "model" | "assignee_peer", value: string) {
    setOverrides(prev => ({
      ...prev,
      [role]: { assignee_peer: "", ...prev[role], [field]: value },
    }));
  }
  return (
    <>
      <Preview template={template} zh={zh} />
      <div className="grid gap-2">
        <p className="font-medium">
          {zh ? "仅本次使用，可在任务中调整" : "For this goal only · editable per task"}
        </p>
        {roles.filter(role => template.steps.some(step => step.role === role)).map(role => (
          <div key={role} className="grid gap-2 sm:grid-cols-2">
            <label className="grid gap-1">
              <span>{names[role]}{zh ? "负责人" : " peer"}</span>
              <Input className="h-8 text-xs" list={peerListId}
                value={overrides[role]?.assignee_peer ?? ""}
                onChange={e => setOverride(role, "assignee_peer", e.target.value)} />
            </label>
            <label className="grid gap-1">
              <span>{names[role]}{zh ? "模型" : " model"}</span>
              <Input className="h-8 text-xs" placeholder={zh ? "默认模型" : "Default model"}
                value={overrides[role]?.model ?? ""}
                onChange={e => setOverride(role, "model", e.target.value)} />
            </label>
          </div>
        ))}
      </div>
      <div className="flex flex-wrap items-center justify-between gap-2">
        {confirming ? (
          <>
            <p className="w-full" role="alert">
              {zh ? "将替换当前所有任务及目标验收标准。其他目标字段保留。"
                : "Replace all tasks and acceptance criteria? Other goal fields will stay unchanged."}
            </p>
            <Button type="button" size="sm" variant="secondary" onClick={() => setConfirming(false)}>
              {zh ? "保留草稿" : "Keep draft"}
            </Button>
          </>
        ) : (
          <p className="text-muted-foreground">
            {zh ? "仅填入草稿，确认后再手动创建。" : "Fills a draft only. Review before creating the goal."}
          </p>
        )}
        <Button type="button" size="sm" onClick={apply}>
          {confirming ? (zh ? "替换任务与验收标准" : "Replace tasks and criteria")
            : (zh ? "使用模板" : "Use template")}
        </Button>
      </div>
    </>
  );
}

export function WorkflowPicker({ zh, disabled, peerListId, confirmReplace, onApply }: PickerProps) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const [templates, setTemplates] = useState<WorkflowTemplate[]>([]);
  const [selected, setSelected] = useState("");
  const [error, setError] = useState("");
  const [editing, setEditing] = useState<{ previous?: WorkflowTemplate } | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [notice, setNotice] = useState("");
  const toggleRef = useRef<HTMLButtonElement>(null);
  const selectRef = useRef<HTMLSelectElement>(null);
  const current = templates.find(item => item.name === selected);
  const template = current ?? starterWorkflow(zh);
  const Chevron = open ? ChevronDown : ChevronRight;

  useLayoutEffect(() => {
    if (notice) (open ? selectRef : toggleRef).current?.focus();
  }, [notice, open]);

  function reload() {
    setNotice("");
    setDeleting(false);
    try {
      setTemplates(readWorkflows(window.localStorage));
      setError("");
    } catch (reason) {
      setTemplates([]);
      setError(workflowMessage(reason, zh));
    }
  }

  function toggle() {
    if (!open) reload();
    else setNotice("");
    setOpen(!open);
  }

  function save(template: WorkflowTemplate) {
    const next = saveWorkflow(window.localStorage, template, editing?.previous);
    setTemplates(next);
    setSelected(template.name.trim());
    setNotice(zh ? "已保存到本机" : "Saved locally");
    setEditing(null);
  }

  function remove() {
    if (!current) return;
    try {
      setTemplates(deleteWorkflow(window.localStorage, current));
      setSelected("");
      setError("");
      setNotice(zh ? "已删除模板" : "Template deleted");
    } catch (reason) {
      setError(workflowMessage(reason, zh));
    }
    setDeleting(false);
  }

  return (
    <section className="rounded-xl border border-border bg-card text-xs text-foreground">
      <Button ref={toggleRef} type="button" variant="ghost" size="sm" className="w-full justify-start"
        aria-expanded={open} aria-controls={id} disabled={disabled} onClick={toggle}>
        <Workflow className="size-4 text-primary" aria-hidden="true" />
        {zh ? "工作流模板" : "Workflow templates"}
        <Chevron className="ml-auto size-4" aria-hidden="true" />
      </Button>
      {notice && <p role="status" className="px-3 pb-2 text-muted-foreground wrap-anywhere">{notice}</p>}
      <div id={id} hidden={!open}>
        <fieldset disabled={disabled} className="grid min-w-0 gap-3 p-3 pt-1">
          {editing ? (
            <WorkflowEditor zh={zh} initial={editing.previous ?? { ...starterWorkflow(zh), name: "" }}
              onSave={save} onCancel={() => setEditing(null)} />
          ) : open && (
            <>
              <div className="flex flex-wrap items-end gap-2">
                <label className="grid min-w-0 flex-1 basis-44 gap-1">
                  <span>{zh ? "模板" : "Template"}</span>
                  <select ref={selectRef} value={current?.name ?? ""} disabled={deleting}
                    onChange={e => { setSelected(e.target.value); setNotice(""); }}
                    className="h-8 min-w-0 rounded-md border border-input bg-background px-2 focus-visible:ring-2 focus-visible:ring-ring">
                    <option value="">{zh ? "内置" : "Built-in"} · {starterWorkflow(zh).name}</option>
                    {templates.map(item => <option key={item.name} value={item.name}>{item.name}</option>)}
                  </select>
                </label>
                <Button type="button" variant="secondary" size="sm" disabled={!!error || deleting}
                  onClick={() => { setNotice(""); setEditing({}); }}>
                  {zh ? "新建模板" : "New template"}
                </Button>
                {current && !deleting && (
                  <>
                    <Button type="button" variant="secondary" size="sm"
                      onClick={() => { setNotice(""); setEditing({ previous: current }); }}>
                      {zh ? "编辑模板" : "Edit template"}
                    </Button>
                    <Button type="button" variant="ghost" size="sm" className="text-destructive"
                      onClick={() => { setNotice(""); setDeleting(true); }}>
                      {zh ? "删除模板" : "Delete template"}
                    </Button>
                  </>
                )}
              </div>
              {deleting && current && (
                <div className="flex flex-wrap items-center gap-2 rounded-lg bg-destructive/10 p-2">
                  <p role="alert" className="min-w-0 flex-1 basis-40 wrap-anywhere">
                    {zh ? `删除「${current.name}」？` : `Delete “${current.name}”?`}
                  </p>
                  <Button type="button" variant="secondary" size="sm" onClick={() => setDeleting(false)}>
                    {zh ? "保留模板" : "Keep template"}
                  </Button>
                  <Button type="button" variant="destructive" size="sm" onClick={remove}>
                    {zh ? "确认删除" : "Confirm deletion"}
                  </Button>
                </div>
              )}
              {error && (
                <div className="flex flex-wrap items-center gap-2">
                  <p role="alert" className="flex-1 basis-48 text-destructive">{error}</p>
                  <Button type="button" variant="outline" size="sm" onClick={reload}>
                    {zh ? "重新加载模板" : "Reload templates"}
                  </Button>
                </div>
              )}
              <UseWorkflow key={current?.name ?? ""} zh={zh} template={template}
                peerListId={peerListId} confirmReplace={confirmReplace}
                onApply={draft => {
                  onApply(draft);
                  setNotice(zh ? `已填入「${template.name}」草稿，请核对负责人后手动创建。`
                    : `Draft filled from “${template.name}”. Review assignees before creating the goal.`);
                  setOpen(false);
                }} />
            </>
          )}
        </fieldset>
      </div>
    </section>
  );
}
