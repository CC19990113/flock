import { useEffect, useState } from "react";
import { CalendarClock, Clock, ExternalLink, Pencil, Play, Plus, Trash2 } from "lucide-react";
import { Badge, Button, ConfirmDialog, UiSwitch } from "../../components/ui";
import type { ScheduledTask, ScheduleRunRecord, ScheduleRunStatus } from "../../types";
import { ScheduleDialog, type ScheduleDialogProps } from "./ScheduleDialog";
import { useScheduleMessages, withCount } from "./messages";
import { formatDate, formatTarget, formatTrigger } from "./model";
import styles from "./Schedules.module.css";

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

const tones = { succeeded: "success", partial: "warning", failed: "danger", skipped_paused: "neutral" } as const;

function Status({ status }: { status?: ScheduleRunStatus | null }) {
  const { t } = useScheduleMessages();
  return status ? <Badge tone={tones[status]}>{t.status[status]}</Badge> : <Badge>{t.never}</Badge>;
}

function TargetCount({ task }: { task: ScheduledTask }) {
  const { t } = useScheduleMessages();
  return <Badge>{withCount(task.targets.length === 1 ? t.single : t.count, task.targets.length)}</Badge>;
}

function RunHistory({ task, runs, onLoadScheduleRuns, onOpenRoom }:
  Pick<SchedulesPageProps, "onLoadScheduleRuns" | "onOpenRoom"> & { task: ScheduledTask; runs: ScheduleRunRecord[] }) {
  const { t, locale } = useScheduleMessages();
  const [retry, setRetry] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  useEffect(() => {
    const request = new AbortController();
    setLoading(true);
    setError("");
    void onLoadScheduleRuns(task.id, request.signal).catch(reason => {
      if (!request.signal.aborted) setError(reason instanceof Error ? reason.message : String(reason));
    }).finally(() => {
      if (!request.signal.aborted) setLoading(false);
    });
    return () => request.abort();
  }, [task.id, task.run_count, retry, onLoadScheduleRuns]);

  return (
    <section className={styles.card}>
      <div className={styles.between}><h3>{t.history}</h3><Badge>{task.run_count}</Badge></div>
      {error && <div className={styles.error} role="alert">
        {t.historyError} · {error}
        <Button onClick={() => setRetry(n => n + 1)}>{t.retry}</Button>
      </div>}
      {!error && !runs.length && <span className={styles.muted}>{loading ? t.historyLoading : t.historyEmpty}</span>}
      {runs.map(run => {
        const roomId = run.room_id;
        return (
          <article key={run.id} className={styles.run}>
            <div className={styles.between}>
              <div className={styles.row}>
                <strong>{formatDate(run.triggered_at, locale)}</strong>
                <Badge>{run.manual ? t.manual : t.automatic}</Badge>
                <Status status={run.status} />
              </div>
              {roomId && <Button variant="ghost" onClick={() => onOpenRoom(roomId)}>
                <ExternalLink size={14} aria-hidden />{t.openRoom}
              </Button>}
            </div>
            <span className={styles.muted}>{t.dispatched} · {run.dispatched_count} / {run.target_count}</span>
            {run.error && <div className={styles.problem}>{run.error}</div>}
          </article>
        );
      })}
    </section>
  );
}

