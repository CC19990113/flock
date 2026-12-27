import {
  useId, useLayoutEffect, useRef, useSyncExternalStore,
  type ReactElement, type RefObject,
} from "react";
import { ShieldAlert } from "lucide-react";
import { Badge, Button, CodeBlock, Dialog } from "../../../../components/ui";
import { usePreferences } from "../../../../PreferencesContext";
import { fmt } from "../../../../i18n";
import type { AssetMutationResult } from "../../../../types";
import type { createMutationGuard, MutationRequest, MutationSnapshot } from "../model";
import { mutationMessages } from "./messages";
import styles from "./MutationDialog.module.css";

export type MutationGuard<T extends object = object> = ReturnType<typeof createMutationGuard<T>>;

export interface MutationDialogProps<T extends object = object> {
  /** Scope-owned guard. Call guard.prepare(requests) to open the review. */
  guard: MutationGuard<T>;
  /** Current draft DTOs, never derived from the displayed preview. */
  requests: readonly MutationRequest<T>[];
  disabled?: boolean;
  title?: string;
  confirmLabel?: string;
  returnFocusRef?: RefObject<HTMLElement | null>;
  onClose?: () => void;
  /** Called once after a write attempt, including a partial or failed batch. */
  onResult?: (result: MutationSnapshot<T>) => void;
  /** Inject the asset preview body. Harness diffs use the built-in code block. */
  children?: (preview: AssetMutationResult, request: MutationRequest<T>) => ReactElement | null;
}

type Labels = typeof mutationMessages.en;
type Item = MutationSnapshot["items"][number];

function describe(request: MutationRequest, t: Labels) {
  if (request.action === "confirm") {
    const { operation, target } = request;
    switch (operation) {
      case "enableSkipPermissions":
      case "deleteMcp":
      case "deleteSkill":
      case "resetPreferences":
      case "clearCommandLogs":
        return { label: t[operation], target };
      default:
        return { label: operation, target };
    }
  }
  const label = t[request.action];
  if ("target" in request) return { label, target: request.target };
  const target = request.action === "adoptMcp" || request.action === "rollbackMcp"
    ? request.params.server_id : request.params.skill_id;
  return { label, target: target ?? t.all };
}

export function SkipPermissionsWarning({ id }: { id?: string }) {
  const t = mutationMessages[usePreferences().resolvedLocale];
  return (
    <div className={styles.warning} id={id} role="alert">
      <ShieldAlert size={20} aria-hidden="true" />
      <div>
        <strong>{t.enableSkipPermissions}</strong>
        <p>{t.risk}</p>
      </div>
    </div>
  );
}

function Scope({ request, t }: { request: MutationRequest; t: Labels }) {
  if (request.action === "confirm") return <p>{request.impact}</p>;
  if ("target" in request) return null;
  const params = request.params;
  return (
    <dl className={styles.scope}>
      {"source_harness" in params ? (
        <>
          <dt>{t.source}</dt><dd>{params.source_harness}</dd>
          <dt>{t.peers}</dt><dd>{params.enabled_peers.join(", ") || t.none}</dd>
          <dt>{t.takeover}</dt><dd>{params.take_over_harnesses.join(", ") || t.none}</dd>
        </>
      ) : (
        <><dt>{t.harness}</dt><dd>{params.harness ?? t.all}</dd></>
      )}
    </dl>
  );
}

const tones = {
  pending: "neutral", ready: "info", unchanged: "neutral", succeeded: "success", failed: "danger",
} as const;

function ReviewItem({ item, t, body }: { item: Item; t: Labels; body: ReactElement | null }) {
  const { label, target } = describe(item.request, t);
  // Never present the successful dry run as the result of a failed write.
  const data = item.status === "failed" ? undefined : item.result ?? item.preview;
  return (
    <li className={styles.item}>
      <div className={styles.header}>
        <strong>{label}</strong>
        <bdi className={styles.target}>{target}</bdi>
        <Badge tone={tones[item.status]}>{item.status === "ready" ? t.reviewed : t[item.status]}</Badge>
      </div>
      <Scope request={item.request} t={t} />
      {item.error && <p className={styles.error}>{item.error}</p>}
      {data && "target" in data && (
        <>
          <p>{data.message}</p>
          {data.needs_restart && <Badge tone="warning">{t.restart}</Badge>}
          {data.backup_path && <p>{t.backup} <bdi>{data.backup_path}</bdi></p>}
          {data.diff_preview && <CodeBlock code={data.diff_preview} language={t.diff} />}
        </>
      )}
      {data && "actions" in data && (body ?? <p>{data.message}</p>)}
    </li>
  );
}

