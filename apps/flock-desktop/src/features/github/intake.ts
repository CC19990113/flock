import { createContext } from "react";
import type { Locale } from "../projects/messages";

export interface PullTarget { root: string; repo: string; number: number }
export interface PullReminder extends PullTarget { attempts?: number; reason: string; revision: number }
interface Check {
  id: string; name: string; source: string; required: boolean | null;
  state: string; conclusion: string | null; run: number | null; attempt: number | null;
}
export interface Failure {
  kind: string; run: number; attempt: number; job: string; step: string;
  path: string | null; line: number | null; reason: string | null;
}
export interface Repair {
  root: string; number: number; agent: string; phase: string;
  attempts: {head: string; goal: string | null; fix: string | null; failure: Failure}[];
}
export function blocksRepair(repair?: Repair) {
  return !!repair && !["passed", "stopped"].includes(repair.phase);
}
export interface Snapshot {
  rollup?: string | null; failure?: Failure | null;
  title?: string | null; author?: string | null; additions?: number | null; deletions?: number | null;
  head: string; head_ref: string; base: string; base_ref: string; source: string | null;
  account: string; permission: string; state: string; draft: boolean; mergeable: string;
  merge_state: string; files: number; review: string | null; checks: Check[];
  blockers: string[]; merge: string | null; outcome: string | null;
}
export interface Observation {
  number: number; revision: number; checked_at: number; fault: string | null;
  pending: boolean; snapshot: Snapshot | null;
}
export type PullState = "OPEN" | "CLOSED" | "MERGED";
export interface PullItem {
  ci?: string | null; mergeable?: string | null; review?: string | null; head?: string | null;
  number: number; branch: string; draft: boolean; title?: string | null;
  author?: string | null; base?: string | null; updated?: string | null;
}
export interface PullPage {
  state: PullState; items: PullItem[]; total?: number; next?: string; partial?: boolean;
}
export interface Approval {
  number: number; revision: number; head: string; base: string; account: string; target: string;
}
interface Operation {
  observed?: string | null; handed_off_at?: number | null;
  id: string; root: string; at: number; approval: Approval;
  response: string | null; merge: string | null; verified_at: number | null;
}
export interface MergeQueue {
  repairs?: Repair[];
  version: number; paused: boolean; items: {number: number; after: number | null}[];
  pending: Operation | null; history: Operation[];
}
export type QueueAction =
  | {kind: "add"; numbers: number[]}
  | {kind: "move"; number: number; up: boolean}
  | {kind: "remove"; number: number}
  | {kind: "depend"; number: number; after: number | null}
  | {kind: "pause"; paused: boolean}
  | {kind: "approve"; approval: Approval}
  | {kind: "repair"; number: number; revision: number; agent: string}
  | {kind: "stop_repair"; number: number}
  | {kind: "handoff"; id: string}
  | {kind: "recheck"};
export interface Board {
  queue?: MergeQueue;
  repo: string | null; rows: Observation[]; partial?: boolean;
  open?: PullItem[]; items?: PullItem[]; state?: PullState; total?: number; next?: string;
}
interface ReviewComment {
  author: string | null; body: string; state?: string | null; at?: string | null; commit?: string | null;
}
export interface Discussion {
  reviews: ReviewComment[]; comments: ReviewComment[]; partial: boolean;
  threads: {path: string; line?: number | null; resolved: boolean; outdated: boolean; comments: ReviewComment[]}[];
}
export interface FilePage {
  files: {path: string; previous?: string | null; status: string; additions: number; deletions: number; patch: string | null}[];
  more: boolean; partial: boolean;
}
export interface Inspection extends PullTarget {
  revision: number; head: string; base: string; view: "files" | "reviews"; page: number;
}
export interface PullApi {
  githubQueue?(body: {root: string; repo: string; version: number; action: QueueAction}, signal: AbortSignal): Promise<Board>;
  githubInspect?(body: Inspection, signal: AbortSignal): Promise<FilePage | Discussion | {error: string}>;
  githubProject(root: string, signal: AbortSignal): Promise<Board>;
  githubRead(request: {root: string; repo: string; number?: number; state?: PullState; after?: string}, signal: AbortSignal):
    Promise<(Board & {error?: string}) | {error: string}>;
}

export const OpenPull = createContext<((target: PullTarget) => void) | null>(null);
export const pullUpdates = new EventTarget();

