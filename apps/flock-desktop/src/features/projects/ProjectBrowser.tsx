import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { ArrowLeft, Bot, ChevronRight, ClipboardList, GitBranch, GitPullRequest, MessageSquarePlus, Plus } from "lucide-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "../../components/ui/tabs";
import type { CreateWorktreeRequest, WorktreeStatusView } from "../../types";
import { ProjectAgents } from "./ProjectAgents";
import { ProjectTasks, ReferencedPullRequests } from "./ProjectTasks";
import type { Project } from "./model";
import { ProjectList, Summary } from "./ProjectList";
import { AddProject, type ProjectCreation } from "./AddProject";
import { action, CopyButton, RoomLinks } from "./ProjectActions";
import { messages, type Locale } from "./messages";

type DetailProps = { project: Project; locale: Locale };

export type ProjectContext = DetailProps & { stale: boolean };

type Panel = "tasks" | "worktrees" | "agents" | "pulls";
export interface ProjectLocation {
  root: string | null;
  panel: Panel;
  query: string;
  attention: boolean;
  pin?: string;
  interrupted?: CreateWorktreeRequest;
}

export interface ProjectExtensions {
  location?: ProjectLocation;
  remember?: (location: ProjectLocation) => void;
  openRoom?: (roomId: string) => void;
  newRoom?: (workspace: string, worktreeId: string) => void;
  openGoal?: (goalId: string, taskId?: string) => void;
  newGoal?: (workspace: string) => void;
  sessionAction?: (peerId: string, sessionId: string) => ReactNode;
  initialRoot?: string;
  initialPanel?: "pulls";
  renderPullRequests?: (context: ProjectContext & { active: boolean }) => ReactNode;
  renderWorktreeRisk?: (context: ProjectContext & { worktree: WorktreeStatusView }) => ReactNode;
  renderCost?: (context: ProjectContext) => ReactNode;
  renderTodos?: (context: ProjectContext) => ReactNode;
}

function Worktrees({ project, locale, stale, allowCreate, extensions, add }: ProjectContext & {
  allowCreate: boolean; extensions?: ProjectExtensions; add?: ReactNode;
}) {
  const t = messages[locale];
  const unbound = project.rooms.filter(r => !r.worktree);
  return (
    <section className="space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-1">
        <h3 className="font-semibold">{t.treeTitle}</h3>
        {add}
      </div>
      {project.worktrees.map(view => {
        const { record, exists, current_branch } = view;
        const rooms = project.rooms.filter(r => r.worktree === view);
        return (
          <article key={record.id} className="space-y-1.5 rounded-xl border border-border bg-card p-4">
            <header className="flex flex-wrap items-center gap-2">
              <GitBranch size={16} aria-hidden className="text-primary" />
              <h4 className="font-medium">{record.name || record.id}</h4>
              {exists === false && <span className="text-xs text-destructive">{t.missing}</span>}
              {exists && view.dirty && <span className="text-xs text-warning">{t.dirty}</span>}
              {exists && view.is_merged && <span className="text-xs text-muted-foreground">{t.merged}</span>}
              {exists && record.path && (extensions?.newRoom || extensions?.newGoal) &&
                <div className="ml-auto flex flex-wrap gap-1">
                  {extensions.newRoom && <button type="button" className={action} disabled={!allowCreate}
                    onClick={() => extensions.newRoom?.(record.path, record.id)}>
                    <MessageSquarePlus size={14} aria-hidden />{t.newRoom}
                  </button>}
                  {extensions.newGoal && <button type="button" className={action} disabled={!allowCreate}
                    onClick={() => extensions.newGoal?.(record.path)}>
                    <Plus size={14} aria-hidden />{t.newGoal}
                  </button>}
                </div>}
            </header>
            <div className="flex flex-wrap items-center gap-1">
              <code className="select-text text-xs text-muted-foreground">{record.path || t.unknown}</code>
              {record.path && <CopyButton value={record.path} label={t.copyPath} locale={locale} />}
            </div>
            <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 text-xs">
              <dt className="text-muted-foreground">{t.current}</dt>
              <dd className="font-mono">{exists && current_branch || t.unknown}</dd>
              {record.branch && (!exists || record.branch !== current_branch) && <>
                <dt className="text-muted-foreground">{t.registered}</dt>
                <dd className="font-mono">{record.branch}</dd>
              </>}
              {(!rooms.length || !extensions?.openRoom) && <>
                <dt className="text-muted-foreground">{t.rooms}</dt>
                <dd>{rooms.map(({ room }) => room.title || room.id).join(" · ") || (record.room_id ? t.unknown : t.noRooms)}</dd>
              </>}
              {record.room_id && <><dt className="text-muted-foreground">{t.roomId}</dt><dd>{record.room_id}</dd></>}
              {record.goal_id && <><dt className="text-muted-foreground">{t.goalId}</dt><dd>{record.goal_id}</dd></>}
              {record.session_id && <><dt className="text-muted-foreground">{t.sessionId}</dt><dd>{record.session_id}</dd></>}
            </dl>
            {!!rooms.length && extensions?.openRoom && <RoomLinks rooms={rooms} locale={locale} onOpen={extensions.openRoom} />}
            {extensions?.renderWorktreeRisk?.({ project, locale, stale, worktree: view })}
          </article>
        );
      })}
      {unbound.length > 0 && (extensions?.openRoom
        ? <RoomLinks rooms={unbound} locale={locale} onOpen={extensions.openRoom} />
        : <p className="text-xs">{t.repository} · {t.rooms} · {unbound.map(r => r.room.title || r.room.id).join(" · ")}</p>)}
    </section>
  );
}

