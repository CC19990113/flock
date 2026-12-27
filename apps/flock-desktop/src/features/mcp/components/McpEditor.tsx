import { useId, useState, type ReactNode } from "react";
import { Plus, Trash2 } from "lucide-react";
import { Button, Dialog, Field, IconButton, Tabs, UiSwitch } from "../../../components/ui";
import { fmt } from "../../../i18n";
import { usePreferences } from "../../../PreferencesContext";
import type { ManagedMcpServer, UpsertMcpServerRequest } from "../../../types";
import { PeerToggleMatrix, togglePeerInList } from "../../assets/catalog/view";
import { mcpMessages } from "../messages";
import {
  buildInitialForm, formToPayload, parseRawMcpJson, validationError, type McpForm, type Pair,
} from "../model/editor";
import styles from "../mcp.module.css";

function Pairs({ title, rows, onChange }: { title: string; rows: Pair[]; onChange: (next: Pair[]) => void }) {
  const { t: { mcp: m } } = usePreferences();
  return (
    <fieldset className={styles.section}>
      <legend>{title}</legend>
      {rows.map((row, i) => (
        <div key={i} className={styles.pair}>
          {([m.keyPlaceholder, m.valuePlaceholder]).map((label, j) => (
            <input key={j} aria-label={`${title} ${label} ${i + 1}`} placeholder={label} value={row[j]}
              onChange={event => {
                const next = rows.slice();
                next[i] = [...row];
                next[i][j] = event.target.value;
                onChange(next);
              }} />
          ))}
          <IconButton aria-label={`${m.deleteBtn} ${title} ${i + 1}`}
            onClick={() => onChange(rows.filter((_, index) => i !== index))}>
            <Trash2 size={16} aria-hidden />
          </IconButton>
        </div>
      ))}
      <Button onClick={() => onChange([...rows, ["", ""]])}><Plus size={16} aria-hidden />{m.addPairBtn}</Button>
    </fieldset>
  );
}

interface EditorProps {
  server?: ManagedMcpServer;
  peerAvatars?: Record<string, string>;
  disabled: boolean;
  writing: boolean;
  notice: ReactNode;
  onClose: () => void;
  onEdit: () => boolean;
  onReview: (payload: UpsertMcpServerRequest) => void;
  taken: (id: string) => boolean;
}

