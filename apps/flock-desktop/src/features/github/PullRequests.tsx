import { useCallback, useEffect, useId, useRef, useState } from "react";
import type { ProjectContext } from "../projects/ProjectBrowser";
import type { Locale } from "../projects/messages";
import { explain, pullUpdates, watchLocalPulls, type Board, type Observation, type PullApi, type PullTarget } from "./intake";

const control = "min-h-8 rounded-lg border border-border bg-card px-3 text-xs hover:bg-secondary focus-visible:outline-2 focus-visible:outline-ring disabled:opacity-50";
const input = "min-h-8 min-w-0 rounded-lg border border-border bg-background px-2 font-mono text-xs";

function Details({ row, repo, stale, locale }: {
  row: Observation; repo: string; stale: boolean; locale: Locale;
}) {
  const zh = locale === "zh-CN";
  const fact = row.snapshot;
  const outdated = stale || row.pending || !!row.fault || Date.now() - row.checked_at > 300_000;
  return <article className="space-y-2 border-t border-border pt-3 text-xs">
    <header className="flex flex-wrap items-baseline justify-between gap-2">
      <strong>{repo} #{row.number}</strong>
      {row.checked_at > 0 && <span className="text-muted-foreground">
        {zh ? "核验于" : "Checked"} {new Date(row.checked_at).toLocaleString(locale)} · v{row.revision}
      </span>}
    </header>
    {outdated && fact && <p role="status">{explain("stale", locale)}</p>}
    {(row.fault || row.pending) && <p role="alert">{explain(row.pending ? "pending" : row.fault!, locale)}</p>}
    {fact && <div className="grid gap-3 sm:grid-cols-2">
      {([[zh ? "来源" : "Source", fact.source, fact.head_ref, fact.head],
        [zh ? "目标" : "Target", repo, fact.base_ref, fact.base]] as const).map(([label, name, branch, sha]) =>
        <div key={label} className="min-w-0 rounded-lg bg-secondary/50 p-2">
          <span className="text-muted-foreground">{label} · {name ?? "—"}</span>
          <p className="font-medium">{branch}</p><code className="break-all">{sha}</code>
        </div>)}
    </div>}
    {fact && !outdated && <>
      <p>{fact.state} · {fact.draft ? (zh ? "草稿" : "Draft") : (zh ? "非草稿" : "Not draft")} · {fact.mergeable} · {fact.merge_state} · {fact.files} {zh ? "个文件" : "files"}</p>
      <p>{zh ? "审查" : "Review"} · {fact.review ?? (zh ? "暂无结论" : "No decision")} · {fact.account} ({fact.permission})</p>
      {fact.merge && <p className="font-mono break-all">{fact.merge}</p>}
      {fact.outcome && <strong>{explain(fact.outcome, locale)}</strong>}
      {fact.blockers.map(reason => <p key={reason} className="font-medium">{explain(reason, locale)}</p>)}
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

export function PullRequests({ project, locale, stale, api, target }: ProjectContext & { api: PullApi; target?: PullTarget }) {
  const zh = locale === "zh-CN";
  // The browser groups path variants, but the Hub stores the exact registered root.
  const root = project.worktrees.find(tree => tree.record.repo_root === target?.root)?.record.repo_root
    ?? project.worktrees[0].record.repo_root;
  const id = useId();
  const [board, setBoard] = useState<Board>({repo: null, rows: []});
  const [repo, setRepo] = useState("");
  const [number, setNumber] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [unavailable, setUnavailable] = useState(false);
  const active = useRef<AbortController | null>(null);
  const repoInput = repo.trim();
  const repoName = repoInput.match(/^https:\/\/github\.com\/([^/]+\/[^/]+)\/?$/i)?.[1] ?? repoInput;
  const mapped = !!board.repo && repoName.toLowerCase() === board.repo.toLowerCase();
  const selected = /^[1-9]\d{0,9}$/.test(number) && Number(number) <= 2147483647 ? Number(number) : undefined;
  const row = board.rows.find(r => r.number === selected);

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
    if (stale || busy) return;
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
          setError("remapped");
        } else {
          setBoard(prev => ({...prev, rows: data.rows}));
          setError(prev => prev === row?.fault || prev === "superseded" ? "" : prev);
        }
        return data.rows.length > 0;
      } catch {
        if (!signal.aborted && current === active.current) setUnavailable(true);
        return false;
      }
    }, false);
  }, [root, api, stale, busy, board.repo, row?.fault, initialize]);

  async function read(pr?: number) {
    initialized.current = true;
    active.current?.abort();
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setError("");
    try {
      const data = await api.githubRead({root, repo: repoName, number: pr}, controller.signal);
      if (controller.signal.aborted) return;
      if ("rows" in data) {
        setUnavailable(false);
        if (pr && data.repo?.toLowerCase() !== repoName.toLowerCase()) {
          setBoard(data);
          setNumber("");
          setError("remapped");
          return;
        }
        setBoard(prev => pr && prev.repo === data.repo ? {...data, open: prev.open, partial: prev.partial} : data);
        if (data.repo !== repoInput) setRepo(data.repo ?? "");
      }
      setError(data.error ?? "");
      pullUpdates.dispatchEvent(new Event("refresh"));
    } catch {
      if (!controller.signal.aborted) setError("offline");
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  }
  return <section className="space-y-3 rounded-xl border border-border bg-card p-4">
    <h3 className="font-semibold">{zh ? "GitHub 拉取请求 · 只读" : "GitHub pull requests · Read only"}</h3>
    <fieldset disabled={busy || stale} className="min-w-0 space-y-2">
      {project.pullRequests.map(({url}) => <button key={url} type="button" className={control}
        onClick={() => { const [,name,n] = url.match(/^https:\/\/github\.com\/([^/]+\/[^/]+)\/pull\/(\d+)$/i)!;
          initialized.current = true;
          setRepo(name); setNumber(n); setError(""); }}>
        {zh ? "填入" : "Use"} {url.slice(19)}
      </button>)}
      <div className="flex flex-wrap items-center gap-2">
        <label className="text-xs" htmlFor={id}>{zh ? "仓库" : "Repository"}</label>
        <input className={input+" flex-1"} id={id} placeholder="owner/repo" value={repo} onChange={e => { initialized.current = true; setRepo(e.target.value); }} />
        <button className={control} type="button" disabled={!repo.trim()} onClick={() => void read()}>
          {mapped ? (zh ? "刷新列表" : "Refresh list") : (zh ? "关联并列出" : "Connect and list")}
        </button>
      </div>
      {!mapped && <p className="text-xs text-muted-foreground">{zh ? "请先为当前项目指定 GitHub 仓库。" : "Choose a GitHub repository for this project."}</p>}
      <div className="flex flex-wrap items-center gap-2">
        <label className="text-xs" htmlFor={id+"-pr"}>{zh ? "PR 编号" : "PR number"}</label>
        <input className={input+" w-24"} id={id+"-pr"} inputMode="numeric" value={number} onChange={e => { initialized.current = true; setNumber(e.target.value); }} />
        <button className={control} type="button" disabled={!mapped || !selected} onClick={() => void read(selected)}>
          {zh ? "刷新 PR" : "Refresh PR"}
        </button>
      </div>
      {mapped && board.open && !stale && !unavailable && !error && <div className="flex max-h-40 flex-wrap gap-1 overflow-auto text-xs">
        {board.open.length === 0 && (zh ? "没有开放的 PR" : "No open pull requests")}
        {board.open.map(pr => <button className={control} key={pr.number} type="button"
          onClick={() => { setNumber(String(pr.number)); void read(pr.number); }}>#{pr.number} · {pr.branch}</button>)}
        {board.partial && <p>{zh ? "仅列出最近 50 项，其他请按编号查询。" : "Latest 50 only. Look up other PRs by number."}</p>}
      </div>}
      {mapped && board.rows.length > 0 && <div className="flex flex-wrap items-center gap-1 text-xs">
        {zh ? "本地快照" : "Local snapshots"}
        {board.rows.map(item => <button type="button" key={item.number} className={control}
          aria-pressed={selected === item.number} onClick={() => {setNumber(String(item.number)); setError("");}}>#{item.number}</button>)}
      </div>}
    </fieldset>
    {busy && <p role="status">{zh ? "读取中…" : "Loading…"}</p>}
    {unavailable && !error && <p role="alert">{explain("offline", locale)}</p>}
    {error && error !== row?.fault && <p role="alert">{explain(error,locale)}</p>}
    {mapped && row && <Details row={row} repo={board.repo!} locale={locale} stale={stale || unavailable || busy || !!error} />}
  </section>;
}