interface BrowserProps {
  refresh: () => void;
  creation?: ProjectCreation;
  disabled: boolean;
  empty: boolean;
  projects: Project[];
  locale: Locale;
  now: number;
  sessionsStale: boolean;
  stale: boolean;
  extensions?: ProjectExtensions;
}

// Mount the PR board on first visit. Preserve its input while other tabs are open.
function PullPanel({ active, render, ...context }: ProjectContext & {
  active: boolean; render: NonNullable<ProjectExtensions["renderPullRequests"]>;
}) {
  const [visited, setVisited] = useState(active);
  useLayoutEffect(() => { if (active) setVisited(true); }, [active]);
  return active || visited ? render({ ...context, active }) : null;
}

function startingLocation(projects: Project[], extensions?: ProjectExtensions): ProjectLocation {
  const { initialRoot, initialPanel, location } = extensions ?? {};
  const target = initialRoot && projects.find(p => p.worktrees.some(w => w.record.repo_root === initialRoot));
  if (target) return { root: target.repoRoot, panel: initialPanel ?? "tasks", query: "", attention: false };
  if (!initialRoot && location && (!location.root || projects.some(p => p.repoRoot === location.root))) return location;
  return { root: null, panel: "tasks", query: "", attention: false };
}

export function ProjectBrowser({ projects, locale, now, sessionsStale, stale, extensions, creation, disabled, empty, refresh }: BrowserProps) {
  const t = messages[locale];
  const [location, setLocation] = useState(() => startingLocation(projects, extensions));
  const { root, panel, attention, query } = location;
  const [adding, setAdding] = useState<"project" | "worktree" | null>(
    location.interrupted ? (root ? "worktree" : "project") : null,
  );
  const heading = useRef<HTMLHeadingElement>(null);
  const last = useRef(root);
  const trigger = useRef<HTMLButtonElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const project = projects.find(p => p.repoRoot === root);
  const showList = !root || !project;
  function move(patch: Partial<ProjectLocation>) {
    const next = { ...location, ...patch };
    setLocation(next);
    extensions?.remember?.(next);
  }
  function open(nextRoot: string, section: Panel, filter = false, pin?: string) {
    last.current = nextRoot;
    move({ root: nextRoot, panel: section, attention: filter, pin, query: adding === "project" ? "" : query, interrupted: undefined });
    setAdding(null);
  }
  function leaveForm(patch: Partial<ProjectLocation>) {
    setAdding(null);
    move({ ...patch, interrupted: undefined });
  }
  useLayoutEffect(() => {
    if (!showList) heading.current?.focus();
    else trigger.current?.focus();
  }, [root, showList]);

  const form = adding && creation && (
    <AddProject {...creation} projects={projects} project={adding === "worktree" ? project : undefined}
      locale={locale} disabled={disabled}
      interrupted={location.interrupted} rememberInterrupted={interrupted => move({ interrupted })}
      onCancel={() => {
        leaveForm({});
        requestAnimationFrame(() => addButton.current?.focus());
      }}
      onRefresh={() => {
        leaveForm(adding === "project" ? { root: null, query: "" } : {});
        refresh();
      }}
      onOpen={(nextRoot, id) => {
        open(nextRoot, "worktrees", adding === "worktree" && attention, id);
        if (nextRoot === root) heading.current?.focus();
      }} />
  );

  if (adding === "project" && form) return form;
  if (showList) return (
    <ProjectList projects={projects} locale={locale} location={location} extensions={extensions}
      empty={empty} disabled={disabled} onAdd={creation && (() => {
        if (root) move({ root: null, interrupted: undefined });
        setAdding("project");
      })}
      onQuery={value => move({ root: null, query: value })} open={open}
      last={last.current} trigger={trigger} addButton={addButton} />
  );

  // Put the selected search result first without mutating the Hub snapshot.
  const pin = location.pin;
  const details = !pin ? project : {
    ...project,
    worktrees: [...project.worktrees].sort((a, b) => Number(b.record.id === pin) - Number(a.record.id === pin)),
    agents: [...project.agents].sort((a, b) => Number(b.peerId === pin) - Number(a.peerId === pin)),
  };
  const trees = project.worktrees.filter(w => w.exists && w.record.path);
  return (
    <div className="min-w-0 space-y-3">
      <header className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
        <button type="button" onClick={() => leaveForm({ root: null })} className={action}>
          <ArrowLeft size={14} aria-hidden />{t.all}
        </button>
        <ChevronRight size={13} aria-hidden className="text-muted-foreground" />
        <h2 ref={heading} tabIndex={-1} title={project.name} className="min-w-0 flex-1 basis-24 truncate text-base font-semibold tracking-tight">
          {project.name}
        </h2>
        <div className="flex w-full min-w-0 flex-wrap items-center justify-between gap-x-3 gap-y-1">
          <code className="min-w-0 max-w-full select-text truncate text-xs text-muted-foreground" title={root}>{root}</code>
          <Summary project={project} locale={locale} />
        </div>
      </header>
      <Tabs key={root} value={panel} onValueChange={value => leaveForm({ panel: value as Panel, pin: undefined })} className="min-w-0 gap-3">
        <TabsList aria-label={t.projectSections} className="h-auto w-full flex-wrap justify-start gap-1 border border-border">
          <TabsTrigger value="tasks" className="h-8 flex-none"><ClipboardList aria-hidden />{t.tasksTab}</TabsTrigger>
          <TabsTrigger value="worktrees" className="h-8 flex-none"><GitBranch aria-hidden />{t.treeTitle}</TabsTrigger>
          <TabsTrigger value="agents" className="h-8 flex-none"><Bot aria-hidden />{t.agentsTab}</TabsTrigger>
          <TabsTrigger value="pulls" className="h-8 flex-none"><GitPullRequest aria-hidden />{t.pullsTab}</TabsTrigger>
        </TabsList>
        <TabsContent value="tasks" forceMount hidden={panel !== "tasks"} className="space-y-3">
          {extensions?.renderTodos?.({ project, locale, stale })}
          {!!project.rooms.length && extensions?.openRoom && <RoomLinks rooms={project.rooms} locale={locale} onOpen={extensions.openRoom} />}
          <ProjectTasks project={project} locale={locale} onOpenGoal={extensions?.openGoal}
            attention={attention} setAttention={value => move({ attention: value })}
            createAction={extensions?.newGoal && trees.length > 0 && (
              <button type="button" className={action} disabled={disabled} onClick={() => trees.length === 1
                ? extensions.newGoal?.(trees[0].record.path) : move({ panel: "worktrees" })}>
                <Plus size={14} aria-hidden />{trees.length === 1 ? t.newGoal : t.chooseTree}
              </button>
            )} />
        </TabsContent>
        <TabsContent value="worktrees" forceMount hidden={panel !== "worktrees"} className="space-y-4">
          {panel === "worktrees" && (form || (
            <Worktrees project={details} locale={locale} stale={stale} allowCreate={!disabled} extensions={extensions}
              add={creation && <button type="button" ref={addButton} className={action} disabled={disabled}
                onClick={() => setAdding("worktree")}>
                <Plus size={14} aria-hidden />{t.newTree}
              </button>} />
          ))}
        </TabsContent>
        <TabsContent value="agents" forceMount hidden={panel !== "agents"} className="space-y-4">
          {panel === "agents" && <>
            {extensions?.renderCost?.({ project, locale, stale })}
            <ProjectAgents project={details} locale={locale} now={now} stale={sessionsStale} sessionAction={extensions?.sessionAction} />
          </>}
        </TabsContent>
        <TabsContent value="pulls" forceMount hidden={panel !== "pulls"} className="space-y-4">
          {extensions?.renderPullRequests && <PullPanel project={project} locale={locale} stale={stale}
            active={panel === "pulls"} render={extensions.renderPullRequests} />}
          {!extensions?.renderPullRequests && <ReferencedPullRequests project={project} locale={locale} />}
        </TabsContent>
      </Tabs>
    </div>
  );
}
