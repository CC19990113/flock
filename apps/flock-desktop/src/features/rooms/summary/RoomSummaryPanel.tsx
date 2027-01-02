import { useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Check, ChevronDown, ChevronUp, Edit3, Loader2, Plus, Sparkles, Trash2, X } from "lucide-react";
import { toast } from "sonner";
import { formatDateTime } from "@/api";
import { normalizeEpochMs } from "@/components/rooms/utils";
import type { ChatMessage, Room, RoomSummary, RoomSummaryWriteRequest } from "@/types";
import styles from "./RoomSummaryPanel.module.css";
import { getRoomSummaryMessages } from "./messages";

function draftFromRoom({ summary, summary_rev }: Room) {
  return {
    // Pin the revision at editor open, including the revision left by a clear.
    baseRev: summary?.rev ?? summary_rev,
    creating: !summary,
    content: summary?.content ?? "",
    conclusion: summary?.conclusion ?? "",
    completed: summary?.completed.join("\n") ?? "",
    openIssues: summary?.open_issues.join("\n") ?? "",
    nextSteps: summary?.next_steps.join("\n") ?? "",
    sourceMessageId: summary?.source_message_id ?? "",
  };
}

type Draft = ReturnType<typeof draftFromRoom>;
type PanelError = "requiredContent" | "conflict" | "saveFailed" | "removeFailed";

function trimContent(value: string) {
  // Extend trim() through Unicode whitespace, controls and format marks (including U+FEFF).
  // Keep everything between the first and last visible characters, including emoji joiners.
  return value.match(/[^\p{White_Space}\p{Cc}\p{Cf}](?:.*[^\p{White_Space}\p{Cc}\p{Cf}])?/su)?.[0] ?? "";
}

function lines(value: string) {
  return value.split(/\r?\n/).map(item => item.trim()).filter(Boolean);
}

function isConflict(reason: unknown) {
  if (reason && typeof reason === "object" && "status" in reason && reason.status === 409) return true;
  return /conflict/i.test(reason instanceof Error ? reason.message : String(reason));
}

export interface RoomSummaryPanelProps {
  room: Room;
  messages: readonly ChatMessage[];
  locale: string;
  disabled?: boolean;
  disabledHint?: string;
  onSave: (roomId: string, body: RoomSummaryWriteRequest) => Promise<unknown>;
  onDelete: (roomId: string, baseRev: number) => Promise<unknown>;
  onJumpToMessage: (messageId: string) => void;
}

export function RoomSummaryPanel(props: RoomSummaryPanelProps) {
  // Never display a draft from the previous room, even for the first render.
  return <RoomSummaryCard key={props.room.id} {...props} />;
}

