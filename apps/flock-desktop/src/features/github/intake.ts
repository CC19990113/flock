import { createContext } from "react";
import type { Locale } from "../projects/messages";

export interface PullTarget { root: string; repo: string; number: number }
export interface PullReminder extends PullTarget { reason: string; revision: number }
interface Check {
  id: string; name: string; source: string; required: boolean | null;
  state: string; conclusion: string | null; run: number | null; attempt: number | null;
}
interface Snapshot {
  head: string; head_ref: string; base: string; base_ref: string; source: string | null;
  account: string; permission: string; state: string; draft: boolean; mergeable: string;
  merge_state: string; files: number; review: string | null; checks: Check[];
  blockers: string[]; merge: string | null; outcome: string | null;
}
export interface Observation {
  number: number; revision: number; checked_at: number; fault: string | null;
  pending: boolean; snapshot: Snapshot | null;
}
export interface Board {
  repo: string | null; rows: Observation[]; partial?: boolean;
  open?: { number: number; branch: string; draft: boolean }[];
}
export interface PullApi {
  githubProject(root: string, signal: AbortSignal): Promise<Board>;
  githubRead(request: {root: string; repo: string; number?: number}, signal: AbortSignal):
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
  manual: ["Unconfirmed outcome · maintainer must verify", "回执不明，需维护者人工复核"],
  created: ["Commit created, branch unchanged", "已创建，未更新分支"],
  updated: ["Branch points to the expected commit", "分支已指向预期提交"],
  merged: ["Merge parents verified", "已核对合并双亲"],
  stale: ["Stale snapshot · refresh before relying on it", "快照已过期，需重新核验"],
};
export function explain(reason: string, locale: Locale) {
  return (reasons[reason] ?? reasons.unknown)[locale === "en" ? 0 : 1];
}
