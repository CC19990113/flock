import { usePreferences } from "../../../../PreferencesContext";
import { UNCONFIRMED_STOP, type SyncRunState } from "../model";
import { syncMessages } from "./messages";
import styles from "./sync.module.css";

interface SyncAlertsProps {
  online: boolean;
  setupError: string | null;
  pollError?: SyncRunState["pollError"];
  onRetrySync?: () => void;
  onRetrySetup: () => void;
}

export function SyncAlerts({ online, setupError, pollError, onRetrySetup, onRetrySync }: SyncAlertsProps) {
  const { resolvedLocale, t } = usePreferences();
  const messages = syncMessages[resolvedLocale];
  return (
    <>
      {!online && <div role="alert" className={styles.error}>{messages.offline}</div>}
      {setupError !== null && (
        <div role="alert" className={styles.error}>
          {messages.setupFailed} {setupError}{" "}
          <button type="button" className="btn btn-sm" disabled={!online} onClick={onRetrySetup}>
            {messages.retrySetup}
          </button>
        </div>
      )}
      {pollError === UNCONFIRMED_STOP ? (
        <div role="alert" className={styles.error}>
          {messages.unconfirmedStop}{" "}
          {onRetrySync && (
            <button type="button" className="btn btn-sm" disabled={!online} onClick={onRetrySync}>
              {t.wizard.retrySyncBtn}
            </button>
          )}
        </div>
      ) : pollError != null && <div role="alert" className={styles.error}>{messages.pollFailed} {pollError}</div>}
    </>
  );
}
