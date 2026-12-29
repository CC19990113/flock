import { useMemo, useState } from "react";
import {
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  ExternalLink,
  FileDiff,
  HelpCircle,
  Loader2,
  ShieldAlert,
  Terminal,
  Wrench,
  X,
  XCircle,
} from "lucide-react";
import { formatTimestamp } from "@/api";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card } from "@/components/ui/card";
import {
  CollapsibleRoot,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/Collapsible";
import { Input } from "@/components/ui/input";
import { PeerAvatar } from "@/components/ui/PeerIdentity";
import { getHarnessShortLabel, resolvePeerHarnessKind } from "@/harnesses";
import { cn } from "@/lib/utils";
import { usePreferences } from "@/PreferencesContext";
import type { PeerStatusSummary } from "@/types";
import { getApprovalLabels } from "./labels";
import type {
  ResolveApprovalHandler,
  RoomApproval,
  RoomApprovalDecision,
  RoomApprovalKind,
  RoomApprovalScope,
  RoomApprovalStatus,
} from "./types";

export interface RoomApprovalCardProps {
  approval: RoomApproval;
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  disabled?: boolean;
  defaultExpanded?: boolean;
  onResolveApproval?: ResolveApprovalHandler;
  onOpenInApp?: (peerId: string, sessionId?: string | null) => void;
  className?: string;
}

const KIND_ICON: Record<RoomApprovalKind, typeof Terminal> = {
  command: Terminal,
  file_change: FileDiff,
  permissions: ShieldAlert,
  elicitation: HelpCircle,
  custom: Wrench,
};

const STATUS_DOT: Record<RoomApprovalStatus, string> = {
  pending: "bg-blue-500 shadow-[0_0_0_3px_rgba(59,130,246,0.22)] animate-pulse",
  approved: "bg-emerald-500",
  denied: "bg-rose-500",
  expired: "bg-muted-foreground/50",
};

const STATUS_BADGE_CLASS: Record<RoomApprovalStatus, string> = {
  pending: "bg-blue-500/12 text-blue-600 dark:text-blue-400 border-blue-500/25",
  approved:
    "bg-emerald-500/12 text-emerald-700 dark:text-emerald-400 border-emerald-500/25",
  denied: "bg-rose-500/12 text-rose-700 dark:text-rose-400 border-rose-500/25",
  expired: "bg-muted text-muted-foreground border-border",
};

function formatPayloadJson(raw?: string | null): string | null {
  if (!raw || !raw.trim()) return null;
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return raw;
  }
}

