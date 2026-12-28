import { useRef, useState } from "react";
import { AlertCircle, ArrowUpCircle, ChevronDown, ChevronRight, Download, ExternalLink, RefreshCw } from "lucide-react";
import { isTauriEnv } from "../../api";
import { Badge, Button, ConfirmDialog, ProgressBar } from "../../components/ui";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { updateMessages } from "./messages";
import { formatUpdateBytes, type SettingsPageProps } from "./model";
import { failureKind, installTarget, progressView, versionLabel } from "./model/update";
import { useUpdateActions } from "./useUpdateActions";
import styles from "./settings.module.css";

export function UpdateSection({ legacy, ...props }: SettingsPageProps & { legacy?: boolean }) {
  const { t, resolvedLocale } = usePreferences();
  const labels = t.settings.update;
  const copy = updateMessages[resolvedLocale];
  const { currentVersion, updateInfo: info, updateProgress: progress, installingUpdate } = props;
  const desktop = props.inDesktop ?? isTauriEnv();
  const actions = useUpdateActions(props, desktop);
  const { error, pending, outcome } = actions;
  const [expanded, setExpanded] = useState<string | null>(null);
  const installButton = useRef<HTMLButtonElement>(null);
  const checking = props.checkingUpdate || pending === "check";
  const installing = installingUpdate || pending === "install" || outcome === "restarting";
  const stage = progressView(outcome ?? progress?.stage ?? "", progress?.percent);
  const manual = stage.stage === "opened_installer";
  const target = installTarget(info);
  const mac = info?.assetName?.toLowerCase().endsWith(".dmg");
  const stale = !!info && (!!error || actions.unconfirmed);
  const notesOpen = expanded === info?.latestVersion;
  const asset = info?.assetName && (info.assetName + (info.assetSize ? " (" + formatUpdateBytes(info.assetSize) + ")" : ""));

  return (
    <section className={legacy ? "card settings-card" : styles.card} aria-labelledby="settings-update-title">
      <div className={legacy ? "settings-section-header" : styles.header}>
        <div>
          <div className={legacy ? "settings-section-title" : styles.title} id="settings-update-title">
            <ArrowUpCircle size={16} aria-hidden />{labels.title}
          </div>
          <div className={legacy ? "settings-section-desc" : styles.description}>{labels.desc}</div>
        </div>
        {info && !stale && !checking && (
          <Badge tone={info.hasUpdate ? "success" : "neutral"}>
            {info.hasUpdate ? fmt(labels.availableBadge, { version: info.latestVersion }) : labels.upToDateBadge}
          </Badge>
        )}
      </div>
      {error && (
        <div className={styles.error} role="alert">
          <AlertCircle size={16} aria-hidden />
          <div>
            <strong>{copy.recovery[failureKind(error)]}</strong>
            <div>{error}</div>
            {stale && <div>{copy.stale}</div>}
          </div>
        </div>
      )}
      {actions.unconfirmed && !error && <div role="alert">{stale ? copy.stale : copy.unconfirmed}</div>}
      {actions.changed && <div role="status">{copy.changed}</div>}
      <div className={styles.updateMain}>
        <div className={styles.updateCopy}>
          <div className={styles.versionRow}>
            <span>{labels.currentVersionLabel} <strong>{versionLabel(info?.currentVersion || currentVersion)}</strong></span>
            {info && !stale && <span>{labels.latestVersionLabel} <strong>{versionLabel(info.latestVersion)}</strong></span>}
          </div>
          <div className={styles.hint}>
            {!desktop ? labels.desktopOnlyHint : checking ? labels.checkingBtn : stale ? null :
              !info ? labels.uncheckedHint : !info.hasUpdate ? labels.upToDateHint :
                target ? asset : copy.unavailable}
          </div>
        </div>
        <div className={styles.actionRow}>
          <Button disabled={!actions.canCheck || installing} busy={checking} onClick={() => void actions.run("check")}>
            <RefreshCw size={12} aria-hidden />{checking ? labels.checkingBtn : labels.checkBtn}
          </Button>
          {target && !stale && !manual && (
            <Button ref={installButton} variant="primary" disabled={!actions.canInstall} busy={installing}
              onClick={actions.review}>
              <Download size={12} aria-hidden />{installing ? labels.installingBtn : labels.installBtn}
            </Button>
          )}
          {actions.release && (
            <Button disabled={!props.onOpenReleaseUrl || !!pending || installing || checking}
              onClick={() => void actions.run("release")}>
              <ExternalLink size={12} aria-hidden />{labels.openGithubBtn}
            </Button>
          )}
        </div>
      </div>
      {info?.releaseUrl && !actions.release && <div role="alert">{copy.invalidLink}</div>}
      {actions.linkError && <div className={styles.error} role="alert">{actions.linkError}</div>}
      {mac && info?.hasUpdate && <div className={styles.hint}>{copy.mac}</div>}
      {(installing || manual) && !error && (
        <div className={styles.progressRow} role="status" aria-live="polite">
          <div className={styles.progressMeta}>
            <span>{copy.progress[stage.stage]}</span>
            {stage.percent !== null && <span className={styles.mono}>{stage.percent}%</span>}
          </div>
          {!manual && <ProgressBar aria-label={copy.progress[stage.stage]} value={stage.percent} />}
        </div>
      )}
      {info?.hasUpdate && info.notes && !stale && (
        <div className={styles.section}>
          <Button aria-expanded={notesOpen} onClick={() => setExpanded(notesOpen ? null : info.latestVersion)}>
            {notesOpen ? <ChevronDown size={12} aria-hidden /> : <ChevronRight size={12} aria-hidden />}
            {notesOpen ? labels.notesToggleHide : labels.notesToggleShow}
          </Button>
          {notesOpen && <pre className={styles.notes}>{info.notes}</pre>}
        </div>
      )}
      <ConfirmDialog
        open={actions.reviewing}
        onOpenChange={open => { if (!open) actions.cancel(); }}
        returnFocusRef={installButton}
        title={copy.confirm}
        description={<>
          <strong>{versionLabel(info?.latestVersion)}</strong> · <bdi>{asset}</bdi>
          <p>{copy.impact}</p>
          {mac && <p>{copy.mac}</p>}
        </>}
        confirmLabel={labels.installBtn}
        cancelLabel={copy.cancel}
        onConfirm={() => { void actions.run("install"); }}
      />
    </section>
  );
}
