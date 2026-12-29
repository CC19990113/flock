import { useId, useMemo, useState, type FormEvent } from "react";
import { Plus, X } from "lucide-react";
import { Badge, Button, Field, ModalDialog, Segmented, UiSwitch } from "../../components/ui";
import type {
  CreateScheduleRequest, Room, ScheduledTask, ScheduleRoomMode, SessionRef, TargetRoute, UpdateScheduleRequest,
} from "../../types";
import { cronPresets, formatCron, nextRunPreview } from "./cron";
import { useScheduleMessages, withCount } from "./messages";
import {
  addTarget, createDraft, draftTrigger, filterSessions, formatDate, removeTarget, sessionLabel,
  toCreateRequest, toUpdateRequest, updateTarget, validateDraft, validateTrigger,
  type ScheduleDraft, type SchedulePeer, type TargetRow,
} from "./model";
import styles from "./Schedules.module.css";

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

function TriggerFields({ draft, change }: {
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
    <section className={styles.section}>
      <div className={styles.between}>
        <strong>{t.trigger}</strong>
        <Segmented<ScheduleDraft["kind"]> aria-label={t.trigger} value={draft.kind}
          onValueChange={kind => change({ kind })}
          items={[{ value: "cron", label: t.cron }, { value: "interval", label: t.interval }, { value: "once", label: t.once }]} />
      </div>
      {draft.kind === "cron" && <>
        <div className={styles.fields}>
          <Field htmlFor={id + "preset"} label={t.preset}>
            <select value={cronPresets.find(expr => expr === draft.expr) ?? ""}
              onChange={e => change({ expr: e.target.value })}>
              {cronPresets.map(expr => <option key={expr} value={expr}>{formatCron(expr, locale)}</option>)}
              <option value="">{t.custom}</option>
            </select>
          </Field>
          <Field htmlFor={id + "zone"} label={t.timezone}>
            <select value={customZone ? "" : draft.timezone} onChange={e => {
              setCustomZone(!e.target.value);
              change({ timezone: e.target.value });
            }}>
              {zones.map(zone => <option key={zone} value={zone}>{zone === "local" ? t.local : zone}</option>)}
              <option value="">{t.custom}</option>
            </select>
          </Field>
        </div>
        <div className={styles.fields}>
          <Field htmlFor={id + "expr"} label={t.expression} hint={t.cronHint} error={error === "invalidCron" && t.invalidCron}>
            <input className={styles.mono} value={draft.expr} spellCheck={false}
              onChange={e => change({ expr: e.target.value })} />
          </Field>
          {customZone && <Field htmlFor={id + "offset"} label={t.offset} error={error === "invalidTimezone" && t.invalidTimezone}>
            <input className={styles.mono} value={draft.timezone} onChange={e => change({ timezone: e.target.value })} />
          </Field>}
        </div>
      </>}
      {draft.kind === "interval" && <div className={styles.fields}>
        <Field htmlFor={id + "every"} label={t.every} error={error && t[error]}>
          <input type="number" min={draft.unit === "seconds" ? 10 : 1} step={1} value={draft.value}
            onChange={e => change({ value: e.target.value })} />
        </Field>
        <Field htmlFor={id + "unit"} label={t.unit}>
          <select value={draft.unit} onChange={e => change({ unit: e.target.value as ScheduleDraft["unit"] })}>
            {Object.entries(t.unitLabels).map(([unit, label]) => <option key={unit} value={unit}>{label}</option>)}
          </select>
        </Field>
      </div>}
      {draft.kind === "once" && <Field htmlFor={id + "once"} label={t.runAt} error={error && t[error]}>
        <input type="datetime-local" step="any" value={draft.once} onChange={e => change({ once: e.target.value })} />
      </Field>}
      {!error && <div className={styles.preview} aria-live="polite">
        {preview == null ? t.noPreview : <>{t.preview} · {formatDate(preview, locale)}</>}
      </div>}
    </section>
  );
}

