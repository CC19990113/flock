import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Clock3, RefreshCw, TriangleAlert } from "lucide-react";
import type { ProjectCreation } from "./AddProject";
import type { WorktreeStatusView } from "../../types";
import { rows } from "../../runtime/decode";
import { buildProjects, hasProjectIdentity, pathKey, type ProjectSources } from "./model";
import { FRESH_MS } from "./agents";
import { isWorktreeRequired } from "./worktreeErrors";
import { ProjectBrowser, type ProjectExtensions } from "./ProjectBrowser";
import { messages, type Locale } from "./messages";

export interface ProjectsPageProps extends Required<Omit<ProjectSources, "worktrees">> {
  locale: Locale;
  onOpenModules?: () => void;
  creation?: ProjectCreation;
  extensions?: ProjectExtensions;
  online: boolean;
  sleeping: boolean;
  failedReads: readonly string[];
  listWorktrees: (params: { repo_root: string } | undefined, opts: { signal: AbortSignal }) => Promise<WorktreeStatusView[]>;
  refreshAll: (opts: { passive: boolean; includeSessions: boolean }) => Promise<void>;
}

function useWorktrees({ listWorktrees, refreshAll, online, sleeping, creation }: ProjectsPageProps) {
  const [trees, setTrees] = useState<WorktreeStatusView[] | null>(null);
  const [updated, setUpdated] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
  const [creating, setCreating] = useState(false);
  const waiting = !!creation?.pending && !creating;
  const enabled = online && !sleeping && !waiting;
  const [error, setError] = useState<"module" | "read" | null>(null);
  const request = useRef<AbortController | null>(null);
  const load = useCallback(async (manual: boolean) => {
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    const timeout = setTimeout(() => {
      controller.abort();
      setError("read");
      setLoading(false);
    }, 15_000);
    signal.addEventListener("abort", () => clearTimeout(timeout), { once: true });
    setLoading(true);
    setError(null);
    try {
      const [data] = await Promise.all([
        listWorktrees(undefined, { signal }),
        manual && refreshAll({ passive: true, includeSessions: true }),
      ]);
      if (!signal.aborted) {
        setTrees(data);
        setUpdated(Date.now());
      }
    } catch (cause) {
      if (!signal.aborted) setError(isWorktreeRequired(cause) ? "module" : "read");
    } finally {
      clearTimeout(timeout);
      if (!signal.aborted) setLoading(false);
    }
  }, [listWorktrees, refreshAll]);

  useEffect(() => {
    if (!enabled) {
      setLoading(false);
      setError(null);
      return;
    }
    void load(false);
    return () => request.current?.abort();
  }, [enabled, load]);
  const add = creation && {
    chooseFolder: creation.chooseFolder,
    async create(body: Parameters<ProjectCreation["create"]>[0]) {
      setCreating(true);
      try {
        const view = await creation.create(body);
        if (!rows.worktree(view) || !hasProjectIdentity(view) || view.record.name !== body.name ||
            !view.record.path.trim() || view.exists !== true || view.record.branch !== "flock/" + body.name ||
            view.current_branch !== view.record.branch) {
          throw new Error("Worktree creation was not confirmed");
        }
        if (pathKey(view.record.repo_root) !== pathKey(body.repo_root)) {
          // A symlink or a Windows junction can give the requested directory a different
          // canonical path. Only the Hub can confirm that the two refer to the same root.
          const signal = AbortSignal.timeout(15_000);
          const matches = await listWorktrees({ repo_root: body.repo_root }, { signal }).catch(() => []);
          if (!matches.some(tree => tree.record.id === view.record.id && tree.record.path === view.record.path &&
              tree.record.repo_root === view.record.repo_root && tree.exists)) {
            throw new Error("Repository identity was not confirmed");
          }
        }
        if (request.current?.signal.aborted) return view;
        setTrees(current => [...(current ?? []).filter(t => t.record.id !== view.record.id), view]);
        // Verify the list again. Do not stamp old entries as fresh based on one write.
        void load(false);
        return view;
      } catch (cause) {
        if (isWorktreeRequired(cause)) setError("module");
        throw cause;
      } finally {
        setCreating(false);
      }
    },
  };
  return { trees, updated, loading, error, refresh: () => load(true), creating, waiting, add };
}

