import React, { useState } from "react";
import {
  AlertCircle,
  AppWindow,
  BookOpen,
  Check,
  ChevronDown,
  Copy,
  Database,
  Eye,
  EyeOff,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
  SlidersHorizontal,
  Stethoscope,
  Terminal,
  WifiOff,
  X,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  CollapsibleContent,
  CollapsibleRoot,
  CollapsibleTrigger,
} from "@/components/ui/Collapsible";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/Switch";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/Tooltip";
import { cn } from "@/lib/utils";
import { selectAssetRows } from "../features/assets/catalog/view";
import { localPeer, supportsSkip, writableTarget } from "../features/harnesses/changes";
import type { DoctorState } from "../features/harnesses/doctor";
import { canReviewRollback, parseHarnessDetails } from "../features/harnesses/integration";
import { getInboundModeInfo, harnessMessages } from "../features/harnesses/messages";
import { useHarnessOperations } from "../features/harnesses/useHarnessOperations";
import { getHarnessLabel, getHarnessMeta } from "../harnesses";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { usePreferences } from "../PreferencesContext";
import type {
  DispatchPreference,
  HarnessDetection,
  PeerProfile,
  PeerStatusSummary,
} from "../types";
import { PeerAvatar } from "./PeerAvatar";

interface HarnessesViewProps {
  online: boolean;
  harnesses?: HarnessDetection[];
  peers?: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  onHarnessesUpdated?: (list: HarnessDetection[]) => void;
  onSavePeer?: (peer: PeerProfile) => Promise<void>;
  onOpenWizard?: () => void;
}

type FilterMode = "all" | "running" | "applied";

function DoctorCollapsiblePanel({
  state,
  onRetry,
  onClose,
}: {
  state: DoctorState;
  onRetry: () => void;
  onClose: () => void;
}) {
  const { t, resolvedLocale } = usePreferences();
  const labels = t.harnesses;
  const m = harnessMessages[resolvedLocale];
  const [open, setOpen] = useState(true);
  const { checking, report, stale, error } = state;

  const summaryTone = error
    ? "destructive"
    : stale
      ? "warning"
      : report && report.failed > 0
        ? "destructive"
        : report && report.unknown > 0
          ? "warning"
          : report
            ? "success"
            : "secondary";

  const summaryBadgeLabel = checking
    ? m.checking
    : error
      ? labels.fail
      : stale
        ? m.stale
        : report && report.failed > 0
          ? `${labels.fail} ${report.failed}`
          : report && report.unknown > 0
            ? `${m.unknown} ${report.unknown}`
            : report
              ? labels.pass
              : m.awaiting;

  return (
    <section
      aria-label={labels.doctorReportTitle}
      className="overflow-hidden rounded-xl border border-border bg-card shadow-xs"
    >
      <CollapsibleRoot open={open} onOpenChange={setOpen}>
        <div className="flex flex-wrap items-center justify-between gap-3 px-5 py-3.5">
          <CollapsibleTrigger className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring/40 rounded-md">
            <Stethoscope className="size-4 shrink-0 text-primary" aria-hidden="true" />
            <span className="text-sm font-semibold tracking-tight text-foreground">
              {labels.doctorReportTitle}
            </span>
            <Badge variant={summaryTone} className="shrink-0">
              {summaryBadgeLabel}
            </Badge>
            {report && (
              <span className="truncate text-xs text-muted-foreground">
                {fmt(m.summary, {
                  total: report.rows.length,
                  failed: report.failed,
                  unknown: report.unknown,
                })}
              </span>
            )}
            <ChevronDown
              className={cn(
                "ml-auto size-4 shrink-0 text-muted-foreground transition-transform duration-150",
                open && "rotate-180"
              )}
              aria-hidden="true"
            />
          </CollapsibleTrigger>
          <div className="flex shrink-0 items-center gap-1.5">
            <Button
              variant="outline"
              size="sm"
              disabled={checking}
              onClick={onRetry}
            >
              {checking ? (
                <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
              ) : (
                <RefreshCw className="size-3.5" aria-hidden="true" />
              )}
              {m.retry}
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={labels.close}
              onClick={onClose}
            >
              <X className="size-4" aria-hidden="true" />
            </Button>
          </div>
        </div>

        <CollapsibleContent className="border-t border-border">
          <div className="flex flex-col divide-y divide-border/70">
            {checking && (
              <div role="status" className="flex items-center gap-2 px-5 py-3 text-xs text-muted-foreground">
                <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
                {m.checking}
              </div>
            )}
            {error && (
              <div
                role="alert"
                className="flex items-center gap-2 bg-destructive/8 px-5 py-3 text-xs text-destructive"
              >
                <AlertCircle className="size-3.5 shrink-0" aria-hidden="true" />
                <span className="min-w-0 break-words">{error}</span>
              </div>
            )}
            {report && report.rows.length === 0 && (
              <div role="status" className="px-5 py-4 text-xs text-muted-foreground">
                {m.noChecks}
              </div>
            )}
            {report?.rows.map((row) => (
              <div
                key={row.index}
                className="grid grid-cols-1 gap-1.5 px-5 py-2.5 text-xs sm:grid-cols-[72px_minmax(140px,1fr)_minmax(120px,0.8fr)_minmax(0,1.6fr)] sm:items-center sm:gap-3"
              >
                <div>
                  <Badge
                    variant={
                      row.status === "fail"
                        ? "destructive"
                        : row.status === "unknown"
                          ? "warning"
                          : "success"
                    }
                  >
                    {row.status === "fail"
                      ? labels.fail
                      : row.status === "unknown"
                        ? m.unknown
                        : labels.pass}
                  </Badge>
                </div>
                <div className="min-w-0 truncate font-medium text-foreground" title={row.name}>
                  {row.name}
                </div>
                <div
                  className="min-w-0 truncate font-mono text-[11px] text-muted-foreground"
                  title={row.target ?? undefined}
                >
                  {row.target ?? "—"}
                </div>
                <div
                  className="min-w-0 break-words text-muted-foreground [overflow-wrap:anywhere]"
                  title={row.message}
                >
                  {row.message}
                </div>
              </div>
            ))}
          </div>
        </CollapsibleContent>
      </CollapsibleRoot>
    </section>
  );
}