export function SchedulesPage(props: SchedulesPageProps) {
  const { t, locale } = useScheduleMessages();
  const { schedules, schedulesLoading, schedulesError, selectedScheduleId, scheduleRunsById,
    peers, sessions, rooms, onOpenRoom, onRefresh, onSelectSchedule } = props;
  const [editor, setEditor] = useState<ScheduledTask | "create" | null>(null);
  const [deleting, setDeleting] = useState<ScheduledTask | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const task = schedules.find(item => item.id === selectedScheduleId) ?? schedules[0];
  const roomId = task?.room_mode === "new_room_per_run" ? task.last_room_id : task?.room_id || task?.last_room_id;
  const room = rooms.find(item => item.id === roomId);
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

  const create = <Button variant="primary" onClick={() => setEditor("create")}>
    <Plus aria-hidden size={16} />{t.create}
  </Button>;

  return (
    <div className={styles.page}>
      <header className={styles.between}>
        <h1><Clock aria-hidden size={21} />{t.page}</h1>
        {task && create}
      </header>
      {schedulesError && <div role="alert" className={styles.error}>
        <span>{t.loadError} · {schedulesError}</span>
        <Button busy={schedulesLoading} onClick={() => void onRefresh()}>{t.retry}</Button>
      </div>}
      {error && <div role="alert" className={styles.error}>{error}</div>}
      {!task && !schedulesError && <div className={styles.empty} role="status">
        <CalendarClock size={38} aria-hidden />
        {schedulesLoading ? t.loading : <>
          <h2>{t.empty}</h2>
          <span className={styles.muted}>{t.emptyHint}</span>
          {create}
        </>}
      </div>}
      {task && <div className={styles.layout}>
        <nav className={styles.list} aria-label={t.list}>
          {schedules.map(item => (
            <div key={item.id} className={styles.task} data-selected={item.id === task.id}>
              <div className={styles.taskTitle}>
                <button type="button" aria-current={item.id === task.id || undefined}
                  onClick={() => onSelectSchedule(item.id)}>{item.name}</button>
                <UiSwitch size="sm" checked={item.enabled} disabled={busy} ariaLabel={t.enabled + " · " + item.name}
                  onCheckedChange={enabled => void perform(() => props.onToggleScheduleEnabled(item.id, enabled))} />
              </div>
              <span>{formatTrigger(item.trigger, locale)}</span>
              <div className={styles.row}>
                <TargetCount task={item} />
                <Status status={item.last_run_status} />
              </div>
              <span className={styles.muted}>{t.next} · {formatDate(item.next_run_at, locale)}</span>
            </div>
          ))}
        </nav>
        <div className={styles.detail} key={task.id}>
          <section className={styles.card}>
            <div className={styles.between}>
              <h2>{task.name}</h2>
              <div className={styles.row}>
                <Button variant="primary" disabled={busy} onClick={() => void perform(() => props.onRunScheduleNow(task.id))}>
                  <Play aria-hidden size={14} />{t.runNow}
                </Button>
                <Button disabled={busy} onClick={() => setEditor(task)}><Pencil aria-hidden size={14} />{t.edit}</Button>
                <Button disabled={busy} onClick={() => setDeleting(task)}><Trash2 aria-hidden size={14} />{t.remove}</Button>
              </div>
            </div>
            <div className={styles.metrics}>
              <div><span>{t.trigger}</span><strong>{formatTrigger(task.trigger, locale)}</strong>
                {task.trigger.kind === "cron" && <code className={styles.mono}>{task.trigger.expr}</code>}
              </div>
              <div><span>{t.next}</span><strong>{formatDate(task.next_run_at, locale)}</strong></div>
              <div><span>{t.last}</span><strong>{formatDate(task.last_run_at, locale)}</strong>
                <Status status={task.last_run_status} />
              </div>
            </div>
            {task.last_error && <div className={styles.error}>{task.last_error}</div>}
            <h3>{t.prompt}</h3>
            <div className={styles.prompt}>{task.prompt}</div>
          </section>
          <section className={styles.card}>
            <div className={styles.row}><h3>{t.targets}</h3><TargetCount task={task} /></div>
            <div className={styles.row}>
              {task.targets.map((target, index) =>
                <span className={styles.chip} key={index}>{formatTarget(target, peers, sessions, locale)}</span>)}
            </div>
            <div className={styles.between}>
              <span className={styles.muted}>
                {task.room_mode === "new_room_per_run" ? t.perRun : t.reuse}
                {room && " · " + room.title}
                {task.default_cwd && <span className={styles.mono}> · {task.default_cwd}</span>}
              </span>
              {roomId && <Button onClick={() => onOpenRoom(roomId)}><ExternalLink aria-hidden size={14} />{t.openRoom}</Button>}
            </div>
          </section>
          <RunHistory task={task} runs={scheduleRunsById[task.id] ?? []}
            onLoadScheduleRuns={props.onLoadScheduleRuns} onOpenRoom={onOpenRoom} />
        </div>
      </div>}
      {editor && <ScheduleDialog task={editor === "create" ? undefined : editor} peers={peers} sessions={sessions}
        rooms={rooms} onClose={() => setEditor(null)} onCreateSchedule={props.onCreateSchedule}
        onUpdateSchedule={props.onUpdateSchedule} />}
      {deleting && <ConfirmDialog open destructive onOpenChange={open => { if (!open) setDeleting(null); }}
        title={t.confirmTitle} description={t.confirmText.replace("{name}", () => deleting.name)}
        confirmLabel={t.remove} cancelLabel={t.cancel}
        onConfirm={async () => {
          await props.onDeleteSchedule(deleting.id);
          setDeleting(null);
        }} />}
    </div>
  );
}
