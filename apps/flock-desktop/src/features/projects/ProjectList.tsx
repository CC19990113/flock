import { useRef, useState, type RefObject } from "react";
import { Bot, ChevronRight, FolderGit2, GitBranch, GitPullRequest, Plus, Search, X } from "lucide-react";
import { action, primaryAction } from "./ProjectActions";
import { messages, type Locale } from "./messages";
import { needsAttention, progress, projectHits, type Project, type ProjectHit } from "./model";
import type { ProjectExtensions, ProjectLocation } from "./ProjectBrowser";

export function Summary({ project, locale }: { project: Project; locale: Locale }) {
  const t = messages[locale];
  const count = project.worktrees.length;
  const { done, total } = progress(project.tasks);
  const attention = project.tasks.filter(needsAttention).length;
  return (
    <span className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted-foreground tabular-nums">
      <span className="inline-flex items-center gap-1.5"><GitBranch size={13} aria-hidden />{count} {count === 1 ? t.oneTree : t.trees}</span>
      {total ? (
        <span className="inline-flex items-center gap-2">
          <progress className="h-1.5 w-16 overflow-hidden rounded-full bg-secondary accent-primary [&::-webkit-progress-bar]:bg-secondary [&::-webkit-progress-value]:rounded-full [&::-webkit-progress-value]:bg-primary" max={total} value={done} aria-label={t.complete} />
          {done}/{total} {t.complete}
        </span>
      ) : <span>{t.noTasks}</span>}
      {attention > 0 && <span className="font-medium text-[color:color-mix(in_srgb,var(--destructive)_86%,var(--foreground))]">
        {attention} {attention === 1 ? t.oneNeedsAttention : t.manyNeedAttention}
      </span>}
    </span>
  );
}

interface ListProps {
  projects: Project[];
  locale: Locale;
  location: ProjectLocation;
  extensions?: ProjectExtensions;
  disabled: boolean;
  empty: boolean;
  onAdd?: () => void;
  onQuery: (query: string) => void;
  open: (root: string, panel: ProjectLocation["panel"], attention?: boolean, pin?: string) => void;
  last: string | null;
  trigger: RefObject<HTMLButtonElement | null>;
  addButton: RefObject<HTMLButtonElement | null>;
}

function Matches({ hits, locale, select }: {
  hits: ProjectHit[]; locale: Locale; select: (hit: ProjectHit) => void;
}) {
  const t = messages[locale];
  const [expanded, setExpanded] = useState(false);
  return (
    <div className="space-y-1 px-3 pb-2">
      {(expanded ? hits : hits.slice(0, 3)).map(hit => (
        <button type="button" key={JSON.stringify([hit.kind, hit.id, hit.kind === "task" && hit.goalId])}
          className={action + " w-full text-left"} onClick={() => select(hit)} title={hit.text}>
          <span className="shrink-0 text-muted-foreground">{t.hit[hit.kind]} · </span>
          <span className="truncate">{hit.text}</span>
          <ChevronRight size={12} aria-hidden className="ml-auto shrink-0" />
        </button>
      ))}
      {hits.length > 3 && <button type="button" className={action} aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
        {expanded ? t.fewerHits : t.moreHits + " (" + (hits.length - 3) + ")"}
      </button>}
    </div>
  );
}