export const HarnessesView: React.FC<HarnessesViewProps> = (props) => {
  const { online, peers, peerAvatars, onSavePeer, onOpenWizard } = props;
  const { resolvedLocale, t } = usePreferences();
  const labels = t.harnesses;
  const m = harnessMessages[resolvedLocale];

  const operations = useHarnessOperations(props);
  const { list: harnesses, resource, doctor, busy, disabled, review } = operations;
  const loading = resource.refreshing || resource.status === "loading";

  const [showUndetected, setShowUndetected] = useState(false);
  const [filterMode, setFilterMode] = useState<FilterMode>("all");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const resolveAvatarUrl = (hId: string, defaultPeerId: string) =>
    peerAvatars?.[hId] ?? peerAvatars?.[defaultPeerId];

  const snapshot = { kind: "harness", harnesses } as const;
  const detectedHarnesses = selectAssetRows(snapshot, { detectedOnly: true });
  const hiddenCount = harnesses.length - detectedHarnesses.length;
  const detectedOnly = !showUndetected;
  const baseVisible = selectAssetRows(snapshot, { detectedOnly });
  const runningCount = selectAssetRows(snapshot, { detectedOnly, status: "running" }).length;
  const appliedCount = selectAssetRows(snapshot, { detectedOnly, status: "applied" }).length;
  const visibleHarnesses = selectAssetRows(snapshot, { detectedOnly, status: filterMode })
    .flatMap((row) => (row.kind === "harness" ? [row.data] : []));

  const copyPath = async (key: string, value: string) => {
    try {
      await navigator.clipboard?.writeText(value);
      setCopiedKey(key);
      window.setTimeout(() => {
        setCopiedKey((prev) => (prev === key ? null : prev));
      }, 1800);
    } catch {
      // clipboard unavailable in headless environments
    }
  };

  const renderStatusBadges = (
    h: HarnessDetection,
    pref: DispatchPreference,
    skipPermissions?: boolean
  ) => {
    const supportsDualMode = Boolean(h.supports_gui && h.supports_cli);
    return (
      <div className="flex flex-wrap items-center gap-1.5">
        {h.phase2 && <Badge variant="default">{labels.phase2Badge}</Badge>}
        {skipPermissions && <Badge variant="warning">{labels.skipPermissionsBadge}</Badge>}
        {!h.installed && <Badge variant="secondary">{labels.notDetectedBadge}</Badge>}
        {!h.phase2 && (
          <Badge variant={h.applied ? "secondary" : "warning"}>
            {h.applied ? labels.appliedBadge : labels.notAppliedBadge}
          </Badge>
        )}
        {supportsDualMode && pref === "cli_only" ? (
          h.running_cli && (
            <Badge variant="success">
              <Terminal aria-hidden="true" />
              {labels.runningCliBadge}
            </Badge>
          )
        ) : supportsDualMode && pref === "app_only" ? (
          h.running_gui ? (
            <Badge variant="success">
              <AppWindow aria-hidden="true" />
              {labels.runningGuiBadge}
            </Badge>
          ) : (
            h.installed && (
              <Badge variant="outline">
                <AppWindow aria-hidden="true" />
                {labels.waitingAppBadge}
              </Badge>
            )
          )
        ) : supportsDualMode && h.running_gui && h.running_cli ? (
          <>
            <Badge variant="success">
              <AppWindow aria-hidden="true" />
              {labels.runningGuiBadge}
            </Badge>
            <Tooltip>
              <TooltipTrigger asChild>
                <Badge variant="outline" className="cursor-default">
                  <Terminal aria-hidden="true" />
                  {labels.cliStandbyBadge}
                </Badge>
              </TooltipTrigger>
              <TooltipContent side="top">{labels.cliStandbyTooltip}</TooltipContent>
            </Tooltip>
          </>
        ) : h.running_gui ? (
          <Badge variant="success">
            <AppWindow aria-hidden="true" />
            {labels.runningGuiBadge}
          </Badge>
        ) : h.running_cli ? (
          <Badge variant="success">
            <Terminal aria-hidden="true" />
            {labels.runningCliBadge}
          </Badge>
        ) : (
          h.running && <Badge variant="success">{labels.runningBadge}</Badge>
        )}
      </div>
    );
  };

  const renderPrimaryActions = (h: HarnessDetection) => {
    const target = writableTarget(h);
    if (!target) {
      return (
        <Badge variant="secondary">
          {h.phase2 ? labels.phase2Badge : m.readOnly}
        </Badge>
      );
    }
    return (
      <div className="flex shrink-0 flex-wrap items-center gap-2">
        <Button
          variant={h.applied ? "outline" : "default"}
          size="sm"
          disabled={disabled || !h.installed}
          onClick={(e) =>
            review({ action: "applyHarness", id: h.id, onlyNew: !h.applied }, e.currentTarget)
          }
        >
          <Eye className="size-3.5" aria-hidden="true" />
          {h.applied ? labels.viewConfig : labels.apply}
        </Button>
        {canReviewRollback(h) && (
          <Button
            variant="ghost"
            size="sm"
            className="text-destructive hover:bg-destructive/10 hover:text-destructive"
            disabled={disabled}
            onClick={(e) =>
              review({ action: "rollbackHarness", id: h.id }, e.currentTarget)
            }
          >
            <RotateCcw className="size-3.5" aria-hidden="true" />
            {h.applied ? labels.rollback : m.cleanup}
          </Button>
        )}
      </div>
    );
  };

  const renderPeerControls = (
    h: HarnessDetection,
    peer?: PeerStatusSummary,
    inboundMode?: PeerStatusSummary["inbound_mode"]
  ) => {
    const target = writableTarget(h);
    if (!target) return null;
    const mode = peer?.permissions.dispatch_preference ?? "app_first";
    const skip = Boolean(peer?.permissions.skip_permissions);
    const dual = Boolean(h.supports_cli && h.supports_gui);
    const inbound = getInboundModeInfo(inboundMode ?? peer?.inbound_mode, resolvedLocale);
    const dispatchId = `harness-mode-${h.id}`;
    const skipId = `harness-skip-${h.id}`;

    const showPeerRow = peer && (dual || supportsSkip(h) || inbound);
    if (!showPeerRow && !inbound) return null;

    return (
      <div className="flex flex-wrap items-center justify-between gap-x-5 gap-y-2.5 border-t border-border/60 pt-3">
        <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs">
          {peer && (
            <span className="truncate font-medium text-foreground">
              {peer.display_name || peer.id}{" "}
              <bdi className="font-mono font-normal text-muted-foreground">({peer.id})</bdi>
            </span>
          )}
          {inbound && (
            <Badge
              variant={
                inbound.mode === "push_gui"
                  ? "success"
                  : inbound.mode === "push_cli"
                    ? "secondary"
                    : "warning"
              }
              className="font-mono text-[10px]"
              data-inbound-mode={inbound.mode}
              title={inbound.mode}
              aria-label={`${inbound.label} (${inbound.mode})`}
            >
              {inbound.label}
            </Badge>
          )}
        </div>

        {peer && (dual || supportsSkip(h)) && (
          <div className="flex flex-wrap items-center gap-4">
            {dual && (
              <div className="flex items-center gap-2">
                <label
                  htmlFor={dispatchId}
                  className="text-xs whitespace-nowrap text-muted-foreground"
                >
                  {labels.dispatchModeLabel}
                </label>
                <Select
                  value={mode}
                  disabled={disabled}
                  onValueChange={(value) =>
                    review(
                      { action: "dispatch", id: h.id, mode: value as DispatchPreference },
                      document.getElementById(dispatchId)
                    )
                  }
                >
                  <SelectTrigger
                    id={dispatchId}
                    size="sm"
                    aria-label={labels.dispatchModeLabel}
                    className="min-w-[140px]"
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {Object.entries(labels.dispatchModes).map(([value, label]) => (
                      <SelectItem key={value} value={value}>
                        {label}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
            )}

            {supportsSkip(h) && (
              <div className="flex items-center gap-2">
                <Switch
                  id={skipId}
                  checked={skip}
                  disabled={disabled}
                  aria-label={labels.skipPermissionsLabel}
                  onCheckedChange={(enabled) =>
                    review(
                      { action: "skip", id: h.id, enabled },
                      document.getElementById(skipId)
                    )
                  }
                />
                <Tooltip>
                  <TooltipTrigger asChild>
                    <label
                      htmlFor={skipId}
                      className="cursor-pointer text-xs whitespace-nowrap text-foreground"
                    >
                      {labels.skipPermissionsLabel}
                    </label>
                  </TooltipTrigger>
                  <TooltipContent side="top" className="max-w-xs">
                    {fmt(t.roster.skipPermissionsDesc, {
                      flags: t.roster.skipPermissionsFlags[target] ?? "",
                    })}
                  </TooltipContent>
                </Tooltip>
              </div>
            )}
          </div>
        )}
      </div>
    );
  };

  const filterItems: Array<{ value: FilterMode; label: string }> = [
    { value: "all", label: fmt(labels.filterAll, { count: baseVisible.length }) },
    { value: "running", label: fmt(labels.filterRunning, { count: runningCount }) },
    { value: "applied", label: fmt(labels.filterApplied, { count: appliedCount }) },
  ];

  return (
    <TooltipProvider>
      <div className="h-full overflow-y-auto">
        <div className="mx-auto flex w-full max-w-5xl flex-col gap-5 px-6 py-6 pb-12 text-foreground">
          {/* Page Header */}
          <header className="flex flex-wrap items-start justify-between gap-4">
            <div className="flex min-w-0 flex-col gap-1">
              <div className="flex flex-wrap items-center gap-2.5">
                <h1 className="text-xl font-semibold tracking-tight text-foreground">
                  {labels.headerTitle}
                </h1>
                <a
                  href={m.docsUrl}
                  target="_blank"
                  rel="noopener noreferrer"
                  onClick={handleExternalLinkClick}
                  className="inline-flex items-center gap-1 rounded-full bg-primary/10 px-2.5 py-0.5 text-xs font-medium text-primary transition-colors hover:bg-primary/15 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/40"
                >
                  <BookOpen className="size-3" aria-hidden="true" />
                  {m.docsLinkLabel}
                </a>
              </div>
              <p className="max-w-2xl text-sm text-muted-foreground">
                {labels.headerDesc}
              </p>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="outline"
                size="sm"
                onClick={() => void resource.retry()}
                disabled={!online || loading || busy}
              >
                <RefreshCw
                  className={cn("size-3.5", loading && "animate-spin")}
                  aria-hidden="true"
                />
                {labels.refresh}
              </Button>
              {hiddenCount > 0 && (
                <Button
                  variant="outline"
                  size="sm"
                  disabled={busy}
                  onClick={() => setShowUndetected((prev) => !prev)}
                >
                  {showUndetected ? (
                    <EyeOff className="size-3.5" aria-hidden="true" />
                  ) : (
                    <Eye className="size-3.5" aria-hidden="true" />
                  )}
                  {showUndetected
                    ? labels.hideUndetected
                    : fmt(labels.showUndetectedCount, { count: hiddenCount })}
                </Button>
              )}
              <Button
                variant="outline"
                size="sm"
                title={!doctor ? m.awaiting : undefined}
                onClick={() => void operations.check()}
                disabled={!online || busy}
              >
                {operations.checking ? (
                  <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
                ) : (
                  <Stethoscope className="size-3.5" aria-hidden="true" />
                )}
                {operations.checking ? m.checking : labels.doctor}
              </Button>
            </div>
          </header>

          {/* SessionGraph Sync Sources */}
          {onOpenWizard && (
            <section className="flex flex-wrap items-center justify-between gap-4 rounded-xl border border-border bg-card px-5 py-3.5 shadow-xs">
              <div className="flex min-w-0 items-center gap-3">
                <div className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
                  <Database className="size-4" aria-hidden="true" />
                </div>
                <div className="min-w-0">
                  <div className="text-sm font-medium text-foreground">
                    {t.settings.sessiongraphTitle}
                  </div>
                  <div className="text-xs text-muted-foreground">
                    {t.settings.sessiongraphDesc}
                  </div>
                </div>
              </div>
              <Button
                variant="outline"
                size="sm"
                disabled={!online || busy}
                onClick={onOpenWizard}
              >
                <SlidersHorizontal className="size-3.5" aria-hidden="true" />
                {t.settings.setupSourcesBtn}
              </Button>
            </section>
          )}

          {/* Zero-Interference Safety Strip */}
          <div
            role="note"
            className="flex flex-wrap items-center justify-between gap-x-4 gap-y-1 rounded-lg bg-emerald-500/8 px-4 py-2 text-xs text-foreground ring-1 ring-emerald-500/20"
          >
            <span className="inline-flex items-center gap-1.5 font-medium">
              <ShieldCheck
                className="size-3.5 shrink-0 text-emerald-600 dark:text-emerald-400"
                aria-hidden="true"
              />
              {m.zeroInterferenceBadge}
            </span>
            <span className="text-muted-foreground">{m.scope}</span>
          </div>

          {/* Filter & Batch Operations Toolbar */}
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div
              role="group"
              aria-label={labels.colStatus}
              className="inline-flex items-center gap-0.5 rounded-lg bg-secondary p-1"
            >
              {filterItems.map((item) => {
                const active = filterMode === item.value;
                return (
                  <button
                    key={item.value}
                    type="button"
                    aria-pressed={active}
                    disabled={busy}
                    onClick={() => setFilterMode(item.value)}
                    className={cn(
                      "inline-flex h-7 cursor-pointer items-center rounded-md px-3 text-xs font-medium whitespace-nowrap transition-all outline-none focus-visible:ring-2 focus-visible:ring-ring/40 disabled:pointer-events-none disabled:opacity-50",
                      active
                        ? "bg-card text-foreground shadow-xs dark:bg-background/80"
                        : "text-muted-foreground hover:text-foreground"
                    )}
                  >
                    {item.label}
                  </button>
                );
              })}
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="outline"
                size="sm"
                disabled={disabled || !operations.canApply}
                onClick={(e) => review({ action: "applyHarness" }, e.currentTarget)}
              >
                <Eye className="size-3.5" aria-hidden="true" />
                {labels.previewDiffAll}
              </Button>
              <Button
                variant="default"
                size="sm"
                disabled={disabled || !operations.hasPending}
                onClick={(e) =>
                  review({ action: "applyHarness", onlyNew: true }, e.currentTarget)
                }
              >
                <Play className="size-3.5" aria-hidden="true" />
                {labels.applyAll}
              </Button>
              <Button
                variant="outline"
                size="sm"
                className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                disabled={disabled || !operations.canRollback}
                onClick={(e) => review({ action: "rollbackHarness" }, e.currentTarget)}
              >
                <RotateCcw className="size-3.5" aria-hidden="true" />
                {labels.rollbackAll}
              </Button>
            </div>
          </div>

          {/* Offline / Error / Doctor Collapsible */}
          {!online && (
            <div
              role="status"
              className="flex items-center gap-2 rounded-xl border border-amber-500/30 bg-amber-500/8 px-4 py-2.5 text-xs text-amber-800 dark:text-amber-300"
            >
              <WifiOff className="size-3.5 shrink-0" aria-hidden="true" />
              {m.offline}
            </div>
          )}

          {online && resource.status === "error" && (
            <div
              role="alert"
              className="flex items-center justify-between gap-3 rounded-xl border border-destructive/30 bg-destructive/8 px-4 py-3 text-xs text-destructive"
            >
              <span className="flex min-w-0 items-center gap-2">
                <AlertCircle className="size-4 shrink-0" aria-hidden="true" />
                <span className="truncate">
                  {resource.error instanceof Error
                    ? resource.error.message
                    : (resource.error ?? m.invalid)}
                </span>
              </span>
              <Button
                variant="outline"
                size="sm"
                onClick={() => void resource.retry()}
              >
                {labels.refresh}
              </Button>
            </div>
          )}

          {doctor && (
            <DoctorCollapsiblePanel
              state={doctor}
              onRetry={() => void operations.check()}
              onClose={operations.closeDoctor}
            />
          )}

          {/* Harnesses List (Single-layer high-breathability cards) */}
          {loading && harnesses.length === 0 ? (
            <div className="flex flex-col gap-3" role="status" aria-busy="true">
              {[0, 1, 2].map((idx) => (
                <div
                  key={idx}
                  className="flex flex-col gap-3 rounded-xl border border-border bg-card px-5 py-4"
                >
                  <div className="flex items-center gap-3">
                    <Skeleton className="size-9 rounded-full" />
                    <div className="flex flex-1 flex-col gap-1.5">
                      <Skeleton className="h-4 w-36" />
                      <Skeleton className="h-3 w-20" />
                    </div>
                    <Skeleton className="h-8 w-24" />
                  </div>
                  <Skeleton className="h-7 w-full rounded-md" />
                </div>
              ))}
            </div>
          ) : !loading && resource.status === "ready" && visibleHarnesses.length === 0 ? (
            <div
              role="status"
              className="rounded-xl border border-border bg-card px-6 py-10 text-center text-sm text-muted-foreground"
            >
              {m.noMatch}
            </div>
          ) : !loading && resource.status === "empty" && online ? (
            <div className="flex flex-col items-center gap-1.5 rounded-xl border border-border bg-card px-6 py-12 text-center">
              <div className="text-sm font-semibold text-foreground">
                {labels.emptyTitle}
              </div>
              <div className="max-w-md text-xs text-muted-foreground">
                {labels.emptyDesc}
              </div>
            </div>
          ) : (
            <div
              data-view="harness-matrix-graphite"
              className="flex flex-col gap-3"
            >
              {visibleHarnesses.map((h) => {
                const meta = getHarnessMeta(h.id);
                const displayLabel = getHarnessLabel(t, h.id) || h.name;
                const peer = localPeer(h, peers);
                const pref: DispatchPreference =
                  peer?.permissions.dispatch_preference ?? "app_first";
                const kvRows = parseHarnessDetails(h.details || "", {
                  path: labels.kvPath,
                  binary: labels.kvBinary,
                  status: labels.kvStatus,
                });
                const primaryDetail =
                  kvRows.find((r) => r.key === labels.kvPath) ??
                  kvRows.find((r) => r.key === labels.kvBinary) ??
                  kvRows[0];
                const secondaryDetails = kvRows.filter((r) => r !== primaryDetail);
                const copyKey = `path:${h.id}`;
                const copyValue = primaryDetail?.value || h.details || "";

                return (
                  <article
                    key={h.id}
                    className="flex flex-col gap-3 rounded-xl border border-border bg-card px-5 py-4 shadow-xs transition-colors hover:border-border/90"
                  >
                    <div className="flex flex-wrap items-start justify-between gap-3">
                      <div className="flex min-w-0 flex-1 items-center gap-3">
                        <PeerAvatar
                          peerId={displayLabel}
                          harnessKind={meta.kind}
                          avatarUrl={resolveAvatarUrl(h.id, meta.defaultPeerId)}
                          size={36}
                        />
                        <div className="flex min-w-0 flex-col gap-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="truncate text-sm font-semibold tracking-tight text-foreground">
                              {displayLabel}
                            </span>
                            <span className="font-mono text-[11px] text-muted-foreground">
                              {h.id}
                            </span>
                          </div>
                          {renderStatusBadges(h, pref, peer?.permissions.skip_permissions)}
                        </div>
                      </div>

                      {renderPrimaryActions(h)}
                    </div>

                    {/* Single-line truncated copyable path / details strip (no nested 4-sided border) */}
                    <div className="flex min-w-0 items-center gap-2 rounded-lg bg-muted/50 px-3 py-1.5">
                      <span className="shrink-0 text-[11px] font-medium text-muted-foreground">
                        {primaryDetail?.key ?? labels.kvStatus}
                      </span>
                      <code
                        className="min-w-0 flex-1 truncate font-mono text-[11px] text-foreground/90"
                        title={copyValue || labels.noDetails}
                      >
                        {copyValue || labels.noDetails}
                      </code>
                      {copyValue && (
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Button
                              variant="ghost"
                              size="icon-xs"
                              className="shrink-0 text-muted-foreground hover:text-foreground"
                              aria-label={
                                copiedKey === copyKey ? t.webhooks.copied : copyValue
                              }
                              onClick={() => void copyPath(copyKey, copyValue)}
                            >
                              {copiedKey === copyKey ? (
                                <Check className="size-3.5 text-emerald-600 dark:text-emerald-400" aria-hidden="true" />
                              ) : (
                                <Copy className="size-3.5" aria-hidden="true" />
                              )}
                            </Button>
                          </TooltipTrigger>
                          <TooltipContent side="top">
                            {copiedKey === copyKey ? t.webhooks.copied : copyValue}
                          </TooltipContent>
                        </Tooltip>
                      )}
                    </div>

                    {secondaryDetails.length > 0 && (
                      <div className="flex flex-wrap gap-x-4 gap-y-1 text-[11px] text-muted-foreground">
                        {secondaryDetails.map((row, idx) => (
                          <span
                            key={`${h.id}-kv-${idx}`}
                            className="inline-flex min-w-0 max-w-full items-center gap-1.5"
                          >
                            <span className="shrink-0 font-medium">{row.key}:</span>
                            <span className="truncate font-mono" title={row.value}>
                              {row.value}
                            </span>
                          </span>
                        ))}
                      </div>
                    )}

                    {renderPeerControls(h, onSavePeer ? peer : undefined, peer?.inbound_mode)}
                  </article>
                );
              })}
            </div>
          )}

          {operations.dialog}
        </div>
      </div>
    </TooltipProvider>
  );
};
