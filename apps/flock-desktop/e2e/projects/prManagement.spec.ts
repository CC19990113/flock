import { expect, test, type Desktop } from "../shared/desktop";
import { tree, goal, task } from "../../tests/ui/projects/fixtures";
import type { Board, MergeQueue, QueueAction } from "../../src/features/github/intake";
import type { CreateGoalRequest } from "../../src/types";

test("open an existing PR, inspect its diff and dispatch a review without an Issue", async ({desktop, page}, info) => {
  const repo = "team/flock", root = "/code/flock";
  const head = "b".repeat(40), base = "a".repeat(40);
  const item = {number: 61, title: "Support repository links", branch: "feature/links", author: "dev", base: "main", draft: false,
    ci: "FAILURE", mergeable: "MERGEABLE", review: "CHANGES_REQUESTED", head};
  const board: Board = {repo: null, rows: []};
  const sent: CreateGoalRequest[] = [];
  desktop.http.set("GET /api/v1/worktrees", () => ({json: [tree("alpha", root)]}));
  desktop.http.set("GET /api/v1/github/reminders", () => ({json: {items: []}}));
  desktop.http.set("GET /api/v1/github/project", () => ({json: board}));
  desktop.http.set("POST /api/v1/github/read", (_, body) => {
    const request = JSON.parse(body!);
    expect(request).toMatchObject({repo, root});
    board.repo = repo;
    if (!request.number) return {json: {...board, open: [item]}};
    expect(request.number).toBe(61);
    board.rows = [{number: 61, checked_at: Date.now(), pending: false, revision: 1, fault: null,
      snapshot: {account: "owner", permission: "ADMIN", source: repo, head_ref: item.branch, head, base_ref: "main", base,
        state: "OPEN", draft: false, mergeable: "MERGEABLE", merge_state: "BLOCKED", files: 1, title: item.title,
        author: item.author, additions: 4, deletions: 1, review: item.review, blockers: ["changes", "failed"], merge: null, outcome: null,
        checks: [{id: "test", source: "GitHub Actions", name: "test", run: 7, attempt: 1, required: true, state: "failed", conclusion: "FAILURE"}]}}];
    return {json: board};
  });
  desktop.http.set("POST /api/v1/github/inspect", (_, body) => {
    expect(JSON.parse(body!)).toMatchObject({root, repo, head, base, number: 61, view: "files"});
    return {json: {files: [{path: "src/links.ts", status: "modified", additions: 4, deletions: 1, patch: "@@ -1 +1 @@\n-old\n+fixed"}], more: false, partial: false}};
  });
  desktop.http.set("POST /api/v1/goals", (_, body) => {
    const request: CreateGoalRequest = JSON.parse(body!);
    sent.push(request);
    const { loop, ...review } = request.tasks[0];
    expect(loop).toBeUndefined();
    const result = goal([task(review.key, review)]);
    Object.assign(result.goal, {title: request.title, description: request.description, canonical_workspace: root, workspace_path: root});
    return {json: result};
  });
  const {settings,button} = await openPulls(desktop);
  const input = settings.getByLabel("Repository", {exact: true});
  await input.fill("https://github.com/team/flock/pull/61");
  await input.press("Enter");
  await expect(input).toHaveValue(repo);
  await button("Files changed").click();
  await expect(settings.getByText("+fixed", {exact: true})).toBeVisible();
  await button("Assign to AI").click();
  await settings.getByLabel("AI agent").selectOption("observer");
  await button("Start review").scrollIntoViewIfNeeded();
  await page.screenshot({path: info.outputPath("pr-review.png")});
  expect(sent).toHaveLength(0);
  await button("Start review").click();
  await expect(button("View task")).toBeVisible();
  expect(sent).toHaveLength(1);
  expect(sent[0]).toMatchObject({workspace_path: root, from_peer: "human", tasks: [{key: "review", assignee_peer: "observer"}]});
  expect(sent[0].tasks[0].instruction).toContain(head);
  await button("View task").click();
  await expect(page.getByRole("dialog", {name: "Review team/flock #61", exact: true})).toBeVisible();
  await page.keyboard.press("Escape");
  const reads = desktop.requests.filter(req => req === "POST /api/v1/github/read").length;
  board.rows.unshift({...board.rows[0], number: 75});
  await button("Back to projects").click();
  await expect(settings.getByRole("tab", {name: "Pull requests"})).toHaveAttribute("aria-selected", "true");
  await expect(settings.getByLabel("PR number", {exact: true})).toHaveValue("61");
  await expect(button("#61")).toHaveAttribute("aria-pressed", "true");
  expect(desktop.requests.filter(req => req === "POST /api/v1/github/read")).toHaveLength(reads);
});

