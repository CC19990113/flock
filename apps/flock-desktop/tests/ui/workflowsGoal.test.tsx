import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import type { CreateGoalRequest } from "../../src/types";
import { keyboardHost, unmount } from "./shared/keyboardHost";

const env = vi.hoisted(() => ({ locale: "en", create: vi.fn() }));
vi.mock("../../src/PreferencesContext", () => ({
  usePreferences: () => ({ resolvedLocale: env.locale, t: { goals: {} } }),
}));
vi.mock("../../src/i18n", () => ({ fmt: vi.fn() }));
vi.mock("../../src/api", () => ({ api: { createGoal: env.create } }));
vi.mock("sonner", () => ({ toast: { success: vi.fn() } }));
// The Node host has no portal or focus trap. Keep the real page, form and controls.
vi.mock("../../src/components/ui/Dialog", () => {
  const inline = ({ children }: { children: ReactNode }) => children;
  return {
    DialogRoot: ({ open, children }: { open: boolean; children: ReactNode }) => open && children,
    DialogContent: inline, DialogHeader: inline, DialogFooter: inline,
    DialogTitle: inline, DialogDescription: inline,
  };
});

afterEach(async () => {
  await unmount();
  expect(env.create).not.toHaveBeenCalled();
  vi.unstubAllGlobals();
});

async function setup(locale = "en") {
  env.locale = locale;
  const ui = await keyboardHost();
  const data = new Map<string, string>();
  Object.assign(window, { localStorage: {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => { data.set(key, value); },
  } });
  const { GoalsView } = await import("../../src/components/GoalsView");
  const create = vi.fn(async (_req: CreateGoalRequest) => {});
  await ui.render(
    <GoalsView goals={[]} peers={[]} selectedGoalId="" onSelectGoal={vi.fn()}
      onControlGoal={vi.fn()} onDeleteGoal={vi.fn()} onOpenRoom={vi.fn()} onCreateGoal={create} />
  );
  const fields = (label: string) => ui.nodes("label")
    .filter(node => node.querySelector("span")?.textContent === label)
    .map(node => node.querySelector("input,textarea,select")!);
  const fill = async (label: string, value: string, index = 0) => {
    const field = fields(label)[index];
    field.value = value;
    await ui.fire(field, field.tagName === "SELECT" ? "change" : "input");
  };
  await ui.click(locale === "en" ? "New Goal" : "新建目标");
  return { ...ui, data, create, fields, fill, submit: () => ui.fire(ui.nodes("form")[0], "submit") };
}

it("opens templates from New Goal, previews a workflow and fills only a draft", async () => {
  const ui = await setup();
  expect(ui.fields("Key")).toHaveLength(1);
  expect(ui.button("Workflow templates")).toBeDefined();
  await ui.click("Workflow templates");
  expect(ui.container.textContent).toContain("Implement the change");
  expect(ui.container.textContent).toContain("Test the change");
  expect(ui.container.textContent).toContain("Review the change");
  expect(ui.button("Use template").closest("form")).toBeNull();
  await ui.click("Use template");
  expect(ui.fields("Key").map(input => input.value)).toEqual(["T1", "T2", "T3"]);
  expect(ui.fields("Blocked by (comma-separated keys)").map(input => input.value)).toEqual(["", "T1", "T2"]);
  expect(ui.fields("Acceptance criteria (optional)")[0].value).toContain("Tests pass");
  expect(ui.fields("Instruction")[2].value).toContain("Review");
  expect(ui.fields("Verify command (optional)").every(input => !input.value)).toBe(true);
  expect(ui.create).not.toHaveBeenCalled();
  expect(ui.data.size).toBe(0);
});

