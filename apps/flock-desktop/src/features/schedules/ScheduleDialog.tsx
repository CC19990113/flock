import { useId, useMemo, useState, type FormEvent } from "react";
import { Plus, X } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Field, ModalDialog, Segmented, UiSwitch } from "../../components/ui";
import type {
  CreateScheduleRequest,
  Room,
  ScheduledTask,
  ScheduleRoomMode,
  SessionRef,
  TargetRoute,
  UpdateScheduleRequest,
} from "../../types";
import { cronPresets, formatCron, nextRunPreview } from "./cron";
import { useScheduleMessages, withCount } from "./messages";
import {
  addTarget,
  createDraft,
  draftTrigger,
  filterSessions,
  formatDate,
  removeTarget,
  sessionLabel,
  toCreateRequest,
  toUpdateRequest,
  updateTarget,
  validateDraft,
  validateTrigger,
  type ScheduleDraft,
  type SchedulePeer,
  type TargetRow,
} from "./model";

export interface ScheduleDialogProps {
  task?: ScheduledTask;
  prefill?: ScheduleDialogPrefill;
  peers: SchedulePeer[];
  sessions: SessionRef[];
  rooms: Room[];
  onCreateSchedule: (body: CreateScheduleRequest) => Promise<void | ScheduledTask>;
  onUpdateSchedule: (id: string, body: UpdateScheduleRequest) => Promise<void>;
  onClose: () => void;
}

export interface ScheduleDialogPrefill {
  room_mode?: ScheduleRoomMode;
  room_id?: string | null;
  default_cwd?: string | null;
  targets?: TargetRoute[];
  name?: string;
  prompt?: string;
  enabled?: boolean;
}

const zones = ["local", "UTC", "+08:00", "-05:00"];

const CONTROL_CLS =
  "h-9 w-full min-w-0 rounded-lg border border-input bg-background px-3 text-xs text-foreground shadow-xs transition-colors outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/30 disabled:cursor-not-allowed disabled:opacity-50";

const TEXTAREA_CLS =
  "w-full min-w-0 resize-y rounded-lg border border-input bg-background px-3 py-2 text-xs leading-relaxed text-foreground shadow-xs transition-colors outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/30 disabled:cursor-not-allowed disabled:opacity-50";

function TriggerFields({
  draft,
  change,
}: {
  draft: ScheduleDraft;
  change: (patch: Partial<ScheduleDraft>) => void;
}) {
  const { t, locale } = useScheduleMessages();
  const id = useId();
  const [customZone, setCustomZone] = useState(!zones.includes(draft.timezone));
  const now = Date.now();
  const error = validateTrigger(draft, now);
  const preview = error ? null : nextRunPreview(draftTrigger(draft), now);

  return (
    <section className="flex flex-col gap-3 rounded-xl border border-border/80 bg-secondary/30 p-3.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <strong className="text-xs font-semibold text-foreground">{t.trigger}</strong>
        <Segmented<ScheduleDraft["kind"]>
          aria-label={t.trigger}
          value={draft.kind}
          onValueChange={(kind) => change({ kind })}
          items={[
            { value: "cron", label: t.cron },
            { value: "interval", label: t.interval },
            { value: "once", label: t.once },
          ]}
        />
      </div>

      {draft.kind === "cron" && (
        <>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <Field htmlFor={id + "preset"} label={t.preset}>
              <select
                className={CONTROL_CLS}
                value={cronPresets.find((expr) => expr === draft.expr) ?? ""}
                onChange={(e) => change({ expr: e.target.value })}
              >
                {cronPresets.map((expr) => (
                  <option key={expr} value={expr}>
                    {formatCron(expr, locale)}
                  </option>
                ))}
                <option value="">{t.custom}</option>
              </select>
            </Field>
            <Field htmlFor={id + "zone"} label={t.timezone}>
              <select
                className={CONTROL_CLS}
                value={customZone ? "" : draft.timezone}
                onChange={(e) => {
                  setCustomZone(!e.target.value);
                  change({ timezone: e.target.value });
                }}
              >
                {zones.map((zone) => (
                  <option key={zone} value={zone}>
                    {zone === "local" ? t.local : zone}
                  </option>
                ))}
                <option value="">{t.custom}</option>
              </select>
            </Field>
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <Field
              htmlFor={id + "expr"}
              label={t.expression}
              hint={t.cronHint}
              error={error === "invalidCron" && t.invalidCron}
            >
              <input
                className={CONTROL_CLS + " font-mono"}
                value={draft.expr}
                spellCheck={false}
                onChange={(e) => change({ expr: e.target.value })}
              />
            </Field>
            {customZone && (
              <Field
                htmlFor={id + "offset"}
                label={t.offset}
                error={error === "invalidTimezone" && t.invalidTimezone}
              >
                <input
                  className={CONTROL_CLS + " font-mono"}
                  value={draft.timezone}
                  onChange={(e) => change({ timezone: e.target.value })}
                />
              </Field>
            )}
          </div>
        </>
      )}

      {draft.kind === "interval" && (
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <Field
            htmlFor={id + "every"}
            label={t.every}
            error={error && t[error]}
          >
            <input
              className={CONTROL_CLS}
              type="number"
              min={draft.unit === "seconds" ? 10 : 1}
              step={1}
              value={draft.value}
              onChange={(e) => change({ value: e.target.value })}
            />
          </Field>
          <Field htmlFor={id + "unit"} label={t.unit}>
            <select
              className={CONTROL_CLS}
              value={draft.unit}
              onChange={(e) => change({ unit: e.target.value as ScheduleDraft["unit"] })}
            >
              {Object.entries(t.unitLabels).map(([unit, label]) => (
                <option key={unit} value={unit}>
                  {label}
                </option>
              ))}
            </select>
          </Field>
        </div>
      )}

      {draft.kind === "once" && (
        <Field htmlFor={id + "once"} label={t.runAt} error={error && t[error]}>
          <input
            className={CONTROL_CLS}
            type="datetime-local"
            step="any"
            value={draft.once}
            onChange={(e) => change({ once: e.target.value })}
          />
        </Field>
      )}

      {!error && (
        <div className="text-[11px] text-muted-foreground" aria-live="polite">
          {preview == null ? t.noPreview : <>{t.preview} · {formatDate(preview, locale)}</>}
        </div>
      )}
    </section>
  );
}

