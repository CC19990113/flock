import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { InboxReview } from "../../src/features/inbox/InboxReview";
import { decisionFor } from "../../src/features/inbox/actions";
import { InboxPanel } from "../../src/features/inbox/InboxPanel";
import { selectInbox } from "../../src/features/inbox/model";
import { approval, empty, goal, task } from "./inboxFixtures";

const model = {
  ...empty, approvals: [approval], goals: [goal([task("needs_input"), task("needs_review"), task("failed")])],
  rooms: [{ id: "room", title: "Workspace" }],
  online: true, sleeping: false, authSyncing: false, reconnecting: false,
  showWebUnlockCard: false, paused: false, failedReads: [],
  handleControlGoal: vi.fn(async () => {}),
  handleResolveApproval: vi.fn(async () => approval),
};
const props = {
  items: selectInbox(model), model, onOpen: vi.fn(), onSubmit: vi.fn(), onRefresh: vi.fn(),
};

it("renders bilingual grouped triage with source labels and keeps navigation for read-only rows", () => {
  const html = renderToStaticMarkup(<InboxPanel {...props} locale="en" />);
  for (const label of ["Inbox", "Approval", "Needs input", "Review", "Failed", "Open goal", "Open room",
    "Run checks", "Workspace", "Project", "View details"]) expect(html).toContain(label);
  expect(html).not.toContain(approval.detail);
  const offline = renderToStaticMarkup(
    <InboxPanel {...props} model={{ ...model, online: false }} locale="zh-CN" />
  );
  for (const label of ["待办", "审批", "需输入", "待确认", "失败", "打开目标", "打开房间", "只读"]) {
    expect(offline).toContain(label);
  }
  expect(offline).not.toContain("查看详情");
  expect(model.handleResolveApproval).not.toHaveBeenCalled();
  expect(model.handleControlGoal).not.toHaveBeenCalled();
});

it("shows the exact question or approval context before offering only the matching actions", () => {
  const render = (kind: "approval" | "input" | "confirmation" | "failure") => {
    const decision = decisionFor(model, props.items.find(item => item.kind === kind)!)!;
    return renderToStaticMarkup(<InboxReview decision={decision} locale="en" onSubmit={props.onSubmit} />);
  };
  const room = render("approval");
  expect(room).toContain(approval.detail);
  expect(room).toContain("@peer");
  expect(room).toContain("Approve once");
  expect(room).toContain("Deny");
  expect(room).not.toContain("Retry");
  const question = render("input");
  expect(question).toContain("What should change?");
  expect(question).toContain("<textarea");
  expect(question).toMatch(/<button[^>]*disabled=""[^>]*>Send answer/);
  expect(question).not.toContain("Approve");
  expect(render("confirmation")).toContain("Approve task");
  expect(render("failure")).toContain("Retry task");
  expect(props.onSubmit).not.toHaveBeenCalled();
});

it("does not announce an empty inbox as current when a source failed to refresh", () => {
  const stale = renderToStaticMarkup(
    <InboxPanel {...props} items={[]} model={{ ...model, failedReads: ["goals"] }} locale="en" />
  );
  expect(stale).toContain("Some items may be out of date.");
  expect(stale).not.toContain("Nothing needs your attention.");
  expect(renderToStaticMarkup(<InboxPanel {...props} items={[]} locale="en" />))
    .toContain("Nothing needs your attention.");
});

it("counts a read-only PR reminder without creating an approval or a task", () => {
  const pulls = [{root: "/code/site", repo: "CC19990113/flock", number: 45, reason: "manual", revision: 2}];
  const html = renderToStaticMarkup(<InboxPanel {...props} items={[]} locale="zh-CN"
    pulls={pulls} onPull={vi.fn()} />);
  expect(html).toContain("待办 · 1");
  expect(html).toContain("CC19990113/flock #45");
  expect(html).toContain("回执不明");
  expect(html).not.toContain("查看详情");
});