async function openPulls(desktop: Desktop) {
  const {page} = desktop;
  for (const path of ["approvals", "modules", "schedules"]) desktop.http.set("GET /api/v1/" + path, () => ({json: []}));
  desktop.native.set("report_frontend", () => null);
  desktop.http.set("GET /api/v1/peers/observer/models", () => ({json: {peer_id: "observer", harness_kind: "chatgpt", supports_model_override: false, models: []}}));
  desktop.http.set("GET /api/v1/rooms/room-a/usage", () => ({json: {room_id: "room-a", message_count: 0, input_tokens: 0, output_tokens: 0, cache_read_tokens: 0,
    cache_write_tokens: 0, total_tokens: 0, estimated_count: 0, by_peer: {}}}));
  await desktop.open();
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog");
  const button = (name: string) => settings.getByRole("button", {name, exact: true});
  await button("Projects").click();
  await settings.getByRole("button", {name: /\/code\/flock/}).click();
  const tab = settings.getByRole("tab", {name: "Pull requests"});
  await tab.click();
  return {settings,button};
}

test("orders independent PRs around a conflict, then reconciles a lost response without another merge", async ({desktop,page},info) => {
  const repo = "team/flock", root = "/code/flock";
  const queue: MergeQueue = {version:0,paused:false,pending:null,items:[],history:[]};
  const board: Board = {repo,queue,rows:[61,62,63].map(number => ({number,revision:1,pending:false,fault:null,checked_at:Date.now(),
    snapshot:{account:"maintainer",permission:"WRITE",head_ref:"change-"+number,base_ref:"main",source:repo,
      head:number.toString().repeat(20),base:"a".repeat(40),files:3,state:"OPEN",draft:false,rollup:"SUCCESS",
      mergeable:number === 61 ? "CONFLICTING" : "MERGEABLE",merge_state:number === 61 ? "DIRTY" : "CLEAN",review:"APPROVED",
      blockers:number === 61 ? ["conflict"] : [],merge:null,outcome:null,
      checks:[{id:"test",source:"github-actions",name:"test",run:1,attempt:1,required:true,state:"passed",conclusion:"SUCCESS"}]}}))};
  desktop.http.set("GET /api/v1/worktrees", () => ({json:[tree("alpha",root)]}));
  desktop.http.set("GET /api/v1/github/reminders", () => ({json:{items:[]}}));
  desktop.http.set("GET /api/v1/github/project", () => ({json:board}));
  const sent: QueueAction[] = [];
  desktop.http.set("POST /api/v1/github/queue", (_,body) => {
    const {action,...params}: {action:QueueAction} = JSON.parse(body!);
    expect(params).toEqual({root,repo,version:queue.version});
    sent.push(action);
    queue.version++;
    switch (action.kind) {
      case "add": queue.items.push(...action.numbers.map(number => ({number,after:null}))); break;
      case "depend": queue.items.find(i => i.number === action.number)!.after = action.after; break;
      case "pause": queue.paused=action.paused; break;
      case "move": {
        const index=queue.items.findIndex(i => i.number === action.number);
        queue.items.splice(index-1,0,...queue.items.splice(index,1));
        break;
      }
      case "approve":
        expect(action.approval).toEqual({number:63,revision:1,account:"maintainer",head:"63".repeat(20),base:"a".repeat(40),target:"main"});
        queue.pending={id:"unconfirmed",root,approval:action.approval,at:Date.now(),response:null,merge:null,verified_at:null};
        return {status:504,json:{error:"timeout"}};
      case "recheck":
        queue.history.push({...queue.pending!,merge:"c".repeat(40),verified_at:Date.now()});
        queue.pending=null;
        queue.items.shift();
        board.rows[2].snapshot!.state="MERGED";
        break;
      default: throw new Error("Unexpected queue operation");
    }
    return {json:board};
  });
  const {settings,button} = await openPulls(desktop);
  for (const n of [61,62,63]) {
    await button("#"+n).click();
    await button("Add #"+n+" to queue").click();
  }
  await settings.getByLabel("Dependency for #62").selectOption("61");
  await expect(button("Move up #62")).toBeDisabled();
  await button("Move up #63").click();
  await button("Move up #63").click();
  await button("Pause queue").click();
  await expect(button("Resume queue")).toBeVisible();
  await expect(button("Review merge")).toHaveCount(0);
  await button("Resume queue").click();
  await button("Review merge").click();
  await button("Confirm merge #63").scrollIntoViewIfNeeded();
  await page.screenshot({path:info.outputPath("queue.png")});
  await button("Confirm merge #63").click();
  await expect(button("Recheck receipt")).toBeVisible();
  await expect(button("Review merge")).toHaveCount(0);
  await button("Recheck receipt").click();
  await settings.getByText("Merge history · 1").click();
  await expect(settings.getByText("c".repeat(40),{exact:true})).toBeVisible();
  expect(sent.filter(a => a.kind === "approve")).toHaveLength(1);
  expect(queue.items).toEqual([{number:61,after:null},{number:62,after:61}]);
});

