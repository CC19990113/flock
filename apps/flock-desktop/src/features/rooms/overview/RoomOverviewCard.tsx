import { toast } from "sonner";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  CalendarClock,
  Check,
  Cloud,
  Copy,
  Database,
  Folder,
  GitBranch,
  PinOff,
  Plus,
  Target,
  UserMinus,
  X,
} from "lucide-react";
import { Button as HeroButton, Chip } from "@heroui/react";
import { cn } from "@/lib/utils";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Separator } from "@/components/ui/separator";
import { Switch } from "@/components/ui/Switch";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/Tooltip";
import { PeerAvatar } from "@/components/ui/PeerIdentity";
import type {
  GoalDetail,
  PeerModelsResponse,
  PeerStatusSummary,
  Room,
  UpdateRoomRequest,
} from "@/types";
import { getSidebarMessages } from "../sidebar/messages";
import type { RoomStatusInfo } from "../sidebar/model";
import { RoomStatusDot, getStatusLabel } from "../sidebar/RoomStatusDot";
import { ConfirmRemoval, RoomParticipantsDialog } from "./RoomParticipantsDialog";
import { getOverviewMessages } from "./messages";

export interface OverviewRoomUsage {
  total_tokens: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  message_count?: number;
  estimated_count?: number;
}

export type OverviewRoom = Room & {
  peer_models?: Record<string, string>;
};

export type OverviewRoomPatch = UpdateRoomRequest & {
  peer_models?: Record<string, string>;
};

export function formatCompactTokenCount(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return "0";
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return String(Math.round(n));
}

async function copyText(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fallback below for restricted webviews.
  }
  const previous = document.activeElement;
  const field = document.createElement("textarea");
  field.value = text;
  field.style.position = "fixed";
  field.style.opacity = "0";
  field.style.pointerEvents = "none";
  try {
    document.body.appendChild(field);
    field.select();
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    field.remove();
    if (previous instanceof HTMLElement) {
      previous.focus({ preventScroll: true });
    }
  }
}

export interface RoomOverviewCardProps {
  room: OverviewRoom;
  peers: readonly PeerStatusSummary[];
  peerAvatars?: Readonly<Record<string, string>>;
  peerModelsById?: Readonly<Record<string, PeerModelsResponse | undefined>>;
  modelsLoading?: boolean;
  roomUsage?: OverviewRoomUsage | null;
  statusInfo?: RoomStatusInfo;
  messageCount?: number;
  goalDetail?: GoalDetail | null;
  locale?: string;
  disabled?: boolean;
  onUpdateRoom: (roomId: string, patch: OverviewRoomPatch) => Promise<void>;
  onDeleteRoom?: (roomId: string) => Promise<void>;
  onOpenGoal?: (goalId: string) => void;
  onCreateRoomGoal?: (room: Room) => void;
  onScheduleFromRoom?: (room: Room) => void;
  onArchived?: () => void;
  onClose: () => void;
  className?: string;
}

