import { useId, useLayoutEffect, useState } from "react";
import { api } from "../../api";
import { Badge, Button, Dialog, Field } from "../../components/ui";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import type { DiscoveredSkillInstance } from "../../types";
import { formatSourceHarnessLabel, PeerToggleMatrix, togglePeerInList } from "../assets/catalog/view";
import { skillMessages } from "./messages";
import { draftError, uniqueSource, type FormDraft } from "./model/changes";
import { checkContent } from "./model/data";
import styles from "./skills.module.css";

export function SourceInfo({ item }: { item: DiscoveredSkillInstance }) {
  const { t } = usePreferences();
  const s = t.skills;
  return (
    <span className={styles.stack}>
      <span className={styles.line}>
        <strong>{formatSourceHarnessLabel(t, item.harness)}</strong>
        <Badge>{fmt(item.file_count === 1 ? s.fileCountSingular : s.fileCount, { count: item.file_count })}</Badge>
        <Badge>{fmt(s.hashLabel, { hash: item.content_hash.slice(0, 10) || "—" })}</Badge>
        {item.locked && <Badge tone="warning">{s.lockedBadge}</Badge>}
        {!item.takeover_supported && <Badge>{s.readOnlyBadge}</Badge>}
      </span>
      <code>{item.path}</code>
      {item.is_symlink && item.symlink_target && <code>{fmt(s.symlinkBadge, { target: item.symlink_target })}</code>}
      {item.lock_reason && <span>{item.lock_reason}</span>}
    </span>
  );
}

interface FormProps {
  draft: FormDraft;
  change: (draft: FormDraft) => void;
  close: () => void;
  submit: () => void;
  peerAvatars?: Record<string, string>;
  online: boolean;
  writing: boolean;
  blocked: string | null;
  retry?: () => Promise<void>;
}

