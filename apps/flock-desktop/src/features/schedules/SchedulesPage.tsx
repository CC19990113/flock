import { useEffect, useState } from "react";
import { CalendarClock, Clock, ExternalLink, Pencil, Play, Plus, Trash2 } from "lucide-react";
import { cn } from "@/lib/utils";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ConfirmDialog, UiSwitch } from "../../components/ui";
import type { ScheduledTask, ScheduleRunRecord, ScheduleRunStatus } from "../../types";
import { ScheduleDialog, type ScheduleDialogProps } from "./ScheduleDialog";
import { useScheduleMessages, withCount } from "./messages";
import { formatDate, formatTarget, formatTrigger } from "./model";

export interface SchedulesPageProps extends Omit<ScheduleDialogProps, "task" | "onClose"> {
  schedules: ScheduledTask[];
  schedulesLoading: boolean;
  schedulesError: string | null;
  selectedScheduleId: string;
  scheduleRunsById: Record<string, ScheduleRunRecord[]>;
  onSelectSchedule: (id: string) => void;
  onRefresh: () => Promise<void>;
  onToggleScheduleEnabled: (id: string, enabled: boolean) => Promise<void>;
  onRunScheduleNow: (id: string) => Promise<void>;
  onDeleteSchedule: (id: string) => Promise<void>;
  onLoadScheduleRuns: (id: string, signal?: AbortSignal) => Promise<void>;
  onOpenRoom: (id: string) => void;
}

const STATUS_BADGE_CLASS: Record<ScheduleRunStatus, string> = {
  succeeded:
    "border-emerald-500/25 bg-emerald-500/12 text-emerald-700 dark:border-emerald-400/30 dark:bg-emerald-400/15 dark:text-emerald-300",
  partial:
    "border-amber-500/25 bg-amber-500/12 text-amber-700 dark:border-amber-400/30 dark:bg-amber-400/15 dark:text-amber-300",
  failed:
    "border-destructive/30 bg-destructive/12 text-destructive dark:bg-destructive/18 dark:text-red-300",
  skipped_paused: "border-border bg-secondary text-muted-foreground",
};

function Status({ status }: { status?: ScheduleRunStatus | null }) {
  const { t } = useScheduleMessages();
  if (!status) {
    return (
      <Badge variant="secondary" className="h-5 px-2 text-[11px] font-medium">
        {t.never}
      </Badge>
    );
  }
  return (
    <Badge
      variant="outline"
      className={cn("h-5 px-2 text-[11px] font-medium", STATUS_BADGE_CLASS[status])}
    >
      {t.status[status]}
    </Badge>
  );
}

function TargetCount({ task }: { task: ScheduledTask }) {
  const { t } = useScheduleMessages();
  return (
    <Badge variant="secondary" className="h-5 px-2 text-[11px] font-medium">
      {withCount(task.targets.length === 1 ? t.single : t.count, task.targets.length)}
    </Badge>
  );
}

