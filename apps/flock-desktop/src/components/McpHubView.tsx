import React, { useMemo, useState } from "react";
import {
  AlertTriangle,
  ClipboardCheck,
  Copy,
  ExternalLink,
  FolderSearch,
  Lock,
  Pencil,
  PlugZap,
  Plus,
  RefreshCw,
  Search,
  Server,
  Trash2,
  Wrench,
  X,
} from "lucide-react";
import { formatDateTime } from "../api";
import {
  formatSourceHarnessLabel,
  isExternalSourceHarness,
  selectAssetRows,
  toAssetPeerId,
} from "../features/assets/catalog/view";
import { catalogMessages } from "../features/assets/catalog/view/messages";
import {
  McpWorkspace,
  type McpControls,
} from "../features/mcp/components/McpWorkspace";
import { summarizeTransport } from "../features/mcp/model/overview";
import { getHarnessMeta, getHarnessShortLabel } from "../harnesses";
import { fmt, type Messages } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { cn } from "@/lib/utils";
import { usePreferences } from "../PreferencesContext";
import {
  ASSET_PEERS,
  type HarnessDetection,
  type ManagedMcpServer,
  type McpServerView,
  type McpTransport,
} from "../types";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardFooter,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Separator } from "@/components/ui/separator";
import { Switch } from "@/components/ui/Switch";
import {
  Tooltip,
  TooltipContent,
  TooltipTrigger,
} from "@/components/ui/Tooltip";
import { PeerAvatar } from "./ui/PeerIdentity";

interface McpHubViewProps {
  online: boolean;
  harnesses?: HarnessDetection[];
  peerAvatars?: Record<string, string>;
}

export const McpHubView: React.FC<McpHubViewProps> = (props) => (
  <McpWorkspace {...props}>
    {(controls) => <McpCatalogView {...controls} />}
  </McpWorkspace>
);

type FilterMode = "all" | "managed" | "unmanaged";

function runtimeBadgeVariant(
  status: string
): "success" | "secondary" | "destructive" | "outline" {
  const norm = status.trim().toLowerCase();
  if (norm === "running" || norm === "connected") return "success";
  if (norm === "cached") return "secondary";
  if (norm === "error" || norm === "failed") return "destructive";
  return "outline";
}

function runtimeDotClass(status: string): string {
  const norm = status.trim().toLowerCase();
  if (norm === "running" || norm === "connected") return "bg-emerald-500";
  if (norm === "cached") return "bg-primary";
  if (norm === "error" || norm === "failed") return "bg-destructive";
  return "bg-muted-foreground/60";
}

function transportBadgeClass(kind: McpTransport["type"]): string {
  if (kind === "stdio") {
    return "border-violet-500/25 bg-violet-500/10 text-violet-700 dark:text-violet-300";
  }
  if (kind === "http") {
    return "border-primary/25 bg-primary/10 text-primary dark:text-indigo-300";
  }
  return "border-amber-500/25 bg-amber-500/10 text-amber-800 dark:text-amber-300";
}

function CopyTextButton({
  text,
  ariaLabel,
  copiedLabel,
}: {
  text: string;
  ariaLabel: string;
  copiedLabel: string;
}) {
  const [copied, setCopied] = useState(false);

  const handleCopy = () => {
    void navigator.clipboard?.writeText(text).then(
      () => {
        setCopied(true);
        window.setTimeout(() => setCopied(false), 1600);
      },
      () => {}
    );
  };

  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <button
          type="button"
          onClick={handleCopy}
          aria-label={copied ? copiedLabel : ariaLabel}
          className="inline-flex size-6 shrink-0 cursor-pointer items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50"
        >
          {copied ? (
            <ClipboardCheck className="size-3.5 text-emerald-500" aria-hidden="true" />
          ) : (
            <Copy className="size-3.5" aria-hidden="true" />
          )}
        </button>
      </TooltipTrigger>
      <TooltipContent side="top">{copied ? copiedLabel : ariaLabel}</TooltipContent>
    </Tooltip>
  );
}