function TargetFields({
  row,
  number,
  peers,
  sessions,
  workspaces,
  change,
  remove,
  submitted,
}: {
  row: TargetRow;
  number: number;
  peers: SchedulePeer[];
  sessions: SessionRef[];
  workspaces: string;
  change: (patch: Partial<TargetRoute>) => void;
  remove?: () => void;
  submitted: boolean;
}) {
  const { t } = useScheduleMessages();
  const id = useId();
  const [query, setQuery] = useState("");
  const strategy = row.session_strategy;
  const matches = useMemo(
    () => (strategy.kind === "existing" ? filterSessions(sessions, row.peer_id, query) : []),
    [strategy.kind, sessions, row.peer_id, query]
  );
  const peer = row.peer_id === "human" ? "" : row.peer_id;

  return (
    <div
      role="group"
      aria-label={withCount(t.target, number)}
      className="flex flex-col gap-2.5 rounded-lg border border-border/70 bg-card p-3"
    >
      <div className="flex items-center justify-between gap-2">
        <Badge variant="secondary" className="h-5 px-2 text-[11px]">
          {withCount(t.target, number)}
        </Badge>
        {remove && (
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={withCount(t.removeTarget, number)}
            onClick={remove}
          >
            <X className="size-3.5" aria-hidden="true" />
          </Button>
        )}
      </div>

      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Field
          htmlFor={id + "peer"}
          label={t.peer}
          error={submitted && !peer && t.missingPeer}
        >
          <select
            className={CONTROL_CLS}
            value={peer}
            onChange={(e) => {
              setQuery("");
              change({ peer_id: e.target.value });
            }}
          >
            <option value="" disabled>
              {t.choosePeer}
            </option>
            {peer && !peers.some((item) => item.id === peer) && (
              <option value={peer}>{peer}</option>
            )}
            {peers.map((item) => (
              <option key={item.id} value={item.id}>
                {item.display_name || item.id}
              </option>
            ))}
          </select>
        </Field>
        <Field htmlFor={id + "strategy"} label={t.strategy}>
          <select
            className={CONTROL_CLS}
            value={strategy.kind}
            onChange={(e) => {
              setQuery("");
              const kind = e.target.value;
              change({
                session_strategy:
                  kind === "existing"
                    ? { kind, session_id: "" }
                    : kind === "new"
                      ? { kind }
                      : { kind: "auto" },
              });
            }}
          >
            <option value="auto">{t.auto}</option>
            <option value="new">{t.new}</option>
            <option value="existing">{t.existing}</option>
          </select>
        </Field>
      </div>

      {strategy.kind === "new" && (
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <Field htmlFor={id + "title"} label={t.title}>
            <input
              className={CONTROL_CLS}
              value={strategy.title ?? ""}
              onChange={(e) =>
                change({ session_strategy: { ...strategy, title: e.target.value } })
              }
            />
          </Field>
          <Field htmlFor={id + "cwd"} label={t.workspace}>
            <input
              className={CONTROL_CLS + " font-mono"}
              list={workspaces}
              value={strategy.cwd ?? ""}
              onChange={(e) =>
                change({ session_strategy: { ...strategy, cwd: e.target.value } })
              }
            />
          </Field>
        </div>
      )}

      {strategy.kind === "existing" && (
        <>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <Field htmlFor={id + "search"} label={t.search}>
              <input
                className={CONTROL_CLS}
                type="search"
                placeholder={t.searchHint}
                disabled={!peer}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </Field>
            <Field htmlFor={id + "matches"} label={t.matches}>
              <select
                className={CONTROL_CLS}
                disabled={!matches.length}
                value={
                  matches.some((s) => s.session_id === strategy.session_id)
                    ? strategy.session_id
                    : ""
                }
                onChange={(e) =>
                  change({ session_strategy: { ...strategy, session_id: e.target.value } })
                }
              >
                <option value="">{matches.length ? t.chooseSession : t.noMatches}</option>
                {matches.map((session) => (
                  <option key={session.session_id} value={session.session_id}>
                    {session.run_state === "offline" ? t.offline : t.live} ·{" "}
                    {sessionLabel(session.session_id, session)}
                  </option>
                ))}
              </select>
            </Field>
          </div>
          <Field
            htmlFor={id + "session"}
            label={t.sessionId}
            hint={t.sessionHint}
            error={submitted && !strategy.session_id.trim() && t.missingSession}
          >
            <input
              className={CONTROL_CLS + " font-mono"}
              value={strategy.session_id}
              onChange={(e) =>
                change({ session_strategy: { ...strategy, session_id: e.target.value } })
              }
            />
          </Field>
          <div className="flex items-center gap-2">
            <UiSwitch
              id={id + "fallback"}
              checked={strategy.fallback_to_new ?? false}
              onCheckedChange={(fallback_to_new) =>
                change({ session_strategy: { ...strategy, fallback_to_new } })
              }
            />
            <label htmlFor={id + "fallback"} className="cursor-pointer text-xs text-foreground">
              {t.fallback}
            </label>
          </div>
        </>
      )}
    </div>
  );
}

