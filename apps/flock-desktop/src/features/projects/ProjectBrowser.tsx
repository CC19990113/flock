import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { ArrowLeft, ChevronRight, FolderGit2, GitBranch } from "lucide-react";
import type { WorktreeStatusView } from "../../types";
import { ProjectAgents } from "./ProjectAgents";
import { ProjectTasks } from "./ProjectTasks";
import { progress, type Project } from "./model";
import { messages, type Locale } from "./messages";

type DetailProps = { project: Project; locale: Locale };

export type ProjectContext = DetailProps & { stale: boolean };

export interface ProjectExtensions {
  initialRoot?: string;
  renderPullRequests?: (context: ProjectContext) => ReactNode;
  renderWorktreeRisk?: (context: ProjectContext & { worktree: WorktreeStatusView }) => ReactNode;
  renderCost?: (context: ProjectContext) => ReactNode;
  renderTodos?: (context: ProjectContext) => ReactNode;
}

function Summary({ project, locale }: DetailProps) {
  const t = messages[locale];
  const count = project.worktrees.length;
  const { done, total, blocked } = progress(project.tasks);
  return (
    <span className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted-foreground tabular-nums">
      <span>{count} {count === 1 ? t.oneTree : t.trees}</span>
      {total ? (
        <span className="inline-flex items-center gap-2">
          <progress className="h-1.5 w-16 accent-primary" max={total} value={done} aria-label={t.complete} />
          {done}/{total} {t.complete}
        </span>
      ) : <span>{t.noTasks}</span>}
      {blocked > 0 && <span className="font-medium text-destructive">{blocked} {t.blocked}</span>}
    </span>
  );
}

function Worktrees({ project, locale, stale, extensions }: ProjectContext & { extensions?: ProjectExtensions }) {
  const t = messages[locale];
  const unbound = project.rooms.filter(r => !r.worktree);
  return (
    <section className="space-y-2">
      <h3 className="font-semibold">{t.treeTitle}</h3>
      {project.worktrees.map(view => {
        const { record, exists, current_branch } = view;
        const rooms = project.rooms.filter(r => r.worktree === view);
        return (
          <article key={record.id} className="space-y-2 rounded-xl border border-border bg-card p-4">
            <header className="flex flex-wrap items-center gap-2">
              <GitBranch size={16} aria-hidden className="text-primary" />
              <h4 className="font-medium">{record.name || record.id}</h4>
              {exists === false && <span className="text-xs text-destructive">{t.missing}</span>}
            </header>
            <p className="font-mono text-xs text-muted-foreground">{record.path || t.unknown}</p>
            <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-xs">
              <dt className="text-muted-foreground">{t.current}</dt>
              <dd className="font-mono">{exists && current_branch || t.unknown}</dd>
              {record.branch && (!exists || record.branch !== current_branch) && <>
                <dt className="text-muted-foreground">{t.registered}</dt>
                <dd className="font-mono">{record.branch}</dd>
              </>}
              <dt className="text-muted-foreground">{t.rooms}</dt>
              <dd>{rooms.map(({ room }) => room.title || room.id).join(" · ") || (record.room_id ? t.unknown : t.noRooms)}</dd>
              {record.room_id && <><dt className="text-muted-foreground">{t.roomId}</dt><dd>{record.room_id}</dd></>}
              {record.goal_id && <><dt className="text-muted-foreground">{t.goalId}</dt><dd>{record.goal_id}</dd></>}
              {record.session_id && <><dt className="text-muted-foreground">{t.sessionId}</dt><dd>{record.session_id}</dd></>}
            </dl>
            {extensions?.renderWorktreeRisk?.({ project, locale, stale, worktree: view })}
          </article>
        );
      })}
      {unbound.length > 0 && <p className="text-xs">{t.repository} · {t.rooms} · {unbound.map(r => r.room.title || r.room.id).join(" · ")}</p>}
    </section>
  );
}

interface BrowserProps {
  projects: Project[];
  locale: Locale;
  now: number;
  sessionsStale: boolean;
  stale: boolean;
  extensions?: ProjectExtensions;
}

export function ProjectBrowser({ projects, locale, now, sessionsStale, stale, extensions }: BrowserProps) {
  const t = messages[locale];
  const [root, setRoot] = useState<string | null>(() => projects.find(p => p.worktrees.some(w => w.record.repo_root === extensions?.initialRoot))?.repoRoot ?? null);
  const heading = useRef<HTMLHeadingElement>(null);
  const last = useRef<string | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (root) heading.current?.focus();
    else trigger.current?.focus();
  }, [root]);

  if (!root) return (
    <ul className="space-y-2">
      {projects.map(project => (
        <li key={project.repoRoot}>
          <button
            type="button"
            ref={last.current === project.repoRoot ? trigger : null}
            className="flex w-full items-center gap-3 rounded-xl border border-border bg-card p-4 text-left hover:bg-secondary/60 focus-visible:outline-2 focus-visible:outline-ring"
            onClick={() => { last.current = project.repoRoot; setRoot(project.repoRoot); }}
          >
            <FolderGit2 size={21} aria-hidden className="shrink-0 text-primary" />
            <span className="min-w-0 flex-1 space-y-1.5">
              <strong className="block font-semibold">{project.name}</strong>
              <span className="block font-mono text-xs text-muted-foreground">{project.repoRoot}</span>
              <Summary project={project} locale={locale} />
            </span>
            <ChevronRight size={16} aria-hidden className="shrink-0 text-muted-foreground" />
          </button>
        </li>
      ))}
    </ul>
  );

  const project = projects.find(p => p.repoRoot === root);
  return (
    <div className="space-y-5">
      <button type="button" onClick={() => setRoot(null)}
        className="inline-flex min-h-8 items-center gap-2 rounded-md px-2 text-xs hover:bg-secondary focus-visible:outline-2 focus-visible:outline-ring">
        <ArrowLeft size={14} aria-hidden />{t.all}
      </button>
      <header className="space-y-1.5">
        <h2 ref={heading} tabIndex={-1} className="text-lg font-semibold tracking-tight">{project?.name || t.removed}</h2>
        <p className="font-mono text-xs text-muted-foreground">{root}</p>
        {project && <Summary project={project} locale={locale} />}
      </header>
      {project && extensions?.renderCost?.({ project, locale, stale })}
      {project && extensions?.renderPullRequests?.({ project, locale, stale })}
      {project && <Worktrees project={project} locale={locale} stale={stale} extensions={extensions} />}
      {project && extensions?.renderTodos?.({ project, locale, stale })}
      {project && <ProjectAgents project={project} locale={locale} now={now} stale={sessionsStale} />}
      {project && <ProjectTasks project={project} locale={locale} />}
    </div>
  );
}
