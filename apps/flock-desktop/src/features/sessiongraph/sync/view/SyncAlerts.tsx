import { usePreferences } from "../../../../PreferencesContext";
import { syncMessages } from "./messages";
import styles from "./sync.module.css";

interface SyncAlertsProps {
  online: boolean;
  setupError: string | null;
  pollError?: string | null;
  onRetrySetup: () => void;
}

export function SyncAlerts({ online, setupError, pollError, onRetrySetup }: SyncAlertsProps) {
  const { resolvedLocale } = usePreferences();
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
      {pollError != null && <div role="alert" className={styles.error}>{messages.pollFailed} {pollError}</div>}
    </>
  );
}