export function MutationDialog<T extends object = object>({
  guard, requests, disabled = false, title, confirmLabel, returnFocusRef, onClose, onResult, children,
}: MutationDialogProps<T>) {
  const t = mutationMessages[usePreferences().resolvedLocale];
  const review = useSyncExternalStore(guard.subscribe, guard.getSnapshot, guard.getSnapshot);
  const { items, status } = review;
  const summary = useRef<HTMLParagraphElement>(null);
  const summaryId = useId();
  const warningId = useId();
  const writing = status === "writing";
  const reviewing = status === "ready" || status === "previewing" || status === "unchanged";
  const stale = reviewing && (disabled || !guard.matches(review, requests));
  const failure = status === "partial" || status === "failed";

  // Invalidate before paint, including when edits arrive during a slow dry run.
  // Result screens must survive the parent's post-write refresh of the draft.
  useLayoutEffect(() => {
    if (stale && guard.getSnapshot() === review && guard.invalidate()) onClose?.();
  }, [guard, review, stale, onClose]);

  useLayoutEffect(() => {
    if (status === "succeeded" || failure) summary.current?.focus();
  }, [status, failure]);

  if (status === "idle" || stale) return null;

  const risk = (reviewing || writing) && items.some(({ request }) =>
    request.action === "confirm" && request.operation === "enableSkipPermissions"
  );
  const bodies = items.map(({ preview, request }) =>
    reviewing && preview && "actions" in preview ? children?.(preview, request) ?? null : null
  );
  const missing = status === "ready" && items.some(({ preview, status: state }, i) =>
    state === "ready" && preview && "actions" in preview && !bodies[i]
  );
  const danger = items.some(({ request }) => request.action !== "applyHarness");
  const count = items.filter((item) => item.status === "ready").length;
  const canConfirm = status === "ready" && !disabled && !missing;

  function close() {
    if (guard.getSnapshot() === review && guard.cancel()) onClose?.();
  }

  async function submit() {
    if (!canConfirm) return;
    const outcome = await guard.confirm(review, requests);
    if (outcome && guard.getSnapshot() === outcome) onResult?.(outcome);
  }

  return (
    <Dialog
      open
      title={title ?? (reviewing || writing ? t.review : t.outcome)}
      onOpenChange={(open) => { if (!open) close(); }}
      busy={writing}
      returnFocusRef={returnFocusRef}
      footer={
        <>
          <Button onClick={close} disabled={writing}>
            {(reviewing && status !== "unchanged") || writing ? t.cancel : t.close}
          </Button>
          {(status === "ready" || writing) && (
            <Button
              variant={danger ? "danger" : "primary"}
              busy={writing}
              disabled={!canConfirm}
              aria-describedby={risk ? summaryId + " " + warningId : summaryId}
              onClick={submit}
            >
              {risk && items.length === 1 ? t.enable : confirmLabel ?? t.confirm}
            </Button>
          )}
        </>
      }
    >
      <div className={styles.review}>
        <p
          id={summaryId}
          ref={summary}
          tabIndex={-1}
          role={failure || missing ? "alert" : "status"}
          className={styles.summary}
        >
          {missing ? t.unavailable : fmt(t[status], { count })}
          {failure && " " + t.recheck}
        </p>
        {risk && <SkipPermissionsWarning id={warningId} />}
        <ul className={styles.list}>
          {items.map((item, index) => (
            <ReviewItem key={index} item={item} t={t} body={bodies[index]} />
          ))}
        </ul>
      </div>
    </Dialog>
  );
}