export function SkillForm({
  draft, change, close, submit, peerAvatars, online, writing, blocked, retry,
}: FormProps) {
  const { t, resolvedLocale } = usePreferences();
  const s = t.skills;
  const m = skillMessages[resolvedLocale];
  const formId = useId();
  const [attempted, setAttempted] = useState(false);
  const [readError, setReadError] = useState("");
  const [attempt, setAttempt] = useState(0);
  const loading = draft.kind === "edit" && draft.content === null;

  useLayoutEffect(() => {
    if (!online || draft.kind !== "edit" || draft.content !== null) return;
    let active = true;
    setReadError("");
    void Promise.resolve().then(async () => {
      if (!active) return;
      const result = await api.getSkillContent(draft.id);
      if (active) change({ ...draft, content: checkContent(result, draft.id, m.invalid) });
    }).catch(cause => {
      if (active) setReadError(cause instanceof Error ? cause.message : String(cause));
    });
    return () => { active = false; };
  }, [online, draft, attempt, change, m]);

  const title = draft.kind === "adopt" ? fmt(s.adoptTitle, { id: draft.group.id })
    : draft.kind === "import" ? s.importModalTitle
    : draft.original ? fmt(s.editorEditTitle, { id: draft.id }) : s.editorNewTitle;
  const label = draft.kind === "adopt" ? s.adoptPreviewBtn : draft.kind === "import" ? s.importConfirmBtn : s.saveSkillBtn;
  const issue = draftError(draft, s, m);
  const disabled = loading || writing || !!blocked;

  return (
    <Dialog
      open title={title} busy={writing} onOpenChange={open => { if (!open) close(); }}
      footer={<>
        <Button disabled={writing} onClick={close}>{s.cancel}</Button>
        <Button variant="primary" type="submit" form={formId} disabled={disabled || (draft.kind === "adopt" && !!issue)}>
          {label}
        </Button>
      </>}
    >
      <form id={formId} className={styles.form} onSubmit={event => {
        event.preventDefault();
        setAttempted(true);
        if (!disabled && !issue) submit();
      }}>
        {blocked && <div role="alert" className={styles.notice}>
          {blocked}
          {retry && <Button onClick={() => void retry()}>{m.retry}</Button>}
        </div>}
        {draft.kind === "edit" && <>
          <Field label={s.skillIdLabel} htmlFor={formId + "-id"}>
            <input value={draft.id} readOnly={!!draft.original || writing} placeholder={s.skillIdPlaceholder}
              onChange={event => change({ ...draft, id: event.target.value })} />
          </Field>
          {loading ? readError ? (
            <div role="alert" className={styles.notice}>
              {readError}
              <Button disabled={!online} onClick={() => setAttempt(value => value + 1)}>{m.retry}</Button>
            </div>
          ) : online && <div role="status">{s.loadingContent}</div> : (
            <Field label={s.skillMdLabel} htmlFor={formId + "-markdown"}>
              <textarea className={styles.editor} value={draft.content ?? ""} readOnly={writing}
                rows={12} spellCheck={false} placeholder={s.skillMdPlaceholder}
                onChange={event => change({ ...draft, content: event.target.value })} />
            </Field>
          )}
        </>}
        {draft.kind === "import" && <>
          <Field label={s.importPathLabel} htmlFor={formId + "-path"} hint={s.importPathHint}>
            <input value={draft.path} readOnly={writing} placeholder={s.importPathPlaceholder}
              onChange={event => change({ ...draft, path: event.target.value })} />
          </Field>
          <Field label={s.importOverrideIdLabel} htmlFor={formId + "-id"}>
            <input value={draft.id} readOnly={writing} placeholder={s.importOverrideIdPlaceholder}
              onChange={event => change({ ...draft, id: event.target.value })} />
          </Field>
        </>}
        {draft.kind === "adopt" && <>
          {(draft.group.has_conflict || draft.group.diff_summary.length > 0) && (
            <div className={styles.notice}>
              <Badge tone="warning">{s.adoptConflictTitle}</Badge>
              {draft.group.diff_summary.map((line, index) => <code key={index}>{line}</code>)}
            </div>
          )}
          <fieldset className={styles.stack}>
            <legend>{s.adoptSourceLabel}</legend>
            {draft.group.instances.map(item => {
              const unique = uniqueSource(draft.group, item.harness);
              return (
                <label key={JSON.stringify([item.harness, item.path])} className={styles.option}>
                  <input type="radio" name={formId + "-source"} value={item.harness}
                    checked={draft.source === item.harness} disabled={!unique || item.locked || writing}
                    onChange={() => change({ ...draft, source: item.harness })} />
                  <span className={styles.stack}>
                    <SourceInfo item={item} />
                    {!unique && <span>{m.ambiguous}</span>}
                  </span>
                </label>
              );
            })}
          </fieldset>
        </>}
        <fieldset className={styles.stack}>
          <legend>{draft.kind === "adopt" ? s.adoptPeersLabel : s.peerAccessLabel}</legend>
          <PeerToggleMatrix t={t} enabledPeers={draft.peers} peerAvatars={peerAvatars}
            disabled={writing || loading}
            onToggle={peer => change({ ...draft, peers: togglePeerInList(draft.peers, peer) })} />
        </fieldset>
        {draft.kind === "adopt" && (
          <fieldset className={styles.stack}>
            <legend>{m.takeover}</legend>
            <div className={styles.note}>{m.takeoverHint}</div>
            {draft.group.instances.map(item => (
              <label key={JSON.stringify([item.harness, item.path])} className={styles.option}>
                <input type="checkbox" checked={draft.targets.includes(item.harness)}
                  disabled={writing || item.locked || !item.takeover_supported || !uniqueSource(draft.group, item.harness)}
                  onChange={event => change({
                    ...draft, targets: event.target.checked
                      ? [...draft.targets, item.harness] : draft.targets.filter(target => target !== item.harness),
                  })} />
                <span className={styles.stack}>
                  <strong>{formatSourceHarnessLabel(t, item.harness)}</strong>
                  <code>{item.path}</code>
                </span>
              </label>
            ))}
          </fieldset>
        )}
        {issue && (attempted || draft.kind === "adopt") && <div role="alert" className={styles.notice}>{issue}</div>}
      </form>
    </Dialog>
  );
}