export function McpEditor({
  server, peerAvatars, disabled, writing, notice, onClose, onEdit, onReview, taken,
}: EditorProps) {
  const { t, resolvedLocale } = usePreferences();
  const m = t.mcp;
  const labels = mcpMessages[resolvedLocale];
  const id = useId();
  const [form, setForm] = useState(() => buildInitialForm(server));
  const [tab, setTab] = useState<"form" | "json">("form");
  const [json, setJson] = useState("");
  const [error, setError] = useState("");
  const title = server ? fmt(m.formModalEditTitle, { id: server.id }) : m.formModalAddTitle;

  function edit(patch: Partial<McpForm>) {
    if (!onEdit()) return;
    setError("");
    setForm(previous => ({ ...previous, ...patch }));
  }

  function payload() {
    try {
      return tab === "form" ? formToPayload(form) : parseRawMcpJson(json, form, server?.id);
    } catch {
      setError(fmt(m.rawJsonInvalid, { error: labels.invalidJson }));
      return null;
    }
  }

  function switchTab(next: typeof tab) {
    if (tab === next || !onEdit()) return;
    const body = payload();
    if (!body) return;
    if (next === "json") setJson(JSON.stringify(body, null, 2));
    else setForm(buildInitialForm(body));
    setTab(next);
    setError("");
  }

  function submit() {
    if (disabled) return;
    const body = payload();
    if (!body) return;
    const reason = validationError(body);
    if (reason) return setError(reason === "timeout" ? labels.timeout : m[reason]);
    if (!server && taken(body.id)) return setError(labels.duplicate);
    setError("");
    onReview(body);
  }

  const fields = (
    <div className={styles.stack}>
      <div className={styles.columns}>
        <Field label={m.serverIdLabel} htmlFor={id + "-server"}>
          <input value={form.id} readOnly={!!server} placeholder={m.serverIdPlaceholder}
            onChange={event => edit({ id: event.target.value })} />
        </Field>
        <Field label={m.transportTypeLabel} htmlFor={id + "-transport"}>
          <select value={form.transportType} onChange={event =>
            edit({ transportType: event.target.value as McpForm["transportType"] })}>
            <option value="stdio">stdio</option><option value="http">HTTP</option><option value="sse">SSE</option>
          </select>
        </Field>
      </div>
      <Field label={m.descriptionLabel} htmlFor={id + "-description"}>
        <input value={form.description} placeholder={m.descriptionPlaceholder}
          onChange={event => edit({ description: event.target.value })} />
      </Field>
      {form.transportType === "stdio" ? (
        <>
          <div className={styles.columns}>
            <Field label={m.commandLabel} htmlFor={id + "-command"}>
              <input value={form.command} placeholder={m.commandPlaceholder}
                onChange={event => edit({ command: event.target.value })} />
            </Field>
            <Field label={m.cwdLabel} htmlFor={id + "-cwd"}>
              <input value={form.cwd} placeholder={m.cwdPlaceholder}
                onChange={event => edit({ cwd: event.target.value })} />
            </Field>
          </div>
          <Field label={m.argsLabel} htmlFor={id + "-args"}>
            <textarea rows={3} value={form.argsText} placeholder={m.argsPlaceholder}
              onChange={event => edit({ argsText: event.target.value })} />
          </Field>
          <Pairs title={m.envVarsLabel} rows={form.envRows} onChange={envRows => edit({ envRows })} />
        </>
      ) : (
        <>
          <Field label={m.urlLabel} htmlFor={id + "-url"}>
            <input value={form.url} placeholder={m.urlPlaceholder} onChange={event => edit({ url: event.target.value })} />
          </Field>
          <Pairs title={m.headersLabel} rows={form.headerRows} onChange={headerRows => edit({ headerRows })} />
        </>
      )}
      <div className={styles.columns}>
        <Field label={m.idleTimeoutLabel} htmlFor={id + "-idle"}>
          <input type="number" min={10} value={form.idleTimeoutSecs}
            onChange={event => edit({ idleTimeoutSecs: event.target.value })} />
        </Field>
        <Field label={m.callTimeoutLabel} htmlFor={id + "-call"}>
          <input type="number" min={5} value={form.callTimeoutSecs}
            onChange={event => edit({ callTimeoutSecs: event.target.value })} />
        </Field>
      </div>
      <div className={styles.line}>
        <UiSwitch checked={form.keepAlive} ariaLabel={m.keepAliveLabel} onCheckedChange={keepAlive => edit({ keepAlive })} />
        {m.keepAliveLabel}
      </div>
      <div className={styles.note}>{m.keepAliveTooltip}</div>
      <fieldset className={styles.section}>
        <legend>{m.peerAccessLabel}</legend>
        <PeerToggleMatrix t={t} enabledPeers={form.enabledPeers} peerAvatars={peerAvatars}
          onToggle={peer => edit({ enabledPeers: togglePeerInList(form.enabledPeers, peer) })} />
      </fieldset>
    </div>
  );

  return (
    <Dialog open title={title} busy={writing} onOpenChange={open => { if (!open) onClose(); }}
      footer={<>
        <Button disabled={writing} onClick={onClose}>{m.cancel}</Button>
        <Button type="submit" form={id} disabled={disabled} variant="primary">{m.saveServerBtn}</Button>
      </>}>
      <form id={id} autoComplete="off" noValidate className={styles.stack}
        onSubmit={event => { event.preventDefault(); submit(); }}>
        {notice}
        <Tabs aria-label={title} value={tab} onValueChange={switchTab} items={[
          { value: "form", label: m.tabForm, panel: fields },
          { value: "json", label: m.tabRawJson, panel: (
            <Field htmlFor={id + "-json"} label={m.rawJsonLabel} hint={m.rawJsonHint}>
              <textarea rows={14} spellCheck={false} value={json} onChange={event => {
                if (onEdit()) { setError(""); setJson(event.target.value); }
              }} />
            </Field>
          ) },
        ]} />
        {error && <div className={styles.error} role="alert">{error}</div>}
      </form>
    </Dialog>
  );
}
