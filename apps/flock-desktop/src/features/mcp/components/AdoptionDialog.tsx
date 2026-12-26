import { useId, type ReactNode } from "react";
import { Badge, Button, Dialog } from "../../../components/ui";
import { fmt } from "../../../i18n";
import { usePreferences } from "../../../PreferencesContext";
import type { DiscoveredMcpGroup } from "../../../types";
import { formatSourceHarnessLabel, PeerToggleMatrix, togglePeerInList } from "../../assets/catalog/view";
import { adoptionOptions, type Adoption } from "../model/adoption";
import { mcpMessages } from "../messages";
import styles from "../mcp.module.css";

interface Props {
  group: DiscoveredMcpGroup;
  draft: Adoption;
  peerAvatars?: Record<string, string>;
  replacing: boolean;
  disabled: boolean;
  writing: boolean;
  notice: ReactNode;
  onEdit: (patch: Partial<Adoption>) => void;
  onPreview: () => void;
  onClose: () => void;
}

export function AdoptionDialog({
  group, draft, peerAvatars, replacing, disabled, writing, notice, onEdit, onPreview, onClose,
}: Props) {
  const { t, resolvedLocale } = usePreferences();
  const m = t.mcp;
  const labels = mcpMessages[resolvedLocale];
  const id = useId();
  const { sources, targets, hasTargets } = adoptionOptions(group);
  const selected = draft.take_over_harnesses;
  const missing = !draft.source_harness || !draft.enabled_peers.length || (hasTargets && !selected.length);

  return (
    <Dialog open title={fmt(m.adoptTitle, { id: group.id })} busy={writing}
      onOpenChange={open => { if (!open) onClose(); }}
      footer={<>
        <Button disabled={writing} onClick={onClose}>{m.cancel}</Button>
        <Button variant="primary" disabled={disabled || missing} onClick={onPreview}>{m.adoptPreviewBtn}</Button>
      </>}>
      <div className={styles.stack}>
        {notice}
        {replacing && <Badge tone="warning">{labels.replace}</Badge>}
        {(group.has_conflict || group.diff_summary.length > 0) && (
          <div className={styles.note}>
            <Badge tone="warning">{m.adoptConflictTitle}</Badge>
            {group.diff_summary.map((line, i) => <div key={i}>{line}</div>)}
          </div>
        )}
        <fieldset className={styles.section}>
          <legend>{m.adoptSourceLabel}</legend>
          {group.instances.map((item, index) => {
            const source = item.harness;
            const allowed = sources.includes(source);
            return (
              <label key={index} className={styles.source}>
                <input type="radio" name={id} value={source} disabled={!allowed || writing}
                  checked={draft.source_harness === source} onChange={() => onEdit({ source_harness: source })} />
                <span>
                  <span className={styles.line}>
                    <strong>{formatSourceHarnessLabel(t, source)}</strong>
                    <Badge>{item.transport.type}</Badge>
                    {item.locked ? <Badge>{m.lockedBadge}</Badge> : !allowed
                      ? <Badge tone="warning">{labels.ambiguous}</Badge>
                      : !item.takeover_supported && <Badge>{m.readOnlyBadge}</Badge>}
                  </span>
                  <span className={styles.note}>{item.raw_summary}</span>
                  <code className={styles.note}>{item.config_path}</code>
                </span>
              </label>
            );
          })}
        </fieldset>
        <fieldset className={styles.section}>
          <legend>{m.adoptPeersLabel}</legend>
          <PeerToggleMatrix t={t} enabledPeers={draft.enabled_peers} peerAvatars={peerAvatars} disabled={writing}
            onToggle={peer => onEdit({ enabled_peers: togglePeerInList(draft.enabled_peers, peer) })} />
        </fieldset>
        <fieldset className={styles.section}>
          <legend>{m.adoptTakeOverLabel}</legend>
          <span className={styles.note}>{m.adoptTakeOverHint}</span>
          <div className={styles.line}>
            {group.instances.map(({ harness }, index) => (
              <label key={index} className={styles.line}>
                <input type="checkbox" value={harness} checked={selected.includes(harness)}
                  disabled={!targets.includes(harness) || writing}
                  onChange={event => onEdit({ take_over_harnesses: event.target.checked
                    ? [...selected, harness] : selected.filter(target => target !== harness) })} />
                {formatSourceHarnessLabel(t, harness)}
              </label>
            ))}
          </div>
        </fieldset>
        {missing && <div role="status">{labels.select}</div>}
      </div>
    </Dialog>
  );
}
