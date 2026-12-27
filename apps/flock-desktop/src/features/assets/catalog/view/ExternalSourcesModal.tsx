import { useEffect, useId, useRef, useState } from "react";
import { FolderSearch, Plus, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { api } from "../../../../api";
import { AsyncState, Badge, Button, ConfirmDialog, Field, ModalDialog } from "../../../../components/ui";
import { fmt, type Messages } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop, type Resource } from "../../../../runtime";
import type { ExternalSourceInfo } from "../../../../types";
import { catalogMessages } from "./messages";
import styles from "./catalog.module.css";

export interface ExternalSourcesModalProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  kind: "mcp" | "skill";
  t: Messages;
  onChanged: () => void | Promise<void>;
}

export function ExternalSourcesModal(props: ExternalSourcesModalProps) {
  return props.open ? <Sources key={props.kind} {...props} /> : null;
}

function Sources({ kind, t, onOpenChange, onChanged }: ExternalSourcesModalProps) {
  const { online } = useDesktop();
  const { resolvedLocale } = usePreferences();
  const m = catalogMessages[resolvedLocale];
  const text = t.externalSources;
  const id = useId();
  const [label, setLabel] = useState("");
  const [path, setPath] = useState("");
  const [pending, setPending] = useState<ExternalSourceInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const writing = useRef(false);
  const active = useRef(false);
  const labelField = useRef<HTMLInputElement>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  const [read, setRead] = useState<Omit<Resource<ExternalSourceInfo[]>, "retry">>({
    status: "loading", data: null, error: null, refreshing: false,
  });

  // One mounted dialog owns one kind. Ignore completions after close or a scope change.
  async function refresh() {
    setRead(prev => ({ ...prev, refreshing: prev.data !== null }));
    try {
      const all = await api.listAssetSources();
      if (!active.current) return;
      if (!all.every(item => item && typeof item.id === "string" && typeof item.kind === "string"
        && typeof item.path === "string" && typeof item.label === "string"
        && typeof item.custom === "boolean" && typeof item.exists === "boolean")) {
        throw new Error(m.loadFailed);
      }
      setRead({ status: "ready", data: all.filter(item => item.kind === kind), error: null, refreshing: false });
    } catch (cause) {
      if (active.current) setRead(prev => ({
        ...prev, status: "error", refreshing: false,
        error: cause instanceof Error ? cause : new Error(String(cause)),
      }));
    }
  }

  useEffect(() => {
    active.current = true;
    let cancelled = false;
    void Promise.resolve().then(() => { if (!cancelled) return refresh(); });
    return () => {
      cancelled = true;
      active.current = false;
    };
  }, []);

  useEffect(() => {
    if (!online && !writing.current) setPending(null);
  }, [online, busy]);

  const disabled = busy || !online || read.status !== "ready" || read.refreshing;
  async function save(source: ExternalSourceInfo | null) {
    if (writing.current || disabled || !active.current) return;
    if (source && (!source.custom || !read.data?.includes(source))) return;
    if (!source && (!label.trim() || !path.trim() || pending)) return;
    writing.current = true;
    setBusy(true);
    setError("");
    try {
      if (source) {
        const result = await api.removeAssetSource(kind, source.id);
        if (result.deleted !== true) throw new Error(m.removeFailed);
        if (!active.current) return;
        toast.success(fmt(text.removedToast, { id: source.id }));
        returnFocus.current = labelField.current;
        setPending(null);
      } else {
        const created = await api.addAssetSource({ kind, label: label.trim(), path: path.trim() });
        if (!active.current) return;
        toast.success(fmt(text.addedToast, { label: created.label }));
        setLabel("");
        setPath("");
      }
      await refresh();
      if (active.current) {
        try {
          await onChanged();
        } catch (cause) {
          setError(`${m.refreshFailed} ${cause instanceof Error ? cause.message : String(cause)}`);
        }
      }
    } catch (cause) {
      // ConfirmDialog reports a failed removal in the topmost layer.
      if (source) throw cause;
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      writing.current = false;
      if (active.current) setBusy(false);
    }
  }

  return (
    <ModalDialog
      open onOpenChange={onOpenChange} busy={busy}
      title={kind === "mcp" ? text.modalTitleMcp : text.modalTitleSkill}
      panelClassName={styles.sourcePanel}
    >
      <div className={styles.stack}>
        <div className={styles.note}>{text.modalDesc}</div>
        {!online && <div role="status">{t.app.daemonOffline}</div>}
        {error && <div className={styles.error} role="alert">{error}</div>}
        <AsyncState resource={{ ...read, retry: refresh }}>
          {sources => [false, true].map(custom => {
            const items = sources.filter(source => source.custom === custom);
            return (
              <section className={styles.stack} key={String(custom)}>
                <h3 className={styles.heading}>{custom ? text.customHeading : text.autoHeading}</h3>
                {items.length === 0 ? (
                  <div className={styles.note}>{custom ? text.emptyCustom : text.emptyAuto}</div>
                ) : (
                  <ul className={styles.entries}>
                    {items.map(source => (
                      <li key={JSON.stringify([source.id, source.path])} className={styles.entry}>
                        <div className={styles.line}>
                          <FolderSearch size={16} aria-hidden />
                          <strong>{source.label}</strong>
                          <Badge>{custom ? text.customBadge : text.autoBadge}</Badge>
                          {!source.exists && <Badge tone="warning">{m.missing}</Badge>}
                          {custom && (
                            <Button variant="danger" disabled={disabled}
                              aria-label={`${text.removeBtn} ${source.label}`}
                              onClick={event => {
                                returnFocus.current = event.currentTarget;
                                setPending(source);
                              }}
                            >
                              <Trash2 size={14} aria-hidden />{text.removeBtn}
                            </Button>
                          )}
                        </div>
                        <code className={styles.path}>{source.path}</code>
                      </li>
                    ))}
                  </ul>
                )}
              </section>
            );
          })}
        </AsyncState>
        <form className={styles.stack} onSubmit={event => {
          event.preventDefault();
          void save(null);
        }}>
          <Field label={text.labelField} htmlFor={id + "-label"}>
            <input ref={labelField} required value={label} readOnly={busy} placeholder={text.labelPlaceholder}
              onChange={event => setLabel(event.target.value)} />
          </Field>
          <Field label={kind === "mcp" ? text.pathFieldMcp : text.pathFieldSkill} htmlFor={id + "-path"}>
            <input required value={path} disabled={busy} className={styles.path}
              placeholder={kind === "mcp" ? text.pathPlaceholderMcp : text.pathPlaceholderSkill}
              onChange={event => setPath(event.target.value)} />
          </Field>
          <Button type="submit" variant="primary" disabled={disabled || !label.trim() || !path.trim()}>
            <Plus size={16} aria-hidden />{text.addBtn}
          </Button>
        </form>
        {pending && (
          <ConfirmDialog
            open destructive title={m.removeTitle} busy={busy} returnFocusRef={returnFocus}
            onOpenChange={open => { if (!open) setPending(null); }}
            description={
              <div className={styles.stack}>
                <strong>{pending.label}</strong>
                <code className={styles.path}>{pending.path}</code>
                {online ? m.removeImpact : t.app.daemonOffline}
              </div>
            }
            confirmLabel={text.removeBtn} cancelLabel={t.mcp.cancel}
            onConfirm={() => save(pending)}
          />
        )}
      </div>
    </ModalDialog>
  );
}