it("maps per-role overrides to the existing Goal request only on explicit form submit", async () => {
  const ui = await setup();
  await ui.fill("Title", "First change");
  await ui.fill("Workspace path", "/project");
  await ui.click("Workflow templates");
  expect(ui.fields("Development peer")).toHaveLength(1);
  await ui.fill("Development peer", "builder");
  await ui.fill("Development model", "small");
  await ui.fill("Testing peer", "tester");
  await ui.fill("Review peer", "reviewer");
  await ui.click("Use template");
  await ui.fill("Model (optional)", "large", 2);
  expect(ui.create).not.toHaveBeenCalled();
  await ui.submit();
  expect(ui.create).toHaveBeenCalledTimes(1);
  const request = ui.create.mock.calls[0][0];
  expect(request).toMatchObject({
    title: "First change", workspace_path: "/project", from_peer: "human", callback_mode: "notify",
    tasks: [
      { key: "T1", assignee_peer: "builder", model: "small" },
      { key: "T2", assignee_peer: "tester", blocked_by: ["T1"] },
      { key: "T3", assignee_peer: "reviewer", model: "large", blocked_by: ["T2"] },
    ],
  });
  expect(request.tasks[2].instruction).toContain("Review");
  expect(request.tasks[1]).not.toHaveProperty("model");
  expect(request.tasks[0]).not.toHaveProperty("loop");
  await ui.click("New Goal");
  await ui.click("Workflow templates");
  expect(ui.fields("Development peer")[0].value).toBe("");
  expect(ui.data.size).toBe(0);
});

it("never silently drops unassigned steps or submits broken dependencies after applying", async () => {
  const ui = await setup("zh-CN");
  await ui.click("工作流模板");
  await ui.fill("开发负责人", "builder");
  await ui.click("使用模板");
  await ui.fill("标题", "改进界面");
  await ui.fill("工作区路径", "/project");
  await ui.submit();
  expect(ui.create).not.toHaveBeenCalled();
  expect(ui.role("alert")[0].textContent).toContain("负责人");
  await ui.fill("负责人 Peer", "tester", 1);
  await ui.fill("负责人 Peer", "reviewer", 2);
  for (const [blocked, message] of [["T2", "循环"], ["missing", "未知"], ["T2,T2", "重复"]]) {
    await ui.fill("依赖 Key（逗号分隔）", blocked);
    await ui.submit();
    expect(ui.create).not.toHaveBeenCalled();
    expect(ui.role("alert")[0].textContent).toContain(message);
  }
  await ui.fill("依赖 Key（逗号分隔）", "");
  expect((await ui.press(ui.fields("标题")[0], "Enter")).defaultPrevented).toBe(true);
  expect(ui.create).not.toHaveBeenCalled();
});

it("requires confirmation before replacing task fields and acceptance, and preserves the manual flow", async () => {
  const ui = await setup();
  await ui.fill("Title", "Manual");
  await ui.fill("Workspace path", "/project");
  await ui.fill("Task title", "Keep this step");
  await ui.fill("Assignee peer", "tester");
  await ui.fill("Acceptance criteria (optional)", "Keep this criterion");
  await ui.click("Workflow templates");
  await ui.click("Use template");
  expect(ui.fields("Task title")[0].value).toBe("Keep this step");
  await ui.click("Keep draft");
  await ui.click("Workflow templates");
  await ui.submit();
  expect(ui.create.mock.calls[0][0]).toMatchObject({
    title: "Manual", acceptance: "Keep this criterion",
    tasks: [{ title: "Keep this step", assignee_peer: "tester" }],
  });
  await ui.click("New Goal");
  await ui.fill("Title", "Next");
  await ui.fill("Model (optional)", "compact");
  await ui.click("Workflow templates");
  await ui.click("Use template");
  await ui.click("Replace tasks and criteria");
  expect(ui.fields("Title")[0].value).toBe("Next");
  expect(ui.fields("Task title")).toHaveLength(3);
  expect(ui.fields("Model (optional)")[0].value).toBe("");
  expect(ui.create).toHaveBeenCalledTimes(1);
});

