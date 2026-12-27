import { Database, Play, RefreshCw, Search, ShieldCheck } from "lucide-react";
import { formatBytes } from "../../../../api";
import { Badge, Button, Dialog } from "../../../../components/ui";
import { formatCounts } from "../../../../formatCounts";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop, type LegacyOverlayProps } from "../../../../runtime";
import { SyncAlerts } from "./SyncAlerts";
import { ProgressPanel } from "./ProgressPanel";
import { useSyncWizard, type Wizard } from "./useSyncWizard";
import styles from "./sync.module.css";

function Sources({ wizard }: { wizard: Wizard }) {
  const { t: { wizard: t } } = usePreferences();
  const {
    messages, stage, discovered, scanning, discoverError, startError, selectedSources,
    runDiscovery, setSelectedSources, toggleSource, starting, online,
  } = wizard;
  const available = discovered.filter(row => row.available);
  if (stage === "discovering") {
    return (
      <div className={styles.stack} role="status" aria-live="polite">
        <strong>{t.discoveringTitle}</strong>
        <span className={styles.secondary}>{t.discoveringDesc}</span>
      </div>
    );
  }
  return (
    <>
      <div className={styles.row}>
        <strong role="status" aria-live="polite">{t.selectTitle}</strong>
        <div className={styles.actions}>
          <Button variant="ghost" disabled={starting || !available.length}
            onClick={() => setSelectedSources(available.map(row => row.source))}>{t.selectAll}</Button>
          <Button variant="ghost" disabled={starting || !selectedSources.length}
            onClick={() => setSelectedSources([])}>{t.clearAll}</Button>
        </div>
      </div>
      {(discoverError || startError) && (
        <div className={styles.error} role="alert">{discoverError || startError}</div>
      )}
      {online && !discovered.length && !discoverError && <div role="status" aria-live="polite">{messages.empty}</div>}
      {online && (discoverError || !available.length || scanning) && (
        <Button onClick={runDiscovery} busy={scanning} disabled={starting}>
          <RefreshCw size={15} aria-hidden />{messages.rescan}
        </Button>
      )}
      {!!discovered.length && (
        <div className={styles.sources} role="group" aria-label={t.selectTitle}>
          {discovered.map(row => {
            const checked = selectedSources.includes(row.source);
            return (
              <label key={row.source} className={styles.source} data-selected={checked}>
                <input type="checkbox" checked={checked} disabled={!row.available || starting}
                  aria-label={row.display_name || row.source} onChange={() => toggleSource(row.source)} />
                <span className={styles.description}>
                  <strong>{row.display_name || row.source}</strong>
                  <span className={styles.path}>{row.root_path}</span>
                  {!!row.workspaces_sample?.length && (
                    <span className={styles.secondary}>{row.workspaces_sample.slice(0, 3).join(" · ")}</span>
                  )}
                </span>
                {row.available ? (
                  <span className={styles.count}>
                    {formatCounts(t.sessionsCount, { count: row.session_count })}
                    <span className={styles.secondary}>{formatBytes(row.total_bytes)}</span>
                  </span>
                ) : <Badge>{t.unavailableBadge}</Badge>}
              </label>
            );
          })}
        </div>
      )}
      <div className={styles.note}><ShieldCheck size={16} aria-hidden />{t.zeroInterferenceBadge}</div>
    </>
  );
}

function WizardFooter({ wizard, onClose, onOpenSearch }: {
  wizard: Wizard;
  onClose: () => void;
  onOpenSearch: () => void;
}) {
  const { t: { wizard: t } } = usePreferences();
  const { stage, starting, canStart, handleStartSync, selectedSummary, runDiscovery, status } = wizard;
  if (stage === "select" || stage === "discovering") {
    return (
      <>
        {stage === "select" && (
          <span className={styles.summary} role="status">
            {formatCounts(t.summarySelected, {
              sources: selectedSummary.count, sessions: selectedSummary.sessions,
              size: formatBytes(selectedSummary.bytes),
            })}
          </span>
        )}
        <Button disabled={starting} onClick={onClose}>{t.skipBtn}</Button>
        {stage === "select" && (
          <Button variant="primary" disabled={!canStart} busy={starting} onClick={handleStartSync}>
            <Play size={15} aria-hidden />{t.startSyncBtn}
          </Button>
        )}
      </>
    );
  }
  if (status.running) {
    return <Button variant="primary" disabled={starting} onClick={onClose}>{t.runInBgBtn}</Button>;
  }
  return (
    <>
      <Button disabled={starting} onClick={runDiscovery}>
        <RefreshCw size={15} aria-hidden />{stage === "done" ? t.resyncBtn : t.retrySyncBtn}
      </Button>
      <Button disabled={starting} onClick={onClose}>{t.enterConsoleBtn}</Button>
      {stage === "done" && (
        <Button variant="primary" disabled={starting} onClick={onOpenSearch}>
          <Search size={15} aria-hidden />{t.openSearchBtn}
        </Button>
      )}
    </>
  );
}

function OpenWizard(props: LegacyOverlayProps["sync"]) {
  const { t: { wizard: t } } = usePreferences();
  const wizard = useSyncWizard(props);
  return (
    <Dialog
      open={props.isOpen}
      onOpenChange={open => { if (!open) props.onClose(); }}
      busy={wizard.starting}
      title={<><Database size={17} aria-hidden />{t.title}</>}
      footer={<WizardFooter wizard={wizard} onClose={props.onClose} onOpenSearch={props.onOpenSearch} />}
    >
      <div className={styles.stack} data-sync-wizard={wizard.stage}>
        <SyncAlerts online={wizard.online} setupError={props.setupError} pollError={props.pollError}
          onRetrySetup={props.onRetrySetup} onRetrySync={wizard.stage === "syncing" ? wizard.runDiscovery : undefined} />
        {wizard.stage === "select" || wizard.stage === "discovering"
          ? <Sources wizard={wizard} />
          : <ProgressPanel wizard={wizard} />}
      </div>
    </Dialog>
  );
}

export function SyncWizard(props: LegacyOverlayProps["sync"]) {
  const { scopeId } = useDesktop();
  return props.isOpen ? <OpenWizard key={scopeId} {...props} /> : null;
}
