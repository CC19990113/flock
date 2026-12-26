import { useEffect, useId, useState } from "react";
import { toast } from "sonner";
import { api } from "../../../../api";
import { Badge, Button, ConfirmDialog, Field, UiSwitch } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useViewState } from "../../../../runtime";
import type { FederationConfigView } from "../../../../types";
import { selectPolicy, type ProjectionDraft } from "../model";
import { storageMessages } from "./messages";
import type { useStorage } from "./useStorage";
import styles from "./storage.module.css";

type Changes = ProjectionDraft["changes"];
const units = {
  projection_max_bytes: 1024 * 1024,
  projection_max_total_bytes: 1024 * 1024,
  projection_sandbox_ttl_secs: 3600,
};

export function PolicyEditor({ config, scopeId, online, onRefresh, busy, write }: {
  config: FederationConfigView;
  scopeId: number;
  online: boolean;
  onRefresh: () => Promise<void>;
  busy: boolean;
  write: ReturnType<typeof useStorage>["write"];
}) {
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  const id = useId();
  const nodeId = config.node_id;
  const [changes, setChanges] = useViewState<Changes>("federation", ["projection-policy", nodeId], {});
  const [confirmation, setConfirmation] = useState<Changes | null>(null);
  const context = {
    scopeId, online, busy,
    config: { status: "ready" as const, data: config, refreshing: false, error: null },
  };
  const baseline = selectPolicy(context)?.values;
  const policy = selectPolicy({ ...context, draft: { scopeId, nodeId, changes } });
  const patch = policy?.savePatch;
  const changed = !!confirmation && JSON.stringify(confirmation) !== JSON.stringify(patch);
  useEffect(() => {
    if (!busy && (!online || changed)) setConfirmation(null);
  }, [busy, online, changed]);
  if (!policy || !baseline) return <div role="alert">{m.noConfig}</div>;

  function edit(key: keyof Changes, value: number | boolean) {
    setChanges(previous => {
      const next = { ...previous, [key]: value };
      if (value === baseline?.[key]) delete next[key];
      return next;
    });
  }

  async function save() {
    if (!confirmation || !patch || changed) return;
    await write(async current => {
      const saved = await api.updateFederationConfig(confirmation);
      if (!current()) return;
      const keys = Object.keys(confirmation) as (keyof Changes)[];
      if (saved?.node_id !== nodeId || keys.some(key => saved[key] !== confirmation[key])) {
        throw new Error(m.unavailable);
      }
      await onRefresh();
      if (!current()) return;
      setChanges({});
      setConfirmation(null);
      toast.success(m.saved);
    });
  }

  const toggles = [
    ["workspace_projection_enabled", t.workspaceProjectionLabel, t.workspaceProjectionDesc],
    ["projection_auto_apply", t.workspaceAutoApplyLabel, t.workspaceAutoApplyDesc],
  ] as const;
  const numbers = [
    ["projection_max_bytes", t.workspaceMaxMbLabel],
    ["projection_max_total_bytes", t.workspaceTotalMaxMbLabel],
    ["projection_sandbox_ttl_secs", t.workspaceTtlHoursLabel],
  ] as const;
  const invalid = (key: keyof typeof units) => changes[key] != null &&
    (!Number.isSafeInteger(policy.values[key] / units[key]) || policy.values[key] < units[key]);
  const canSave = !!patch && !numbers.some(([key]) => invalid(key));
  return (
    <details className={styles.policy}>
      <summary>
        <strong>{m.policy}</strong>{" "}
        <Badge>{policy.values.workspace_projection_enabled ? m.enabled : m.disabled}</Badge>{" "}
        {policy.dirty && <Badge tone="warning">{m.unsaved}</Badge>}
      </summary>
      <div className={styles.stack}>
        {toggles.map(([key, label, hint]) => (
          <div key={key} className={styles.toggle}>
            <label htmlFor={id + key}><strong>{label}</strong><span>{hint}</span></label>
            <UiSwitch id={id + key} ariaLabel={label} checked={policy.values[key]}
              disabled={busy} onCheckedChange={value => edit(key, value)} />
          </div>
        ))}
        <div className={styles.warning}>{t.workspaceProjectionWarning}</div>
        <div className={styles.fields}>
          {numbers.map(([key, label]) => (
            <Field key={key} label={label} htmlFor={id + key} error={invalid(key) ? m.invalid : undefined}>
              <input type="number" min={1} step={1} disabled={busy}
                value={policy.values[key] === 0 ? "" : policy.values[key] / units[key]}
                onChange={event => edit(key, Number(event.target.value) * units[key])} />
            </Field>
          ))}
        </div>
        <div className={styles.line}>
          <Button variant="primary" disabled={!canSave} onClick={() => setConfirmation(patch ?? null)}>
            {m.save}
          </Button>
          <Button disabled={busy || !Object.keys(changes).length} onClick={() => setChanges({})}>
            {m.discard}
          </Button>
        </div>
      </div>
      <ConfirmDialog open={!!confirmation && (busy || (online && !changed))}
        title={m.saveTitle} onOpenChange={open => { if (!open) setConfirmation(null); }}
        description={<div className={styles.stack}>
          <strong>{fmt(m.saveImpact, { node: nodeId })}</strong>
          {toggles.map(([key, label]) => confirmation?.[key] != null &&
            <div key={key}>{label} · {confirmation[key] ? m.enabled : m.disabled}</div>)}
          {numbers.map(([key, label]) => confirmation?.[key] != null &&
            <div key={key}>{label} · {confirmation[key] / units[key]}</div>)}
          {(confirmation?.workspace_projection_enabled || confirmation?.projection_auto_apply) &&
            <div className={styles.warning}>{t.workspaceProjectionWarning}</div>}
        </div>}
        confirmLabel={m.save} cancelLabel={t.cancelBtn} busy={busy} onConfirm={save} />
    </details>
  );
}