function createPrefilledDraft(
  task: ScheduledTask | undefined,
  prefill: ScheduleDialogPrefill | undefined
) {
  const draft = createDraft(task);
  if (task || !prefill) return draft;
  const targets = prefill.targets?.length
    ? prefill.targets.map((target, key) => ({ ...target, key }))
    : draft.targets;
  return {
    ...draft,
    ...(prefill.name !== undefined ? { name: prefill.name } : {}),
    ...(prefill.prompt !== undefined ? { prompt: prefill.prompt } : {}),
    ...(prefill.enabled !== undefined ? { enabled: prefill.enabled } : {}),
    ...(prefill.room_mode !== undefined ? { roomMode: prefill.room_mode } : {}),
    ...(prefill.room_id !== undefined ? { roomId: prefill.room_id ?? "" } : {}),
    ...(prefill.default_cwd !== undefined ? { defaultCwd: prefill.default_cwd ?? "" } : {}),
    targets,
    nextKey: targets.length,
  };
}

export function ScheduleDialog({
  task,
  prefill,
  peers,
  sessions,
  rooms,
  onCreateSchedule,
  onUpdateSchedule,
  onClose,
}: ScheduleDialogProps) {
  const { t } = useScheduleMessages();
  const id = useId();
  const [draft, setDraft] = useState(() => createPrefilledDraft(task, prefill));
  const [submitted, setSubmitted] = useState(false);
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState("");
  const tools = peers.filter((peer) => peer.id !== "human");
  const workspaces = useMemo(
    () =>
      Array.from(
        new Set(
          [
            ...sessions.map((session) => session.workspace_path),
            ...rooms.map((room) => room.default_cwd),
          ].filter((path): path is string => !!path)
        )
      ).sort(),
    [sessions, rooms]
  );
  const count = draft.targets.length;
  const error = submitted && validateDraft(draft, Date.now());
  const change = (patch: Partial<ScheduleDraft>) => setDraft((prev) => ({ ...prev, ...patch }));

  async function save(event: FormEvent) {
    event.preventDefault();
    setSubmitted(true);
    setFailure("");
    if (saving || validateDraft(draft, Date.now())) return;
    setSaving(true);
    try {
      if (task) {
        const patch = toUpdateRequest(draft, task);
        if (Object.keys(patch).length) await onUpdateSchedule(task.id, patch);
      } else {
        await onCreateSchedule(toCreateRequest(draft));
      }
      onClose();
    } catch (reason) {
      setFailure(reason instanceof Error ? reason.message : String(reason));
      setSaving(false);
    }
  }

  return (
    <ModalDialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
      busy={saving}
      title={task ? t.editTitle : t.create}
      panelClassName="!w-[min(680px,calc(100vw-32px))] !rounded-xl !border !border-border !bg-card !text-card-foreground !shadow-xl"
      footer={
        <div className="flex w-full flex-wrap items-center justify-end gap-2">
          {(error || failure) && (
            <span
              role="alert"
              className="mr-auto min-w-0 text-xs font-medium text-destructive break-words"
            >
              {error ? t[error] : failure}
            </span>
          )}
          <Button type="button" variant="outline" size="sm" disabled={saving} onClick={onClose}>
            {t.cancel}
          </Button>
          <Button type="submit" form={id} size="sm" disabled={saving}>
            {task ? t.save : t.createTask}
          </Button>
        </div>
      }
    >
      <form id={id} onSubmit={save} noValidate>
        <fieldset className="m-0 flex min-w-0 flex-col gap-4 border-0 p-0" disabled={saving}>
          <div className="grid grid-cols-1 items-end gap-3 sm:grid-cols-[minmax(0,1fr)_auto]">
            <Field
              htmlFor={id + "name"}
              label={t.name}
              error={submitted && !draft.name.trim() && t.missingName}
            >
              <input
                className={CONTROL_CLS}
                value={draft.name}
                required
                onChange={(e) => change({ name: e.target.value })}
              />
            </Field>
            <div className="flex h-9 items-center gap-2">
              <label htmlFor={id + "enabled"} className="cursor-pointer text-xs text-foreground">
                {t.enabled}
              </label>
              <UiSwitch
                id={id + "enabled"}
                checked={draft.enabled}
                onCheckedChange={(enabled) => change({ enabled })}
              />
            </div>
          </div>

          <Field
            htmlFor={id + "prompt"}
            label={t.prompt}
            error={submitted && !draft.prompt.trim() && t.missingPrompt}
          >
            <textarea
              className={TEXTAREA_CLS}
              rows={4}
              value={draft.prompt}
              required
              onChange={(e) => change({ prompt: e.target.value })}
            />
          </Field>

          <TriggerFields draft={draft} change={change} />

          <section className="flex flex-col gap-3 rounded-xl border border-border/80 bg-secondary/30 p-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <strong className="text-xs font-semibold text-foreground">{t.targets}</strong>
              <span aria-live="polite" className="text-[11px] text-muted-foreground">
                {withCount(count === 1 ? t.singleSummary : t.summary, count)}
              </span>
            </div>
            <datalist id={id + "paths"}>
              {workspaces.map((path) => (
                <option key={path} value={path} />
              ))}
            </datalist>
            {draft.targets.map((row, index) => (
              <TargetFields
                key={row.key}
                row={row}
                number={index + 1}
                peers={tools}
                sessions={sessions}
                submitted={submitted}
                workspaces={id + "paths"}
                change={(patch) => setDraft((prev) => updateTarget(prev, row.key, patch))}
                remove={
                  count > 1
                    ? () => setDraft((prev) => removeTarget(prev, row.key))
                    : undefined
                }
              />
            ))}
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="w-fit"
              onClick={() => setDraft((prev) => addTarget(prev))}
            >
              <Plus className="size-3.5" aria-hidden="true" />
              {t.addTarget}
            </Button>
          </section>

          <section className="flex flex-col gap-3 rounded-xl border border-border/80 bg-secondary/30 p-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <strong className="text-xs font-semibold text-foreground">{t.roomMode}</strong>
              <Segmented<ScheduleDraft["roomMode"]>
                aria-label={t.roomMode}
                value={draft.roomMode}
                onValueChange={(roomMode) => change({ roomMode })}
                items={[
                  { value: "reuse_bound_room", label: t.reuse },
                  { value: "new_room_per_run", label: t.perRun },
                ]}
              />
            </div>
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              {draft.roomMode === "reuse_bound_room" && (
                <Field htmlFor={id + "room"} label={t.room}>
                  <select
                    className={CONTROL_CLS}
                    value={draft.roomId}
                    onChange={(e) => change({ roomId: e.target.value })}
                  >
                    <option value="">{t.bindOnRun}</option>
                    {draft.roomId && !rooms.some((room) => room.id === draft.roomId) && (
                      <option value={draft.roomId}>{draft.roomId}</option>
                    )}
                    {rooms
                      .filter((room) => !room.archived || room.id === draft.roomId)
                      .map((room) => (
                        <option key={room.id} value={room.id}>
                          {room.title || room.id}
                        </option>
                      ))}
                  </select>
                </Field>
              )}
              <Field htmlFor={id + "defaultCwd"} label={t.defaultCwd}>
                <input
                  className={CONTROL_CLS + " font-mono"}
                  value={draft.defaultCwd}
                  list={id + "paths"}
                  onChange={(e) => change({ defaultCwd: e.target.value })}
                />
              </Field>
            </div>
          </section>
        </fieldset>
      </form>
    </ModalDialog>
  );
}
