import { useCallback, useEffect, useId, useRef, useState } from "react";
import { PullAssignment, type Assignment } from "./PullAssignment";
import { ExternalLink, GitPullRequest } from "lucide-react";
import { handleExternalLinkClick } from "../../lib/externalUrl";
import { PullContent } from "./PullContent";
import { PullRepair } from "./PullRepair";
import { PullQueue } from "./PullQueue";
import { PullList } from "./PullList";
import type { ProjectContext } from "../projects/ProjectBrowser";
import type { Locale } from "../projects/messages";
import { messages as projectMessages } from "../projects/messages";
import { blocksRepair, explain, parsePullInput, pullNumber, pullUpdates, watchLocalPulls, type Board, type Observation, type PullApi, type PullPage, type PullState, type PullTarget, type QueueAction } from "./intake";

const control = "min-h-8 rounded-lg border border-border bg-card px-3 text-xs hover:bg-secondary focus-visible:outline-2 focus-visible:outline-ring disabled:opacity-50";
const input = "min-h-8 min-w-0 rounded-lg border border-border bg-background px-2 font-mono text-xs";

function Details({ row, repo, stale, locale, children }: {
  children: React.ReactNode;
  row: Observation; repo: string; stale: boolean; locale: Locale;
}) {
  const zh = locale === "zh-CN";
  const fact = row.snapshot;
  const outdated = stale || row.pending || !!row.fault || Date.now() - row.checked_at > 300_000;
  return <article className="space-y-2 [overflow-wrap:anywhere] border-t border-border pt-3 text-xs">
    <header className="flex flex-wrap items-baseline justify-between gap-2">
      <a className="inline-flex items-center gap-1 font-semibold text-primary hover:underline" href={"https://github.com/" + repo + "/pull/" + row.number}
        target="_blank" rel="noopener noreferrer" onClick={e => handleExternalLinkClick(e)}>{repo} #{row.number}<ExternalLink size={13} aria-hidden /></a>
      {row.checked_at > 0 && <span className="text-muted-foreground">
        {zh ? "核验于" : "Checked"} {new Date(row.checked_at).toLocaleString(locale)} · v{row.revision}
      </span>}
    </header>
    {fact?.title && <h4 className="text-sm font-semibold">{fact.title} {fact.author && <span className="font-normal text-muted-foreground">@{fact.author}</span>}</h4>}
    {outdated && fact && <p role="status">{explain("stale", locale)}</p>}
    {(row.fault || row.pending) && <p role="alert">{explain(row.pending ? "pending" : row.fault!, locale)}</p>}
    {fact && !outdated && <>
      <div className="flex flex-wrap items-center gap-2">
        <span className="rounded bg-muted px-2 py-1 font-medium">{fact.draft ? (zh ? "草稿" : "Draft") : fact.state}</span>
        {fact.files} {zh ? "个文件" : fact.files === 1 ? "file" : "files"}
        {fact.rollup && <span>CI · {fact.rollup}</span>}
        {fact.additions != null && <span className="font-mono text-emerald-700 dark:text-emerald-400">+{fact.additions}</span>}
        {fact.deletions != null && <span className="font-mono text-destructive">−{fact.deletions}</span>}
        <span>{zh ? "审查" : "Review"} · {fact.review ?? (zh ? "暂无结论" : "No decision")}</span>
      </div>
      {fact.state === "OPEN" && <div className="space-y-1 rounded-lg border border-border bg-muted/30 p-2.5">
        <strong>{fact.blockers.length ? (zh ? "需处理或核实" : "Needs attention") : (zh ? "未发现已知阻塞项" : "No known blockers")}</strong>
        {fact.blockers.map(reason => <p key={reason}>• {explain(reason, locale)}</p>)}
      </div>}
      {children}
    </>}
    {fact && <div className="grid gap-3 sm:grid-cols-2">
      {([[zh ? "来源" : "Source", fact.source, fact.head_ref, fact.head],
        [zh ? "目标" : "Target", repo, fact.base_ref, fact.base]] as const).map(([label, name, branch, sha]) =>
        <div key={label} className="min-w-0 rounded-lg bg-secondary/50 p-2">
          <span className="text-muted-foreground">{label} · {name ?? "—"}</span>
          <p className="font-medium">{branch}</p><code className="break-all">{sha}</code>
        </div>)}
    </div>}
    {fact && !outdated && <>
      <p className="text-muted-foreground">{fact.mergeable} · {fact.merge_state} · {fact.account} ({fact.permission})</p>
      {fact.merge && <p className="font-mono break-all">{fact.merge}</p>}
      {fact.outcome && <strong>{explain(fact.outcome, locale)}</strong>}
      <h4 className="font-medium">{zh ? "检查" : "Checks"} · {fact.checks.length}</h4>
      {fact.checks.map(c => <div key={c.id} className="flex flex-wrap justify-between gap-x-3 rounded-lg border border-border p-2">
        <span>{c.source} · {c.name} {c.run != null && <code>#{c.run} · {zh ? "尝试" : "Attempt"} {c.attempt ?? "—"}</code>}</span>
        <span>{c.required == null ? (zh ? "必需性未知" : "Requirement unknown") :
          c.required ? (zh ? "必需" : "Required") : (zh ? "可选" : "Optional")} · {c.conclusion ?? c.state}</span>
      </div>)}
      <p className="text-muted-foreground">{zh ? "功能回归未验证 · 平台实测未验证" : "Functional tests unverified · Platform tests unverified"}</p>
    </>}
  </article>;
}

export function PullRequests({ project, locale, stale, api, target, assignment, active: visible = true, onLeave }: ProjectContext & {
  api: PullApi; target?: PullTarget; assignment?: Assignment; active?: boolean; onLeave?: (target: PullTarget) => void;
}) {
  const zh = locale === "zh-CN";
  // The browser groups path variants, but the Hub stores the exact registered root.
  const root = project.worktrees.find(tree => tree.record.repo_root === target?.root)?.record.repo_root
    ?? project.worktrees[0].record.repo_root;
  const id = useId();
  const [board, setBoard] = useState<Board>({repo: null, rows: []});
  const [repo, setRepo] = useState("");
  const [number, setNumber] = useState("");
  const [error, setError] = useState("");
  const [assigning, setAssigning] = useState(false);
  const [busy, setBusy] = useState(false);
  const [unavailable, setUnavailable] = useState(false);
  const active = useRef<AbortController | null>(null);
  const [page, setPage] = useState<PullPage | null>(null);
  const parsed = parsePullInput(repo);
  const repoName = parsed?.repo ?? "";
  const linked = parsed?.number;
  const mapped = !!board.repo && repoName.toLowerCase() === board.repo.toLowerCase();
  const selected = linked ?? pullNumber(number);
  const row = board.rows.find(r => r.number === selected);
  // Keep the exact, locally verified PR as a return destination for reviews and repairs.
  const actions = assignment && onLeave && mapped && row ? {
    ...assignment,
    openGoal(id: string, taskId?: string) {
      onLeave({ root, repo: board.repo!, number: row.number });
      assignment.openGoal(id, taskId);
    },
  } : assignment;

  const repair = board.queue?.repairs?.find(item => item.number === selected);
  const initialized = useRef(false);
  const initialize = useCallback((data: Board) => {
    initialized.current = true;
    setBoard(data);
    setUnavailable(false);
    setRepo(data.repo ?? "");
    if (target?.root === root && target.repo.toLowerCase() !== data.repo?.toLowerCase()) {
      setNumber("");
      setError("remapped");
      return;
    }
    setError("");
    const focus = target?.root === root ? target.number : undefined;
    setNumber(String(focus ?? data.rows[0]?.number ?? ""));
  }, [root, target]);

  useEffect(() => {
    if (stale) { setBusy(false); return; }
    initialized.current = false;
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setError("");
    api.githubProject(root, controller.signal).then(data => {
      if (!controller.signal.aborted) initialize(data);
    }).catch(() => { if (!controller.signal.aborted) setUnavailable(true); })
      .finally(() => { if (!controller.signal.aborted) setBusy(false); });
    return () => active.current?.abort();
  }, [root, stale, api, initialize]);

  // Refresh the local observations only. A user may be typing a different
  // repository or number, or have a newer explicit read in progress.
  useEffect(() => {
    if (!visible || stale || busy || assigning) return;
    return watchLocalPulls(async signal => {
      const current = active.current;
      try {
        const data = await api.githubProject(root, signal);
        if (signal.aborted || current !== active.current) return true;
        setUnavailable(false);
        if (!initialized.current) {
          initialize(data);
        } else if (data.repo?.toLowerCase() !== board.repo?.toLowerCase()) {
          setBoard(data);
          setPage(null);
          setNumber("");
          setError("remapped");
        } else {
          setBoard(prev => ({...prev, rows: data.rows, queue: data.queue}));
          setError(prev => prev === row?.fault || prev === "superseded" ? "" : prev);
        }
        return !!data.queue || data.rows.length > 0;
      } catch {
        if (!signal.aborted && current === active.current) setUnavailable(true);
        return false;
      }
    }, false);
  }, [root, api, stale, busy, assigning, board.repo, row?.fault, initialize, visible]);

  async function read(pr?: number, state?: PullState, after?: string) {
    if (!parsed) { setError("invalid"); return; }
    initialized.current = true;
    active.current?.abort();
    const controller = new AbortController();
    const {signal} = controller;
    active.current = controller;
    setBusy(true);
    setError("");
    try {
      if (!pr || !mapped) {
        const data = await api.githubRead({root, repo: repoName, state, after}, signal);
        if (signal.aborted) return;
        if (!("rows" in data)) { setError(data.error); return; }
        setUnavailable(false);
        setBoard(data);
        if (data.repo?.toLowerCase() !== repoName.toLowerCase()) {
          setPage(null); setNumber(""); setError("remapped"); return;
        }
        if (data.error) { setError(data.error); return; }
        const items = data.open ?? data.items ?? [];
        setPage(prev => {
          const combined = after && prev && prev.state === state ? [...prev.items, ...items] : items;
          return {state: data.state ?? "OPEN", items: [...new Map(combined.map(item => [item.number, item])).values()],
            total: data.total, next: data.next, partial: data.partial};
        });
        setRepo(data.repo);
        if (!mapped) setNumber("");
        if (!pr) return;
      }
      setNumber(String(pr));
      const data = await api.githubRead({root, repo: repoName, number: pr}, signal);
      if (signal.aborted) return;
      if ("rows" in data) {
        setUnavailable(false);
        setBoard(data);
        if (data.repo?.toLowerCase() !== repoName.toLowerCase()) {
          setPage(null); setNumber(""); setError("remapped"); return;
        }
        setRepo(data.repo);
      }
      setError(data.error ?? "");
    } catch {
      if (!signal.aborted) setError("offline");
    } finally {
      if (!signal.aborted) {
        setBusy(false);
        pullUpdates.dispatchEvent(new Event("refresh"));
      }
    }
  }

  const [queueError, setQueueError] = useState(false);
  async function command(action: QueueAction) {
    if (!api.githubQueue || !board.repo || !mapped || stale || busy || assigning || unavailable) return;
    const controller = new AbortController();
    active.current?.abort();
    active.current = controller;
    const {signal} = controller;
    setBusy(true);
    setQueueError(false);
    try {
      let next: Board;
      try {
        next = await api.githubQueue({root, repo: board.repo, version: board.queue?.version ?? 0, action}, signal);
      } catch {
        // Read back a durable claim after a lost response. Never retry a write.
        if (signal.aborted) return;
        setQueueError(true);
        next = await api.githubProject(root, signal);
      }
      if (signal.aborted) return;
      setBoard(next);
      if (next.repo !== board.repo) { setNumber(""); setPage(null); setError("remapped"); }
      else {
        setError("");
        if (action.kind === "approve" || action.kind === "recheck") setPage(null);
      }
    } catch {
      if (!signal.aborted) setUnavailable(true);
    } finally {
      if (!signal.aborted) { setBusy(false); pullUpdates.dispatchEvent(new Event("refresh")); }
    }
  }

  const connectLabel = linked
    ? (mapped ? (zh ? "打开" : "Open") : (zh ? "关联并打开" : "Connect and open")) + " #" + linked
    : mapped ? (zh ? "刷新列表" : "Refresh list") : (zh ? "关联并列出" : "Connect and list");
  return <section className="space-y-3 rounded-xl border border-border bg-card p-4">
    <h3 className="flex items-center gap-2 font-semibold"><GitPullRequest aria-hidden size={17} />{zh ? "GitHub 拉取请求" : "GitHub pull requests"}
      <span className="ml-auto text-xs font-normal text-muted-foreground">{api.githubQueue ? (zh ? "合并需逐项确认" : "Each merge requires confirmation") : (zh ? "GitHub 只读" : "Read-only GitHub access")}</span>
    </h3>
    <fieldset disabled={busy || stale || assigning} className="min-w-0 space-y-2">
      {project.pullRequests.length > 0 && <div className="space-y-1.5 rounded-lg bg-secondary/50 p-2.5 text-xs">
        <p className="text-muted-foreground">{projectMessages[locale].source}</p>
        {project.pullRequests.map(({url, tasks}) => {
          const parsedLink = parsePullInput(url);
          return <div key={url} className="flex flex-wrap items-center gap-2">
            <button type="button" className={control + " max-w-full break-all"} title={url}
              disabled={!parsedLink?.number}
              onClick={() => {
                if (!parsedLink?.number) return;
                initialized.current = true;
                setRepo(parsedLink.repo); setNumber(String(parsedLink.number)); setError("");
              }}>
              {projectMessages[locale].useLink} {parsedLink?.number ? parsedLink.repo + " #" + parsedLink.number : url}
            </button>
            <span className="text-muted-foreground">{tasks.map(row => [row.goal.title || row.goal.id, row.task.key].join(" / ")).join(" · ")}</span>
          </div>;
        })}
      </div>}
      <div className="flex flex-wrap items-center gap-2">
        <label className="text-xs" htmlFor={id}>{zh ? "仓库" : "Repository"}</label>
        <input className={input+" flex-1"} id={id} placeholder={zh ? "owner/repo、仓库网址或 PR 链接" : "owner/repo, repository or PR URL"} value={repo}
          onKeyDown={e => { if (e.key === "Enter" && !e.nativeEvent.isComposing && repo.trim()) void read(linked); }}
          onChange={e => { initialized.current = true; setRepo(e.target.value); setError(""); }} />
        <button className={control} type="button" disabled={!repo.trim()} onClick={() => void read(linked)}>{connectLabel}</button>
      </div>
      {board.repo && !mapped && parsed && <p role="status" className="text-xs">{zh ? "关联后将替换当前仓库" : "Connecting will replace"} {board.repo} → {repoName}</p>}
      {!mapped && <p className="text-xs text-muted-foreground">{zh ? "请先为当前项目指定 GitHub 仓库。" : "Choose a GitHub repository for this project."}</p>}
      <div className="flex flex-wrap items-center gap-2">
        <label className="text-xs" htmlFor={id+"-pr"}>{zh ? "PR 编号" : "PR number"}</label>
        <input className={input+" w-24"} id={id+"-pr"} inputMode="numeric" value={linked ?? number} readOnly={!!linked} onChange={e => { initialized.current = true; setNumber(e.target.value); }} />
        <button className={control} type="button" disabled={!mapped || !selected} onClick={() => void read(selected)}>
          {zh ? "刷新 PR" : "Refresh PR"}
        </button>
      </div>
      {mapped && !linked && !stale && !unavailable && <PullList key={board.repo} page={page} locale={locale} selected={selected}
        queued={board.queue?.items.map(i => i.number)}
        enqueue={api.githubQueue && !board.queue?.pending ? numbers => void command({kind:"add",numbers}) : undefined}
        browse={(state, after) => void read(undefined, state, after)} open={n => void read(n)} />}
      {mapped && board.rows.length > 0 && <div className="flex flex-wrap items-center gap-1 text-xs">
        {zh ? "本地快照" : "Local snapshots"}
        {board.rows.map(item => <button type="button" key={item.number} className={control}
          aria-pressed={selected === item.number} onClick={() => {setNumber(String(item.number)); setError("");}}>#{item.number}</button>)}
      </div>}
    </fieldset>
    {mapped && api.githubQueue && <PullQueue root={root} key={board.repo} board={board} locale={locale} row={row}
      disabled={busy || stale || assigning || unavailable || !!linked} command={command} refresh={read} />}
    {queueError && <p role="alert" className="text-xs text-destructive">{zh ? "操作未确认，请核对最新队列和回执。" : "Action unconfirmed. Check the latest queue and receipt."}</p>}
    {busy && <p role="status">{zh ? "读取中…" : "Loading…"}</p>}
    {unavailable && !error && <p role="alert">{explain("offline", locale)}</p>}
    {error && error !== row?.fault && <p role="alert">{explain(error,locale)}</p>}
    {mapped && row && api.githubQueue && (repair || row.snapshot?.failure) && <PullRepair key={[board.repo,row.number,row.revision].join("/")}
      row={row} repair={repair} locale={locale} assignment={actions} command={command}
      disabled={busy || stale || unavailable || assigning || !!board.queue?.pending || !!linked} paused={!!board.queue?.paused} />}
    {mapped && row && <Details key={[root, board.repo, row.number, row.revision].join("/")} row={row} repo={board.repo!} locale={locale} stale={stale || unavailable || busy || !!error}>
      {actions && !blocksRepair(repair) && !board.queue?.pending &&
      <PullAssignment project={project} root={root} repo={board.repo!} row={row}
        locale={locale} assignment={actions} api={api} onBusy={setAssigning} onBoard={data => {
          setBoard(data);
          setError(data.repo?.toLowerCase() === repoName.toLowerCase() ? "changed" : "remapped");
          setPage(null);
        }} />}
      {api.githubInspect && !assigning && <PullContent root={root} repo={board.repo!} row={row} inspect={api.githubInspect} locale={locale} invalidate={setError} />}
    </Details>}
  </section>;
}
