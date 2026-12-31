import { act, useState, type ReactNode } from "react";
import { expect, it, vi } from "vitest";
import { OpenPull, pullUpdates, type PullTarget } from "../../../src/features/github/intake";
import { PullRequests } from "../../../src/features/github/PullRequests";
import { Inbox } from "../../../src/features/inbox/Inbox";
import { ProjectsPage } from "../../../src/features/projects/ProjectsPage";
import { empty } from "../inboxFixtures";
import { keyboardHost } from "../shared/keyboardHost";
import { tree } from "./fixtures";

const reminders = vi.hoisted(() => vi.fn());
vi.mock("../../../src/api", () => ({api: {githubReminders: reminders}}));
vi.mock("radix-ui", async importOriginal => {
  const pass = ({children}: {children: ReactNode}) => children;
  return { ...await importOriginal<typeof import("radix-ui")>(), Popover: {Root: pass, Trigger: pass, Portal: pass, Content: pass}};
});

function desktopModel() {
  return {...empty, online: true, sleeping: false, paused: false, failedReads: [], rooms: [],
    authSyncing: false, reconnecting: false, showWebUnlockCard: false, desktop: {scopeId: 1},
    deliveryLock: {}, navigate: vi.fn(), refreshAll: vi.fn()};
}

it("opens the exact local PR from 07 and removes the reminder when resolved", async () => {
  const ui = await keyboardHost();
  const target = {root: "/code/site", repo: "CC19990113/flock", number: 45, reason: "manual", revision: 1};
  reminders.mockResolvedValue({items: [target]});
  const model = desktopModel();
  const api = {githubProject: vi.fn(async () => ({
    repo: target.repo, rows: [44, 45].map(number => ({
      number, fault: "missing", snapshot: null, pending: false, revision: 1, checked_at: 0,
    })),
  })), githubRead: vi.fn()};
  function Host() {
    const [pull, open] = useState<PullTarget>();
    return <OpenPull.Provider value={open}>
      <Inbox model={model} locale="en" />
      {pull && <ProjectsPage rooms={[]} goals={[]} sessions={[]} peers={[]} locale="en"
        sleeping={false} online failedReads={[]} listWorktrees={async () => [tree("b", "/b"), tree("a")]}
        refreshAll={model.refreshAll} extensions={{
          initialRoot: pull.root, initialPanel: "pulls",
          renderPullRequests: context => <PullRequests {...context} api={api} target={pull} />,
        }} />}
    </OpenPull.Provider>;
  }
  await ui.render(<Host />);
  await ui.click("Open PR");
  expect(ui.role("tab").find(tab => tab.textContent === "Pull requests")?.attrs.get("aria-selected")).toBe("true");
  expect(ui.field("PR number").value).toBe("45");
  expect(api.githubProject).toHaveBeenCalledWith(target.root, expect.any(AbortSignal));
  expect(api.githubRead).not.toHaveBeenCalled();
  expect(model.navigate).not.toHaveBeenCalled();
  reminders.mockResolvedValue({items: []});
  await act(async () => { pullUpdates.dispatchEvent(new Event("refresh")); });
  expect(ui.button("Open PR")).toBeUndefined();
});

it("clears a recovered reminder without a same-window refresh and pauses in sleep", async () => {
  vi.useFakeTimers({toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"]});
  try {
    const ui = await keyboardHost();
    const target = {root: "/code/site", repo: "CC19990113/flock", number: 45, reason: "pending", revision: 1};
    reminders.mockReset().mockResolvedValueOnce({items: [target]}).mockResolvedValue({items: []});
    const model = desktopModel();
    const inbox = (sleeping: boolean) => <OpenPull.Provider value={vi.fn()}>
      <Inbox model={{...model, sleeping}} locale="en" />
    </OpenPull.Provider>;
    await ui.render(inbox(false));
    expect(ui.button("Open PR")).toBeDefined();
    await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
    expect(ui.button("Open PR")).toBeUndefined();
    expect(reminders).toHaveBeenCalledTimes(2);
    await ui.render(inbox(true));
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
    expect(reminders).toHaveBeenCalledTimes(2);
  } finally {
    vi.useRealTimers();
  }
});

it("retries the local 07 list after a worktree 503 and follows Hub recovery", async () => {
  vi.useFakeTimers({toFake: ["setTimeout", "clearTimeout"]});
  try {
    const ui = await keyboardHost();
    const target = {root: "/code/site", repo: "CC19990113/flock", number: 45, reason: "pending", revision: 1};
    reminders.mockReset().mockRejectedValueOnce(new Error("503"))
      .mockResolvedValueOnce({items: [target]}).mockResolvedValue({items: []});
    const model = desktopModel();
    await ui.render(<OpenPull.Provider value={vi.fn()}>
      <Inbox model={model} locale="en" />
    </OpenPull.Provider>);
    const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
    await advance(29_999);
    expect(reminders).toHaveBeenCalledTimes(1);
    expect(ui.button("Open PR")).toBeUndefined();
    await advance(1);
    expect(ui.button("Open PR")).toBeDefined();
    await advance(5_000);
    expect(ui.button("Open PR")).toBeUndefined();
    expect(reminders).toHaveBeenCalledTimes(3);
    expect(model.refreshAll).not.toHaveBeenCalled();
  } finally {
    vi.useRealTimers();
  }
});

it("stops observing a hidden window or disabled worktree and drops late replies", async () => {
  const ui = await keyboardHost();
  const inbox = (enabled: boolean) => {
    const model = {...desktopModel(), modules: [{id: "worktree" as const, enabled}]};
    return <OpenPull.Provider value={vi.fn()}><Inbox model={model} locale="en" /></OpenPull.Provider>;
  };
  let finish!: (data: unknown) => void;
  reminders.mockReset().mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockResolvedValue({items: []});
  await ui.render(inbox(false));
  expect(reminders).not.toHaveBeenCalled();
  await ui.render(inbox(true));
  expect(reminders).toHaveBeenCalledTimes(1);
  const visible = async (show: boolean) => act(async () => {
    Object.assign(ui.doc, {hidden: !show});
    ui.doc.dispatchEvent(new Event("visibilitychange"));
  });
  await visible(false);
  expect(reminders.mock.calls[0][0].aborted).toBe(true);
  await visible(true);
  await act(async () => finish({items: [{root: "/code/site", repo: "CC19990113/flock",
    number: 45, reason: "pending", revision: 1}]}));
  expect(ui.button("Open PR")).toBeUndefined();
  await ui.render(inbox(false));
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  expect(reminders).toHaveBeenCalledTimes(2);
});
