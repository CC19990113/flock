import { act } from "react";
import { it, expect, vi } from "vitest";
import { api as desktopApi } from "../../../src/api";
import { ProjectsPage, type ProjectsPageProps } from "../../../src/features/projects/ProjectsPage";
import { PullRequests } from "../../../src/features/github/PullRequests";
import type { PullApi, Board } from "../../../src/features/github/intake";
import { keyboardHost } from "../shared/keyboardHost";
import { tree } from "./fixtures";

const repo = "CC19990113/flock";
const empty: Board = { repo: null, rows: [] };
const saved: Board = {
  repo, rows: [{ number: 44, revision: 1, fault: null, pending: false, checked_at: Date.now(),
    snapshot: { head: "75210b649", base: "7cd2dfc", head_ref: "patch", base_ref: "master",
      source: "contributor/flock", permission: "READ", account: "reader", state: "OPEN", draft: false,
      files: 2, review: null, mergeable: "MERGEABLE", merge_state: "BLOCKED", merge: null, outcome: null,
      blockers: ["approval"], checks: [{ id: "actions/1", name: "check-attribution", source: "GitHub Actions",
        required: null, attempt: 1, state: "approval", conclusion: "action_required", run: 1 }] } }],
};

function page(api: PullApi, target?: {root:string;repo:string;number:number}): ProjectsPageProps {
  return { locale: "en", online: true, sleeping: false, failedReads: [], rooms: [], goals: [], peers: [], sessions: [],
    listWorktrees: async () => [tree("one"), tree("other", "/other")], refreshAll: async () => {},
    extensions: { initialRoot: target?.root, initialPanel: target ? "pulls" : undefined,
      renderPullRequests: context => <PullRequests key={context.project.repoRoot} {...context} api={api} target={target} /> },
  };
}

it("requires an explicit mapping and reads a PR with no Goal, Issue or task", async () => {
  const ui = await keyboardHost();
  const api: PullApi = { githubProject: vi.fn(async () => empty),
    githubRead: vi.fn(async ({number}) => number ? saved : {repo, rows: [], open: []}) };
  await ui.render(<ProjectsPage {...page(api)} />);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  await ui.press(ui.role("tab").find(tab => tab.textContent === "Pull requests")!, "Enter");
  expect(api.githubRead).not.toHaveBeenCalled();
  expect(ui.field("Repository").value).toBe("");
  await ui.change("Repository", repo);
  await ui.click("Connect and list");
  await ui.change("PR number", "44");
  await ui.click("Refresh PR");
  expect(api.githubRead).toHaveBeenLastCalledWith({root: "/code/site", repo, number: 44}, expect.any(AbortSignal));
  expect(ui.container.textContent).toContain("Maintainer approval required");
  expect(ui.container.textContent).toContain("75210b649");
  expect(ui.container.textContent).toContain("Functional tests unverified");
  expect(ui.nodes("button").some(b => /^(Approve|Merge|Repair)$/.test(b.textContent))).toBe(false);
});

it("connects a project when the repository URL is pasted", async () => {
  const ui = await keyboardHost();
  const githubRead = vi.fn<PullApi["githubRead"]>().mockResolvedValue({repo, rows: [], open: [{number: 44, branch: "patch", draft: false}]});
  await ui.render(<ProjectsPage {...page({githubProject: async () => empty, githubRead})} />);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  await ui.press(ui.role("tab").find(tab => tab.textContent === "Pull requests")!, "Enter");
  await ui.change("Repository", " https://github.com/CC19990113/flock/ ");
  await ui.click("Connect and list");
  expect(githubRead).toHaveBeenCalledWith(expect.objectContaining({root: "/code/site", repo}), expect.any(AbortSignal));
  expect(ui.field("Repository").value).toBe(repo);
  expect(ui.container.textContent).toContain("#44 · patch");
});

it("explains an invalid repository when the Hub rejects the input", async () => {
  const ui = await keyboardHost();
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue(Response.json({error: "Invalid GitHub project or PR selection"}, {status: 400})));
  await ui.render(<ProjectsPage {...page({githubProject: async () => empty, githubRead: desktopApi.githubRead})} />);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  await ui.press(ui.role("tab").find(tab => tab.textContent === "Pull requests")!, "Enter");
  await ui.change("Repository", "https://example.org/CC19990113/flock");
  await ui.click("Connect and list");
  expect(ui.container.textContent).toContain("Check the repository and PR number");
});

it("cancels an old refresh on project switch and never infers a repo from the path", async () => {
  const ui = await keyboardHost();
  let finish!: (data: Board) => void;
  const githubRead = vi.fn<PullApi["githubRead"]>(() => new Promise(resolve => { finish = resolve; }));
  const api: PullApi = { githubProject: async root => root === "/other" ? empty : saved, githubRead };
  await ui.render(<ProjectsPage {...page(api, {root: "/code/site", repo, number: 44})} />);
  await ui.click("Refresh PR");
  await ui.click("All projects");
  expect(githubRead.mock.calls[0][1].aborted).toBe(true);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/other"))!, "click");
  await ui.press(ui.role("tab").find(tab => tab.textContent === "Pull requests")!, "Enter");
  await act(async () => finish(saved));
  expect(ui.field("Repository").value).toBe("");
  expect(ui.container.textContent).not.toContain("75210b649");
});

