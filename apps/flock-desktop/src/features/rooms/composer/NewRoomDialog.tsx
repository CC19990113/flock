import { useId, useMemo, useState } from "react";
import { Button, Dialog, Field, MultiSelectDropdown, UiSwitch } from "../../../components/ui";
import { getMessages } from "../../../i18n";
import { useSettingsCenter } from "../../../app/SettingsCenter";
import { canSubmitWorktree, useModuleActive } from "../../modules";
import { getComposerMessages, type ComposerLocale } from "./messages";
import {
  collectWorkspaceCandidates,
  type ComposerPeer,
  type ComposerSession,
  type CreateRoomPayload,
} from "./model";
import styles from "./Composer.module.css";

export interface NewRoomDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  peers: readonly ComposerPeer[];
  sessions?: readonly ComposerSession[];
  defaultCwd?: string;
  onCreateRoom: (payload: CreateRoomPayload) => void | Promise<void>;
  locale?: ComposerLocale;
  error?: string | null;
  busy?: boolean;
}

function errorMessage(error: unknown, fallback: string) {
  return error instanceof Error && error.message.trim() ? error.message : fallback;
}

function safeIdPart(value: string) {
  return value.replace(/[^A-Za-z0-9_-]+/g, "-") || "item";
}

export function NewRoomDialog({
  open,
  onOpenChange,
  peers,
  sessions = [],
  defaultCwd = "",
  onCreateRoom,
  locale = "en",
  error,
  busy = false,
}: NewRoomDialogProps) {
  const messages = getComposerMessages(locale);
  const modMsg = getMessages(locale === "zh" ? "zh-CN" : "en").modules;
  const { openSettings } = useSettingsCenter();
  const worktreeModuleActive = useModuleActive("worktree");
  const instanceId = safeIdPart(useId());
  const fieldId = (suffix: string) => `${instanceId}-${suffix}`;
  const [selectedPeers, setSelectedPeers] = useState<string[]>([]);
  const [title, setTitle] = useState("");
  const [firstMessage, setFirstMessage] = useState("");
  const [cwd, setCwd] = useState(defaultCwd);
  const [worktreeEnabled, setWorktreeEnabled] = useState(false);
  const [worktreeName, setWorktreeName] = useState("");
  const [branch, setBranch] = useState("");
  const [repoRoot, setRepoRoot] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const workspaceCandidates = useMemo(() => collectWorkspaceCandidates(sessions), [sessions]);
  const peerOptions = useMemo(() => peers
    .filter(peer => peer.id.trim().toLocaleLowerCase() !== "human")
    .map(peer => ({
      value: peer.id,
      label: peer.display_name.trim() || peer.id,
      description: peer.id,
    })), [peers]);
  const submittingNow = submitting || busy;
  const worktreeInvalid = worktreeEnabled && !worktreeName.trim();
  const blocked = !canSubmitWorktree(worktreeEnabled, worktreeModuleActive);
  const canCreate = selectedPeers.length > 0 && !blocked && !worktreeInvalid && !submittingNow;
  const blockedHint = (modMsg as typeof modMsg & { worktreeBlocked?: string }).worktreeBlocked;
  const displayError = blocked ? blockedHint ?? modMsg.gatingWorktreeHint : localError ?? error;

  async function submit() {
    if (submittingNow || blocked || !canSubmitWorktree(worktreeEnabled)) return;
    if (!canCreate) {
      setLocalError(selectedPeers.length ? messages.validationWorktreeName : messages.validationPeer);
      return;
    }
    setSubmitting(true);
    setLocalError(null);
    try {
      await onCreateRoom({
        members: [...selectedPeers],
        ...(title.trim() ? { title: title.trim() } : {}),
        ...(firstMessage.trim() ? { first_message: firstMessage } : {}),
        ...(cwd.trim() ? { cwd: cwd.trim() } : {}),
        ...(worktreeEnabled ? {
          worktree: {
            name: worktreeName.trim(),
            ...(branch.trim() ? { branch: branch.trim() } : {}),
            ...(repoRoot.trim() ? { repo_root: repoRoot.trim() } : {}),
          },
        } : {}),
      });
      setSelectedPeers([]);
      setTitle("");
      setFirstMessage("");
      setCwd("");
      setWorktreeEnabled(false);
      setWorktreeName("");
      setBranch("");
      setRepoRoot("");
      onOpenChange(false);
    } catch (createError) {
      setLocalError(errorMessage(createError, messages.createError));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={next => {
        if (next) setLocalError(null);
        onOpenChange(next);
      }}
      title={messages.newRoom}
      busy={submittingNow}
      footer={(
        <div className={styles.dialogFooter}>
          <Button type="button" variant="ghost" onClick={() => onOpenChange(false)} disabled={submittingNow}>
            {messages.cancel}
          </Button>
          <Button type="button" variant="primary" busy={submittingNow} disabled={!canCreate} onClick={() => void submit()}>
            {messages.create}
          </Button>
        </div>
      )}
    >
      <div className={styles.dialogBody}>
        <Field
          label={messages.peers}
          htmlFor={fieldId("peers")}
          hint={messages.selectPeerHint}
          error={!selectedPeers.length ? messages.validationPeer : undefined}
        >
          <MultiSelectDropdown
            id={fieldId("peers")}
            values={selectedPeers}
            onChange={setSelectedPeers}
            options={peerOptions}
            placeholder={messages.peers}
            emptyText={messages.noMatches}
            ariaLabel={messages.peers}
            aria-invalid={!selectedPeers.length || undefined}
          />
        </Field>

        <Field label={messages.roomTitle} htmlFor={fieldId("title")}>
          <input
            id={fieldId("title")}
            className={styles.control}
            value={title}
            onChange={event => setTitle(event.currentTarget.value)}
            disabled={submittingNow}
          />
        </Field>

        <Field label={messages.firstMessage} htmlFor={fieldId("first-message")}>
          <textarea
            id={fieldId("first-message")}
            className={styles.control}
            rows={4}
            value={firstMessage}
            onChange={event => setFirstMessage(event.currentTarget.value)}
            disabled={submittingNow}
          />
        </Field>

        <Field label={messages.workspace} htmlFor={fieldId("cwd")}>
          <input
            id={fieldId("cwd")}
            className={styles.control}
            value={cwd}
            onChange={event => setCwd(event.currentTarget.value)}
            list={fieldId("workspaces")}
            disabled={submittingNow}
          />
        </Field>

        {worktreeModuleActive || worktreeEnabled ? (
          <>
            <div className={styles.switchRow}>
              <UiSwitch
                id={fieldId("worktree")}
                checked={worktreeEnabled}
                onCheckedChange={setWorktreeEnabled}
                disabled={submittingNow}
                ariaLabel={messages.worktreeIsolation}
              />
              <div>
                <label htmlFor={fieldId("worktree")}>{messages.worktreeIsolation}</label>
                <div className={styles.fieldHint}>{messages.worktreeHint}</div>
              </div>
            </div>

            {worktreeEnabled && (
              <div className={styles.worktreeFields}>
                <Field label={messages.worktreeName} htmlFor={fieldId("worktree-name")} error={worktreeInvalid ? messages.validationWorktreeName : undefined}>
                  <input
                    id={fieldId("worktree-name")}
                    className={styles.control}
                    value={worktreeName}
                    onChange={event => setWorktreeName(event.currentTarget.value)}
                    disabled={submittingNow}
                    aria-invalid={worktreeInvalid || undefined}
                  />
                </Field>
                <Field label={messages.branch} htmlFor={fieldId("branch")}>
                  <input
                    id={fieldId("branch")}
                    className={styles.control}
                    value={branch}
                    onChange={event => setBranch(event.currentTarget.value)}
                    disabled={submittingNow}
                  />
                </Field>
                <Field label={messages.repoRoot} htmlFor={fieldId("repo-root")}>
                  <input
                    id={fieldId("repo-root")}
                    className={styles.control}
                    value={repoRoot}
                    onChange={event => setRepoRoot(event.currentTarget.value)}
                    list={fieldId("workspaces")}
                    disabled={submittingNow}
                  />
                </Field>
              </div>
            )}
          </>
        ) : (
          <div className={styles.switchRow}>
            <div className={styles.fieldHint}>
              <span>{modMsg.gatingWorktreeHint} </span>
              <Button
                type="button"
                variant="ghost"
                onClick={() => {
                  onOpenChange(false);
                  openSettings("modules");
                }}
              >
                {modMsg.openModulesSettings}
              </Button>
            </div>
          </div>
        )}

        <datalist id={fieldId("workspaces")}>
          {workspaceCandidates.map(candidate => <option key={candidate} value={candidate} />)}
        </datalist>
        {displayError && <div className={styles.error} role="alert">{displayError}</div>}
      </div>
    </Dialog>
  );
}
