import { expect, it } from "vitest";
import { instantiateWorkflow, starterWorkflow } from "../../src/features/workflows/model";
import { deleteWorkflow, readWorkflows, saveWorkflow, workflowStorageKey } from "../../src/features/workflows/storage";

it("creates independent editable drafts from one workflow with per-role overrides", () => {
  const template = starterWorkflow(false);
  const first = instantiateWorkflow(template, {
    development: { assignee_peer: "builder", model: "compact" },
    testing: { assignee_peer: "tester", model: "" },
  }, false);
  const second = instantiateWorkflow(template, {}, false);

  expect(first.acceptance).toBe(template.acceptance);
  expect(first.tasks.map(task => task.assignee_peer)).toEqual(["builder", "tester", ""]);
  expect(first.tasks[0].model).toBe("compact");
  expect(first.tasks.map(task => task.blocked_by)).toEqual([[], ["T1"], ["T2"]]);
  for (const [index, role] of ["Development", "Testing", "Review"].entries()) {
    expect(first.tasks[index].instruction).toContain(role);
    expect(first.tasks[index].instruction).toContain(template.steps[index].acceptance);
  }
  first.tasks[1].blocked_by!.push("T3");
  first.tasks[0].title = "Changed in draft";
  expect(second.tasks[0].assignee_peer).toBe("");
  expect(second.tasks[0].model).toBeFalsy();
  expect(second.tasks[0].title).toBe(template.steps[0].title);
  expect(second.tasks[1].blocked_by).toEqual(["T1"]);
  expect(template.steps[1].blocked_by).toEqual(["T1"]);
});

it.each([
  ["duplicateKey", " T1 ", []],
  ["duplicateDependency", "T2", ["T1", " T1 "]],
  ["unknownDependency", "T2", ["absent"]],
  ["cycle", "T2", ["T3"]],
  ["cycle", "T2", ["T2"]],
  ["invalidKey", "T2,T4", []],
] as const)("rejects an invalid dependency graph (%s) before filling a draft", (code, key, deps) => {
  const template = starterWorkflow(false);
  template.steps[1] = { ...template.steps[1], key, blocked_by: [...deps] };
  expect(() => instantiateWorkflow(template, {}, false)).toThrow(code);
});

function memoryStore() {
  const data = new Map<string, string>();
  return {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => { data.set(key, value); },
    data,
  };
}

it("persists only reusable workflow fields under a separate v1 key", () => {
  const store = memoryStore();
  const template = starterWorkflow(true);
  const withDraft = {
    ...template, workspace_path: "/project", description: "current objective",
    steps: template.steps.map(step => ({
      ...step, assignee_peer: "builder", model: "local", instruction: "current draft",
      verify_cmd: "check", loop: { enabled: true }, workspace_path: "/project",
    })),
  };
  saveWorkflow(store, withDraft);
  expect([...store.data.keys()]).toEqual(["flock.workflowTemplates.v1"]);
  expect(JSON.parse(store.getItem(workflowStorageKey)!)).toEqual({ version: 1, templates: [template] });
  expect(readWorkflows(store)).toEqual([template]);
  expect(instantiateWorkflow(readWorkflows(store)[0], {}, true).tasks[2].instruction).toContain("审核");
});

it.each([
  ["broken JSON", "{"],
  ["newer format", JSON.stringify({ version: 2, templates: [] })],
  ["invalid shape", JSON.stringify({ version: 1, templates: [{}] })],
  ["invalid role", JSON.stringify({ version: 1, templates: [{
    ...starterWorkflow(false), steps: [{ ...starterWorkflow(false).steps[0], role: "other" }],
  }] })],
  ["empty steps", JSON.stringify({ version: 1, templates: [{ ...starterWorkflow(true), steps: [] }] })],
  ["duplicate records", JSON.stringify({ version: 1, templates: [starterWorkflow(false), starterWorkflow(false)] })],
])("keeps the original data intact on %s", (_, raw) => {
  const store = memoryStore();
  store.setItem(workflowStorageKey, raw);
  expect(() => readWorkflows(store)).toThrow("unreadable");
  expect(() => saveWorkflow(store, starterWorkflow(true))).toThrow("unreadable");
  expect(store.getItem(workflowStorageKey)).toBe(raw);
});

it("refuses private paths in reusable text and never writes invalid drafts", () => {
  const store = memoryStore();
  const template = starterWorkflow(false);
  template.steps[0].acceptance = "Check /project/private/report";
  expect(() => saveWorkflow(store, template)).toThrow("privateText");
  template.steps[0].acceptance = "Verify output";
  template.steps[0].blocked_by = ["T3"];
  expect(() => saveWorkflow(store, template)).toThrow("cycle");
  template.steps[0].blocked_by = [];
  template.name = " ";
  expect(() => saveWorkflow(store, template)).toThrow("invalidTemplate");
  expect(store.data.size).toBe(0);
});

it("renames and removes just the chosen template, protecting duplicates and stale edits", () => {
  const store = memoryStore();
  const original = starterWorkflow(false);
  const other = starterWorkflow(true);
  saveWorkflow(store, original);
  saveWorkflow(store, other);
  expect(() => saveWorkflow(store, original)).toThrow("duplicateName");
  expect(() => saveWorkflow(store, other, original)).toThrow("duplicateName");
  const renamed = { ...original, name: "Delivery" };
  saveWorkflow(store, renamed, original);
  expect(readWorkflows(store)).toEqual([renamed, other]);
  const updated = { ...renamed, acceptance: "Checks completed" };
  saveWorkflow(store, updated, renamed);
  expect(() => deleteWorkflow(store, renamed)).toThrow("changed");
  expect(() => saveWorkflow(store, original, renamed)).toThrow("changed");
  expect(readWorkflows(store)).toEqual([updated, other]);
  deleteWorkflow(store, updated);
  expect(readWorkflows(store)).toEqual([other]);
});
