import { act } from "react";
import { it, expect, vi } from "vitest";
import { api as desktopApi } from "../../../src/api";
import { ProjectsPage, type ProjectsPageProps } from "../../../src/features/projects/ProjectsPage";
import { PullRequests } from "../../../src/features/github/PullRequests";
import type { PullApi, Board } from "../../../src/features/github/intake";
import { keyboardHost } from "../shared/keyboardHost";
import type { CreateGoalRequest } from "../../../src/types";
import { peer } from "../shared/data";
import { goal, task, tree } from "./fixtures";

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

function page(api: PullApi, target?: {root:string;repo:string;number:number}, assignment?: React.ComponentProps<typeof PullRequests>["assignment"]): ProjectsPageProps {
  return { locale: "en", online: true, sleeping: false, failedReads: [], rooms: [], goals: [], peers: [], sessions: [],
    listWorktrees: async () => [tree("one"), tree("other", "/other")], refreshAll: async () => {},
    extensions: { initialRoot: target?.root, initialPanel: target ? "pulls" : undefined,
      renderPullRequests: context => <PullRequests key={context.project.repoRoot} {...context} api={api} target={target} assignment={assignment} /> },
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

it.each([
  " https://github.com/CC19990113/flock/ ",
  "https://github.com/CC19990113/flock.git",
])("connects a project when pasting %s", async url => {
  const ui = await keyboardHost();
  const githubRead = vi.fn<PullApi["githubRead"]>().mockResolvedValue({repo, rows: [], open: [{number: 44, branch: "patch", draft: false}]});
  await ui.render(<ProjectsPage {...page({githubProject: async () => empty, githubRead})} />);
  await ui.fire(ui.nodes("button").find(b => b.textContent.includes("/code/site"))!, "click");
  await ui.press(ui.role("tab").find(tab => tab.textContent === "Pull requests")!, "Enter");
  await ui.change("Repository", url);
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
  await ui.change("Repository", "other/project");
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

it("opens a pasted PR link in one action, mapping before reading when necessary", async () => {
  const ui = await keyboardHost();
  const githubRead = vi.fn<PullApi["githubRead"]>(async ({number}) => number ? saved : {repo, rows: [], open: []});
  await ui.render(<ProjectsPage {...page({githubProject: async () => empty, githubRead}, {root: "/code/site", repo, number: 44})} />);
  await ui.change("Repository", " https://github.com/CC19990113/flock/pull/44/files?diff=split#diff-123 ");
  expect(githubRead).not.toHaveBeenCalled();
  await ui.click("Connect and open #44");
  expect(githubRead.mock.calls.map(([req]) => [req.repo, req.number])).toEqual([[repo, undefined], [repo, 44]]);
  expect(ui.field("Repository").value).toBe(repo);
  expect(ui.field("PR number").value).toBe("44");
  expect(ui.container.textContent).toContain("75210b649");
  await ui.change("Repository", "https://github.com/CC19990113/flock/pull/44");
  await ui.click("Open #44");
  expect(githubRead).toHaveBeenCalledTimes(3);
});

it("filters a PR list locally and loads older and merged entries on demand", async () => {
  const ui = await keyboardHost();
  const first = {number: 61, branch: "feature/url", title: "Accept URLs", author: "alice", draft: false, ci: "FAILURE", mergeable: "CONFLICTING", review: "CHANGES_REQUESTED"};
  const second = {number: 60, branch: "fix", title: "Fix upload", author: "bob", draft: true};
  const githubRead = vi.fn<PullApi["githubRead"]>(async ({state, after}) => {
    if (state === "MERGED") return {repo, rows: [], state, items: [{...first, number: 42, title: "Already merged"}]};
    if (after) return {repo, rows: [], open: [second, {...first, number: 52, title: "Earlier"}]};
    return {repo, rows: [], open: [first, second], total: 3, next: "page-2"};
  });
  await ui.render(<ProjectsPage {...page({githubProject: async () => saved, githubRead}, {root: "/code/site", repo, number: 44})} />);
  await ui.click("Refresh list");
  await ui.change("Filter pull requests", "ALICE");
  expect(ui.container.textContent).toContain("Accept URLs");
  expect(ui.container.textContent).toContain("CI failed");
  expect(ui.container.textContent).toContain("Conflict");
  expect(ui.container.textContent).toContain("Changes requested");
  expect(ui.container.textContent).not.toContain("Fix upload");
  await ui.change("Filter pull requests", "");
  await ui.click("Drafts");
  expect(ui.container.textContent).not.toContain("Accept URLs");
  expect(ui.container.textContent).toContain("Fix upload");
  expect(githubRead).toHaveBeenCalledTimes(1);
  await ui.click("Open");
  await ui.click("Load more");
  expect(githubRead.mock.calls.at(-1)?.[0].after).toBe("page-2");
  expect(ui.container.textContent).toContain("Earlier");
  expect(ui.nodes("button").filter(b => b.textContent.includes("Fix upload"))).toHaveLength(1);
  await ui.click("Merged");
  expect(ui.container.textContent).toContain("Already merged");
  expect(ui.container.textContent).not.toContain("Fix upload");
});

function assignmentFixture() {
  const created = goal([task("review", {assignee_peer: "codex"})]);
  return {
    peers: [{...peer, id: "codex", display_name: "Codex"}],
    createGoal: vi.fn(async (_request: CreateGoalRequest) => created), openGoal: vi.fn(),
  };
}

it("rechecks the selected commit then dispatches a real review goal to the chosen local AI", async () => {
  const ui = await keyboardHost();
  const assignment = assignmentFixture();
  const githubRead = vi.fn<PullApi["githubRead"]>().mockResolvedValue(saved);
  await ui.render(<ProjectsPage {...page({githubProject: async () => saved, githubRead}, {root: "/code/site", repo, number: 44}, assignment)} />);
  await ui.click("Assign to AI");
  await ui.change("AI agent", "codex");
  await ui.change("Focus (optional)", "Check cancellation");
  expect(assignment.createGoal).not.toHaveBeenCalled();
  await ui.click("Start review");
  expect(githubRead).toHaveBeenCalledWith({root: "/code/site", repo, number: 44}, expect.any(AbortSignal));
  expect(assignment.createGoal).toHaveBeenCalledTimes(1);
  const request = vi.mocked(assignment.createGoal).mock.calls[0][0];
  expect(request.workspace_path).toBe("/code/site");
  expect(request.tasks[0]).toMatchObject({key: "review", assignee_peer: "codex"});
  for (const expected of ["https://github.com/CC19990113/flock/pull/44", "75210b649", "7cd2dfc", "Check cancellation", "read-only"]) {
    expect(request.tasks[0].instruction).toContain(expected);
  }
  expect(request.tasks[0].verify_cmd).toBeUndefined();
  await ui.click("View task");
  expect(assignment.openGoal).toHaveBeenCalledWith("g", "task-review");
});

it("opens version-bound file patches and reviews only on demand, then drops them on a stale read", async () => {
  const ui = await keyboardHost();
  const githubInspect = vi.fn(async ({view}) => view === "files" ? {
    files: [{path: "src/main.ts", status: "modified", additions: 1, deletions: 1, patch: "-old\n+fixed"}], more: false, partial: false,
  } : {reviews: [{state: "CHANGES_REQUESTED", author: "amy", body: "Add a test", commit: "previous"}], threads: [{path: "main.ts", line: 2,
    resolved: false, outdated: false, comments: [{author: "lee", body: "Missing guard"}]}], comments: [], partial: false});
  const props = page({githubProject: async () => saved, githubRead: vi.fn(), githubInspect}, {root: "/code/site", repo, number: 44});
  await ui.render(<ProjectsPage {...props} />);
  expect(githubInspect).not.toHaveBeenCalled();
  await ui.click("Files changed");
  expect(githubInspect).toHaveBeenCalledWith({root: "/code/site", repo, number: 44, head: "75210b649", base: "7cd2dfc", revision: 1, view: "files", page: 1}, expect.any(AbortSignal));
  expect(ui.container.textContent).toContain("src/main.ts");
  expect(ui.container.textContent).toContain("+fixed");
  await ui.click("Reviews");
  expect(ui.container.textContent).toContain("Add a test");
  expect(ui.container.textContent).toContain("Earlier commit");
  expect(ui.container.textContent).toContain("Missing guard");
  await ui.render(<ProjectsPage {...props} online={false} />);
  expect(ui.container.textContent).not.toContain("Missing guard");
});

it("queues a blocked PR and pauses the queue without sending a merge", async () => {
  const ui = await keyboardHost();
  const queue = {version: 1, paused: false, items: [{number:44, after:null}], pending:null, history:[]};
  const githubQueue = vi.fn().mockResolvedValueOnce({...saved, queue}).mockResolvedValueOnce({...saved, queue:{...queue, version:2, paused:true}});
  const api = {githubProject: async () => saved, githubRead: vi.fn(), githubQueue};
  await ui.render(<ProjectsPage {...page(api, {root:"/code/site",repo,number:44})} />);
  await ui.click("Add #44 to queue");
  expect(githubQueue.mock.calls[0][0]).toEqual({root:"/code/site",repo,version:0,action:{kind:"add",numbers:[44]}});
  expect(ui.container.textContent).not.toContain("Review merge");
  await ui.click("Pause queue");
  expect(githubQueue.mock.calls[1][0]).toMatchObject({version:1,action:{kind:"pause",paused:true}});
  expect(ui.container.textContent).toContain("Resume queue");
});

it("confirms exactly one revision and only allows rechecking an uncertain receipt", async () => {
  const ui = await keyboardHost();
  const approval = {number:44, revision:1, account:"owner", head:"a".repeat(40), base:"b".repeat(40), target:"master"};
  const queue = {version:1, paused:false, items:[{number:44,after:null}], pending:null, history:[]};
  const board: Board = {repo, queue, rows:[{...saved.rows[0], snapshot:{...saved.rows[0].snapshot!, ...approval,
    permission:"WRITE", rollup:"SUCCESS", merge_state:"CLEAN", blockers:[], checks:[{...saved.rows[0].snapshot!.checks[0], required:true, state:"passed", conclusion:"success"}]}}]};
  const pending = {approval, root:"/code/site", id:"request-id", at:Date.now(), response:null, merge:null, verified_at:null};
  const githubQueue = vi.fn().mockResolvedValueOnce({...board,queue:{...queue,version:2,pending}})
    .mockResolvedValueOnce({...board, queue:{...queue,version:3,items:[],history:[{...pending,merge:"c".repeat(40),verified_at:Date.now()}]}});
  const api = {githubProject:async () => board, githubRead:vi.fn(), githubQueue};
  await ui.render(<ProjectsPage {...page(api, {root:"/code/site",repo,number:44})} />);
  await ui.click("Review merge");
  expect(githubQueue).not.toHaveBeenCalled();
  await ui.click("Confirm merge #44");
  expect(githubQueue.mock.calls[0][0]).toMatchObject({version:1, action:{kind:"approve",approval}});
  expect(ui.container.textContent).not.toContain("Review merge");
  await ui.click("Recheck receipt");
  expect(githubQueue.mock.calls[1][0].action).toEqual({kind:"recheck"});
  expect(ui.container.textContent).toContain("c".repeat(40));
});

function failedBoard(runs: number[]): Board {
  const snapshot = saved.rows[0].snapshot!;
  const failure = {kind:"code",run:7,attempt:1,job:"lint",step:"Check types",path:"src/main.ts",line:12,reason:"TS123"};
  const checks = runs.map(run => ({...snapshot.checks[0], id:"actions/" + run, run, state:"failed", conclusion:"failure"}));
  return {repo, rows:[{...saved.rows[0], snapshot:{...snapshot, blockers:["failed"], rollup:"FAILURE", failure, checks}}]};
}

it("keeps diagnostics visible but hides auto-repair when another CI run also failed", async () => {
  const ui = await keyboardHost();
  const api = {githubProject:async () => failedBoard([7,8]), githubRead:vi.fn(), githubQueue:vi.fn()};
  await ui.render(<ProjectsPage {...page(api,{root:"/code/site",repo,number:44},assignmentFixture())} />);
  expect(ui.container.textContent).toContain("src/main.ts:12");
  expect(ui.container.textContent).not.toContain("Enable local auto-repair");
});

it("opts in to bounded CI repair for a diagnosed failure and follows its Goal", async () => {
  const ui = await keyboardHost();
  const assignment = assignmentFixture();
  const board = failedBoard([7]);
  const failure = board.rows[0].snapshot!.failure!;
  const repair = {number:44,agent:"codex",root:"/code/site",phase:"waiting",attempts:[{goal:"auto-id",head:"old",fix:"abc",failure}]};
  const githubQueue = vi.fn().mockResolvedValue({...board,queue:{items:[],version:2,history:[],repairs:[repair]}});
  const api = {githubProject:async () => board,githubRead:vi.fn(),githubQueue};
  await ui.render(<ProjectsPage {...page(api,{root:"/code/site",repo,number:44},assignment)} />);
  expect(ui.container.textContent).toContain("src/main.ts:12");
  await ui.change("CI repair agent","codex");
  expect(githubQueue).not.toHaveBeenCalled();
  await ui.click("Enable local auto-repair");
  expect(githubQueue.mock.calls[0][0]).toMatchObject({version:0,action:{kind:"repair",agent:"codex",number:44,revision:1}});
  expect(ui.container.textContent).toContain("1/2");
  await ui.click("View repair 1");
  expect(assignment.openGoal).toHaveBeenCalledWith("auto-id");
  await ui.click("Stop auto-repair");
  expect(githubQueue.mock.calls[1][0]).toMatchObject({version:2,action:{kind:"stop_repair",number:44}});
});

it("keeps a manual handoff distinct from a verified merge", async () => {
  const ui = await keyboardHost();
  const approval = {number:44,revision:1,head:"a",base:"b",target:"master",account:"owner"};
  const pending = {id:"lost",root:"/code/site",at:Date.now()-90000,approval,merge:null,response:null,verified_at:null};
  const queue = {items:[{number:44,after:null}],version:2,paused:false,pending,history:[]};
  const githubQueue = vi.fn().mockResolvedValue({...saved,queue:{...queue,paused:true,pending:null,history:[{...pending,observed:"OPEN"}]}});
  const api = {githubProject:async () => ({...saved,queue}),githubRead:vi.fn(),githubQueue};
  await ui.render(<ProjectsPage {...page(api,{root:"/code/site",repo,number:44})} />);
  await ui.click("Archive as unverified and pause");
  expect(githubQueue.mock.calls[0][0]).toMatchObject({action:{kind:"handoff",id:"lost"}});
  expect(ui.container.textContent).toContain("Unverified · OPEN");
  expect(ui.container.textContent).not.toContain("Merge parents verified");
});

it("adds only filtered open PRs in list order and omits queued entries", async () => {
  const ui=await keyboardHost();
  const queue={version:3,items:[{number:44,after:null}],paused:false,pending:null,history:[]};
  const board={...saved,queue};
  const githubQueue=vi.fn().mockResolvedValue(board);
  const githubRead=vi.fn().mockResolvedValue({...board,open:[51,44,45,46].map(number => ({number,draft:false,branch:number===45?"other":"patch"}))});
  const api={githubQueue,githubRead,githubProject:async()=>board};
  await ui.render(<ProjectsPage {...page(api,{root:"/code/site",repo,number:44})} />);
  await ui.click("Refresh list");
  await ui.change("Filter pull requests","patch");
  await ui.click("Queue visible PRs (2)");
  expect(githubQueue.mock.calls[0][0]).toEqual({root:"/code/site",repo,version:3,action:{kind:"add",numbers:[51,46]}});
});
