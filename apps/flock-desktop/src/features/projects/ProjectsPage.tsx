import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Clock3, FolderGit2, RefreshCw, TriangleAlert } from "lucide-react";
import type { WorktreeStatusView } from "../../types";
import { buildProjects, hasProjectIdentity, type ProjectSources } from "./model";
import { FRESH_MS } from "./agents";
import { ProjectBrowser, type ProjectExtensions } from "./ProjectBrowser";
import { messages, type Locale } from "./messages";

export interface ProjectsPageProps extends Required<Omit<ProjectSources, "worktrees">> {
  locale: Locale;
  onOpenModules?: () => void;
  extensions?: ProjectExtensions;
  online: boolean;
  sleeping: boolean;
  failedReads: readonly string[];
  listWorktrees: (params: undefined, opts: { signal: AbortSignal }) => Promise<WorktreeStatusView[]>;
  refreshAll: (opts: { passive: boolean; includeSessions: boolean }) => Promise<void>;
}

function isWorktreeRequired(error: unknown) {
  if (!error || typeof error !== "object" || !("status" in error) || error.status !== 503 ||
      !("body" in error) || typeof error.body !== "string") return false;
  try {
    const body = JSON.parse(error.body);
    return body?.error === "module_required" && body.module === "worktree";
  } catch { return false; }
}

function useWorktrees({ listWorktrees, refreshAll, online, sleeping }: ProjectsPageProps) {
  const enabled = online && !sleeping;
  const [trees, setTrees] = useState<WorktreeStatusView[] | null>(null);
  const [updated, setUpdated] = useState<number | null>(null);
  const [loading, setLoading] = useState(true);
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
  return { trees, updated, loading, error, refresh: () => load(true) };
}

const control = "inline-flex min-h-8 items-center gap-2 rounded-lg border border-border bg-card px-3 text-xs font-medium hover:bg-secondary focus-visible:outline-2 focus-visible:outline-ring disabled:opacity-60";

export function ProjectsPage(props: ProjectsPageProps) {
  const t = messages[props.locale];
  const unavailable = !props.online || props.sleeping;
  const { trees, updated, loading, error, refresh } = useWorktrees(props);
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
    <section className="@container mx-auto w-full max-w-5xl space-y-4 px-4 py-4 text-sm text-foreground [overflow-wrap:anywhere] sm:px-6">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span role="status" className="flex min-w-0 flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
          {updated != null && !loading && <Clock3 size={13} aria-hidden />}
          {loading ? t.loading : updated != null && (
            <>{t.updated} <time dateTime={new Date(updated).toISOString()}>{new Date(updated).toLocaleString(props.locale)}</time></>
          )}
        </span>
        <button type="button" className={control} onClick={refresh} disabled={loading || unavailable}>
          <RefreshCw size={14} aria-hidden className={loading ? "motion-safe:animate-spin" : undefined} />{error ? t.retry : t.refresh}
        </button>
      </div>
      {unavailable && <p role="status">{props.online ? t.asleep : t.offline}</p>}
      {error === "read" && <p role="alert">{t.error}</p>}
      {error === "module" && (
        <div className="space-y-3 rounded-xl border border-border bg-card p-5 text-center">
          <p role="status">{t.moduleRequired}</p>
          <button type="button" className={control} onClick={props.onOpenModules}>{t.installModule}</button>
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
        extensions={props.extensions} stale={staleLabels.length > 0}
        sessionsStale={unavailable || failed.includes("sessions") || failed.includes("peers")} />}
      {trees?.length === 0 && !error && !loading && !unavailable && (
        <div className="rounded-xl border border-dashed border-border px-4 py-10 text-center">
          <span className="mx-auto mb-3 grid size-10 place-items-center rounded-lg bg-secondary text-muted-foreground">
            <FolderGit2 size={19} aria-hidden />
          </span>
          <h2 className="font-semibold">{t.empty}</h2>
          <p className="mt-1 text-xs text-muted-foreground">{t.emptyHint}</p>
        </div>
      )}
    </section>
  );
}
