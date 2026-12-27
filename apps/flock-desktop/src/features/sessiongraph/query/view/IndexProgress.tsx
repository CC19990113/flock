import { ProgressBar } from "../../../../components/ui";
import { usePreferences } from "../../../../PreferencesContext";
import type { SyncProgress } from "../../sync/model";
import { useQueryMessages } from "./messages";
import styles from "./query.module.css";

export function IndexProgress({ sync }: { sync: SyncProgress }) {
  const { t } = usePreferences();
  const { m } = useQueryMessages();
  return (
    <>
      {sync.running && <>
        <span role="status">{t.wizard.phaseLabels[sync.phase ?? ""] ?? m.syncing}
          {sync.value != null && " " + sync.value + "%"}</span>
        <ProgressBar aria-label={m.syncing} value={sync.value} />
      </>}
      {sync.phase === "error" && <div role="alert" className={styles.problem}>{sync.error || m.syncingError}</div>}
    </>
  );
}
