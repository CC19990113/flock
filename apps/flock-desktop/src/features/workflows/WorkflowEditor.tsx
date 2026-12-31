import { useState } from "react";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { roleNames, roles, type Role, type WorkflowStep, type WorkflowTemplate } from "./model";
import { workflowMessage } from "./messages";

interface EditorProps {
  zh: boolean;
  initial: WorkflowTemplate;
  onSave: (value: WorkflowTemplate) => void;
  onCancel: () => void;
}

function Field({ label, value, onChange }: {
  label: string;
  value: string;
  onChange: (text: string) => void;
}) {
  return (
    <label className="grid min-w-0 gap-1">
      <span>{label}</span>
      <Input className="h-8 text-xs" value={value} onChange={e => onChange(e.target.value)} />
    </label>
  );
}

export function WorkflowEditor({ zh, initial, onSave, onCancel }: EditorProps) {
  const [draft, setDraft] = useState(initial);
  const [error, setError] = useState("");
  const names = roleNames(zh);

  function changeStep(index: number, changes: Partial<WorkflowStep>) {
    setDraft(prev => ({
      ...prev, steps: prev.steps.map((step, i) => i === index ? { ...step, ...changes } : step),
    }));
  }

  function addStep() {
    const keys = new Set(draft.steps.map(step => step.key.trim()));
    let index = draft.steps.length + 1;
    while (keys.has("T" + index)) index++;
    const next: WorkflowStep = {
      key: "T" + index, title: "", role: "development", blocked_by: [], acceptance: "",
    };
    setDraft({ ...draft, steps: [...draft.steps, next] });
  }

  function save() {
    try {
      onSave(draft);
    } catch (reason) {
      setError(workflowMessage(reason, zh));
    }
  }

  return (
    <>
      <p className="text-muted-foreground">
        {zh ? "仅在本机保存以下通用内容。请勿填写私密信息。当前目标和执行参数不会保存。"
          : "Only the fields below are saved on this device. Omit private information. Goal drafts and runtime settings stay separate."}
      </p>
      <Field label={zh ? "模板名称" : "Template name"} value={draft.name}
        onChange={name => setDraft({ ...draft, name })} />
      <Field label={zh ? "目标验收标准" : "Goal criteria"} value={draft.acceptance}
        onChange={acceptance => setDraft({ ...draft, acceptance })} />
      {draft.steps.map((step, index) => (
        <fieldset key={index} className="grid min-w-0 gap-2 rounded-lg bg-secondary/45 p-3">
          <legend className="font-medium">{zh ? "步骤" : "Step"} {index + 1}</legend>
          <div className="grid gap-2 sm:grid-cols-3">
            <Field label={zh ? "标识" : "Step key"} value={step.key}
              onChange={key => changeStep(index, { key })} />
            <label className="grid min-w-0 gap-1">
              <span>{zh ? "角色" : "Role"}</span>
              <select className="h-8 min-w-0 rounded-md border border-input bg-background px-2 focus-visible:ring-2 focus-visible:ring-ring"
                value={step.role} onChange={e => changeStep(index, { role: e.target.value as Role })}>
                {roles.map(role => <option key={role} value={role}>{names[role]}</option>)}
              </select>
            </label>
            <Field label={zh ? "依赖（逗号分隔）" : "Dependencies"} value={step.blocked_by.join(",")}
              onChange={text => changeStep(index, { blocked_by: text.trim() ? text.split(",") : [] })} />
          </div>
          <Field label={zh ? "步骤标题" : "Step title"} value={step.title}
            onChange={title => changeStep(index, { title })} />
          <Field label={zh ? "步骤验收条件" : "Step criteria"} value={step.acceptance}
            onChange={acceptance => changeStep(index, { acceptance })} />
          {draft.steps.length > 1 && (
            <Button type="button" size="sm" variant="ghost" className="justify-self-end text-destructive"
              onClick={() => setDraft({ ...draft, steps: draft.steps.filter((_, i) => i !== index) })}>
              {zh ? "移除步骤" : "Remove step"} {index + 1}
            </Button>
          )}
        </fieldset>
      ))}
      <Button type="button" size="sm" variant="outline" onClick={addStep}>
        {zh ? "添加步骤" : "Add step"}
      </Button>
      {error && <p role="alert" className="text-destructive">{error}</p>}
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" size="sm" variant="secondary" onClick={onCancel}>
          {zh ? "取消编辑" : "Cancel editing"}
        </Button>
        <Button type="button" size="sm" onClick={save}>
          {zh ? "保存到本机" : "Save locally"}
        </Button>
      </div>
    </>
  );
}
