import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { ArrowLeft, Bot, ChevronRight, ClipboardList, FolderGit2, GitBranch, GitPullRequest } from "lucide-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "../../components/ui/tabs";
import type { WorktreeStatusView } from "../../types";
import { ProjectAgents } from "./ProjectAgents";
import { ProjectTasks, ReferencedPullRequests } from "./ProjectTasks";
import { needsAttention, progress, type Project } from "./model";
import { messages, type Locale } from "./messages";

type DetailProps = { project: Project; locale: Locale };

export type ProjectContext = DetailProps & { stale: boolean };

export interface ProjectExtensions {
  initialRoot?: string;
  initialPanel?: "pulls";
  renderPullRequests?: (context: ProjectContext) => ReactNode;
  renderWorktreeRisk?: (context: ProjectContext & { worktree: WorktreeStatusView }) => ReactNode;
  renderCost?: (context: ProjectContext) => ReactNode;
  renderTodos?: (context: ProjectContext) => ReactNode;
}

function Summary({ project, locale }: DetailProps) {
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
      {attention > 0 && <span className="font-medium text-destructive">{attention} {attention === 1 ? t.oneNeedsAttention : t.manyNeedAttention}</span>}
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
    <ul className="grid grid-cols-1 gap-3 @3xl:grid-cols-2">
      {projects.map(project => (
        <li key={project.repoRoot}>
          <button
            type="button"
            ref={last.current === project.repoRoot ? trigger : null}
            className="group flex h-full w-full items-start gap-3 rounded-xl border border-border bg-card p-4 text-left transition-colors hover:border-primary/30 hover:bg-secondary/40 focus-visible:outline-2 focus-visible:outline-ring"
            onClick={() => { last.current = project.repoRoot; setRoot(project.repoRoot); }}
          >
            <span className="grid size-9 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary"><FolderGit2 size={18} aria-hidden /></span>
            <span className="min-w-0 flex-1 space-y-1.5">
              <strong className="block font-semibold">{project.name}</strong>
              <span className="block font-mono text-xs text-muted-foreground">{project.repoRoot}</span>
              <Summary project={project} locale={locale} />
            </span>
            <ChevronRight size={16} aria-hidden className="mt-1 shrink-0 text-muted-foreground group-hover:text-foreground" />
          </button>
        </li>
      ))}
    </ul>
  );

  const project = projects.find(p => p.repoRoot === root);
  const initialPanel = extensions?.initialRoot && project?.worktrees.some(w => w.record.repo_root === extensions.initialRoot)
    ? extensions.initialPanel : undefined;
  return (
    <div className="space-y-5">
      <button type="button" onClick={() => setRoot(null)}
        className="inline-flex min-h-8 items-center gap-2 rounded-md px-2 text-xs hover:bg-secondary focus-visible:outline-2 focus-visible:outline-ring">
        <ArrowLeft size={14} aria-hidden />{t.all}
      </button>
      <header className="flex items-start gap-3 rounded-xl border border-border bg-card p-4">
        <span className="grid size-10 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary">
          <FolderGit2 size={20} aria-hidden />
        </span>
        <div className="min-w-0 space-y-1.5">
          <h2 ref={heading} tabIndex={-1} className="text-xl font-semibold tracking-tight">{project?.name || t.removed}</h2>
          <p className="font-mono text-xs text-muted-foreground">{root}</p>
          {project && <Summary project={project} locale={locale} />}
        </div>
      </header>
      {project && (
        <ProjectPanels key={root} {...{ project, locale, stale, now, sessionsStale, initialPanel, extensions }} />
      )}
    </div>
  );
}

function ProjectPanels({ project, locale, stale, now, sessionsStale, initialPanel, extensions }:
  ProjectContext & Pick<BrowserProps, "now" | "sessionsStale" | "extensions"> & { initialPanel?: "pulls" }) {
  const t = messages[locale];
  const [panel, setPanel] = useState<string>(initialPanel ?? "tasks");
  return (
    <Tabs value={panel} onValueChange={setPanel} className="min-w-0 gap-4">
      <TabsList aria-label={t.projectSections} className="h-auto w-full flex-wrap justify-start gap-1 border border-border">
        <TabsTrigger value="tasks" className="h-8 flex-none"><ClipboardList aria-hidden />{t.tasksTab}</TabsTrigger>
        <TabsTrigger value="worktrees" className="h-8 flex-none"><GitBranch aria-hidden />{t.treeTitle}</TabsTrigger>
        <TabsTrigger value="agents" className="h-8 flex-none"><Bot aria-hidden />{t.agentsTab}</TabsTrigger>
        <TabsTrigger value="pulls" className="h-8 flex-none"><GitPullRequest aria-hidden />{t.pullsTab}</TabsTrigger>
      </TabsList>
      <TabsContent value="tasks" forceMount hidden={panel !== "tasks"} className="space-y-4 focus-visible:outline-2 focus-visible:outline-ring">
        {extensions?.renderTodos?.({ project, locale, stale })}
        <ProjectTasks project={project} locale={locale} />
      </TabsContent>
      <TabsContent value="worktrees" forceMount hidden={panel !== "worktrees"} className="space-y-4 focus-visible:outline-2 focus-visible:outline-ring">
        {panel === "worktrees" && <Worktrees project={project} locale={locale} stale={stale} extensions={extensions} />}
      </TabsContent>
      <TabsContent value="agents" forceMount hidden={panel !== "agents"} className="space-y-4 focus-visible:outline-2 focus-visible:outline-ring">
        {panel === "agents" && <>
          {extensions?.renderCost?.({ project, locale, stale })}
          <ProjectAgents project={project} locale={locale} now={now} stale={sessionsStale} />
        </>}
      </TabsContent>
      <TabsContent value="pulls" forceMount hidden={panel !== "pulls"} className="space-y-4 focus-visible:outline-2 focus-visible:outline-ring">
        {extensions?.renderPullRequests?.({ project, locale, stale })}
        <ReferencedPullRequests project={project} locale={locale} />
      </TabsContent>
    </Tabs>
  );
}
