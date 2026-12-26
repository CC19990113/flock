import { useState, type RefObject } from "react";
import { AsyncState, Badge, Button, CodeBlock, ModalDialog } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import type { ProjectionApplyResult, ProjectionFileDiff } from "../../../../types";
import type { ProjectionSnapshot } from "../model";
import { storageMessages } from "./messages";
import type { ProjectionRow } from "./StorageList";
import styles from "./storage.module.css";

function FileDiff({ file }: { file: ProjectionFileDiff }) {
  const m = storageMessages[usePreferences().resolvedLocale];
  const [expanded, setExpanded] = useState(false);
  const { change, path, eol_only, unified_diff } = file;
  const label = change === "added" || change === "modified" || change === "deleted" ? m[change] : change;
  return (
    <details className={styles.file} onToggle={event => setExpanded(event.currentTarget.open)}>
      <summary>
        <Badge tone={change === "deleted" ? "danger" : change === "added" ? "success" : "info"}>
          {label}
        </Badge>{" "}
        <code>{path}</code>{eol_only && <Badge>{m.eol}</Badge>}
      </summary>
      {expanded && (unified_diff ? <CodeBlock code={unified_diff} language="diff" /> : <p>{m.noText}</p>)}
    </details>
  );
}

export function FileChanges({ result }: { result: ProjectionApplyResult }) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  return (
    <div className={styles.stack}>
      <div>{m.revision} · <code>{result.revision}</code></div>
      {result.conflicts.length > 0 && (
        <div role="alert" className={styles.error}>
          <strong>{fmt(t.workspaceConflictsBanner, { count: result.conflicts.length })}</strong>
          <ul>
            {result.conflicts.map(c => <li key={c.path}><code>{c.path}</code> — {c.reason}</li>)}
          </ul>
        </div>
      )}
      {result.diffs.length === 0 && <span>{m.noFiles}</span>}
      {result.diffs.map(file => <FileDiff file={file} key={file.path} />)}
    </div>
  );
}

interface DiffProps {
  preview: NonNullable<ProjectionSnapshot["preview"]>;
  row?: ProjectionRow;
  trigger: RefObject<HTMLButtonElement | null>;
  busy: boolean;
  onClose: () => void;
  onApply: () => void;
  retry: () => Promise<void>;
}

export function ProjectionDiff({ preview, row, trigger, busy, onClose, onApply, retry }: DiffProps) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  return (
    <ModalDialog open onOpenChange={open => { if (!open) onClose(); }} title={t.workspaceDiffTitle}
      returnFocusRef={trigger} busy={busy} panelClassName={styles.diff}
      footer={<>
        <Button disabled={busy} onClick={onClose}>{m.close}</Button>
        <Button variant="primary" disabled={!row?.canApply} busy={busy} onClick={onApply}>
          {t.workspaceApplyBtn}
        </Button>
      </>}>
      <div className={styles.stack}>
        <strong className={styles.id}>{preview.projectionId}</strong>
        {row?.item.local_path && <code>{row.item.local_path}</code>}
        {busy && <div role="status">{m.pending}</div>}
        <AsyncState resource={{ ...preview, retry }}>
          {result => <>
            {row?.canApply && <p>{m.applyImpact}</p>}
            {row?.conflicted && result.conflicts.length === 0 && <Badge tone="danger">{m.conflict}</Badge>}
            {!busy && !row?.canApply && !row?.conflicted && result.diffs.length > 0 &&
              <div className={styles.error} role="alert">{m.changed}</div>}
            <FileChanges result={result} />
          </>}
        </AsyncState>
      </div>
    </ModalDialog>
  );
}
