import { useId, useState } from "react";
import { GitMerge, GitPullRequest, GitPullRequestClosed, GitPullRequestDraft, Search } from "lucide-react";
import type { Locale } from "../projects/messages";
import type { PullItem, PullPage, PullState } from "./intake";

const attention = (p: PullItem) => p.ci === "FAILURE" || p.ci === "ERROR" || p.mergeable === "CONFLICTING" ||
  p.review === "CHANGES_REQUESTED" || p.review === "REVIEW_REQUIRED";

function Status({item, zh}: {item: PullItem; zh: boolean}) {
  const {ci, mergeable, review} = item;
  const failed = ci === "FAILURE" || ci === "ERROR";
  return <span className="mt-1.5 flex flex-wrap gap-x-3 gap-y-1 text-[11px] text-muted-foreground">
    <span className={failed ? "text-destructive" : undefined}>{failed ? (zh ? "CI 失败" : "CI failed")
      : ci === "SUCCESS" ? (zh ? "CI 通过" : "CI passed") : ci === "PENDING" || ci === "EXPECTED" ? (zh ? "CI 等待中" : "CI pending") : (zh ? "CI 无结果" : "No CI result")}</span>
    <span className={mergeable === "CONFLICTING" ? "text-destructive" : undefined}>{mergeable === "CONFLICTING" ? (zh ? "存在冲突" : "Conflict")
      : mergeable === "MERGEABLE" ? (zh ? "无冲突" : "No conflict") : (zh ? "冲突待核实" : "Conflict unknown")}</span>
    <span>{review === "APPROVED" ? (zh ? "已批准" : "Approved") : review === "CHANGES_REQUESTED" ? (zh ? "要求修改" : "Changes requested")
      : review === "REVIEW_REQUIRED" ? (zh ? "需要评审" : "Review required") : (zh ? "暂无评审结论" : "No review decision")}</span>
  </span>;
}

interface Props {
  page: PullPage | null;
  locale: Locale;
  selected?: number;
  queued?: number[];
  enqueue?(numbers: number[]): void;
  browse(state: PullState, after?: string): void;
  open(number: number): void;
}

export function PullList({page, locale, selected, browse, open, queued = [], enqueue}: Props) {
  const id = useId();
  const zh = locale === "zh-CN";
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState<"DRAFT" | "ATTENTION">();
  const active = page?.state === "OPEN" && filter ? filter : page?.state;
  const query = search.trim().toLowerCase();
  const visible = page?.items.filter(p => (active !== "DRAFT" || p.draft) && (active !== "ATTENTION" || attention(p)) &&
    ["#" + p.number, p.title, p.author && "@" + p.author, p.branch, p.base].some(s => s?.toLowerCase().includes(query)));
  const candidates = page?.state === "OPEN" && enqueue ? visible?.filter(p => !queued.includes(p.number)).map(p => p.number) ?? [] : [];
  const filters = [
    ["OPEN", zh ? "开放" : "Open"], ["DRAFT", zh ? "草稿" : "Drafts"], ["ATTENTION", zh ? "待处理" : "Needs attention"],
    ["MERGED", zh ? "已合并" : "Merged"], ["CLOSED", zh ? "已关闭" : "Closed"],
  ] as const;
  return <div className="min-w-0 space-y-2 text-xs">
    <div className="flex flex-wrap items-center gap-2">
      <div className="inline-flex flex-wrap rounded-lg bg-muted p-0.5">
        {filters.map(([key, label]) => <button type="button" key={key} aria-pressed={key === active}
          className="min-h-7 rounded-md px-2 text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-foreground aria-pressed:shadow-xs"
          onClick={() => {
            const local = key === "DRAFT" || key === "ATTENTION";
            const state = local ? "OPEN" : key;
            setFilter(local ? key : undefined);
            if (page?.state !== state) browse(state);
          }}>{label}</button>)}
      </div>
      {page && <div className="relative min-w-36 flex-1">
        <Search aria-hidden className="absolute top-2 left-2 size-3.5 text-muted-foreground" />
        <label htmlFor={id} className="sr-only">{zh ? "筛选拉取请求" : "Filter pull requests"}</label>
        <input type="search" id={id} value={search} onChange={e => setSearch(e.target.value)}
          className="h-8 w-full rounded-lg border border-border bg-background pr-2 pl-7" placeholder={zh ? "编号、标题、作者或分支" : "Number, title, author or branch"} />
      </div>}
    </div>
    {page && visible && <>
      <div className="max-h-64 divide-y divide-border overflow-y-auto rounded-lg border border-border">
        {visible.length === 0 && <p className="p-4 text-center text-muted-foreground">{query || filter
          ? (zh ? "已加载的 PR 中没有匹配项" : "No matches in the loaded pull requests")
          : (zh ? "该状态下没有 PR" : "No pull requests in this state")}</p>}
        {visible.map(p => {
          const Icon = page.state === "MERGED" ? GitMerge : page.state === "CLOSED" ? GitPullRequestClosed : p.draft ? GitPullRequestDraft : GitPullRequest;
          return <button type="button" key={p.number} aria-pressed={selected === p.number} onClick={() => open(p.number)}
            className="flex w-full items-start gap-2.5 p-2.5 text-left hover:bg-secondary/70 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring aria-pressed:bg-primary/10">
            <Icon aria-hidden className="mt-0.5 size-4 shrink-0 text-primary" />
            <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">
              {p.title && <strong className="mb-0.5 block font-medium">{p.title}</strong>}
              <span className="text-muted-foreground">#{p.number} · {p.branch}{p.base && " → " + p.base}{p.author && " · @" + p.author}</span>
              {page.state === "OPEN" && <Status item={p} zh={zh} />}
            </span>
            {p.draft && <span className="rounded bg-muted px-1.5 py-0.5 text-muted-foreground">{zh ? "草稿" : "Draft"}</span>}
            {p.updated && <time className="shrink-0 text-muted-foreground" dateTime={p.updated}>{new Date(p.updated).toLocaleDateString(locale)}</time>}
          </button>;
        })}
      </div>
      <div className="flex flex-wrap items-center justify-between gap-2 text-muted-foreground">
        <span>{zh ? "显示" : "Showing"} {visible.length} · {zh ? "已加载" : "Loaded"} {page.items.length}{page.total != null && " / " + page.total}</span>
        {candidates.length > 0 && <button type="button" className="min-h-7 px-2 font-medium text-primary hover:underline disabled:opacity-50"
          disabled={candidates.length + queued.length > 50} onClick={() => enqueue?.(candidates)}>
          {candidates.length + queued.length > 50 ? (zh ? "最多 50 项，请缩小筛选范围" : "Filter further · 50 PR limit") :
            (zh ? "加入筛选结果" : "Queue visible PRs") + " (" + candidates.length + ")"}</button>}
        {page.next ? <button type="button" className="min-h-7 px-2 font-medium text-primary hover:underline" onClick={() => browse(page.state, page.next)}>{zh ? "加载更多" : "Load more"}</button>
          : page.partial && <span>{zh ? "列表不完整，请按编号查询" : "Partial list · look up by number"}</span>}
      </div>
    </>}
  </div>;
}