/**
 * Authorization pill matrix for MCP servers.
 * Active pills are strictly distinguished by primary highlight + aria-pressed="true"
 * (never a checkmark icon). Inactive pills stay in a low-saturation ghost style.
 */
function McpPeerMatrix({
  t,
  enabledPeers,
  peerAvatars,
  disabled,
  onToggle,
}: {
  t: Messages;
  enabledPeers: string[];
  peerAvatars?: Record<string, string>;
  disabled: boolean;
  onToggle: (peerId: string) => void;
}) {
  return (
    <div
      className="flex flex-wrap gap-1.5"
      role="group"
      aria-label={t.mcp.peerAccessLabel}
    >
      {ASSET_PEERS.map((peerId) => {
        const meta = getHarnessMeta(peerId);
        const label = getHarnessShortLabel(t, peerId);
        const active = enabledPeers.includes(peerId);
        const avatarUrl = peerAvatars?.[peerId] ?? peerAvatars?.[meta.target];
        return (
          <button
            key={peerId}
            type="button"
            disabled={disabled}
            aria-pressed={active}
            onClick={() => onToggle(peerId)}
            className={cn(
              "inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-xs font-medium transition-colors outline-none select-none cursor-pointer",
              "focus-visible:ring-2 focus-visible:ring-ring/50",
              "disabled:cursor-not-allowed disabled:opacity-50",
              active
                ? "border-primary/80 bg-primary text-primary-foreground shadow-xs hover:bg-primary-hover"
                : "border-border bg-transparent text-muted-foreground hover:border-primary/35 hover:bg-secondary/70 hover:text-foreground"
            )}
          >
            <span
              className="inline-flex shrink-0 items-center justify-center overflow-hidden rounded-full"
              aria-hidden="true"
            >
              <PeerAvatar
                peerId={peerId}
                harnessKind={meta.kind}
                avatarUrl={avatarUrl}
                size={15}
              />
            </span>
            <span className="truncate">{label}</span>
          </button>
        );
      })}
    </div>
  );
}

/**
 * Built-in locked `flock` gateway peer pills.
 * Must always cover all `ASSET_PEERS` (plus any extra non-duplicate sources) and
 * use native `<button disabled aria-disabled="true">` WITHOUT `pointer-events-none`
 * so hover reliably surfaces `cursor: not-allowed` and dimmed disabled feedback.
 */
function BuiltinGatewayPeers({
  t,
  peers,
  peerAvatars,
}: {
  t: Messages;
  peers: string[];
  peerAvatars?: Record<string, string>;
}) {
  return (
    <div
      className="flex flex-wrap gap-1.5"
      role="group"
      aria-label={t.mcp.builtinGatewayPeersLabel}
    >
      {peers.map((harnessId) => {
        const meta = getHarnessMeta(harnessId);
        const avatarUrl =
          peerAvatars?.[harnessId] ?? peerAvatars?.[meta.target];
        return (
          <button
            key={harnessId}
            type="button"
            disabled
            aria-disabled="true"
            title={t.mcp.builtinGatewayManagedBy}
            className={cn(
              "inline-flex h-7 items-center gap-1.5 rounded-full border px-2.5 text-xs font-medium select-none",
              "border-primary/35 bg-primary/12 text-foreground/85 opacity-80",
              "cursor-not-allowed transition-opacity hover:opacity-50 disabled:cursor-not-allowed disabled:opacity-80 disabled:hover:opacity-50"
            )}
          >
            <span
              className="inline-flex shrink-0 items-center justify-center overflow-hidden rounded-full"
              aria-hidden="true"
            >
              <PeerAvatar
                peerId={harnessId}
                harnessKind={meta.kind}
                avatarUrl={avatarUrl}
                size={15}
              />
            </span>
            <span className="truncate">{formatSourceHarnessLabel(t, harnessId)}</span>
          </button>
        );
      })}
    </div>
  );
}

