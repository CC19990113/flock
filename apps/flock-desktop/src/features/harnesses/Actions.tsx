import { Eye, Play, RotateCcw } from "lucide-react";
import { Badge, Button, Field, SelectDropdown, UiSwitch, UiTooltip } from "../../components/ui";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import type { DispatchPreference, HarnessDetection, PeerStatusSummary } from "../../types";
import { supportsSkip, writableTarget } from "./changes";
import { canReviewRollback } from "./integration";
import { getInboundModeInfo, harnessMessages } from "./messages";
import type { useHarnessOperations } from "./useHarnessOperations";
import styles from "./harnesses.module.css";

type Operations = ReturnType<typeof useHarnessOperations>;

export function BatchActions({ operations }: { operations: Operations }) {
  const { t: { harnesses: t } } = usePreferences();
  const { review, disabled, canApply, canRollback, hasPending } = operations;
  return (
    <>
      <Button disabled={disabled || !canApply}
        onClick={e => review({ action: "applyHarness" }, e.currentTarget)}>
        <Eye size={16} aria-hidden />{t.previewDiffAll}
      </Button>
      <Button variant="primary" disabled={disabled || !hasPending}
        onClick={e => review({ action: "applyHarness", onlyNew: true }, e.currentTarget)}>
        <Play size={16} aria-hidden />{t.applyAll}
      </Button>
      <Button variant="danger" disabled={disabled || !canRollback}
        onClick={e => review({ action: "rollbackHarness" }, e.currentTarget)}>
        <RotateCcw size={16} aria-hidden />{t.rollbackAll}
      </Button>
    </>
  );
}

interface ActionProps {
  h: HarnessDetection;
  peer?: PeerStatusSummary;
  inboundMode?: PeerStatusSummary["inbound_mode"];
  disabled: boolean;
  review: Operations["review"];
}

export function HarnessActions({ h, peer, inboundMode, disabled, review }: ActionProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = t.harnesses;
  const { id } = h;
  const target = writableTarget(h);
  if (!target) return <Badge>{h.phase2 ? labels.phase2Badge : harnessMessages[resolvedLocale].readOnly}</Badge>;
  const mode = peer?.permissions.dispatch_preference ?? "app_first";
  const skip = Boolean(peer?.permissions.skip_permissions);
  const dual = h.supports_cli && h.supports_gui;
  const inbound = getInboundModeInfo(inboundMode ?? peer?.inbound_mode, resolvedLocale);
  const dispatchId = "harness-mode-" + id;
  const skipId = "harness-skip-" + id;

  return (
    <div className={styles.actions}>
      <div className={styles.row}>
        <Button variant={h.applied ? "default" : "primary"} disabled={disabled || !h.installed}
          onClick={e => review({ action: "applyHarness", id, onlyNew: !h.applied }, e.currentTarget)}>
          <Eye size={16} aria-hidden />{h.applied ? labels.viewConfig : labels.apply}
        </Button>
        {canReviewRollback(h) && (
          <Button variant="danger" disabled={disabled}
            onClick={e => review({ action: "rollbackHarness", id }, e.currentTarget)}>
            <RotateCcw size={16} aria-hidden />{h.applied ? labels.rollback : harnessMessages[resolvedLocale].cleanup}
          </Button>
        )}
      </div>
      {peer && (dual || supportsSkip(h) || inbound) && (
        <div className={styles.options}>
          <div className={styles.row}>
            <strong>{peer.display_name || peer.id} <bdi>({peer.id})</bdi></strong>
            {inbound && (
              <Badge
                className={styles.modePill}
                data-inbound-mode={inbound.mode}
                title={inbound.mode}
                aria-label={`${inbound.label} (${inbound.mode})`}
                tone={inbound.mode === "push_gui" ? "success" : inbound.mode === "push_cli" ? "info" : "warning"}
              >
                {inbound.label}
              </Badge>
            )}
          </div>
          {dual && (
            <Field htmlFor={dispatchId} label={labels.dispatchModeLabel}
              hint={mode === "app_only" && h.installed && !h.running_gui ? labels.waitingAppBadge :
                mode === "app_first" && h.running_gui && h.running_cli ? labels.cliStandbyTooltip : undefined}>
              <SelectDropdown value={mode} disabled={disabled} ariaLabel={labels.dispatchModeLabel}
                options={Object.entries(labels.dispatchModes).map(([value, label]) => ({ value, label }))}
                onChange={value => review(
                  { action: "dispatch", id, mode: value as DispatchPreference },
                  document.getElementById(dispatchId),
                )} />
            </Field>
          )}
          {supportsSkip(h) && (
            <div className={styles.row}>
              <UiSwitch id={skipId} checked={skip} disabled={disabled}
                ariaLabel={labels.skipPermissionsLabel}
                onCheckedChange={enabled => review(
                  { action: "skip", id, enabled }, document.getElementById(skipId),
                )} />
              <UiTooltip content={fmt(t.roster.skipPermissionsDesc, {
                flags: t.roster.skipPermissionsFlags[target] ?? "",
              })}>
                <label htmlFor={skipId}>{labels.skipPermissionsLabel}</label>
              </UiTooltip>
              {skip && <Badge tone="warning">{labels.skipPermissionsBadge}</Badge>}
            </div>
          )}
        </div>
      )}
      {!peer && inbound && (
        <div className={styles.modeRow}>
          <Badge
            className={styles.modePill}
            data-inbound-mode={inbound.mode}
            title={inbound.mode}
            aria-label={`${inbound.label} (${inbound.mode})`}
            tone={inbound.mode === "push_gui" ? "success" : inbound.mode === "push_cli" ? "info" : "warning"}
          >
            {inbound.label}
          </Badge>
        </div>
      )}
    </div>
  );
}