function RunHistory({
  task,
  runs,
  onLoadScheduleRuns,
  onOpenRoom,
}: Pick<SchedulesPageProps, "onLoadScheduleRuns" | "onOpenRoom"> & {
  task: ScheduledTask;
  runs: ScheduleRunRecord[];
}) {
  const { t, locale } = useScheduleMessages();
  const [retry, setRetry] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");

  useEffect(() => {
    const request = new AbortController();
    setLoading(true);
    setError("");
    void onLoadScheduleRuns(task.id, request.signal)
      .catch((reason) => {
        if (!request.signal.aborted) {
          setError(reason instanceof Error ? reason.message : String(reason));
        }
      })
      .finally(() => {
        if (!request.signal.aborted) setLoading(false);
      });
    return () => request.abort();
  }, [task.id, task.run_count, retry, onLoadScheduleRuns]);

  return (
    <section className="flex flex-col gap-3 rounded-xl border border-border bg-card p-4 shadow-xs">
      <div className="flex items-center justify-between gap-3">
        <h3 className="m-0 text-sm font-semibold tracking-tight text-foreground">{t.history}</h3>
        <Badge variant="secondary" className="h-5 px-2 font-mono text-[11px]">
          {task.run_count}
        </Badge>
      </div>

      {error && (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
        >
          <span className="min-w-0 flex-1 break-words">
            {t.historyError} · {error}
          </span>
          <Button variant="outline" size="sm" onClick={() => setRetry((n) => n + 1)}>
            {t.retry}
          </Button>
        </div>
      )}

      {!error && !runs.length && (
        <span className="py-3 text-xs text-muted-foreground">
          {loading ? t.historyLoading : t.historyEmpty}
        </span>
      )}

      {runs.length > 0 && (
        <div className="divide-y divide-border/70">
          {runs.map((run) => {
            const roomId = run.room_id;
            return (
              <article key={run.id} className="flex flex-col gap-1.5 py-3 first:pt-1 last:pb-1">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <strong className="text-xs font-semibold text-foreground">
                      {formatDate(run.triggered_at, locale)}
                    </strong>
                    <Badge variant="secondary" className="h-5 px-2 text-[11px]">
                      {run.manual ? t.manual : t.automatic}
                    </Badge>
                    <Status status={run.status} />
                  </div>
                  {roomId && (
                    <Button
                      variant="ghost"
                      size="sm"
                      className="h-7 gap-1.5 px-2 text-xs"
                      onClick={() => onOpenRoom(roomId)}
                    >
                      <ExternalLink className="size-3.5" aria-hidden="true" />
                      {t.openRoom}
                    </Button>
                  )}
                </div>
                <span className="text-xs text-muted-foreground">
                  {t.dispatched} · {run.dispatched_count} / {run.target_count}
                </span>
                {run.error && (
                  <div className="rounded-lg bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive break-words dark:bg-destructive/18 dark:text-red-200">
                    {run.error}
                  </div>
                )}
              </article>
            );
          })}
        </div>
      )}
    </section>
  );
}