export function ProjectList({ projects, locale, location, extensions, disabled, empty, onAdd, onQuery, open, last, trigger, addButton }: ListProps) {
  const t = messages[locale];
  const { root, query } = location;
  const search = useRef<HTMLInputElement>(null);
  const visible = projects.flatMap(project => {
    const hits = projectHits(project, query);
    if (!hits) return [];
    const waiting = project.tasks.filter(needsAttention);
    const next = waiting.find(row => row.status === "needs_input") ?? waiting.find(row => !row.blocker) ?? waiting[0];
    return [{ project, hits, count: waiting.length, next }];
  }).sort((a, b) => b.count - a.count);

  function select(project: Project, hit?: ProjectHit) {
    const root = project.repoRoot;
    if (hit?.kind === "worktree") return open(root, "worktrees", false, hit.id);
    if (hit?.kind === "agent") return open(root, "agents", false, hit.id);
    if (hit?.kind === "room" && extensions?.openRoom) return extensions.openRoom(hit.id);
    if (hit?.kind === "goal" && extensions?.openGoal) return extensions.openGoal(hit.id);
    if (hit?.kind === "task" && extensions?.openGoal) return extensions.openGoal(hit.goalId, hit.id);
    open(root, "tasks");
  }
  const add = onAdd && (
    <button type="button" ref={addButton} disabled={disabled} onClick={onAdd} className={primaryAction}>
      <Plus size={15} aria-hidden />{t.add}
    </button>
  );
  function clear() {
    onQuery("");
    search.current?.focus();
  }
  return <>
    {root && <p role="status" className="text-xs text-muted-foreground">{t.removed}</p>}
    {!root && extensions?.initialRoot && !projects.some(p => p.worktrees.some(w => w.record.repo_root === extensions.initialRoot)) &&
      <p role="status" className="text-xs text-muted-foreground">{t.missingReminder}</p>}
    {empty ? (
      <div className="rounded-xl border border-dashed border-border px-4 py-10 text-center">
        <span className="mx-auto mb-3 grid size-10 place-items-center rounded-lg bg-secondary text-muted-foreground">
          <FolderGit2 size={19} aria-hidden />
        </span>
        <h2 className="font-semibold">{t.empty}</h2>
        <p className="mb-4 mt-1 text-xs text-muted-foreground">{t.emptyHint}</p>
        {add}
      </div>
    ) : projects.length === 0 ? add : <>
      <div className="flex flex-wrap items-center gap-2">
        <div className="flex min-h-9 min-w-0 flex-1 basis-48 items-center gap-2 rounded-lg border border-border bg-card px-2.5 focus-within:ring-2 focus-within:ring-ring">
          <Search size={15} className="shrink-0 text-muted-foreground" aria-hidden />
          <input ref={search} autoFocus={!last} className="min-w-0 flex-1 bg-transparent text-xs outline-none" aria-label={t.search}
            placeholder={t.search} value={query} onChange={e => onQuery(e.target.value)}
            onKeyDown={event => {
              if (event.nativeEvent.isComposing) return;
              if (event.key === "Enter" && query.trim() && visible.length === 1) {
                const { project, hits } = visible[0];
                select(project, hits.length === 1 ? hits[0] : undefined);
              }
              if (event.key === "Escape" && query) {
                event.stopPropagation();
                clear();
              }
            }} />
          {query && <button type="button" className={action} aria-label={t.clear} onClick={clear}><X size={14} /></button>}
        </div>
        {add}
      </div>
      {!visible.length && <div className="py-8 text-center text-sm text-muted-foreground">
        <p role="status">{t.noResults}</p>
        <button type="button" className={action} onClick={clear}>{t.clear}</button>
      </div>}
      <ul className={visible.length === 1 ? "grid grid-cols-1" : "grid grid-cols-1 gap-3 @3xl:grid-cols-2"}>
        {visible.map(({ project: p, hits, count, next }) => (
          <li key={p.repoRoot} aria-label={p.repoRoot} className="flex min-w-0 flex-col overflow-hidden rounded-xl border border-border bg-card">
            <button type="button" ref={last === p.repoRoot ? trigger : null}
              className="group flex w-full flex-1 items-start gap-3 p-3.5 text-left transition-colors hover:bg-secondary/50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
              onClick={() => open(p.repoRoot, "tasks")}>
              <span className="grid size-9 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary"><FolderGit2 size={18} aria-hidden /></span>
              <span className="min-w-0 flex-1 space-y-1.5">
                <strong className="block truncate font-semibold" title={p.name}>{p.name}</strong>
                <span className="block truncate font-mono text-xs text-muted-foreground" title={p.repoRoot}>{p.repoRoot}</span>
                <Summary project={p} locale={locale} />
                {!hits.length && next && <span className="block truncate text-xs" title={next.task.title}>
                  <span className="font-medium">{t.statuses[next.status]}</span>
                  <span className="text-muted-foreground"> · {next.task.title || next.task.key}</span>
                </span>}
              </span>
              <ChevronRight size={16} aria-hidden className="mt-1 shrink-0 text-muted-foreground group-hover:text-foreground" />
            </button>
            {hits.length > 0 && <Matches key={query} hits={hits} locale={locale} select={hit => select(p, hit)} />}
            <div role="group" aria-label={p.repoRoot} className="flex flex-wrap items-center justify-end gap-1 border-t border-border/70 px-2 py-1">
              {count > 0 && <button type="button" className={action + " mr-auto"} onClick={() => open(p.repoRoot, "tasks", true)}>
                {t.attentionTasks} <ChevronRight size={12} aria-hidden />
              </button>}
              {([["worktrees", GitBranch, t.treeTitle], ["agents", Bot, t.agentsTab], ["pulls", GitPullRequest, t.pullsTab]] as const)
                .map(([key, Icon, label]) => <button type="button" key={key} onClick={() => open(p.repoRoot, key)}
                  className="inline-flex min-h-7 items-center gap-1.5 rounded-md px-2 text-xs font-medium text-muted-foreground hover:bg-secondary hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring">
                  <Icon size={13} aria-hidden />{label}
                  {key === "agents" && p.agents.length > 0 && <span className="tabular-nums">{p.agents.length}</span>}
                </button>)}
            </div>
          </li>
        ))}
      </ul>
    </>}
  </>;
}