export function RoomApprovalCard({
  approval,
  peers,
  peerAvatars,
  disabled = false,
  defaultExpanded,
  onResolveApproval,
  onOpenInApp,
  className,
}: RoomApprovalCardProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = getApprovalLabels(resolvedLocale);
  const [note, setNote] = useState(approval.decision_note ?? "");
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [detailOpen, setDetailOpen] = useState(
    defaultExpanded ?? (approval.status === "pending" && approval.detail.length <= 600),
  );
  const [payloadOpen, setPayloadOpen] = useState(false);

  const isPending = approval.status === "pending";
  const peer = peers.find((p) => p.id === approval.peer_id);
  const harnessKind = peer || approval.peer_id
    ? resolvePeerHarnessKind(approval.peer_id, peers)
    : null;
  const avatarUrl = peerAvatars?.[approval.peer_id];
  const KindIcon = KIND_ICON[approval.kind] ?? Wrench;
  const formattedPayload = useMemo(
    () => formatPayloadJson(approval.payload_json),
    [approval.payload_json],
  );
  const hasDetail = Boolean(approval.detail && approval.detail.trim());

  async function submit(decision: RoomApprovalDecision, scope: RoomApprovalScope) {
    if (!onResolveApproval || disabled || busyAction || !isPending) return;
    const actionKey = `${decision}:${scope}`;
    const trimmedNote = note.trim();
    setBusyAction(actionKey);
    setError(null);
    try {
      await onResolveApproval(approval.id, {
        decision,
        scope,
        ...(trimmedNote ? { note: trimmedNote } : {}),
      });
    } catch (cause) {
      setError(
        cause instanceof Error && cause.message
          ? cause.message
          : labels.actionFailed,
      );
    } finally {
      setBusyAction(null);
    }
  }

  const StatusIcon =
    approval.status === "approved"
      ? CheckCircle2
      : approval.status === "denied"
        ? XCircle
        : Clock;

  return (
    <Card
      data-approval-id={approval.id}
      data-approval-status={approval.status}
      data-approval-source={approval.source}
      className={cn(
        "relative min-w-0 max-w-full overflow-hidden rounded-xl border bg-card transition-colors",
        isPending
          ? "border-blue-500/35 shadow-[0_6px_24px_-12px_rgba(59,130,246,0.35)]"
          : "border-border/70 bg-card/70 opacity-90",
        className,
      )}
    >
      {/* Subtle top blue accent line for pending approvals */}
      {isPending && (
        <div
          aria-hidden="true"
          className="h-[2px] w-full bg-gradient-to-r from-blue-500 via-indigo-500 to-purple-500/80"
        />
      )}

      <div className="flex flex-col gap-3 p-3.5 sm:p-4">
        {/* Header row: blue dot + agent identity + source/kind/status badges */}
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <span
              aria-hidden="true"
              className={cn("h-2.5 w-2.5 shrink-0 rounded-full", STATUS_DOT[approval.status])}
            />
            {approval.peer_id && (
              <div className="flex min-w-0 items-center gap-1.5">
                <PeerAvatar
                  peerId={approval.peer_id}
                  harnessKind={harnessKind}
                  avatarUrl={avatarUrl}
                  size={20}
                />
                <span className="truncate text-xs font-semibold text-foreground">
                  @{approval.peer_id}
                </span>
              </div>
            )}
            {harnessKind && harnessKind !== "remote" && (
              <Badge
                variant="secondary"
                className="h-5 rounded-md px-1.5 text-[10px] font-medium"
              >
                {getHarnessShortLabel(t, harnessKind)}
              </Badge>
            )}
            <Badge
              variant="outline"
              className="h-5 gap-1 rounded-md border-border/80 px-1.5 text-[10px] font-medium text-muted-foreground"
            >
              <KindIcon className="h-3 w-3 shrink-0" aria-hidden="true" />
              {labels.kind[approval.kind] ?? approval.kind}
            </Badge>
            <Badge
              variant="outline"
              className="h-5 rounded-md border-border/70 px-1.5 text-[10px] font-normal text-muted-foreground"
            >
              {labels.source[approval.source] ?? approval.source}
            </Badge>
          </div>

          <div className="flex items-center gap-2">
            <Badge
              variant="outline"
              className={cn(
                "h-5 gap-1 rounded-full px-2 text-[10px] font-medium",
                STATUS_BADGE_CLASS[approval.status],
              )}
            >
              {!isPending && <StatusIcon className="h-3 w-3 shrink-0" aria-hidden="true" />}
              {labels.status[approval.status] ?? approval.status}
            </Badge>
            <span className="text-[11px] tabular-nums text-muted-foreground">
              {formatTimestamp(
                approval.resolved_at ?? approval.created_at,
                resolvedLocale,
              )}
            </span>
          </div>
        </div>

        {/* Title */}
        <div className="min-w-0">
          <h4 className="min-w-0 max-w-full break-words text-sm font-semibold leading-snug text-foreground [overflow-wrap:anywhere]">
            {approval.title}
          </h4>
          {approval.session_id && (
            <p className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground">
              {labels.sessionLabel}: {approval.session_id}
            </p>
          )}
        </div>

        {/* Collapsible detail preview */}
        {hasDetail && (
          <CollapsibleRoot open={detailOpen} onOpenChange={setDetailOpen}>
            <CollapsibleTrigger asChild>
              <button
                type="button"
                className="inline-flex h-7 items-center gap-1 rounded-md px-1.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-muted/70 hover:text-foreground"
              >
                {detailOpen ? (
                  <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
                ) : (
                  <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
                )}
                <span>{detailOpen ? labels.hideDetail : labels.showDetail}</span>
              </button>
            </CollapsibleTrigger>
            <CollapsibleContent className="pt-1.5">
              <pre className="max-h-60 min-w-0 max-w-full overflow-x-auto overflow-y-auto rounded-lg bg-muted/70 p-3 font-mono text-xs leading-relaxed text-foreground">
                <code>{approval.detail}</code>
              </pre>
            </CollapsibleContent>
          </CollapsibleRoot>
        )}

        {/* Collapsible raw payload JSON */}
        {formattedPayload && (
          <CollapsibleRoot open={payloadOpen} onOpenChange={setPayloadOpen}>
            <CollapsibleTrigger asChild>
              <button
                type="button"
                className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] text-muted-foreground transition-colors hover:bg-muted/60 hover:text-foreground"
              >
                {payloadOpen ? (
                  <ChevronDown className="h-3 w-3" aria-hidden="true" />
                ) : (
                  <ChevronRight className="h-3 w-3" aria-hidden="true" />
                )}
                <span>{payloadOpen ? labels.hidePayload : labels.showPayload}</span>
              </button>
            </CollapsibleTrigger>
            <CollapsibleContent className="pt-1">
              <pre className="max-h-48 min-w-0 max-w-full overflow-x-auto overflow-y-auto rounded-lg bg-muted/50 p-2.5 font-mono text-[11px] leading-relaxed text-muted-foreground">
                <code>{formattedPayload}</code>
              </pre>
            </CollapsibleContent>
          </CollapsibleRoot>
        )}

        {/* Resolved decision summary */}
        {!isPending && (approval.scope || approval.decision_note) && (
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 rounded-lg bg-muted/50 px-3 py-2 text-xs text-muted-foreground">
            {approval.scope && (
              <span className="font-medium text-foreground/85">
                {labels.decidedWith.replace(
                  "{scope}",
                  labels.scope[approval.scope] ?? approval.scope,
                )}
              </span>
            )}
            {approval.decision_note && (
              <span className="min-w-0 break-words [overflow-wrap:anywhere]">
                {approval.decision_note}
              </span>
            )}
          </div>
        )}

        {/* Error banner */}
        {error && (
          <div
            role="alert"
            className="rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs text-destructive"
          >
            {error}
          </div>
        )}

        {/* Pending controls */}
        {isPending && (
          <div className="flex flex-col gap-2.5 pt-0.5">
            <Input
              value={note}
              disabled={disabled || busyAction !== null}
              aria-label={labels.noteLabel}
              placeholder={labels.notePlaceholder}
              onChange={(event) => setNote(event.target.value)}
              className="h-8 bg-background/70 text-xs"
            />
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  type="button"
                  size="sm"
                  disabled={disabled || busyAction !== null || !onResolveApproval}
                  onClick={() => void submit("approve", "once")}
                  className="h-8 gap-1.5 bg-gradient-to-r from-[#4f5ee8] to-[#7c3aed] text-white shadow-sm hover:opacity-95"
                >
                  {busyAction === "approve:once" ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                  ) : (
                    <Check className="h-3.5 w-3.5" aria-hidden="true" />
                  )}
                  {labels.approveOnce}
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="secondary"
                  disabled={disabled || busyAction !== null || !onResolveApproval}
                  onClick={() => void submit("approve", "session")}
                  className="h-8 gap-1.5"
                >
                  {busyAction === "approve:session" && (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                  )}
                  {labels.approveSession}
                </Button>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  disabled={disabled || busyAction !== null || !onResolveApproval}
                  onClick={() => void submit("deny", "once")}
                  className="h-8 gap-1.5 border-rose-500/30 text-rose-600 hover:bg-rose-500/10 hover:text-rose-700 dark:text-rose-400"
                >
                  {busyAction === "deny:once" ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                  ) : (
                    <X className="h-3.5 w-3.5" aria-hidden="true" />
                  )}
                  {labels.deny}
                </Button>
              </div>

              {onOpenInApp && approval.peer_id && (
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  onClick={() => onOpenInApp(approval.peer_id, approval.session_id)}
                  className="h-8 gap-1 text-xs text-muted-foreground hover:text-foreground"
                >
                  <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
                  {labels.openInApp}
                </Button>
              )}
            </div>
            {disabled && (
              <p className="text-[11px] text-muted-foreground">{labels.offlineHint}</p>
            )}
          </div>
        )}
      </div>
    </Card>
  );
}
