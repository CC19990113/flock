import { type ReactNode } from "react";
import { ShieldAlert, ShieldCheck, ShieldX } from "lucide-react";
import { Button, Card, Chip } from "@heroui/react";
import { cn } from "@/lib/utils";

export type ConfirmationStatus = "pending" | "approved" | "denied" | "expired";
export type ConfirmationRisk = "low" | "medium" | "high";

export interface ConfirmationProps {
  title: ReactNode;
  description?: ReactNode;
  command?: string;
  details?: ReactNode;
  status?: ConfirmationStatus;
  risk?: ConfirmationRisk;
  approveLabel?: string;
  denyLabel?: string;
  statusLabel?: string;
  isSubmitting?: boolean;
  disabled?: boolean;
  onApprove?: () => void;
  onDeny?: () => void;
  className?: string;
}

const STATUS_CONFIG: Record<
  ConfirmationStatus,
  { color: "warning" | "success" | "danger" | "default"; label: string }
> = {
  pending: { color: "warning", label: "Pending" },
  approved: { color: "success", label: "Approved" },
  denied: { color: "danger", label: "Denied" },
  expired: { color: "default", label: "Expired" },
};

const RISK_COLOR: Record<ConfirmationRisk, "default" | "warning" | "danger"> = {
  low: "default",
  medium: "warning",
  high: "danger",
};

export function Confirmation({
  title,
  description,
  command,
  details,
  status = "pending",
  risk,
  approveLabel = "Approve",
  denyLabel = "Deny",
  statusLabel,
  isSubmitting = false,
  disabled = false,
  onApprove,
  onDeny,
  className,
}: ConfirmationProps) {
  const statusMeta = STATUS_CONFIG[status];
  const isPending = status === "pending";
  const controlsDisabled = disabled || isSubmitting;

  return (
    <Card
      data-slot="ai-confirmation"
      data-status={status}
      variant="secondary"
      className={cn(
        "w-full min-w-0 border border-border/80 bg-surface",
        status === "pending" && "border-warning/35",
        status === "approved" && "border-success/35",
        status === "denied" && "border-destructive/35",
        className,
      )}
    >
      <Card.Header className="flex flex-row items-start justify-between gap-2 pb-1">
        <div className="flex min-w-0 items-center gap-2">
          {status === "approved" ? (
            <ShieldCheck
              aria-hidden="true"
              className="h-4 w-4 shrink-0 text-success"
            />
          ) : status === "denied" ? (
            <ShieldX
              aria-hidden="true"
              className="h-4 w-4 shrink-0 text-destructive"
            />
          ) : (
            <ShieldAlert
              aria-hidden="true"
              className={cn(
                "h-4 w-4 shrink-0",
                status === "pending" ? "text-warning" : "text-muted-foreground",
              )}
            />
          )}
          <Card.Title className="truncate text-sm font-semibold text-foreground">
            {title}
          </Card.Title>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {risk && (
            <Chip size="sm" variant="soft" color={RISK_COLOR[risk]}>
              <Chip.Label className="capitalize">{risk}</Chip.Label>
            </Chip>
          )}
          <Chip size="sm" variant="soft" color={statusMeta.color}>
            <Chip.Label>{statusLabel ?? statusMeta.label}</Chip.Label>
          </Chip>
        </div>
      </Card.Header>

      {(description || command || details) && (
        <Card.Content className="flex flex-col gap-2 pt-1">
          {description && (
            <Card.Description className="text-xs leading-relaxed text-muted-foreground">
              {description}
            </Card.Description>
          )}
          {command && (
            <pre className="max-h-40 overflow-auto rounded-lg border border-border/70 bg-background/70 px-2.5 py-2 font-mono text-[11.5px] leading-relaxed text-foreground">
              <code>{command}</code>
            </pre>
          )}
          {details}
        </Card.Content>
      )}

      {isPending && (onApprove || onDeny) && (
        <Card.Footer className="flex items-center justify-end gap-2 pt-2">
          {onDeny && (
            <Button
              type="button"
              size="sm"
              variant="danger-soft"
              isDisabled={controlsDisabled}
              onPress={onDeny}
            >
              {denyLabel}
            </Button>
          )}
          {onApprove && (
            <Button
              type="button"
              size="sm"
              variant="primary"
              isDisabled={controlsDisabled}
              onPress={onApprove}
            >
              {approveLabel}
            </Button>
          )}
        </Card.Footer>
      )}
    </Card>
  );
}