test("requests a bounded local repair and opens its handoff without publishing", async ({desktop,page},info) => {
  const repo="team/flock", root="/code/flock", head="b".repeat(40), base="a".repeat(40);
  const failure={kind:"code",job:"Unit tests",step:"Run cargo test",run:86,attempt:2,path:"src/lib.rs",line:12,reason:"Assertion failed"};
  const board:Board={repo,rows:[{number:61,revision:3,checked_at:Date.now(),pending:false,fault:null,snapshot:{
    account:"owner",permission:"ADMIN",source:repo,head_ref:"patch",head,base_ref:"main",base,state:"OPEN",draft:false,
    mergeable:"MERGEABLE",merge_state:"BLOCKED",files:1,review:null,blockers:["rules","failed"],rollup:"FAILURE",failure,
    merge:null,outcome:null,checks:[{id:"unit",name:"Unit tests",source:"github-actions",run:86,attempt:2,required:true,state:"failed",conclusion:"FAILURE"}]}}]};
  desktop.http.set("GET /api/v1/worktrees", () => ({json:[tree("alpha",root)]}));
  desktop.http.set("GET /api/v1/github/reminders", () => ({json:{items:[]}}));
  desktop.http.set("GET /api/v1/github/project", () => ({json:board}));
  desktop.http.set("POST /api/v1/github/queue", (_,body) => {
    expect(JSON.parse(body!)).toEqual({root,repo,version:0,action:{kind:"repair",number:61,revision:3,agent:"observer"}});
    board.queue={version:2,paused:false,items:[],history:[],pending:null,repairs:[{number:61,root,agent:"observer",phase:"exhausted",
      attempts:[{head,goal:"first",failure,fix:"c".repeat(40)},{head:"c".repeat(40),goal:"second",failure,fix:"d".repeat(40)}]}]};
    return {json:board};
  });
  const {settings,button}=await openPulls(desktop);
  await expect(settings.getByText("src/lib.rs:12",{exact:true})).toBeVisible();
  await expect(button("Enable local auto-repair")).toBeDisabled();
  await settings.getByLabel("CI repair agent").selectOption("observer");
  await button("Enable local auto-repair").click();
  await expect(settings.getByText(/Two fixes failed CI/)).toBeVisible();
  await expect(button("Enable local auto-repair")).toHaveCount(0);
  await button("View repair 2").scrollIntoViewIfNeeded();
  await page.screenshot({path:info.outputPath("repair.png")});
  expect(desktop.requests.filter(request => request.startsWith("POST /api/v1/github"))).toEqual(["POST /api/v1/github/queue"]);
});
