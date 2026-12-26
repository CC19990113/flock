import { usePreferences } from "../../../PreferencesContext";
import { Button, Dialog } from "../../../components/ui";
import { getRosterViewMessages } from "./messages";
import type { useRosterEditor } from "./useRosterEditor";
import styles from "./RosterPage.module.css";

export function RosterLeaveDialog({
  open, busy, stay, discard, save,
}: ReturnType<typeof useRosterEditor>["leaveDialog"]) {
  const { resolvedLocale } = usePreferences();
  const messages = getRosterViewMessages(resolvedLocale);
  return (
    <Dialog
      open={open}
      onOpenChange={next => { if (!next) stay(); }}
      title={messages.unsavedTitle}
      busy={busy}
      footer={
        <div className={styles.actions}>
          <Button disabled={busy} onClick={stay}>{messages.stayHere}</Button>
          <Button variant="danger" disabled={busy} onClick={discard}>{messages.discardAndContinue}</Button>
          <Button variant="primary" busy={busy} onClick={save}>{messages.saveAndContinue}</Button>
        </div>
      }
    >
      <p className={styles.muted}>{messages.unsavedDescription}</p>
    </Dialog>
  );
}
