import { useRef } from "react";
import { BookOpen, Database, RefreshCw, ShieldCheck, Stethoscope } from "lucide-react";
import { AsyncState, Badge, Button, UiTooltip } from "../../components/ui";
import { handleExternalLinkClick } from "../../lib/externalUrl";
import { usePreferences } from "../../PreferencesContext";
import { useDesktop, type LegacyPageProps } from "../../runtime";
import { AssetList } from "../assets/catalog/view";
import { DoctorReport } from "./DoctorReport";
import { BatchActions, HarnessActions } from "./Actions";
import { localPeer } from "./changes";
import { harnessMessages } from "./messages";
import { useHarnessOperations } from "./useHarnessOperations";
import styles from "./harnesses.module.css";

type Props = LegacyPageProps["harnesses"];

export function HarnessesPage(props: Props) {
  const desktop = useDesktop();
  return <Workspace key={desktop.scopeId} {...props} online={desktop.online && props.online} />;
}

function Workspace(props: Props) {
  const { online, onOpenWizard, onSavePeer, peers, peerAvatars } = props;
  const { t, resolvedLocale } = usePreferences();
  const labels = t.harnesses;
  const m = harnessMessages[resolvedLocale];
  const doctorButton = useRef<HTMLButtonElement>(null);
  const operations = useHarnessOperations(props);
  const { busy, checking, resource, disabled, doctor, closeDoctor, review } = operations;
  const loading = resource.status === "loading" || resource.refreshing;
  const empty = <div><strong>{labels.emptyTitle}</strong><p>{labels.emptyDesc}</p></div>;

  return (
    <div className={`page-scroll ${styles.page}`}>
      <header className={styles.header}>
        <div className={styles.titleGroup}>
          <h2 className={styles.title}>{t.app.tabs.harnesses.title}</h2>
          <a
            className={styles.docsLink}
            href={m.docsUrl}
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
          >
            <BookOpen size={13} aria-hidden />{m.docsLinkLabel}
          </a>
        </div>
        <div className={styles.row}>
          {onOpenWizard && (
            <UiTooltip content={t.settings.sessiongraphDesc}>
              <Button disabled={!online || busy} onClick={onOpenWizard}>
                <Database size={16} aria-hidden />{t.settings.setupSourcesBtn}
              </Button>
            </UiTooltip>
          )}
          <Button ref={doctorButton} title={!doctor ? m.awaiting : undefined} disabled={!online || busy} busy={checking} onClick={() => void operations.check()}>
            <Stethoscope size={16} aria-hidden />{labels.doctor}
          </Button>
          <Button disabled={!online || busy} busy={online && loading} onClick={() => void resource.retry()}>
            <RefreshCw size={16} aria-hidden />{labels.refresh}
          </Button>
        </div>
      </header>

      <div className={styles.safetyStrip} role="note">
        <span className={styles.safetyBadge}>
          <ShieldCheck className={styles.safetyIcon} size={14} aria-hidden />
          {m.zeroInterferenceBadge}
        </span>
        <p className={styles.scope}>{m.scope}</p>
      </div>

      <div role="group" aria-label={labels.allTargetsLabel} className={styles.row}>
        <BatchActions operations={operations} />
      </div>
      {!online && <div role="status"><Badge tone="warning">{m.offline}</Badge></div>}
      {online && <AsyncState resource={resource} empty={empty}>{() => null}</AsyncState>}
      {!!resource.data?.length && (
        <div className={styles.catalog}>
          <AssetList
            snapshot={{ kind: "harness", harnesses: resource.data }}
            peerAvatars={peerAvatars}
            busy={busy}
            renderActions={row => {
              if (row.kind !== "harness") return null;
              const peer = localPeer(row.data, peers);
              return (
                <HarnessActions
                  h={row.data}
                  peer={onSavePeer ? peer : undefined}
                  inboundMode={peer?.inbound_mode}
                  disabled={disabled}
                  review={review}
                />
              );
            }}
          />
        </div>
      )}

      {operations.dialog}
      {doctor && (
        <DoctorReport state={doctor} returnFocusRef={doctorButton} retry={operations.check} close={closeDoctor} />
      )}
    </div>
  );
}
