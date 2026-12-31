import { assertDependencies, roles, WorkflowError, type WorkflowTemplate } from "./model";

export const workflowStorageKey = "flock.workflowTemplates.v1";
type Store = Pick<Storage, "getItem" | "setItem">;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function required(value: unknown) {
  if (typeof value !== "string" || !value.trim()) throw new WorkflowError("invalidTemplate");
  // Single-line labels only. Catch common pasted paths, links, assignments and opaque identifiers.
  if (
    /[\r\n\t]|:\/\/|(?:^|[\s"'(=：:~])[/\\]\S|[a-z]:[/\\]|\S+@\S+\.\S+/i.test(value) ||
    /(?:password|secret|token|api[_ -]?key|authorization|密码|密钥)\s*[:=：]|[a-z0-9_+-]{28,}/i.test(value)
  ) throw new WorkflowError("privateText");
  return value.trim();
}

// Reconstruct both incoming edits and stored data. Never serialize a Goal or a task draft.
function parseTemplate(value: unknown): WorkflowTemplate {
  if (!isRecord(value) || !Array.isArray(value.steps) || !value.steps.length) {
    throw new WorkflowError("invalidTemplate");
  }
  const steps = value.steps.map((step: unknown) => {
    if (!isRecord(step) || !Array.isArray(step.blocked_by)) throw new WorkflowError("invalidTemplate");
    const role = roles.find(item => item === step.role);
    if (!role) throw new WorkflowError("invalidTemplate");
    return {
      key: required(step.key),
      role,
      title: required(step.title),
      blocked_by: step.blocked_by.map(required),
      acceptance: required(step.acceptance),
    };
  });
  assertDependencies(steps);
  return { name: required(value.name), acceptance: required(value.acceptance), steps };
}

export function readWorkflows(store: Store): WorkflowTemplate[] {
  const raw = store.getItem(workflowStorageKey);
  if (raw === null) return [];
  try {
    const data: unknown = JSON.parse(raw);
    if (!isRecord(data) || data.version !== 1 || !Array.isArray(data.templates)) {
      throw new WorkflowError("unreadable");
    }
    const templates = data.templates.map(parseTemplate);
    if (new Set(templates.map(t => t.name)).size !== templates.length) {
      throw new WorkflowError("unreadable");
    }
    return templates;
  } catch {
    throw new WorkflowError("unreadable");
  }
}

function update(store: Store, previous?: WorkflowTemplate, next?: WorkflowTemplate) {
  const templates = readWorkflows(store);
  let index = templates.length;
  if (previous) {
    index = templates.findIndex(item => item.name === previous.name);
    if (index < 0 || JSON.stringify(templates[index]) !== JSON.stringify(parseTemplate(previous))) {
      throw new WorkflowError("changed");
    }
  }
  if (next) {
    const template = parseTemplate(next);
    if (templates.some((item, i) => i !== index && item.name === template.name)) {
      throw new WorkflowError("duplicateName");
    }
    templates[index] = template;
  } else {
    templates.splice(index, 1);
  }
  store.setItem(workflowStorageKey, JSON.stringify({ version: 1, templates }));
  return templates;
}

export function saveWorkflow(store: Store, template: WorkflowTemplate, previous?: WorkflowTemplate) {
  return update(store, previous, template);
}

export function deleteWorkflow(store: Store, previous: WorkflowTemplate) {
  return update(store, previous);
}