// Hub recovery and other windows do not emit this window's refresh event.
// Only read local state. Schedule the next poll after this one settles.
export function watchLocalPulls(load: (signal: AbortSignal) => Promise<boolean>, immediate = true) {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let active: AbortController | undefined;
  function cancel() {
    clearTimeout(timer);
    active?.abort();
  }
  function update() {
    cancel();
    if (document.hidden) return;
    active = new AbortController();
    const { signal } = active;
    void load(signal).then(hasItems => {
      if (!signal.aborted) timer = setTimeout(update, hasItems ? 5_000 : 30_000);
    });
  }
  if (immediate) update();
  else timer = setTimeout(update, 5_000);
  pullUpdates.addEventListener("refresh", update);
  document.addEventListener("visibilitychange", update);
  window.addEventListener("focus", update);
  return () => {
    cancel();
    pullUpdates.removeEventListener("refresh", update);
    document.removeEventListener("visibilitychange", update);
    window.removeEventListener("focus", update);
  };
}

const reasons: Record<string, [string, string]> = {
  approval: ["Maintainer approval required", "等待维护者批准运行"],
  draft: ["Author must mark ready for review", "作者需将草稿标为可审查"],
  missing_source: ["Maintainer must verify the source repository", "来源仓库缺失，请维护者核对"],
  conflict: ["Author must resolve GitHub conflicts", "GitHub 远端冲突，需作者解决"],
  computing: ["GitHub is computing mergeability", "GitHub 正在计算合并条件"],
  behind: ["Author must update the branch", "目标已前进，需作者更新分支"],
  rules: ["Maintainer must review branch rules", "维护者需核对分支规则"],
  changes: ["Reviewer requested changes from author", "审查者要求作者修改"],
  review: ["Review required", "等待审查者批准"],
  no_checks: ["No checks reported", "尚无检查结果"],
  failed: ["Check failed · author to investigate", "检查失败，需作者排查"],
  running: ["Checks in progress", "检查运行中"],
  unknown: ["Unknown result · verify on GitHub", "结果未知，请在 GitHub 核实"],
  pending: ["Refresh not confirmed", "读取尚未确认"],
  unverified: ["Startup check stopped · refresh this PR", "启动对账已中止，此 PR 待重新核验"],
  changed: ["Evidence changed · refresh again", "核验期间版本或检查变化，请重新刷新"],
  partial: ["Incomplete page · verify on GitHub", "分页不完整，请到 GitHub 核对"],
  incomplete: ["Incomplete GitHub response", "GitHub 返回信息不完整"],
  denied: ["No access · check gh permissions", "无权限，请核对 gh 登录与权限"],
  offline: ["Cannot reach GitHub or gh", "无法连接 GitHub 或调用 gh"],
  limited: ["GitHub rate limit reached", "GitHub 已限流"],
  missing: ["Not found or inaccessible", "未找到或无权访问"],
  timeout: ["GitHub read timed out", "读取 GitHub 超时"],
  remapped: ["Repository mapping changed · select the PR again", "仓库关联已变更，请重新选择 PR"],
  superseded: ["A newer refresh took precedence", "已有更新的读取请求"],
  invalid: ["Check the repository and PR number", "请核对仓库和 PR 编号"],
  repair_limit: ["Two fixes failed CI · inspect both attempts and take over", "两轮修复后 CI 仍失败，请核对两次尝试并接手"],
  repair_manual: ["Repair needs attention · verify the task and commits", "修复需人工处理，请核对任务及提交"],
  repair_waiting: ["Verify and publish the local fix, then wait for CI", "请核对并发布本地修复，等待 CI 结果"],
  manual: ["Unconfirmed outcome · maintainer must verify", "回执不明，需维护者人工复核"],
  created: ["Commit created, branch unchanged", "已创建，未更新分支"],
  updated: ["Branch points to the expected commit", "分支已指向预期提交"],
  merged: ["Merge parents verified", "已核对合并双亲"],
  stale: ["Stale snapshot · refresh before relying on it", "快照已过期，需重新核验"],
};
export function explain(reason: string, locale: Locale) {
  return (reasons[reason] ?? reasons.unknown)[locale === "en" ? 0 : 1];
}

export function pullNumber(value: string) {
  return /^[1-9]\d{0,9}$/.test(value) && Number(value) <= 2147483647 ? Number(value) : undefined;
}

// Only send a slug and a number to the Hub. Never forward URL parameters.
export function parsePullInput(input: string) {
  const value = input.trim();
  const link = /^https:\/\/github\.com\/([\w.-]+\/[\w.-]+)(?:\/pull\/(\d+)(?:\/(?:files|commits|checks|changes))?)?\/?(?:[?#].*)?$/i.exec(value);
  const repo = link ? link[1].replace(/\.git$/i, "") : value;
  const number = link?.[2] ? pullNumber(link[2]) : undefined;
  if ((link?.[2] && !number) || !/^[a-z\d](?:[a-z\d-]{0,37}[a-z\d])?\/(?!\.{1,2}$)[\w.-]{1,100}$/i.test(repo)) return null;
  return {repo, number};
}