it("saves deliberately authored steps, reopens the library and reuses the same template twice", async () => {
  const ui = await setup();
  await ui.fill("Title", "Draft only");
  await ui.fill("Workspace path", "/project");
  await ui.fill("Objective", "Not reusable");
  await ui.click("Workflow templates");
  await ui.fill("Development peer", "builder");
  expect(ui.button("New template")).toBeDefined();
  await ui.click("New template");
  await ui.fill("Template name", "Release checks");
  await ui.fill("Goal criteria", "Review is recorded");
  await ui.fill("Step title", "Implement layout");
  await ui.fill("Step criteria", "Layout matches brief");
  await ui.fill("Dependencies", "T1, T2", 2);
  expect(ui.data.size).toBe(0);
  await ui.click("Save locally");
  expect(ui.create).not.toHaveBeenCalled();
  expect(ui.data.size).toBe(1);
  const saved = Array.from(ui.data.values())[0];
  for (const privateField of ["Draft only", "Not reusable", "/project", "builder"]) {
    expect(saved).not.toContain(privateField);
  }
  await ui.click("Cancel");

  for (const title of ["First", "Second"]) {
    await ui.click("New Goal");
    await ui.click("Workflow templates");
    await ui.fill("Template", "Release checks");
    expect(ui.container.textContent).toContain("Implement layout");
    await ui.fill("Development peer", "builder");
    await ui.fill("Testing peer", "tester");
    await ui.fill("Review peer", "reviewer");
    await ui.click("Use template");
    await ui.fill("Title", title);
    await ui.fill("Workspace path", "/project");
    if (title === "First") await ui.fill("Task title", "One-off");
    await ui.submit();
  }
  expect(ui.create).toHaveBeenCalledTimes(2);
  const [first, second] = ui.create.mock.calls.map(([req]) => req);
  expect(first.tasks[0].title).toBe("One-off");
  expect(second.tasks[0].title).toBe("Implement layout");
  expect(second.tasks[0].instruction).toContain("Layout matches brief");
  expect(second.acceptance).toBe("Review is recorded");
  expect(second.tasks[2].blocked_by).toEqual(["T1", "T2"]);
  expect(second.tasks[2].blocked_by).not.toBe(first.tasks[2].blocked_by);
  expect(Array.from(ui.data.values())).toEqual([saved]);
});

it("edits the selected template and role, keeping the previous record on validation errors", async () => {
  const ui = await setup();
  await ui.click("Workflow templates");
  await ui.click("New template");
  await ui.fill("Template name", "Checklist");
  await ui.click("Save locally");
  const before = Array.from(ui.data.values());
  expect(ui.button("Edit template")).toBeDefined();
  await ui.click("Edit template");
  await ui.fill("Template name", "Review checklist");
  await ui.fill("Role", "review", 0);
  await ui.fill("Dependencies", "T3");
  await ui.click("Save locally");
  expect(ui.role("alert")[0].textContent).toContain("cycle");
  expect(Array.from(ui.data.values())).toEqual(before);
  await ui.fill("Dependencies", "");
  await ui.click("Save locally");
  expect(ui.fields("Development peer")).toHaveLength(0);
  expect(ui.fields("Template")[0].options.map(option => option.textContent)).toContain("Review checklist");
  expect(ui.fields("Template")[0].options.map(option => option.textContent)).not.toContain("Checklist");
  await ui.fill("Review peer", "reviewer");
  await ui.click("Use template");
  expect(ui.fields("Assignee peer").map(input => input.value)).toEqual(["reviewer", "", "reviewer"]);
  expect(ui.create).not.toHaveBeenCalled();
});

