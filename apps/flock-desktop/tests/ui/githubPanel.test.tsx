import { act } from "react";
import { expect, it, vi } from "vitest";
import { GitHubPanel, GitHubWorkflow } from "../../src/features/github";
import { keyboardHost } from "./shared/keyboardHost";
import { detail, failed, input, issue, linked, ref } from "./githubFixtures";

it("previews the Issue plan and branch while keeping unapproved actions disabled", async () => {
  const ui = await keyboardHost();
  const createGoal = vi.fn(async () => detail());
  const workflow = new GitHubWorkflow(input, { createGoal });
  await ui.render(<GitHubPanel workflow={workflow} locale="en" />);
  expect(ui.container.textContent).toContain("north/maps#17");
  expect(ui.container.textContent).toContain(issue.title);
  expect(ui.container.textContent).toContain(ref.branch);
  expect(ui.container.textContent).toContain(input.target.assignee);
  expect(ui.button("Create task").hasAttribute("disabled")).toBe(true);
  expect(ui.role("status")[0].textContent).toContain("Approval required");
  expect(createGoal).not.toHaveBeenCalled();
});

it("follows an approved task into an explicit PR write and announces the linked number in Chinese", async () => {
  const ui = await keyboardHost();
  const publish = vi.fn(async () => ({ number: 21 }));
  const workflow = new GitHubWorkflow(input, {
    createGoal: async () => detail(), publish, authorize: () => true,
  });
  await ui.render(<GitHubPanel workflow={workflow} locale="zh-CN" />);
  await ui.click("创建任务");
  expect(ui.container.textContent).toContain("已完成");
  expect(publish).not.toHaveBeenCalled();
  await ui.click("创建 PR");
  expect(publish).toHaveBeenCalledTimes(1);
  expect(ui.container.textContent).toContain("PR #21");
  expect(ui.role("status")[0].textContent).toContain("已关联");
  expect(ui.nodes("button")).toHaveLength(0);
});

it("shows CI diagnostics, retry progress and the final handoff from live events", async () => {
  const ui = await keyboardHost();
  const addTodo = vi.fn(async () => {});
  const workflow = new GitHubWorkflow(linked, {
    authorize: () => true, addTodo,
    repairAndRecheck: async action => ({ head: action.head, run: action.run + 1 }),
  });
  await ui.render(<GitHubPanel workflow={workflow} locale="en" />);
  expect(ui.button("Update PR").hasAttribute("disabled")).toBe(true);
  for (const run of [1, 2]) {
    await act(async () => { workflow.ingest(failed(run)); });
    for (const text of ["Desktop", "Unit tests", "src/map.ts:42", "Route missing"]) {
      expect(ui.container.textContent).toContain(text);
    }
    await ui.click("Repair and recheck");
    expect(ui.container.textContent).toContain(`Repairs ${run}/2`);
    expect(ui.container.textContent).toContain("Running");
    expect(ui.nodes("button")).toHaveLength(0);
  }
  await act(async () => { workflow.ingest(failed(3)); });
  expect(ui.container.textContent).toContain("Repair limit reached");
  await ui.click("Send to to-do list");
  expect(addTodo).toHaveBeenCalledTimes(1);
  expect(ui.role("status")[0].textContent).toContain("Added to to-do list");
});


it("locks the action while publishing and reports an uncertain result without exposing port errors", async () => {
  const ui = await keyboardHost();
  let reject!: (error: Error) => void;
  const workflow = new GitHubWorkflow(linked, {
    authorize: () => true,
    publish: () => new Promise((_, fail) => { reject = fail; }),
  });
  await ui.render(<GitHubPanel workflow={workflow} locale="en" />);
  await ui.click("Update PR");
  expect(ui.button("Update PR").hasAttribute("disabled")).toBe(true);
  expect(ui.role("status")[0].textContent).toBe("Working…");
  await act(async () => { reject(new Error("port details")); });
  expect(ui.nodes("button")).toHaveLength(0);
  expect(ui.role("status")[0].textContent).toContain("Verify the result");
  expect(ui.container.textContent).not.toContain("port details");
});

it("shows the linked Goal and explains why a paused Goal cannot publish", async () => {
  const ui = await keyboardHost();
  const goal = detail();
  goal.goal.status = "paused";
  const workflow = new GitHubWorkflow({ ...linked, goal }, {
    authorize: () => true, publish: async () => ({ number: 35 }),
  });
  await ui.render(<GitHubPanel workflow={workflow} locale="zh-CN" />);
  expect(ui.container.textContent).toContain("route / fix");
  expect(ui.role("status")[0].textContent).toContain("目标已暂停");
  expect(ui.nodes("button")).toHaveLength(0);
  goal.goal.status = "active";
  goal.goal.updated_at++;
  await act(async () => { workflow.syncGoal(goal); });
  expect(ui.button("更新 PR").hasAttribute("disabled")).toBe(false);
});

it("refreshes a revoked approval on click and keeps the PR unchanged", async () => {
  const ui = await keyboardHost();
  let granted = true;
  const publish = vi.fn(async () => ({ number: 35 }));
  const workflow = new GitHubWorkflow(linked, { authorize: () => granted, publish });
  await ui.render(<GitHubPanel workflow={workflow} locale="en" />);
  granted = false;
  await ui.click("Update PR");
  expect(publish).not.toHaveBeenCalled();
  expect(ui.role("status")[0].textContent).toBe("Approval required");
  expect(ui.button("Update PR").hasAttribute("disabled")).toBe(true);
});
