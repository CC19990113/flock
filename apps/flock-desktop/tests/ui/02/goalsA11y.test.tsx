import { useState } from "react";
import { expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { GoalsView } from "../../../src/components/GoalsView";
import type { GoalDetail, GoalTask } from "../../../src/types";
import { goal } from "../shared/data";
import { keyboardHost } from "../shared/keyboardHost";

const task: GoalTask = {
  id: "first", goal_id: goal.goal.id, key: "A", title: "Check layout", instruction: "",
  assignee_peer: "observer", status: "needs_input", question: "Which layout?", blocked_by: [],
  attempt: 0, retry_count: 0, created_at: 1, updated_at: 1,
};
const active: GoalDetail = { ...goal, tasks: [
  task, { ...task, id: "second", key: "B", status: "done", title: "Review", summary: "Ready" },
] };
const done: GoalDetail = { ...goal, goal: { ...goal.goal, id: "done", title: "Completed", status: "completed" } };

async function setup() {
  const ui = await keyboardHost();
  const control = vi.fn(async () => {});
  const remove = vi.fn(async () => {});
  function Page({ goals }: { goals: GoalDetail[] }) {
    const [selected, select] = useState("");
    return <PreferencesProvider>
      <GoalsView goals={goals} selectedGoalId={selected} onSelectGoal={select} peers={[]}
        onControlGoal={control} onDeleteGoal={remove} onOpenRoom={vi.fn()} />
    </PreferencesProvider>;
  }
  const show = (goals = [active, done]) => ui.render(<Page goals={goals} />);
  await show();
  return { ...ui, show, control, remove };
}

it("roves through goals, keeps one visible tab stop across filters and restores after confirmation", async () => {
  const ui = await setup();
  const aside = ui.nodes("aside")[0];
  const rows = () => aside.querySelectorAll("[aria-current]");
  const filters = aside.querySelectorAll("[aria-pressed]");
  expect(filters.map(n => n.attrs.get("aria-pressed"))).toEqual(["true", "false", "false"]);
  expect(rows().map(n => n.attrs.get("tabindex"))).toEqual(["0", "-1"]);
  await ui.press(rows()[0], "ArrowDown", { defaultPrevented: true });
  expect(rows()[0].attrs.get("aria-current")).toBe("true");
  await ui.press(rows()[0], "End");
  expect(document.activeElement === rows()[1]).toBe(true);
  expect(rows()[1].attrs.get("aria-current")).toBe("true");
  const detail = ui.container.querySelector(".goals-detail")!;
  const trigger = detail.querySelectorAll("button").at(-1)!;
  await ui.fire(trigger, "click");
  const confirm = detail.querySelector("[role=group]")!;
  const cancel = confirm.querySelectorAll("button").at(-1)!;
  expect(document.activeElement === cancel).toBe(true);
  await ui.press(cancel, "Escape", { isComposing: true });
  expect(confirm.isConnected).toBe(true);
  await ui.press(cancel, "Escape");
  expect(document.activeElement === trigger).toBe(true);
  expect(ui.remove).not.toHaveBeenCalled();

  await ui.fire(filters[1], "click");
  expect(rows().map(n => n.attrs.get("tabindex"))).toEqual(["0"]);
  expect(rows()[0].attrs.get("aria-current")).toBe("true");
  expect(detail.attrs.get("aria-label")).toBe(active.goal.title);
  const cancelGoal = detail.querySelectorAll("button").find(n => n.textContent.trim() === "Cancel Goal")!;
  await ui.fire(cancelGoal, "click");
  const prompt = detail.querySelector("[aria-busy]")!;
  expect(prompt.attrs.get("role")).toBe("group");
  const dismiss = prompt.querySelectorAll("button").at(-1)!;
  expect(document.activeElement === dismiss).toBe(true);
  await ui.press(dismiss, "Escape");
  expect(document.activeElement === cancelGoal).toBe(true);
  expect(ui.control).not.toHaveBeenCalled();
  await ui.press(rows()[0], "Home");
  expect(ui.container.querySelector(".goal-dag")).toBeTruthy();
});

it("labels the answer and sends only an unconsumed non-repeating shortcut", async () => {
  const ui = await setup();
  const answer = ui.nodes("input").find(n => n.attrs.get("aria-label") === task.question)!;
  answer.value = "classic";
  await ui.fire(answer, "input");
  for (const flag of [{ repeat: true }, { keyCode: 229 }, { isComposing: true }, { defaultPrevented: true }]) {
    await ui.press(answer, "Enter", { ctrlKey: true, ...flag });
  }
  expect(ui.control).not.toHaveBeenCalled();
  await ui.press(answer, "Enter", { metaKey: true });
  expect(ui.control).toHaveBeenCalledExactlyOnceWith(goal.goal.id, { action: "answer", task_id: task.id, text: "classic" });
});

it("shows loop evidence and submits human retry instructions with the original task id", async () => {
  const ui = await setup();
  await ui.show([{ ...active, tasks: [{
    ...task, status: "needs_review", question: undefined,
    loop: {
      enabled: true, phase: "stopped", completed_rounds: 4, max_rounds: 4, extra_rounds: 0,
      max_duration_secs: 300, extra_seconds: 0, stagnant_cycles: 1, max_stagnant_rounds: 2,
      stop_reason: "budget_rounds", fresh_session: true, max_handoff_chars: 2000,
      stop_file: "STOP", rotation: [{ peer: "observer", role: "review", model: "review-model" }],
      trajectory: ["4 observer exit=1"], handoff: "Check missing file",
    },
  }] }]);
  for (const text of ["4/4", "budget_rounds", "review-model", "Check missing file", "4 rounds + 300s"]) {
    expect(ui.container.textContent).toContain(text);
  }
  const guidance = ui.nodes("textarea").find(n => n.attrs.get("placeholder") === "Additional instructions (optional)")!;
  guidance.value = "Check the fixtures";
  await ui.fire(guidance, "input");
  const retry = ui.nodes("button").find(n => n.textContent.trim().startsWith("Retry"))!;
  await ui.fire(retry, "click");
  expect(ui.control).toHaveBeenCalledExactlyOnceWith(goal.goal.id, {
    action: "retry", task_id: task.id, text: "Check the fixtures",
  });
});

it("traps both Tab directions, roves nodes and clears the DAG search before restoring its toggle", async () => {
  const ui = await setup();
  const toggle = () => ui.container.querySelector(".goal-dag-toggle")!;
  await ui.fire(toggle(), "click");
  const dialog = ui.nodes("dialog")[0];
  expect(dialog.attrs.get("aria-modal")).toBe("true");
  expect(ui.doc.getElementById(dialog.attrs.get("aria-labelledby")!)?.textContent).toContain(goal.goal.title);
  expect(document.activeElement === toggle()).toBe(true);
  const nodes = dialog.querySelectorAll(".goal-dag-node");
  expect(nodes.map(n => n.attrs.get("tabindex"))).toEqual(["0", "-1"]);
  const first = dialog.querySelector("button:enabled")!;
  await ui.press(first, "Tab", { shiftKey: true });
  expect(document.activeElement === nodes[0]).toBe(true);
  await ui.press(nodes[0], "Tab");
  expect(document.activeElement === first).toBe(true);
  await ui.press(nodes[0], "End");
  expect(document.activeElement === nodes[1]).toBe(true);
  expect(nodes.map(n => n.attrs.get("tabindex"))).toEqual(["-1", "0"]);
  const search = dialog.querySelector("input")!;
  search.value = "layout";
  await ui.fire(search, "input");
  for (const flags of [{ defaultPrevented: true }, { keyCode: 229 }, { isComposing: true }, { repeat: true }]) {
    await ui.press(search, "Enter", flags);
    await ui.press(search, "Escape", flags);
    expect(search.value).toBe("layout");
    expect(nodes[1].attrs.get("aria-pressed")).toBe("true");
  }
  await ui.press(search, "Escape");
  expect(search.value).toBe("");
  expect(dialog.isConnected).toBe(true);
  await ui.press(search, "Escape");
  expect(dialog.isConnected).toBe(false);
  expect(document.activeElement === toggle()).toBe(true);
});

it("does not transfer focus to the next goal's delete action when the original disappears", async () => {
  const ui = await setup();
  const next = { ...done, goal: { ...done.goal, id: "next", title: "Another goal" } };
  await ui.show([done, next]);
  const detail = ui.container.querySelector(".goals-detail")!;
  await ui.fire(detail.querySelectorAll("button").at(-1)!, "click");
  const confirm = detail.querySelector("[role=group]")!.querySelector("button")!;
  confirm.focus();
  await ui.fire(confirm, "focusin");
  await ui.show([next]);
  expect(document.activeElement === ui.container.querySelector("[aria-current=true]")).toBe(true);
  expect(ui.remove).not.toHaveBeenCalled();
});

it("falls back to a visible goal when live data removes the expanded graph", async () => {
  const ui = await setup();
  await ui.fire(ui.container.querySelector(".goal-dag-toggle")!, "click");
  await ui.fire(ui.nodes("dialog")[0].querySelector("input")!, "focusin");
  await ui.show([done]);
  expect(ui.nodes("dialog")).toHaveLength(0);
  expect(document.activeElement === ui.container.querySelector("[aria-current=true]")).toBe(true);
});

it("does not offer a task approval without an unambiguous task id", async () => {
  const ui = await setup();
  const invalid = { ...task, id: "", status: "needs_review" as const };
  await ui.show([{ ...active, tasks: [invalid] }]);
  expect(ui.nodes("button").some(node => node.textContent.includes("Approve"))).toBe(false);
  expect(ui.control).not.toHaveBeenCalled();
});

it("keeps the roving tab stop on the focused node after clearing selection", async () => {
  const ui = await setup();
  const nodes = ui.container.querySelectorAll(".goal-dag-node");
  await ui.press(nodes[0], "End");
  await ui.press(nodes[1], "Escape");
  expect(document.activeElement === nodes[1]).toBe(true);
  expect(nodes[1].attrs.get("aria-pressed")).toBe("false");
  expect(nodes.map(n => n.attrs.get("tabindex"))).toEqual(["-1", "0"]);
});

it("discards a draft when the same task asks a different question", async () => {
  const ui = await setup();
  const answer = ui.nodes("input").find(node => node.attrs.get("aria-label") === task.question)!;
  answer.value = "first answer";
  await ui.fire(answer, "input");
  await ui.show([{ ...active, tasks: [{ ...task, question: "New question?" }] }]);
  expect(ui.nodes("input").find(node => node.attrs.get("aria-label") === "New question?")!.value).toBe("");
});