it("supports a custom step count and checks references after removing a step", async () => {
  const ui = await setup();
  await ui.click("Workflow templates");
  await ui.click("New template");
  await ui.fill("Template name", "Handoff");
  expect(ui.button("Add step")).toBeDefined();
  await ui.click("Add step");
  expect(ui.fields("Step key")[3].value).toBe("T4");
  await ui.fill("Step title", "Write handoff", 3);
  await ui.fill("Step criteria", "Record decisions", 3);
  await ui.fill("Dependencies", "T3", 3);
  await ui.click("Remove step 3");
  await ui.click("Save locally");
  expect(ui.data.size).toBe(0);
  expect(ui.role("alert")[0].textContent).toContain("unknown");
  await ui.fill("Dependencies", "T2", 2);
  await ui.click("Save locally");
  await ui.click("Use template");
  expect(ui.fields("Key").map(input => input.value)).toEqual(["T1", "T2", "T4"]);
  expect(ui.fields("Task title")[2].value).toBe("Write handoff");
  expect(ui.create).not.toHaveBeenCalled();
});

it("deletes only after explicit confirmation without clearing the instantiated draft", async () => {
  const ui = await setup("zh-CN");
  await ui.click("工作流模板");
  expect(ui.button("删除模板")).toBeUndefined();
  await ui.click("新建模板");
  await ui.fill("模板名称", "本地检查");
  await ui.fill("步骤标题", "检查需求");
  await ui.click("保存到本机");
  await ui.click("使用模板");
  await ui.click("工作流模板");
  const before = Array.from(ui.data.values());
  expect(ui.button("删除模板")).toBeDefined();
  await ui.click("删除模板");
  await ui.click("保留模板");
  expect(Array.from(ui.data.values())).toEqual(before);
  await ui.click("删除模板");
  await ui.click("确认删除");
  expect(ui.fields("模板")[0].options).toHaveLength(1);
  expect(ui.fields("任务标题")[0].value).toBe("检查需求");
  expect(Array.from(ui.data.values())[0]).not.toContain("本地检查");
  expect(ui.create).not.toHaveBeenCalled();
});

it("keeps the editor on a storage failure and acknowledges a successful retry", async () => {
  const ui = await setup();
  await ui.click("Workflow templates");
  await ui.click("New template");
  await ui.fill("Template name", "Release");
  vi.spyOn(window.localStorage, "setItem").mockImplementationOnce(() => { throw new Error("Write failed"); });
  await ui.click("Save locally");
  expect(ui.data.size).toBe(0);
  expect(ui.role("alert")[0].textContent).toContain("Local storage unavailable");
  expect(ui.fields("Template name")[0].value).toBe("Release");
  await ui.click("Save locally");
  expect(ui.data.size).toBe(1);
  expect(ui.role("status").some(node => node.textContent.includes("Saved locally"))).toBe(true);
  expect(document.activeElement === (ui.fields("Template")[0] as unknown)).toBe(true);
  await ui.click("Use template");
  expect(ui.role("status").some(node => node.textContent.includes("Release"))).toBe(true);
  expect(document.activeElement === (ui.button("Workflow templates") as unknown)).toBe(true);
  expect(ui.create).not.toHaveBeenCalled();
});

it("keeps incompatible data untouched and allows the built-in draft when storage is unavailable", async () => {
  const ui = await setup();
  const newer = JSON.stringify({ version: 2, templates: [] });
  ui.data.set("flock.workflowTemplates.v1", newer);
  await ui.click("Workflow templates");
  expect(ui.button("New template").hasAttribute("disabled")).toBe(true);
  expect(ui.role("alert")[0].textContent).toContain("incompatible");
  vi.spyOn(window.localStorage, "getItem").mockImplementationOnce(() => { throw new Error("Read failed"); });
  expect(ui.button("Reload templates")).toBeDefined();
  await ui.click("Reload templates");
  expect(ui.role("alert")[0].textContent).toContain("Local storage unavailable");
  await ui.click("Use template");
  expect(ui.fields("Task title")).toHaveLength(3);
  expect(ui.data.get("flock.workflowTemplates.v1")).toBe(newer);
  expect(ui.create).not.toHaveBeenCalled();
});