function TargetFields({ row, number, peers, sessions, workspaces, change, remove, submitted }: {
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
  const matches = useMemo(() => strategy.kind === "existing" ? filterSessions(sessions, row.peer_id, query) : [],
    [strategy.kind, sessions, row.peer_id, query]);
  const peer = row.peer_id === "human" ? "" : row.peer_id;
  return (
    <div className={styles.target} role="group" aria-label={withCount(t.target, number)}>
      <div className={styles.between}>
        <Badge>{withCount(t.target, number)}</Badge>
        {remove && <Button variant="ghost" aria-label={withCount(t.removeTarget, number)} onClick={remove}>
          <X size={15} aria-hidden />
        </Button>}
      </div>
      <div className={styles.fields}>
        <Field htmlFor={id + "peer"} label={t.peer} error={submitted && !peer && t.missingPeer}>
          <select value={peer} onChange={e => {
            setQuery("");
            change({ peer_id: e.target.value });
          }}>
            <option value="" disabled>{t.choosePeer}</option>
            {peer && !peers.some(item => item.id === peer) && <option value={peer}>{peer}</option>}
            {peers.map(item => <option key={item.id} value={item.id}>{item.display_name || item.id}</option>)}
          </select>
        </Field>
        <Field htmlFor={id + "strategy"} label={t.strategy}>
          <select value={strategy.kind} onChange={e => {
            setQuery("");
            const kind = e.target.value;
            change({ session_strategy: kind === "existing" ? { kind, session_id: "" }
              : kind === "new" ? { kind } : { kind: "auto" } });
          }}>
            <option value="auto">{t.auto}</option>
            <option value="new">{t.new}</option>
            <option value="existing">{t.existing}</option>
          </select>
        </Field>
      </div>
      {strategy.kind === "new" && <div className={styles.fields}>
        <Field htmlFor={id + "title"} label={t.title}>
          <input value={strategy.title ?? ""} onChange={e => change({ session_strategy: { ...strategy, title: e.target.value } })} />
        </Field>
        <Field htmlFor={id + "cwd"} label={t.workspace}>
          <input list={workspaces} value={strategy.cwd ?? ""} onChange={e => change({ session_strategy: { ...strategy, cwd: e.target.value } })} />
        </Field>
      </div>}
      {strategy.kind === "existing" && <>
        <div className={styles.fields}>
          <Field htmlFor={id + "search"} label={t.search}>
            <input type="search" placeholder={t.searchHint} disabled={!peer} value={query} onChange={e => setQuery(e.target.value)} />
          </Field>
          <Field htmlFor={id + "matches"} label={t.matches}>
            <select disabled={!matches.length} value={matches.some(s => s.session_id === strategy.session_id) ? strategy.session_id : ""}
              onChange={e => change({ session_strategy: { ...strategy, session_id: e.target.value } })}>
              <option value="">{matches.length ? t.chooseSession : t.noMatches}</option>
              {matches.map(session => <option key={session.session_id} value={session.session_id}>
                {session.run_state === "offline" ? t.offline : t.live} · {sessionLabel(session.session_id, session)}
              </option>)}
            </select>
          </Field>
        </div>
        <Field htmlFor={id + "session"} label={t.sessionId} hint={t.sessionHint}
          error={submitted && !strategy.session_id.trim() && t.missingSession}>
          <input className={styles.mono} value={strategy.session_id}
            onChange={e => change({ session_strategy: { ...strategy, session_id: e.target.value } })} />
        </Field>
        <div className={styles.row}>
          <UiSwitch id={id + "fallback"} checked={strategy.fallback_to_new ?? false}
            onCheckedChange={fallback_to_new => change({ session_strategy: { ...strategy, fallback_to_new } })} />
          <label htmlFor={id + "fallback"}>{t.fallback}</label>
        </div>
      </>}
    </div>
  );
}

function createPrefilledDraft(task: ScheduledTask | undefined, prefill: ScheduleDialogPrefill | undefined) {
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

export function ScheduleDialog({ task, prefill, peers, sessions, rooms, onCreateSchedule, onUpdateSchedule, onClose }: ScheduleDialogProps) {
  const { t } = useScheduleMessages();
  const id = useId();
  const [draft, setDraft] = useState(() => createPrefilledDraft(task, prefill));
  const [submitted, setSubmitted] = useState(false);
  const [saving, setSaving] = useState(false);
  const [failure, setFailure] = useState("");
  const tools = peers.filter(peer => peer.id !== "human");
  const workspaces = useMemo(() => Array.from(new Set([
    ...sessions.map(session => session.workspace_path), ...rooms.map(room => room.default_cwd),
  ].filter((path): path is string => !!path))).sort(), [sessions, rooms]);
  const count = draft.targets.length;
  const error = submitted && validateDraft(draft, Date.now());
  const change = (patch: Partial<ScheduleDraft>) => setDraft(prev => ({ ...prev, ...patch }));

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
      } else await onCreateSchedule(toCreateRequest(draft));
      onClose();
    } catch (reason) {
      setFailure(reason instanceof Error ? reason.message : String(reason));
      setSaving(false);
    }
  }

  return (
    <ModalDialog open onOpenChange={open => { if (!open) onClose(); }} busy={saving}
      title={task ? t.editTitle : t.create} panelClassName={styles.dialog}
      footer={<>
        {(error || failure) && <span role="alert" className={styles.formError}>{error ? t[error] : failure}</span>}
        <Button disabled={saving} onClick={onClose}>{t.cancel}</Button>
        <Button type="submit" form={id} variant="primary" busy={saving}>{task ? t.save : t.createTask}</Button>
      </>}>
      <form id={id} onSubmit={save} noValidate>
        <fieldset className={styles.form} disabled={saving}>
          <div className={styles.nameRow}>
            <Field htmlFor={id + "name"} label={t.name} error={submitted && !draft.name.trim() && t.missingName}>
              <input value={draft.name} required onChange={e => change({ name: e.target.value })} />
            </Field>
            <div className={styles.row}>
              <label htmlFor={id + "enabled"}>{t.enabled}</label>
              <UiSwitch id={id + "enabled"} checked={draft.enabled} onCheckedChange={enabled => change({ enabled })} />
            </div>
          </div>
          <Field htmlFor={id + "prompt"} label={t.prompt} error={submitted && !draft.prompt.trim() && t.missingPrompt}>
            <textarea rows={4} value={draft.prompt} required onChange={e => change({ prompt: e.target.value })} />
          </Field>
          <TriggerFields draft={draft} change={change} />
          <section className={styles.section}>
            <div className={styles.between}>
              <strong>{t.targets}</strong>
              <span aria-live="polite" className={styles.preview}>{withCount(count === 1 ? t.singleSummary : t.summary, count)}</span>
            </div>
            <datalist id={id + "paths"}>
              {workspaces.map(path => <option key={path} value={path} />)}
            </datalist>
            {draft.targets.map((row, index) => (
              <TargetFields key={row.key} row={row} number={index + 1} peers={tools} sessions={sessions} submitted={submitted}
                workspaces={id + "paths"} change={patch => setDraft(prev => updateTarget(prev, row.key, patch))}
                remove={count > 1 ? () => setDraft(prev => removeTarget(prev, row.key)) : undefined} />
            ))}
            <Button onClick={() => setDraft(prev => addTarget(prev))}><Plus aria-hidden size={15} />{t.addTarget}</Button>
          </section>
          <section className={styles.section}>
            <div className={styles.between}>
              <strong>{t.roomMode}</strong>
              <Segmented<ScheduleDraft["roomMode"]> aria-label={t.roomMode} value={draft.roomMode}
                onValueChange={roomMode => change({ roomMode })}
                items={[{ value: "reuse_bound_room", label: t.reuse }, { value: "new_room_per_run", label: t.perRun }]} />
            </div>
            <div className={styles.fields}>
              {draft.roomMode === "reuse_bound_room" && <Field htmlFor={id + "room"} label={t.room}>
                <select value={draft.roomId} onChange={e => change({ roomId: e.target.value })}>
                  <option value="">{t.bindOnRun}</option>
                  {draft.roomId && !rooms.some(room => room.id === draft.roomId) &&
                    <option value={draft.roomId}>{draft.roomId}</option>}
                  {rooms.filter(room => !room.archived || room.id === draft.roomId).map(room =>
                    <option key={room.id} value={room.id}>{room.title || room.id}</option>)}
                </select>
              </Field>}
              <Field htmlFor={id + "defaultCwd"} label={t.defaultCwd}>
                <input value={draft.defaultCwd} list={id + "paths"} onChange={e => change({ defaultCwd: e.target.value })} />
              </Field>
            </div>
          </section>
        </fieldset>
      </form>
    </ModalDialog>
  );
}