export function RoomOverviewCard({
  room,
  peers,
  peerAvatars,
  peerModelsById,
  modelsLoading = false,
  roomUsage = null,
  statusInfo,
  messageCount = 0,
  goalDetail,
  locale = "zh-CN",
  disabled = false,
  onUpdateRoom,
  onOpenGoal,
  onCreateRoomGoal,
  onScheduleFromRoom,
  onClose,
  className,
}: RoomOverviewCardProps) {
  const labels = getOverviewMessages(locale);
  const statusLabels = getSidebarMessages(locale);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [removePeer, setRemovePeer] = useState<string | null>(null);
  const [participantsDialogOpen, setParticipantsDialogOpen] = useState(false);
  const [optimisticOptIn, setOptimisticOptIn] = useState<string[] | null>(null);
  const [confirmState, setConfirmState] = useState<
    { kind: "cloud_enable"; peerId: string } | null
  >(null);

  const mountedRef = useRef(true);
  const copyTimerRef = useRef<number | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    setOptimisticOptIn(null);
    setRemovePeer(null);
    setParticipantsDialogOpen(false);
    setNotice("");
    setError("");
    setCopied(false);
    setConfirmState(null);
  }, [room.id]);

  const peerLookup = useMemo(() => {
    const map = new Map<string, PeerStatusSummary>();
    for (const peer of peers) map.set(peer.id, peer);
    return map;
  }, [peers]);

  const members = useMemo(
    () => [
      ...new Set(
        (room.members ?? [])
          .map((id) => id.trim())
          .filter((id) => id && id.toLowerCase() !== "human"),
      ),
    ],
    [room.members],
  );
  const peerModels = useMemo(() => room.peer_models ?? {}, [room.peer_models]);
  const hasUsage = Boolean(roomUsage && roomUsage.total_tokens > 0);

  // Cloud opt-in computation: includes BOTH known cloud peers AND orphan IDs.
  const cloudPullPeers = peers.filter(
    (peer) => peer.endpoint.kind === "cloud_pull" || peer.harness_kind === "cloud",
  );
  const currentCloudOptIn = optimisticOptIn ?? room.cloud_opt_in_peers ?? [];
  const orphanCloudOptInIds = currentCloudOptIn.filter(
    (id) => !cloudPullPeers.some((peer) => peer.id === id),
  );
  const showCloudSection =
    cloudPullPeers.length > 0 || orphanCloudOptInIds.length > 0;

  const defaultCwd = room.default_cwd?.trim() || "";
  const worktreeId = room.worktree_id?.trim() || "";
  const goal =
    room.goal_id && goalDetail?.goal.id === room.goal_id ? goalDetail : null;
  const tone = statusInfo?.tone ?? "idle";
  const roomTitle = room.title?.trim() || room.id;

  const handleCopyId = async () => {
    const ok = await copyText(room.id);
    if (!mountedRef.current) return;
    if (ok) {
      setCopied(true);
      toast.success(labels.copiedRoomId, { id: "room-id-copied", duration: 1800 });
      if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
      copyTimerRef.current = window.setTimeout(() => {
        if (mountedRef.current) setCopied(false);
      }, 1800);
    } else {
      toast.error(labels.copyFailed, { id: "room-id-copied" });
    }
  };

  const applyPatch = async (patch: OverviewRoomPatch) => {
    if (disabled || busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await onUpdateRoom(room.id, patch);
      if (!mountedRef.current) return;
      if (patch.cloud_opt_in_peers) {
        setNotice(labels.cloudOptInSaved);
      }
    } catch (cause) {
      if (!mountedRef.current) return;
      const msg = cause instanceof Error && cause.message ? cause.message : labels.actionFailed;
      setError(
        patch.cloud_opt_in_peers
          ? labels.cloudOptInFailed.replace("{error}", msg)
          : msg,
      );
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  };

  const handleSaveParticipants = async (
    nextMembers: string[],
    nextPeerModels: Record<string, string>,
  ) => {
    if (disabled || busy) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await onUpdateRoom(room.id, {
        members: nextMembers,
        peer_models: nextPeerModels,
      });
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  };

  const handleToggleCloudOptIn = async (peerId: string, enabled: boolean) => {
    if (disabled || busy) return;
    if (enabled) {
      setConfirmState({ kind: "cloud_enable", peerId });
      return;
    }
    const next = currentCloudOptIn.filter((id) => id !== peerId);
    setOptimisticOptIn(next);
    try {
      await applyPatch({ cloud_opt_in_peers: next });
    } finally {
      if (mountedRef.current) setOptimisticOptIn(null);
    }
  };

  const handleConfirmCloudEnable = async (peerId: string) => {
    const next = [...new Set([...currentCloudOptIn, peerId])];
    setOptimisticOptIn(next);
    setConfirmState(null);
    try {
      await applyPatch({ cloud_opt_in_peers: next });
    } finally {
      if (mountedRef.current) setOptimisticOptIn(null);
    }
  };

  return (
    <>
      <aside
        aria-label={labels.overviewTitle}
        data-room-overview=""
        className={cn(
          "flex flex-col overflow-hidden rounded-3xl border border-border/60 bg-popover text-popover-foreground",
          "shadow-[var(--overlay-shadow)]",
          className,
        )}
      >
        {/* Header */}
        <header className="flex items-center justify-between gap-2 px-4 py-3">
          <div className="flex min-w-0 items-center gap-2">
            <RoomStatusDot tone={tone} labels={statusLabels} showTooltip={false} />
            <h2 className="truncate text-[13px] font-semibold tracking-[-0.01em]">
              {labels.overviewTitle}
            </h2>
          </div>
          <Tooltip>
            <TooltipTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                aria-label={labels.closeOverview}
                onClick={onClose}
                className="h-7 w-7 shrink-0 rounded-full text-muted-foreground hover:bg-secondary hover:text-foreground"
              >
                <PinOff className="h-3.5 w-3.5" aria-hidden="true" />
              </Button>
            </TooltipTrigger>
            <TooltipContent side="left" className="text-xs">
              {labels.unpinOverview}
            </TooltipContent>
          </Tooltip>
        </header>

        <Separator className="opacity-60" />

        <ScrollArea className="min-h-0 flex-1">
          <div className="flex w-full min-w-0 flex-col gap-4 p-4">
            {disabled && (
              <p
                role="status"
                className="rounded-lg bg-muted/70 px-2.5 py-2 text-[11px] text-muted-foreground"
              >
                {labels.offlineHint}
              </p>
            )}
            {notice && !error && (
              <p
                role="status"
                className="rounded-lg bg-primary/10 px-2.5 py-1.5 text-[11px] text-primary"
              >
                {notice}
              </p>
            )}
            {error && (
              <p
                role="alert"
                className="rounded-lg bg-destructive/10 px-2.5 py-1.5 text-[11px] text-destructive break-words"
              >
                {error}
              </p>
            )}

            {/* Room ID copy chip */}
            <section className="flex min-w-0 flex-col gap-1.5">
              <span className="text-[11px] font-medium text-muted-foreground">
                {labels.roomIdLabel}
              </span>
              <button
                type="button"
                onClick={() => void handleCopyId()}
                title={labels.copyRoomId}
                className={cn(
                  "flex w-full min-w-0 items-center justify-between gap-2 overflow-hidden rounded-2xl border border-border/45",
                  "bg-secondary/55 px-3 py-2 text-left transition-colors hover:bg-secondary/85",
                )}
              >
                <code className="min-w-0 flex-1 truncate font-mono text-[11px] text-foreground/85">
                  {room.id}
                </code>
                {copied ? (
                  <Check className="h-3.5 w-3.5 shrink-0 text-emerald-500" aria-hidden="true" />
                ) : (
                  <Copy className="h-3.5 w-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
                )}
              </button>
            </section>

            {/* Status summary */}
            <section className="flex min-w-0 flex-col gap-2">
              <span className="text-[11px] font-medium text-muted-foreground">
                {labels.statusSummary}
              </span>
              <div className="flex flex-wrap items-center gap-1.5">
                <Chip variant="soft" color="default" size="sm" className="gap-1.5 rounded-full text-[11px] font-medium">
                  <RoomStatusDot tone={tone} labels={statusLabels} showTooltip={false} />
                  <Chip.Label>{getStatusLabel(tone, statusLabels)}</Chip.Label>
                </Chip>
                <Badge variant="outline" className="rounded-full text-[11px] font-normal tabular-nums text-muted-foreground">
                  {labels.messagesCount.replace("{count}", String(messageCount))}
                </Badge>
                {(statusInfo?.pendingApprovalCount ?? 0) > 0 && (
                  <Chip variant="soft" color="accent" size="sm" className="rounded-full text-[11px] font-medium tabular-nums">
                    <Chip.Label>
                      {labels.pendingApprovalsCount.replace(
                        "{count}",
                        String(statusInfo?.pendingApprovalCount ?? 0),
                      )}
                    </Chip.Label>
                  </Chip>
                )}
                {(statusInfo?.activeDeliveryCount ?? 0) > 0 && (
                  <Chip variant="soft" color="warning" size="sm" className="rounded-full text-[11px] font-medium tabular-nums">
                    <Chip.Label>
                      {labels.activeDeliveriesCount.replace(
                        "{count}",
                        String(statusInfo?.activeDeliveryCount ?? 0),
                      )}
                    </Chip.Label>
                  </Chip>
                )}
              </div>
            </section>

            <Separator className="opacity-50" />

            {/* Token usage card */}
            <section
              className="flex min-w-0 flex-col gap-1.5"
              aria-label={labels.usageTitle}
              data-room-usage-card=""
            >
              {hasUsage && roomUsage ? (
                <>
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-1.5">
                      <Database className="h-3.5 w-3.5 shrink-0 text-primary/80" aria-hidden="true" />
                      <span className="truncate text-[11px] font-medium text-muted-foreground">
                        {labels.usageTitle}
                      </span>
                    </div>
                    {(roomUsage?.estimated_count ?? 0) > 0 && (
                      <span className="shrink-0 text-[10px] tabular-nums text-muted-foreground/80">
                        {labels.usageEstimatedHint.replace(
                          "{count}",
                          String(roomUsage?.estimated_count ?? 0),
                        )}
                      </span>
                    )}
                  </div>
                  <div className="flex min-w-0 flex-col gap-2 rounded-2xl border border-border/45 bg-secondary/55 px-3.5 py-3">
                    <div className="flex items-baseline justify-between gap-2">
                      <span className="text-[11px] text-muted-foreground">
                        {labels.usageTotalLabel}
                      </span>
                      <span className="text-sm font-semibold tabular-nums text-foreground">
                        {formatCompactTokenCount(roomUsage.total_tokens)}{" "}
                        <span className="text-[11px] font-normal text-muted-foreground">
                          {labels.usageUnit}
                        </span>
                      </span>
                    </div>
                    <div className="grid grid-cols-2 gap-x-3 gap-y-1 border-t border-border/50 pt-1.5 text-[10px]">
                      <div className="flex min-w-0 items-center justify-between gap-1">
                        <span className="truncate text-muted-foreground">{labels.usageInput}</span>
                        <span className="shrink-0 font-medium tabular-nums text-foreground/90">
                          {formatCompactTokenCount(roomUsage.input_tokens)}
                        </span>
                      </div>
                      <div className="flex min-w-0 items-center justify-between gap-1">
                        <span className="truncate text-muted-foreground">{labels.usageOutput}</span>
                        <span className="shrink-0 font-medium tabular-nums text-foreground/90">
                          {formatCompactTokenCount(roomUsage.output_tokens)}
                        </span>
                      </div>
                      <div className="flex min-w-0 items-center justify-between gap-1">
                        <span className="truncate text-muted-foreground">{labels.usageCacheRead}</span>
                        <span className="shrink-0 font-medium tabular-nums text-foreground/90">
                          {formatCompactTokenCount(roomUsage.cache_read_tokens)}
                        </span>
                      </div>
                      <div className="flex min-w-0 items-center justify-between gap-1">
                        <span className="truncate text-muted-foreground">{labels.usageCacheWrite}</span>
                        <span className="shrink-0 font-medium tabular-nums text-foreground/90">
                          {formatCompactTokenCount(roomUsage.cache_write_tokens)}
                        </span>
                      </div>
                    </div>
                  </div>
                </>
              ) : (
                <div className="flex min-w-0 items-center justify-between gap-2 rounded-2xl border border-border/45 bg-secondary/55 px-3.5 py-2.5">
                  <div className="flex min-w-0 items-center gap-1.5">
                    <Database className="h-3.5 w-3.5 shrink-0 text-primary/80" aria-hidden="true" />
                    <span className="truncate text-[11px] font-medium text-muted-foreground">
                      {labels.usageTitle}
                    </span>
                  </div>
                  <span className="shrink-0 text-[11px] text-muted-foreground">
                    {labels.usageEmpty}
                  </span>
                </div>
              )}
            </section>

            <Separator className="opacity-50" />

            {/* Workspace (STRICTLY READ-ONLY for existing rooms!) */}
            <section className="flex min-w-0 flex-col gap-1.5" aria-label={labels.workspaceReadOnlyTitle}>
              <div className="flex items-center justify-between">
                <span className="text-[11px] font-medium text-muted-foreground">
                  {labels.workspaceReadOnlyTitle}
                </span>
              </div>
              {defaultCwd || worktreeId ? (
                <div className="flex min-w-0 flex-col gap-1.5">
                  {defaultCwd && (
                    <div
                      title={defaultCwd}
                      className="flex min-w-0 items-start gap-2 rounded-2xl border border-border/45 bg-secondary/55 px-3 py-2.5 text-[11px]"
                    >
                      <Folder className="mt-0.5 h-3.5 w-3.5 shrink-0 text-primary/75" aria-hidden="true" />
                      <div className="min-w-0 flex-1">
                        <div className="text-[10px] text-muted-foreground">
                          {labels.workspaceCwd}
                        </div>
                        <code className="block break-all font-mono text-[11px] text-foreground/90">
                          {defaultCwd}
                        </code>
                      </div>
                    </div>
                  )}
                  {worktreeId && (
                    <div
                      title={worktreeId}
                      className="flex min-w-0 items-start gap-2 rounded-2xl border border-border/45 bg-secondary/55 px-3 py-2.5 text-[11px]"
                    >
                      <GitBranch className="mt-0.5 h-3.5 w-3.5 shrink-0 text-primary/75" aria-hidden="true" />
                      <div className="min-w-0 flex-1">
                        <div className="text-[10px] text-muted-foreground">
                          {labels.workspaceWorktree}
                        </div>
                        <code className="block break-all font-mono text-[11px] text-foreground/90">
                          {worktreeId}
                        </code>
                      </div>
                    </div>
                  )}
                </div>
              ) : (
                <p className="rounded-2xl border border-border/45 bg-secondary/55 px-3 py-2.5 text-[11px] text-muted-foreground">
                  {labels.workspaceUnset}
                </p>
              )}
              <p className="text-[10px] text-muted-foreground/80">
                {labels.workspaceReadOnlyHint}
              </p>
            </section>

            <Separator className="opacity-50" />

            {/* Participants management (single Add button -> multi-select + per-agent model dialog) */}
            <section className="flex min-w-0 flex-col gap-2" aria-label={labels.participantsTitle}>
              <div className="flex min-w-0 items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-1.5">
                  <span className="truncate text-[11px] font-medium text-muted-foreground">
                    {labels.participantsTitle}
                  </span>
                  <Chip
                    variant="soft"
                    color="default"
                    size="sm"
                    className="h-4 min-w-[18px] shrink-0 justify-center rounded-full px-1.5 text-[10px] font-medium tabular-nums"
                  >
                    <Chip.Label>{members.length}</Chip.Label>
                  </Chip>
                </div>
                <HeroButton
                  type="button"
                  size="sm"
                  variant="secondary"
                  isDisabled={disabled || busy}
                  data-participants-add-btn=""
                  onPress={() => setParticipantsDialogOpen(true)}
                  className="h-6 shrink-0 gap-1 rounded-full bg-secondary px-2.5 text-[11px] font-medium hover:bg-[var(--default-hover)]"
                >
                  <Plus className="h-3 w-3" aria-hidden="true" />
                  {labels.addParticipant}
                </HeroButton>
              </div>

              {members.length === 0 ? (
                <p className="text-[11px] text-muted-foreground">
                  {room.members ? labels.emptyMembers : labels.unrestrictedMembers}
                </p>
              ) : (
                <ul className="flex min-w-0 flex-col gap-1">
                  {members.map((peerId) => {
                    const peer = peerLookup.get(peerId);
                    const isLast = members.length <= 1;
                    const assignedModel = peerModels[peerId]?.trim() || "";
                    const modelLabel = assignedModel || labels.defaultModelLabel;
                    return (
                      <li
                        key={peerId}
                        data-overview-member={peerId}
                        className="flex w-full min-w-0 items-center gap-2 rounded-2xl border border-transparent px-2.5 py-2 transition-colors hover:border-border/45 hover:bg-secondary/55"
                      >
                        <PeerAvatar
                          peerId={peerId}
                          harnessKind={peer?.harness_kind}
                          avatarUrl={peerAvatars?.[peerId]}
                          size={22}
                        />
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-xs font-medium leading-tight">
                            {peer?.display_name || peerId}
                          </div>
                          <div className="mt-0.5 flex min-w-0 items-center gap-1.5">
                            <span className="min-w-0 truncate text-[10px] text-muted-foreground">
                              @{peerId}
                            </span>
                            <button
                              type="button"
                              disabled={disabled || busy}
                              data-member-model-badge={peerId}
                              aria-label={labels.editMemberModelAria.replace("{peer}", peerId)}
                              title={modelLabel}
                              onClick={() => setParticipantsDialogOpen(true)}
                              className="inline-flex max-w-[116px] shrink-0 items-center rounded-full focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-60"
                            >
                              <Chip
                                variant={assignedModel ? "soft" : "tertiary"}
                                color={assignedModel ? "accent" : "default"}
                                size="sm"
                                className={cn(
                                  "max-w-full cursor-pointer truncate rounded-full px-1.5 py-0 text-[9.5px] font-normal transition-colors",
                                  !assignedModel && "text-muted-foreground hover:text-foreground",
                                )}
                              >
                                <Chip.Label className="truncate">{modelLabel}</Chip.Label>
                              </Chip>
                            </button>
                          </div>
                        </div>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          aria-label={`${labels.removeParticipant} @${peerId}`}
                          disabled={disabled || busy || isLast}
                          onClick={() => setRemovePeer(peerId)}
                          className="h-6 w-6 shrink-0 rounded-md text-muted-foreground hover:bg-destructive/10 hover:text-destructive"
                        >
                          <UserMinus className="h-3.5 w-3.5" aria-hidden="true" />
                        </Button>
                      </li>
                    );
                  })}
                </ul>
              )}

              {members.length === 1 && (
                <p className="text-[10px] text-muted-foreground/80">
                  {labels.lastMemberHint}
                </p>
              )}
            </section>

            {/* Cloud Opt-In section (preserves exact id="room-cloud-optin-${roomId}-${peerId}" including orphan peers!) */}
            {showCloudSection && (
              <>
                <Separator className="opacity-50" />
                <section
                  className="flex min-w-0 flex-col gap-2 rounded-2xl border border-border/45 bg-secondary/55 p-3"
                  aria-label={labels.cloudOptInTitle}
                >
                  <div className="flex items-center gap-1.5">
                    <Cloud className="h-3.5 w-3.5 shrink-0 text-primary/80" aria-hidden="true" />
                    <span className="truncate text-[11px] font-medium text-muted-foreground">
                      {labels.cloudOptInTitle}
                    </span>
                  </div>
                  <p className="text-[10px] leading-relaxed text-muted-foreground">
                    {labels.cloudOptInWarning}
                  </p>
                  <div className="flex min-w-0 flex-col gap-1.5">
                    {cloudPullPeers.map((peer) => {
                      const switchId = `room-cloud-optin-${room.id}-${peer.id}`;
                      const checked = currentCloudOptIn.includes(peer.id);
                      return (
                        <div
                          key={peer.id}
                          className="flex min-w-0 items-center justify-between gap-2 rounded-xl bg-card px-2.5 py-2 shadow-[var(--field-shadow)]"
                        >
                          <label
                            htmlFor={switchId}
                            className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 text-xs"
                          >
                            <PeerAvatar
                              peerId={peer.id}
                              harnessKind={peer.harness_kind}
                              avatarUrl={peerAvatars?.[peer.id]}
                              size={18}
                            />
                            <span className="truncate font-medium">@{peer.id}</span>
                          </label>
                          <Switch
                            id={switchId}
                            className="shrink-0"
                            checked={checked}
                            disabled={disabled || busy}
                            aria-label={labels.cloudOptInToggleAria.replace("{peer}", peer.id)}
                            onCheckedChange={(enabled) =>
                              void handleToggleCloudOptIn(peer.id, enabled)
                            }
                          />
                        </div>
                      );
                    })}

                    {/* Orphan cloud opt-in peers (detached/removed peers still stored on room) */}
                    {orphanCloudOptInIds.map((peerId) => {
                      const switchId = `room-cloud-optin-${room.id}-${peerId}`;
                      return (
                        <div
                          key={`orphan-${peerId}`}
                          className="flex min-w-0 items-center justify-between gap-2 rounded-lg border border-amber-500/25 bg-amber-500/[0.08] px-2.5 py-2"
                        >
                          <label
                            htmlFor={switchId}
                            className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-xs"
                          >
                            <span className="truncate font-medium">@{peerId}</span>
                            <Badge
                              variant="outline"
                              className="shrink-0 rounded-full border-amber-500/35 px-1.5 py-0 text-[9px] text-amber-600 dark:text-amber-400"
                            >
                              {labels.cloudOptInOrphanBadge}
                            </Badge>
                          </label>
                          <Switch
                            id={switchId}
                            className="shrink-0"
                            checked
                            disabled={disabled || busy}
                            aria-label={labels.cloudOptInToggleAria.replace("{peer}", peerId)}
                            onCheckedChange={(enabled) =>
                              void handleToggleCloudOptIn(peerId, enabled)
                            }
                          />
                        </div>
                      );
                    })}
                  </div>
                </section>
              </>
            )}

            {onCreateRoomGoal && !room.goal_id && !room.archived && (
              <HeroButton type="button" variant="outline" size="sm" fullWidth
                isDisabled={disabled || busy || !members.length}
                onPress={() => onCreateRoomGoal(room)} className="h-8 gap-1.5 rounded-xl text-xs">
                <Target className="size-3.5 text-primary" aria-hidden />
                {locale === "zh-CN" ? "新建 Goal DAG" : "Create Goal DAG"}
              </HeroButton>
            )}

            {/* Linked Goal */}
            {goal && (
              <>
                <Separator className="opacity-50" />
                <section className="flex flex-col gap-2" aria-label={labels.linkedGoalTitle}>
                  <div className="flex items-center gap-1.5">
                    <Target className="h-3.5 w-3.5 text-primary/80" aria-hidden="true" />
                    <span className="text-[11px] font-medium text-muted-foreground">
                      {labels.linkedGoalTitle}
                    </span>
                  </div>
                  <div className="flex flex-col gap-2 rounded-2xl bg-primary/[0.08] p-3.5">
                    <div className="flex items-start justify-between gap-2">
                      <span className="text-xs font-semibold leading-snug">
                        {goal.goal.title}
                      </span>
                      <Badge variant="secondary" className="shrink-0 rounded-full text-[10px]">
                        {goal.goal.status}
                      </Badge>
                    </div>
                    <span className="text-[11px] tabular-nums text-muted-foreground">
                      {labels.goalProgress
                        .replace(
                          "{done}",
                          String(goal.tasks.filter((task) => task.status === "done").length),
                        )
                        .replace("{total}", String(goal.tasks.length))}
                    </span>
                    {onOpenGoal && (
                      <HeroButton
                        type="button"
                        variant="secondary"
                        size="sm"
                        fullWidth
                        onPress={() => onOpenGoal(goal.goal.id)}
                        className="h-7 rounded-lg text-xs"
                      >
                        {labels.viewGoal}
                      </HeroButton>
                    )}
                  </div>
                </section>
              </>
            )}
          </div>
        </ScrollArea>

        {/* Optional quick action footer (Schedule from room only; archive/delete live on sidebar row hover) */}
        {onScheduleFromRoom && (
          <>
            <Separator className="opacity-60" />
            <footer className="p-3">
              <HeroButton
                type="button"
                variant="outline"
                size="sm"
                fullWidth
                isDisabled={disabled || busy}
                onPress={() => onScheduleFromRoom(room)}
                className="h-8 gap-1.5 rounded-xl text-xs"
              >
                <CalendarClock className="h-3.5 w-3.5 text-primary" aria-hidden="true" />
                {locale === "zh-CN" ? "创建定时任务" : "Schedule from room"}
              </HeroButton>
            </footer>
          </>
        )}
      </aside>

      {/* Participants multi-select & per-agent model dialog */}
      <RoomParticipantsDialog
        open={participantsDialogOpen}
        onOpenChange={setParticipantsDialogOpen}
        peers={peers}
        peerAvatars={peerAvatars}
        peerModelsById={peerModelsById}
        modelsLoading={modelsLoading}
        initialMembers={members}
        initialPeerModels={peerModels}
        labels={labels}
        disabled={disabled}
        onSave={handleSaveParticipants}
      />

      {removePeer && members.includes(removePeer) && members.length > 1 && (
        <ConfirmRemoval members={[removePeer]} labels={labels} onCancel={() => setRemovePeer(null)}
          onConfirm={() => {
            const patch: OverviewRoomPatch = { members: members.filter(id => id !== removePeer) };
            if (removePeer in peerModels) {
              patch.peer_models = { ...peerModels };
              delete patch.peer_models[removePeer];
            }
            void applyPatch(patch);
          }} />
      )}

      {/* Cloud opt-in confirmation dialog */}
      <AlertDialog
        open={confirmState?.kind === "cloud_enable"}
        onOpenChange={(open) => {
          if (!open) setConfirmState(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle className="flex items-center gap-2">
              <Cloud className="h-4 w-4 text-primary" aria-hidden="true" />
              {labels.cloudOptInTitle}
            </AlertDialogTitle>
            <AlertDialogDescription>
              {confirmState?.kind === "cloud_enable"
                ? `${labels.cloudOptInConfirm
                    .replace("{peer}", confirmState.peerId)
                    .replace("{room}", roomTitle)} ${labels.cloudOptInWarning}`
                : ""}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={busy}>{labels.cancel}</AlertDialogCancel>
            <AlertDialogAction
              disabled={busy}
              onClick={(event) => {
                event.preventDefault();
                if (confirmState?.kind === "cloud_enable") {
                  void handleConfirmCloudEnable(confirmState.peerId);
                }
              }}
            >
              {labels.cloudOptInAllow}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  );
}

/** Optional dismiss button helper exported for compact headers. */
export { X as OverviewCloseIcon };