function RoomSummaryCard({
  room, messages, locale, disabled, disabledHint, onSave, onDelete, onJumpToMessage,
}: RoomSummaryPanelProps) {
  const labels = getRoomSummaryMessages(locale);
  const summary = room.summary;
  const bodyId = useId();
  const [collapsed, setCollapsed] = useState(false);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<PanelError | null>(null);
  const active = useRef(false);
  useLayoutEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);

  const updatedAt = summary?.updated_at;
  const stale = useMemo(() => {
    if (updatedAt === undefined) return false;
    const since = normalizeEpochMs(updatedAt);
    return messages.some(message => message.room_id === room.id && normalizeEpochMs(message.created_at) > since);
  }, [messages, room.id, updatedAt]);

  function beginEditing() {
    setDraft(draftFromRoom(room));
    setError(null);
    setCollapsed(false);
  }

  function conflict() {
    setError("conflict");
    toast.error(labels.conflict, { id: `room-summary-conflict-${room.id}` });
  }

  async function write(action: "save" | "remove") {
    if (disabled || busy) return;
    const content = action === "save" && draft ? trimContent(draft.content) : "";
    if (action === "save" && !content) {
      setError("requiredContent");
      return;
    }
    // Never turn a create into an edit of someone else's summary.
    if (draft?.creating && summary) return conflict();
    if (action === "remove" && (!summary || !window.confirm(labels.removeConfirm))) return;

    setBusy(true);
    setError(null);
    try {
      if (action === "save" && draft) {
        await onSave(room.id, {
          content,
          conclusion: draft.conclusion.trim() || null,
          completed: lines(draft.completed),
          open_issues: lines(draft.openIssues),
          next_steps: lines(draft.nextSteps),
          source_message_id: draft.sourceMessageId.trim() || null,
          ...(draft.baseRev !== undefined && { base_rev: draft.baseRev }),
        });
      } else if (action === "remove" && summary) {
        await onDelete(room.id, draft?.baseRev ?? summary.rev);
      }
      if (active.current) setDraft(null);
    } catch (reason) {
      if (!active.current) return;
      if (isConflict(reason)) conflict();
      else setError(action === "save" ? "saveFailed" : "removeFailed");
    } finally {
      if (active.current) setBusy(false);
    }
  }

  const field = (key: Exclude<keyof Draft, "baseRev" | "creating">, placeholder: string, rows = 3) => {
    if (!draft) return null;
    const id = `${bodyId}-${key}`;
    const props = {
      id, placeholder, disabled: busy, value: draft[key],
      onChange: (event: React.ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) =>
        setDraft({ ...draft, [key]: event.target.value }),
    };
    return (
      <div className={styles.field}>
        <label htmlFor={id}>{labels[key]}</label>
        {key === "sourceMessageId" ? <input {...props} /> : <textarea {...props} rows={rows} />}
      </div>
    );
  };

  const alert = error && <p className={styles.error} role="alert">{labels[error]}</p>;
  const toggleLabel = collapsed ? labels.expand : labels.collapse;
  return (
    <div className={styles.wrapper} data-room-summary-wrapper="">
      <article className={styles.card} data-room-summary="" aria-label={labels.title}>
        <header className={styles.header}>
          <div className={styles.heading}>
            <Sparkles className={styles.icon} aria-hidden="true" />
            <h2 className={styles.title}>{labels.title}</h2>
            {summary && <span className={styles.revision}>{labels.revision(summary.rev)}</span>}
            {stale && <span className={styles.staleBadge} title={labels.stale}>{labels.stale}</span>}
          </div>
          <div className={styles.actions}>
            {summary && !draft && !disabled && (
              <>
                <button type="button" className={styles.iconButton} aria-label={labels.edit}
                  title={labels.edit} onClick={beginEditing} disabled={busy}>
                  <Edit3 aria-hidden="true" />
                </button>
                <button type="button" className={`${styles.iconButton} ${styles.dangerButton}`}
                  aria-label={labels.remove} title={labels.remove} onClick={() => void write("remove")} disabled={busy}>
                  <Trash2 aria-hidden="true" />
                </button>
              </>
            )}
            <button type="button" className={styles.iconButton} aria-label={toggleLabel} title={toggleLabel}
              aria-expanded={!collapsed} aria-controls={bodyId} onClick={() => setCollapsed(value => !value)}>
              {collapsed ? <ChevronDown aria-hidden="true" /> : <ChevronUp aria-hidden="true" />}
            </button>
          </div>
        </header>
        {!collapsed && (
          <div id={bodyId} className={styles.body}>
            {disabled && <p className={styles.offlineHint}>{disabledHint ?? labels.offlineHint}</p>}
            {draft ? (
              <form className={styles.editor} data-room-summary-editor=""
                onSubmit={event => { event.preventDefault(); void write("save"); }}>
                {field("content", labels.contentPlaceholder)}
                {field("conclusion", labels.conclusionPlaceholder, 2)}
                <div className={styles.fieldGrid}>
                  {field("completed", labels.listPlaceholder)}
                  {field("openIssues", labels.listPlaceholder)}
                  {field("nextSteps", labels.listPlaceholder)}
                </div>
                {field("sourceMessageId", labels.sourceMessageId)}
                {alert}
                <div className={styles.formActions}>
                  {summary && !draft.creating && (
                    <button type="button" className={styles.clearButton} onClick={() => void write("remove")} disabled={busy || disabled}>
                      <Trash2 aria-hidden="true" />{labels.clear}
                    </button>
                  )}
                  <span className={styles.formSpacer} />
                  <button type="button" className={styles.secondaryButton} disabled={busy}
                    onClick={() => { setDraft(null); setError(null); }}>
                    <X aria-hidden="true" />{labels.cancel}
                  </button>
                  <button type="submit" className={styles.primaryButton} disabled={busy || disabled}>
                    {busy ? <Loader2 className={styles.spin} aria-hidden="true" /> : <Check aria-hidden="true" />}
                    {busy ? labels.saving : labels.save}
                  </button>
                </div>
              </form>
            ) : summary ? (
              <SummaryDetails summary={summary} locale={locale} onJumpToMessage={onJumpToMessage} />
            ) : (
              <div className={styles.empty} data-room-summary-empty="">
                <p>{labels.empty}</p>
                {!disabled && (
                  <button type="button" className={styles.primaryButton} onClick={beginEditing} disabled={busy}>
                    <Plus aria-hidden="true" />{labels.add}
                  </button>
                )}
              </div>
            )}
            {!draft && alert}
          </div>
        )}
      </article>
    </div>
  );
}

function SummaryDetails({ summary, locale, onJumpToMessage }: {
  summary: RoomSummary; locale: string; onJumpToMessage: (messageId: string) => void;
}) {
  const labels = getRoomSummaryMessages(locale);
  const sourceId = summary.source_message_id;
  const sections = [
    [labels.completed, summary.completed],
    [labels.openIssues, summary.open_issues],
    [labels.nextSteps, summary.next_steps],
  ] as const;
  return (
    <>
      <p className={styles.content}>{summary.content}</p>
      {summary.conclusion && (
        <section className={styles.section}>
          <h3>{labels.conclusion}</h3>
          <p>{summary.conclusion}</p>
        </section>
      )}
      {sections.map(([label, items]) => items.length > 0 && (
        <section className={styles.section} key={label}>
          <h3>{label}</h3>
          <ul>{items.map((item, index) => <li key={index}>{item}</li>)}</ul>
        </section>
      ))}
      <footer className={styles.metadata}>
        <span>{labels.updatedBy(summary.updated_by)}</span>
        <span>{labels.updatedAt(formatDateTime(summary.updated_at, locale))}</span>
        {sourceId && (
          <button type="button" className={styles.sourceButton} onClick={() => onJumpToMessage(sourceId)}>
            {labels.jumpToSource}
          </button>
        )}
      </footer>
    </>
  );
}