const control = "inline-flex min-h-8 items-center gap-2 rounded-lg border border-border bg-card px-3 text-xs font-medium hover:bg-secondary focus-visible:outline-2 focus-visible:outline-ring disabled:opacity-60";

export function ProjectsPage(props: ProjectsPageProps) {
  const t = messages[props.locale];
  const unavailable = !props.online || props.sleeping;
  const { trees, updated, loading, error, refresh, creating, waiting, add } = useWorktrees(props);
  const { rooms, goals, sessions, peers } = props;
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, []);
  const failed = (Object.keys(t.sources) as (keyof typeof t.sources)[]).filter(key => props.failedReads.includes(key));
  const projects = useMemo(() => buildProjects({
    worktrees: trees ?? [], rooms, goals, sessions, peers,
  }), [trees, rooms, goals, sessions, peers]);
  const unassigned = trees?.filter(view => !hasProjectIdentity(view)).length ?? 0;
  const expired = updated != null && (error || unavailable || now - updated > FRESH_MS);
  const staleLabels = failed.map(key => t.sources[key]);
  if (expired) staleLabels.unshift(t.treeTitle);
  return (
    <section data-slot="project-center" className="@container mx-auto w-full max-w-5xl space-y-3 px-4 py-3 text-sm text-foreground [overflow-wrap:anywhere] sm:px-6">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span role="status" className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
          {updated != null && !loading && <Clock3 size={13} aria-hidden />}
          {waiting ? t.pendingCreate : loading ? t.loading : updated != null && (
            <>{t.updated} <time dateTime={new Date(updated).toISOString()}>{new Date(updated).toLocaleString(props.locale)}</time></>
          )}
        </span>
        <button type="button" className={control} onClick={refresh} disabled={loading || unavailable || creating || waiting}>
          <RefreshCw size={14} aria-hidden className={loading ? "motion-safe:animate-spin" : undefined} />{error ? t.retry : t.refresh}
        </button>
      </div>
      {unavailable && <p role="status">{props.online ? t.asleep : t.offline}</p>}
      {error === "read" && <p role="alert">{t.error}</p>}
      {error === "module" && (
        <div className="space-y-3 rounded-xl border border-border bg-card p-5 text-center">
          <p role="status">{t.moduleRequired}</p>
          {props.onOpenModules && <button type="button" className={control} onClick={props.onOpenModules}>{t.openModules}</button>}
        </div>
      )}
      {staleLabels.length > 0 && (
        <div role="status" className="flex items-start gap-2.5 rounded-xl border border-warning/30 bg-warning/8 px-3 py-2.5 text-xs">
          <TriangleAlert size={15} aria-hidden className="mt-0.5 shrink-0 text-warning" />
          <div className="space-y-1">
            <p className="font-medium">{t.staleData} · {staleLabels.join(" · ")}</p>
            <p className="text-muted-foreground">{expired ? t.staleWorktreesHint : t.staleSourcesHint}</p>
          </div>
        </div>
      )}
      {unassigned > 0 && <p role="status" className="text-xs">{t.unassigned} · {unassigned}</p>}
      {trees && <ProjectBrowser projects={projects} locale={props.locale} now={now}
        refresh={refresh} creation={add} disabled={unavailable || loading || creating || waiting || !!error || !!expired}
        empty={trees.length === 0 && !error && !loading && !unavailable}
        extensions={props.extensions} stale={staleLabels.length > 0}
        sessionsStale={unavailable || !!expired || failed.includes("sessions") || failed.includes("peers")} />}
    </section>
  );
}