function McpCatalogView({
  snapshot,
  peerAvatars,
  disabled,
  refreshing: loading,
  refresh,
  edit,
  remove,
  togglePeer,
  inspect,
  keepAlive,
  adopt,
  sources,
}: McpControls) {
  const { resolvedLocale: locale, t } = usePreferences();
  const zh = locale === "zh-CN";
  const cm = catalogMessages[locale];
  const [query, setQuery] = useState("");
  const [filterMode, setFilterMode] = useState<FilterMode>("all");

  const all = useMemo(() => selectAssetRows(snapshot), [snapshot]);
  const gateway = useMemo(
    () => all.find((row) => row.kind === "gateway"),
    [all]
  );
  const builtinGatewayGroup = gateway?.data ?? null;
  const endpoint = builtinGatewayGroup?.instances.find(
    (item) => item.transport.type !== "stdio"
  );
  const builtinGatewayEndpoint = endpoint
    ? summarizeTransport(endpoint.transport)
    : "http://127.0.0.1:47200/mcp";

  // Always include all 10 ASSET_PEERS in the built-in gateway card, plus any
  // non-duplicate external/custom sources reported by discovery.
  const builtinGatewayPeers = useMemo(() => {
    const seen = new Set<string>();
    const list: string[] = [];
    for (const peerId of ASSET_PEERS) {
      seen.add(peerId);
      list.push(peerId);
    }
    for (const raw of gateway?.sources ?? []) {
      const canonical = toAssetPeerId(raw);
      if (canonical && seen.has(canonical)) continue;
      const key = canonical ?? raw;
      if (seen.has(key)) continue;
      seen.add(key);
      list.push(raw);
    }
    return list;
  }, [gateway]);

  const rows = useMemo(
    () =>
      selectAssetRows(
        {
          ...snapshot,
          gatewayTerms: [
            t.mcp.builtinGatewayBadge,
            t.mcp.builtinGatewayDesc,
            builtinGatewayEndpoint,
            ...builtinGatewayPeers,
          ],
        },
        { query, status: filterMode }
      ),
    [
      snapshot,
      query,
      filterMode,
      t.mcp.builtinGatewayBadge,
      t.mcp.builtinGatewayDesc,
      builtinGatewayEndpoint,
      builtinGatewayPeers,
    ]
  );

  const queryNorm = query.trim().toLowerCase();
  const gatewayMatchesQuery = useMemo(() => {
    if (!queryNorm) return true;
    const hay = [
      builtinGatewayGroup?.id ?? "flock",
      t.mcp.builtinGatewayBadge,
      t.mcp.builtinGatewayDesc,
      builtinGatewayEndpoint,
      ...builtinGatewayPeers,
    ]
      .join(" ")
      .toLowerCase();
    return hay.includes(queryNorm);
  }, [
    queryNorm,
    builtinGatewayGroup?.id,
    t.mcp.builtinGatewayBadge,
    t.mcp.builtinGatewayDesc,
    builtinGatewayEndpoint,
    builtinGatewayPeers,
  ]);

  const showBuiltinGateway =
    filterMode !== "unmanaged" &&
    (rows.some((row) => row.kind === "gateway") || gatewayMatchesQuery);

  const filteredManaged = useMemo(
    () =>
      rows.flatMap((row) =>
        row.kind === "mcp" && row.managed ? [row.data] : []
      ),
    [rows]
  );
  const filteredDiscovered = useMemo(
    () =>
      rows.flatMap((row) =>
        row.kind === "mcp" && !row.managed ? [row.data] : []
      ),
    [rows]
  );

  const managedServerCount = snapshot.overview.managed.length;
  const managedTotalCount = managedServerCount + 1;
  const unmanagedCount = snapshot.overview.discovered.filter(
    (group) => !(group.locked && group.id.toLowerCase() === "flock")
  ).length;
  const totalCount = managedTotalCount + unmanagedCount;
  const filteredManagedCount =
    filteredManaged.length + Number(showBuiltinGateway);
  const showManagedSection = filterMode !== "unmanaged";
  const showDiscoveredSection = filterMode !== "managed";
  const hasActiveFilter = queryNorm.length > 0 || filterMode !== "all";

  const clearFilters = () => {
    setQuery("");
    setFilterMode("all");
  };

  const renderRuntimeBadge = (status: string) => {
    const key = status.trim().toLowerCase();
    const label = t.mcp.runtimeStatuses[key] ?? status;
    return (
      <Badge variant={runtimeBadgeVariant(status)} className="gap-1.5">
        <span
          className={cn("size-1.5 rounded-full", runtimeDotClass(status))}
          aria-hidden="true"
        />
        {label}
      </Badge>
    );
  };

  const renderToolCountTrigger = (item: McpServerView) => {
    const countLabel =
      item.tool_count === 1
        ? fmt(t.mcp.toolCountSingular, { count: item.tool_count })
        : fmt(t.mcp.toolCount, { count: item.tool_count });
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <button
            type="button"
            disabled={disabled}
            onClick={() => inspect(item.server.id)}
            className="inline-flex h-5 cursor-pointer items-center gap-1 rounded-full border border-border bg-secondary/70 px-2 text-[11px] font-medium text-secondary-foreground transition-colors hover:border-primary/40 hover:bg-primary/10 hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50"
          >
            <Wrench className="size-3" aria-hidden="true" />
            <span>{countLabel}</span>
          </button>
        </TooltipTrigger>
        <TooltipContent side="top">{t.mcp.toolsInspectorTooltip}</TooltipContent>
      </Tooltip>
    );
  };

  const renderKeepAliveSwitch = (srv: ManagedMcpServer) => (
    <Tooltip>
      <TooltipTrigger asChild>
        <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-muted-foreground select-none">
          <span>{t.mcp.keepAliveLabel}</span>
          <Switch
            checked={srv.keep_alive}
            disabled={disabled}
            aria-label={`${t.mcp.keepAliveLabel} ${srv.id}`}
            onCheckedChange={(checked) => keepAlive(srv, checked)}
          />
        </label>
      </TooltipTrigger>
      <TooltipContent side="top">{t.mcp.keepAliveTooltip}</TooltipContent>
    </Tooltip>
  );

  return (
    <div className="mx-auto w-full max-w-5xl space-y-6 px-5 py-5 sm:px-6">
      {/* Header & primary actions */}
      <div className="flex flex-col gap-4 sm:flex-row sm:items-start sm:justify-between">
        <div className="min-w-0 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-base font-semibold tracking-tight text-foreground">
              {t.mcp.headerTitle}
            </h2>
            <Badge
              variant="outline"
              className="border-primary/25 bg-primary/10 text-primary dark:text-indigo-300"
            >
              {zh ? "内置 14 工具" : "14 built-in tools"}
            </Badge>
            <a
              href={
                zh
                  ? "https://cc19990113.github.io/flock/docs/tools/mcp-gateway/"
                  : "https://cc19990113.github.io/flock/docs/en/tools/mcp-gateway/"
              }
              target="_blank"
              rel="noopener noreferrer"
              onClick={handleExternalLinkClick}
              className="inline-flex items-center gap-1 rounded-full border border-border bg-secondary/50 px-2 py-0.5 text-[11px] font-medium text-muted-foreground transition-colors hover:border-primary/35 hover:text-primary"
            >
              <ExternalLink className="size-3" aria-hidden="true" />
              <span>{zh ? "网关文档" : "Gateway Docs"}</span>
            </a>
          </div>
          <p className="text-xs leading-relaxed text-muted-foreground">
            {t.mcp.headerDesc}
          </p>
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-2">
          <Button
            variant="outline"
            size="sm"
            disabled={disabled}
            onClick={() => void refresh()}
          >
            <RefreshCw
              className={cn("size-3.5", loading && "animate-spin")}
              aria-hidden="true"
            />
            {t.mcp.refreshScan}
          </Button>
          <Button
            variant="outline"
            size="sm"
            disabled={disabled}
            onClick={() => sources()}
          >
            <FolderSearch className="size-3.5" aria-hidden="true" />
            {t.mcp.externalSourcesBtn}
          </Button>
          <Button size="sm" disabled={disabled} onClick={() => edit()}>
            <Plus className="size-3.5" aria-hidden="true" />
            {t.mcp.addMcp}
          </Button>
        </div>
      </div>

      {/* Filter segments + Search */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div
          className="inline-flex w-fit shrink-0 items-center gap-1 rounded-lg border border-border bg-secondary/50 p-1"
          role="group"
          aria-label={t.mcp.kvStatus}
        >
          {(
            [
              ["all", t.mcp.filterAll, totalCount],
              ["managed", t.mcp.filterManaged, managedTotalCount],
              ["unmanaged", t.mcp.filterUnmanaged, unmanagedCount],
            ] as const
          ).map(([status, label, count]) => {
            const active = filterMode === status;
            return (
              <button
                key={status}
                type="button"
                aria-pressed={active}
                onClick={() => setFilterMode(status)}
                className={cn(
                  "cursor-pointer whitespace-nowrap rounded-md px-2.5 py-1 text-xs font-medium tabular-nums transition-colors outline-none",
                  "focus-visible:ring-2 focus-visible:ring-ring/50",
                  active
                    ? "bg-card text-foreground shadow-xs"
                    : "text-muted-foreground hover:text-foreground"
                )}
              >
                {fmt(label, { count })}
              </button>
            );
          })}
        </div>

        <div className="relative w-full min-w-[220px] flex-1 sm:max-w-80">
          <Search
            className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
            aria-hidden="true"
          />
          <Input
            type="search"
            value={query}
            aria-label={t.mcp.searchPlaceholder}
            placeholder={t.mcp.searchPlaceholder}
            onChange={(e) => setQuery(e.target.value)}
            className="h-8 bg-card pl-8 pr-8 text-xs"
          />
          {query && (
            <button
              type="button"
              aria-label={cm.clear}
              onClick={() => setQuery("")}
              className="absolute top-1/2 right-2 -translate-y-1/2 cursor-pointer rounded p-0.5 text-muted-foreground hover:text-foreground"
            >
              <X className="size-3.5" aria-hidden="true" />
            </button>
          )}
        </div>
      </div>

      {/* Section 1: Managed MCP Gateway & Servers */}
      {showManagedSection && (
        <section className="space-y-3">
          <div className="flex items-center gap-2 text-xs font-semibold text-foreground">
            <Server className="size-3.5 text-muted-foreground" aria-hidden="true" />
            <span>{fmt(t.mcp.managedHeading, { count: filteredManagedCount })}</span>
          </div>

          {!loading && filteredManagedCount === 0 ? (
            <Card className="border-dashed bg-card/60">
              <CardContent className="flex flex-col items-center justify-center gap-2 py-10 text-center">
                <Server className="size-6 text-muted-foreground/60" aria-hidden="true" />
                <div className="text-sm font-medium text-foreground">
                  {hasActiveFilter ? cm.noMatch : t.mcp.managedEmptyTitle}
                </div>
                <p className="max-w-md text-xs text-muted-foreground">
                  {hasActiveFilter
                    ? zh
                      ? "没有匹配的已托管 MCP 服务，试试调整关键词或清除筛选。"
                      : "No managed MCP servers match your current search or filter."
                    : t.mcp.managedEmptyDesc}
                </p>
                {hasActiveFilter && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={clearFilters}
                    className="mt-1"
                  >
                    {cm.clear}
                  </Button>
                )}
              </CardContent>
            </Card>
          ) : (
            <div className="grid grid-cols-1 gap-4 xl:grid-cols-2">
              {showBuiltinGateway && (
                <Card
                  key="__builtin-flock__"
                  data-testid="builtin-flock-gateway"
                  className="border-primary/25 bg-gradient-to-br from-card via-card to-primary/[0.04]"
                >
                  <CardHeader className="gap-2 pb-3">
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="min-w-0 space-y-1">
                        <CardTitle className="flex items-center gap-2 text-sm">
                          <span className="truncate font-mono">
                            {builtinGatewayGroup?.id ?? "flock"}
                          </span>
                        </CardTitle>
                        <CardDescription className="text-xs leading-relaxed">
                          {t.mcp.builtinGatewayDesc}
                        </CardDescription>
                      </div>
                      <div className="flex flex-wrap items-center gap-1.5">
                        <Badge
                          variant="outline"
                          className={transportBadgeClass("http")}
                        >
                          http
                        </Badge>
                        <Badge variant="success">
                          {t.mcp.builtinGatewayBadge}
                        </Badge>
                        <Tooltip>
                          <TooltipTrigger asChild>
                            <Badge variant="outline" className="text-muted-foreground">
                              <Lock className="size-3" aria-hidden="true" />
                              {t.mcp.lockedBadge}
                            </Badge>
                          </TooltipTrigger>
                          {builtinGatewayGroup?.lock_reason && (
                            <TooltipContent side="top">
                              {builtinGatewayGroup.lock_reason}
                            </TooltipContent>
                          )}
                        </Tooltip>
                      </div>
                    </div>
                  </CardHeader>

                  <CardContent className="flex flex-1 flex-col gap-4 pb-3">
                    <div className="flex items-center justify-between gap-2 rounded-lg bg-muted/60 px-3 py-2">
                      <code className="min-w-0 truncate font-mono text-xs text-foreground/90">
                        {builtinGatewayEndpoint}
                      </code>
                      <CopyTextButton
                        text={builtinGatewayEndpoint}
                        ariaLabel={zh ? "复制端点" : "Copy endpoint"}
                        copiedLabel={zh ? "已复制" : "Copied"}
                      />
                    </div>

                    <div className="space-y-2">
                      <div className="text-[11px] font-medium text-muted-foreground">
                        {t.mcp.builtinGatewayPeersLabel}
                      </div>
                      <BuiltinGatewayPeers
                        t={t}
                        peers={builtinGatewayPeers}
                        peerAvatars={peerAvatars}
                      />
                    </div>
                  </CardContent>

                  <CardFooter className="mt-auto justify-between gap-2 py-2.5 text-xs text-muted-foreground">
                    <span className="inline-flex items-center gap-1.5">
                      <Lock className="size-3" aria-hidden="true" />
                      {t.mcp.builtinGatewayManagedBy}
                    </span>
                  </CardFooter>
                </Card>
              )}

              {filteredManaged.map((item) => {
                const srv = item.server;
                const endpointSummary = summarizeTransport(srv.transport);
                return (
                  <Card key={srv.id} className="bg-card">
                    <CardHeader className="gap-2 pb-3">
                      <div className="flex flex-wrap items-start justify-between gap-2">
                        <div className="min-w-0 space-y-1">
                          <CardTitle className="truncate font-mono text-sm">
                            {srv.id}
                          </CardTitle>
                          {srv.description && (
                            <CardDescription className="line-clamp-2 text-xs leading-relaxed">
                              {srv.description}
                            </CardDescription>
                          )}
                        </div>
                        <div className="flex flex-wrap items-center gap-1.5">
                          <Badge
                            variant="outline"
                            className={transportBadgeClass(srv.transport.type)}
                          >
                            {srv.transport.type}
                          </Badge>
                          {renderRuntimeBadge(item.runtime_status)}
                          {renderToolCountTrigger(item)}
                          {item.stashed_harnesses.length > 0 && (
                            <Badge variant="outline" className="text-muted-foreground">
                              {fmt(t.mcp.stashedBadge, {
                                count: item.stashed_harnesses.length,
                              })}
                            </Badge>
                          )}
                        </div>
                      </div>
                    </CardHeader>

                    <CardContent className="flex flex-1 flex-col gap-3.5 pb-3">
                      <div className="space-y-1.5">
                        <div className="flex items-center justify-between gap-2 rounded-lg bg-muted/60 px-3 py-2">
                          <code className="min-w-0 truncate font-mono text-xs text-foreground/90">
                            {endpointSummary}
                          </code>
                          <CopyTextButton
                            text={endpointSummary}
                            ariaLabel={zh ? "复制命令或地址" : "Copy command or URL"}
                            copiedLabel={zh ? "已复制" : "Copied"}
                          />
                        </div>
                        {(item.tools_updated_at || item.last_used_at) && (
                          <div className="text-[11px] text-muted-foreground">
                            {item.tools_updated_at
                              ? fmt(t.mcp.toolsUpdatedLabel, {
                                  time: formatDateTime(
                                    item.tools_updated_at,
                                    locale
                                  ),
                                })
                              : ""}
                            {item.tools_updated_at && item.last_used_at
                              ? " · "
                              : ""}
                            {item.last_used_at
                              ? fmt(t.mcp.lastUsedLabel, {
                                  time: formatDateTime(
                                    item.last_used_at,
                                    locale
                                  ),
                                })
                              : ""}
                          </div>
                        )}
                        {item.last_error && (
                          <div className="rounded-lg border border-destructive/25 bg-destructive/10 px-3 py-2 text-xs break-words text-destructive">
                            {item.last_error}
                          </div>
                        )}
                      </div>

                      <Separator />

                      <div className="space-y-2">
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-[11px] font-medium text-muted-foreground">
                            {t.mcp.peerAccessLabel}
                          </span>
                          {renderKeepAliveSwitch(srv)}
                        </div>
                        <McpPeerMatrix
                          t={t}
                          enabledPeers={srv.enabled_peers}
                          peerAvatars={peerAvatars}
                          disabled={disabled}
                          onToggle={(peerId) => togglePeer(srv, peerId)}
                        />
                      </div>
                    </CardContent>

                    <CardFooter className="mt-auto justify-end gap-2 py-2.5">
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={disabled}
                        onClick={() => edit(srv)}
                      >
                        <Pencil className="size-3.5" aria-hidden="true" />
                        {t.mcp.edit}
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        disabled={disabled}
                        onClick={() => remove(srv.id)}
                        className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                      >
                        <Trash2 className="size-3.5" aria-hidden="true" />
                        {t.mcp.deleteBtn}
                      </Button>
                    </CardFooter>
                  </Card>
                );
              })}
            </div>
          )}
        </section>
      )}

      {/* Section 2: Discovered Unmanaged MCP Servers */}
      {showDiscoveredSection && (
        <section className="space-y-3">
          <div className="flex items-center gap-2 text-xs font-semibold text-foreground">
            <PlugZap className="size-3.5 text-muted-foreground" aria-hidden="true" />
            <span>
              {fmt(t.mcp.discoveredHeading, {
                count: filteredDiscovered.length,
              })}
            </span>
          </div>

          {!loading && filteredDiscovered.length === 0 ? (
            <Card className="border-dashed bg-card/60">
              <CardContent className="flex flex-col items-center justify-center gap-2 py-8 text-center">
                <PlugZap className="size-5 text-muted-foreground/60" aria-hidden="true" />
                <div className="text-sm font-medium text-foreground">
                  {hasActiveFilter ? cm.noMatch : t.mcp.discoveredEmptyTitle}
                </div>
                <p className="max-w-md text-xs text-muted-foreground">
                  {hasActiveFilter
                    ? zh
                      ? "没有匹配的待接管 MCP 服务。"
                      : "No discovered MCP servers match your current search or filter."
                    : t.mcp.discoveredEmptyDesc}
                </p>
                {hasActiveFilter && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={clearFilters}
                    className="mt-1"
                  >
                    {cm.clear}
                  </Button>
                )}
              </CardContent>
            </Card>
          ) : (
            <div className="grid grid-cols-1 gap-4 xl:grid-cols-2">
              {filteredDiscovered.map((group) => (
                <Card key={group.id} className="bg-card">
                  <CardHeader className="gap-2 pb-3">
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <CardTitle className="truncate font-mono text-sm">
                        {group.id}
                      </CardTitle>
                      <div className="flex flex-wrap items-center gap-1.5">
                        {group.has_conflict && (
                          <Badge variant="warning">
                            <AlertTriangle className="size-3" aria-hidden="true" />
                            {t.mcp.conflictBadge}
                          </Badge>
                        )}
                        {group.locked && (
                          <Tooltip>
                            <TooltipTrigger asChild>
                              <Badge variant="outline" className="text-muted-foreground">
                                <Lock className="size-3" aria-hidden="true" />
                                {t.mcp.lockedBadge}
                              </Badge>
                            </TooltipTrigger>
                            {group.lock_reason && (
                              <TooltipContent side="top">
                                {group.lock_reason}
                              </TooltipContent>
                            )}
                          </Tooltip>
                        )}
                      </div>
                    </div>
                    {group.locked && group.lock_reason && (
                      <CardDescription className="text-xs">
                        {group.lock_reason}
                      </CardDescription>
                    )}
                  </CardHeader>

                  <CardContent className="flex flex-1 flex-col gap-3 pb-3">
                    <div className="divide-y divide-border rounded-lg bg-muted/45">
                      {group.instances.map((inst, idx) => {
                        const meta = getHarnessMeta(inst.harness);
                        return (
                          <div
                            key={`${inst.harness}-${inst.config_path}-${idx}`}
                            className="space-y-1 px-3 py-2.5"
                          >
                            <div className="flex flex-wrap items-center justify-between gap-2">
                              <div className="flex min-w-0 items-center gap-2">
                                {isExternalSourceHarness(inst.harness) ? (
                                  <FolderSearch
                                    className="size-4 shrink-0 text-primary"
                                    aria-hidden="true"
                                  />
                                ) : (
                                  <span
                                    className="inline-flex shrink-0 items-center justify-center overflow-hidden rounded-full"
                                    aria-hidden="true"
                                  >
                                    <PeerAvatar
                                      peerId={inst.harness}
                                      harnessKind={meta.kind}
                                      avatarUrl={peerAvatars?.[meta.defaultPeerId]}
                                      size={18}
                                    />
                                  </span>
                                )}
                                <span className="truncate text-xs font-medium text-foreground">
                                  {formatSourceHarnessLabel(t, inst.harness)}
                                </span>
                                <Badge
                                  variant="outline"
                                  className={transportBadgeClass(
                                    inst.transport.type
                                  )}
                                >
                                  {inst.transport.type}
                                </Badge>
                              </div>
                              <div className="flex flex-wrap items-center gap-1">
                                {!inst.takeover_supported && (
                                  <Badge variant="secondary">
                                    {t.mcp.readOnlyBadge}
                                  </Badge>
                                )}
                                {inst.locked && (
                                  <Tooltip>
                                    <TooltipTrigger asChild>
                                      <Badge variant="outline">
                                        <Lock className="size-2.5" aria-hidden="true" />
                                        {t.mcp.lockedBadge}
                                      </Badge>
                                    </TooltipTrigger>
                                    {inst.lock_reason && (
                                      <TooltipContent side="top">
                                        {inst.lock_reason}
                                      </TooltipContent>
                                    )}
                                  </Tooltip>
                                )}
                              </div>
                            </div>
                            <code className="block break-all font-mono text-[11px] text-foreground/85">
                              {inst.raw_summary ||
                                summarizeTransport(inst.transport)}
                            </code>
                            <code className="block break-all font-mono text-[11px] text-muted-foreground">
                              {inst.config_path}
                            </code>
                          </div>
                        );
                      })}
                    </div>

                    {group.diff_summary.length > 0 && (
                      <div
                        className={cn(
                          "space-y-0.5 rounded-lg px-3 py-2 font-mono text-[11px]",
                          group.has_conflict
                            ? "bg-amber-500/10 text-amber-800 dark:text-amber-300"
                            : "bg-muted/60 text-muted-foreground"
                        )}
                      >
                        {group.diff_summary.map((line, i) => (
                          <div key={i} className="break-words">
                            {line}
                          </div>
                        ))}
                      </div>
                    )}
                  </CardContent>

                  <CardFooter className="mt-auto justify-end py-2.5">
                    <Button
                      size="sm"
                      disabled={
                        disabled || group.locked || !group.instances.length
                      }
                      onClick={() => adopt(group)}
                    >
                      <PlugZap className="size-3.5" aria-hidden="true" />
                      {t.mcp.adoptBtn}
                    </Button>
                  </CardFooter>
                </Card>
              ))}
            </div>
          )}
        </section>
      )}
    </div>
  );
}