it("opens only the requested local snapshot and invalidates it offline", async () => {
  const ui = await keyboardHost();
  const props = page({ githubProject: async () => ({...saved, rows: [{...saved.rows[0], number: 46}, ...saved.rows]}),
    githubRead: vi.fn() }, {root: "/code/site", repo, number: 44});
  await ui.render(<ProjectsPage {...props} />);
  expect(ui.container.textContent).toContain(repo + " #44");
  await ui.render(<ProjectsPage {...props} online={false} />);
  expect(ui.container.textContent).toContain("Stale snapshot");
  expect(ui.container.textContent).not.toContain("Maintainer approval required");
});

it("does not open a different repository when a reminder predates remapping", async () => {
  const ui = await keyboardHost();
  const api = { githubProject: async () => saved, githubRead: vi.fn() };
  await ui.render(<ProjectsPage {...page(api, {root: "/code/site", repo: "other/project", number: 44})} />);
  expect(ui.container.textContent).not.toContain("75210b649");
  expect(ui.container.textContent).toContain("Repository mapping changed");
  expect(api.githubRead).not.toHaveBeenCalled();
});

it("revalidates a visible snapshot across windows without reading GitHub or replacing input", async () => {
  const ui = await keyboardHost();
  const githubProject = vi.fn<PullApi["githubProject"]>().mockResolvedValue(saved);
  const api = {githubProject, githubRead: vi.fn()};
  await ui.render(<ProjectsPage {...page(api, {root: "/code/site", repo, number: 44})} />);
  expect(ui.container.textContent).toContain("Maintainer approval required");
  for (const fault of ["denied", "offline", "limited", "unverified"]) {
    githubProject.mockResolvedValue({...saved, rows: [{...saved.rows[0], fault, revision: 2}]});
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    expect(ui.container.textContent).toContain("Stale snapshot");
    expect(ui.container.textContent).not.toContain("Maintainer approval required");
    expect(ui.field("PR number").value).toBe("44");
  }
  githubProject.mockResolvedValue(saved);
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  expect(ui.container.textContent).toContain("Maintainer approval required");
  await ui.change("PR number", "99");
  await ui.change("Repository", "other/project");
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  expect(ui.field("PR number").value).toBe("99");
  expect(ui.field("Repository").value).toBe("other/project");
  expect(api.githubRead).not.toHaveBeenCalled();
});

it("opens the requested PR when the worktree module becomes ready after the first lookup", async () => {
  const ui = await keyboardHost();
  const githubProject = vi.fn<PullApi["githubProject"]>().mockRejectedValueOnce(new Error("not ready"))
    .mockResolvedValue({...saved, rows: [{...saved.rows[0], number: 45}, ...saved.rows]});
  const api = {githubProject, githubRead: vi.fn()};
  await ui.render(<ProjectsPage {...page(api, {root: "/code/site", repo, number: 44})} />);
  expect(ui.container.textContent).not.toContain("Maintainer approval required");
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  expect(ui.field("Repository").value).toBe(repo);
  expect(ui.field("PR number").value).toBe("44");
  expect(ui.container.textContent).toContain("Maintainer approval required");
  expect(api.githubRead).not.toHaveBeenCalled();
});

it("keeps the last commit but hides outdated review, merge and CI conclusions until reverified", async () => {
  const ui = await keyboardHost();
  const snapshot = {...saved.rows[0].snapshot!, review: "APPROVED", merge_state: "CLEAN",
    blockers: [], checks: [{...saved.rows[0].snapshot!.checks[0], state: "passed", conclusion: "SUCCESS"}]};
  const current = {...saved.rows[0], snapshot, checked_at: Date.now()};
  const githubProject = vi.fn<PullApi["githubProject"]>().mockResolvedValue({repo, rows: [current]});
  await ui.render(<ProjectsPage {...page({githubProject, githubRead: vi.fn()}, {root: "/code/site", repo, number: 44})} />);
  const contents = () => ui.container.textContent;
  expect(contents()).toContain("APPROVED");
  expect(contents()).toContain("MERGEABLE");
  expect(contents()).toContain("SUCCESS");
  for (const fields of [{pending: true}, {fault: "denied"}, {checked_at: Date.now() - 301_000}]) {
    githubProject.mockResolvedValue({repo, rows: [{...current, ...fields}]});
    await act(async () => { window.dispatchEvent(new Event("focus")); });
    expect(contents()).toContain("Stale snapshot");
    expect(contents()).toContain(snapshot.head);
    expect(contents()).not.toMatch(/APPROVED|MERGEABLE|CLEAN|SUCCESS/);
  }
  githubProject.mockResolvedValue({repo, rows: [current]});
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  expect(contents()).toContain("APPROVED");
  expect(contents()).toContain("SUCCESS");
});

it("uses the reminder's registered root when the project groups equivalent paths", async () => {
  const ui = await keyboardHost();
  const root = "/code/site/";
  const githubProject = vi.fn<PullApi["githubProject"]>(async path => path === root ? saved : empty);
  const api = {githubProject, githubRead: vi.fn()};
  const props = page(api, {root, repo, number: 44});
  await ui.render(<ProjectsPage {...props} listWorktrees={async () => [tree("one"), tree("two", root)]} />);
  expect(githubProject).toHaveBeenCalledWith(root, expect.any(AbortSignal));
  expect(ui.container.textContent).toContain(repo + " #44");
  expect(api.githubRead).not.toHaveBeenCalled();
});