export function SchedulesPage(props: SchedulesPageProps) {
  const { t, locale } = useScheduleMessages();
  const {
    schedules,
    schedulesLoading,
    schedulesError,
    selectedScheduleId,
    scheduleRunsById,
    peers,
    sessions,
    rooms,
    onOpenRoom,
    onRefresh,
    onSelectSchedule,
  } = props;
  const [editor, setEditor] = useState<ScheduledTask | "create" | null>(null);
  const [deleting, setDeleting] = useState<ScheduledTask | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const task = schedules.find((item) => item.id === selectedScheduleId) ?? schedules[0];
  const roomId =
    task?.room_mode === "new_room_per_run"
      ? task.last_room_id
      : task?.room_id || task?.last_room_id;
  const room = rooms.find((item) => item.id === roomId);

  useEffect(() => {
    if (task && !selectedScheduleId) onSelectSchedule(task.id);
  }, [task?.id, selectedScheduleId, onSelectSchedule]);

  async function perform(action: () => Promise<void>) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (reason) {
      setError(reason instanceof Error ? reason.message : String(reason));
    } finally {
      setBusy(false);
    }
  }

  const createButton = (
    <Button size="sm" onClick={() => setEditor("create")}>
      <Plus className="size-3.5" aria-hidden="true" />
      {t.create}
    </Button>
  );

  return (
    <div className="flock-glow-bg flex h-full min-h-0 flex-1 flex-col gap-4 overflow-y-auto bg-background p-5 sm:p-6">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="m-0 flex items-center gap-2 text-lg font-semibold tracking-tight text-foreground">
          <Clock className="size-5 text-primary" aria-hidden="true" />
          <span>{t.page}</span>
        </h1>
        {task && createButton}
      </header>

      {schedulesError && (
        <div
          role="alert"
          className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-destructive/30 bg-destructive/10 px-4 py-2.5 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
        >
          <span className="min-w-0 flex-1 break-words">
            {t.loadError} · {schedulesError}
          </span>
          <Button
            variant="outline"
            size="sm"
            disabled={schedulesLoading}
            onClick={() => void onRefresh()}
          >
            {t.retry}
          </Button>
        </div>
      )}

      {error && (
        <div
          role="alert"
          className="rounded-xl border border-destructive/30 bg-destructive/10 px-4 py-2.5 text-xs text-destructive break-words dark:bg-destructive/18 dark:text-red-200"
        >
          {error}
        </div>
      )}

      {!task && !schedulesError && (
        <div
          role="status"
          className="flex flex-1 flex-col items-center justify-center gap-3 rounded-xl border border-dashed border-border bg-card/60 px-6 py-16 text-center"
        >
          <span className="inline-flex size-12 items-center justify-center rounded-2xl bg-primary/10 text-primary dark:bg-primary/18 dark:text-indigo-300">
            <CalendarClock className="size-6" aria-hidden="true" />
          </span>
          {schedulesLoading ? (
            <span className="text-sm text-muted-foreground">{t.loading}</span>
          ) : (
            <>
              <h2 className="m-0 text-base font-semibold text-foreground">{t.empty}</h2>
              <span className="max-w-md text-xs leading-relaxed text-muted-foreground">
                {t.emptyHint}
              </span>
              <div className="pt-1">{createButton}</div>
            </>
          )}
        </div>
      )}

      {task && (
        <div className="grid min-h-0 flex-1 grid-cols-1 gap-4 lg:grid-cols-[minmax(260px,310px)_minmax(0,1fr)]">
          <nav
            aria-label={t.list}
            className="flex flex-col gap-2 overflow-y-auto pr-0.5"
          >
            {schedules.map((item) => {
              const selected = item.id === task.id;
              return (
                <div
                  key={item.id}
                  data-selected={selected}
                  className={cn(
                    "flex flex-col gap-2 rounded-xl border p-3.5 transition-colors",
                    selected
                      ? "border-primary/40 bg-primary/8 shadow-xs dark:bg-primary/14"
                      : "border-border bg-card hover:bg-secondary/50"
                  )}
                >
                  <div className="flex items-start justify-between gap-2">
                    <button
                      type="button"
                      aria-current={selected || undefined}
                      onClick={() => onSelectSchedule(item.id)}
                      className="min-w-0 flex-1 cursor-pointer truncate border-0 bg-transparent p-0 text-left text-sm font-semibold text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    >
                      {item.name}
                    </button>
                    <UiSwitch
                      size="sm"
                      checked={item.enabled}
                      disabled={busy}
                      ariaLabel={t.enabled + " · " + item.name}
                      onCheckedChange={(enabled) =>
                        void perform(() => props.onToggleScheduleEnabled(item.id, enabled))
                      }
                    />
                  </div>
                  <span className="text-xs text-muted-foreground">
                    {formatTrigger(item.trigger, locale)}
                  </span>
                  <div className="flex flex-wrap items-center gap-1.5">
                    <TargetCount task={item} />
                    <Status status={item.last_run_status} />
                  </div>
                  <span className="text-[11px] text-muted-foreground">
                    {t.next} · {formatDate(item.next_run_at, locale)}
                  </span>
                </div>
              );
            })}
          </nav>

          <div key={task.id} className="flex min-w-0 flex-col gap-4 overflow-y-auto pr-0.5">
            <section className="flex flex-col gap-4 rounded-xl border border-border bg-card p-4 shadow-xs">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <h2 className="m-0 min-w-0 text-base font-semibold tracking-tight text-foreground break-words">
                  {task.name}
                </h2>
                <div className="flex flex-wrap items-center gap-2">
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() => void perform(() => props.onRunScheduleNow(task.id))}
                  >
                    <Play className="size-3.5" aria-hidden="true" />
                    {t.runNow}
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={busy}
                    onClick={() => setEditor(task)}
                  >
                    <Pencil className="size-3.5" aria-hidden="true" />
                    {t.edit}
                  </Button>
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={busy}
                    className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                    onClick={() => setDeleting(task)}
                  >
                    <Trash2 className="size-3.5" aria-hidden="true" />
                    {t.remove}
                  </Button>
                </div>
              </div>

              <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                <div className="flex flex-col gap-1 rounded-lg bg-secondary/55 px-3 py-2.5">
                  <span className="text-[11px] font-medium text-muted-foreground">
                    {t.trigger}
                  </span>
                  <strong className="text-xs font-semibold text-foreground">
                    {formatTrigger(task.trigger, locale)}
                  </strong>
                  {task.trigger.kind === "cron" && (
                    <code className="font-mono text-[11px] text-muted-foreground">
                      {task.trigger.expr}
                    </code>
                  )}
                </div>
                <div className="flex flex-col gap-1 rounded-lg bg-secondary/55 px-3 py-2.5">
                  <span className="text-[11px] font-medium text-muted-foreground">{t.next}</span>
                  <strong className="text-xs font-semibold text-foreground">
                    {formatDate(task.next_run_at, locale)}
                  </strong>
                </div>
                <div className="flex flex-col gap-1 rounded-lg bg-secondary/55 px-3 py-2.5">
                  <span className="text-[11px] font-medium text-muted-foreground">{t.last}</span>
                  <div className="flex flex-wrap items-center gap-1.5">
                    <strong className="text-xs font-semibold text-foreground">
                      {formatDate(task.last_run_at, locale)}
                    </strong>
                    <Status status={task.last_run_status} />
                  </div>
                </div>
              </div>

              {task.last_error && (
                <div className="rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive break-words dark:bg-destructive/18 dark:text-red-200">
                  {task.last_error}
                </div>
              )}

              <div className="space-y-1.5">
                <h3 className="m-0 text-xs font-semibold text-muted-foreground">{t.prompt}</h3>
                <div className="whitespace-pre-wrap break-words rounded-lg bg-secondary/45 px-3.5 py-2.5 text-sm leading-relaxed text-foreground">
                  {task.prompt}
                </div>
              </div>
            </section>

            <section className="flex flex-col gap-3 rounded-xl border border-border bg-card p-4 shadow-xs">
              <div className="flex flex-wrap items-center gap-2">
                <h3 className="m-0 text-sm font-semibold tracking-tight text-foreground">
                  {t.targets}
                </h3>
                <TargetCount task={task} />
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {task.targets.map((target, index) => (
                  <span
                    key={index}
                    className="inline-flex items-center rounded-md bg-secondary px-2.5 py-1 text-xs font-medium text-secondary-foreground"
                  >
                    {formatTarget(target, peers, sessions, locale)}
                  </span>
                ))}
              </div>

              <div className="flex flex-wrap items-center justify-between gap-3 border-t border-border/60 pt-3">
                <span className="min-w-0 text-xs text-muted-foreground break-words">
                  {task.room_mode === "new_room_per_run" ? t.perRun : t.reuse}
                  {room && " · " + room.title}
                  {task.default_cwd && (
                    <span className="font-mono"> · {task.default_cwd}</span>
                  )}
                </span>
                {roomId && (
                  <Button variant="outline" size="sm" onClick={() => onOpenRoom(roomId)}>
                    <ExternalLink className="size-3.5" aria-hidden="true" />
                    {t.openRoom}
                  </Button>
                )}
              </div>
            </section>

            <RunHistory
              task={task}
              runs={scheduleRunsById[task.id] ?? []}
              onLoadScheduleRuns={props.onLoadScheduleRuns}
              onOpenRoom={onOpenRoom}
            />
          </div>
        </div>
      )}

      {editor && (
        <ScheduleDialog
          task={editor === "create" ? undefined : editor}
          peers={peers}
          sessions={sessions}
          rooms={rooms}
          onClose={() => setEditor(null)}
          onCreateSchedule={props.onCreateSchedule}
          onUpdateSchedule={props.onUpdateSchedule}
        />
      )}

      {deleting && (
        <ConfirmDialog
          open
          destructive
          onOpenChange={(open) => {
            if (!open) setDeleting(null);
          }}
          title={t.confirmTitle}
          description={t.confirmText.replace("{name}", () => deleting.name)}
          confirmLabel={t.remove}
          cancelLabel={t.cancel}
          onConfirm={async () => {
            await props.onDeleteSchedule(deleting.id);
            setDeleting(null);
          }}
        />
      )}
    </div>
  );
}
