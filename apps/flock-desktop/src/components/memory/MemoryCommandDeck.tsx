import React from "react";
import {
  AlertTriangle,
  BookOpen,
  Database,
  FileCode2,
  FileText,
  Layers,
  RefreshCw,
  RotateCcw,
  Search,
  SlidersHorizontal,
  Sparkles,
  X,
} from "lucide-react";
import { formatBytes } from "../../api";
import { countValue, formatCounts } from "../../formatCounts";
import { usePreferences } from "../../PreferencesContext";
import { SelectDropdown, type DropdownOption } from "../Dropdown";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { composing } from "../ui/keyboard";
import { UiTooltip } from "../ui/Tooltip";
import { cn } from "@/lib/utils";
import { IndexFailures } from "../../features/sessiongraph/sync/view/SyncReport";
import type { SessionGraphIndexResponse, SessionGraphStatusResponse } from "../../types";
import {
  ROLE_KINDS,
  type SearchMode,
  type TimeRangeKey,
} from "./memoryUtils";

interface MemoryCommandDeckProps {
  online: boolean;
  query: string;
  searchMode: SearchMode;
  sourceFilter: string;
  workspaceFilter: string;
  timeRange: TimeRangeKey;
  nodeFilter: string;
  roleFilter: string;
  errorsOnly: boolean;
  hasActiveFilters: boolean;
  hasWorkspaces: boolean;
  hasRemoteHubs: boolean;
  sourceOptions: DropdownOption[];
  workspaceOptions: DropdownOption[];
  nodeOptions: DropdownOption[];
  status: SessionGraphStatusResponse | null;
  searching: boolean;
  reindexing: boolean;
  reindexNotice: string | null;
  syncing?: boolean;
  reindexFailures?: SessionGraphIndexResponse["failed"];
  errorMsg: string | null;
  searchInputRef: React.RefObject<HTMLInputElement | null>;
  onQueryChange: (val: string) => void;
  onClearQuery: () => void;
  onSubmit: (e: React.FormEvent) => void;
  onModeChange: (mode: SearchMode) => void;
  onSourceChange: (val: string) => void;
  onWorkspaceChange: (val: string) => void;
  onTimeRangeChange: (val: TimeRangeKey) => void;
  onNodeChange: (val: string) => void;
  onRoleChange: (val: string) => void;
  onErrorsOnlyChange: (next: boolean) => void;
  onResetFilters: () => void;
  statusError?: boolean;
  vaultOpen?: boolean;
  onToggleVault?: () => void;
  onOpenWizard?: () => void;
  onReindex: () => void;
  onDismissNotice: () => void;
  entryKindLabel: (kind: string) => string;
}

export const MemoryCommandDeck: React.FC<MemoryCommandDeckProps> = ({
  online,
  query,
  searchMode,
  sourceFilter,
  workspaceFilter,
  timeRange,
  nodeFilter,
  roleFilter,
  errorsOnly,
  hasActiveFilters,
  hasWorkspaces,
  hasRemoteHubs,
  sourceOptions,
  workspaceOptions,
  nodeOptions,
  status,
  searching,
  reindexing,
  reindexNotice,
  syncing,
  reindexFailures = [],
  errorMsg,
  searchInputRef,
  onQueryChange,
  onClearQuery,
  onSubmit,
  onModeChange,
  onSourceChange,
  onWorkspaceChange,
  onTimeRangeChange,
  onNodeChange,
  onRoleChange,
  onErrorsOnlyChange,
  onResetFilters,
  statusError,
  vaultOpen,
  onToggleVault,
  onOpenWizard,
  onReindex,
  onDismissNotice,
  entryKindLabel,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const isTouchedMode = searchMode === "touched";

  const timeRanges: { key: TimeRangeKey; label: string }[] = [
    { key: "all", label: t.sessiongraph.timeRangeAll },
    { key: "24h", label: t.sessiongraph.timeRange24h },
    { key: "7d", label: t.sessiongraph.timeRange7d },
    { key: "30d", label: t.sessiongraph.timeRange30d },
  ];

  const modeBtnClass = (active: boolean) =>
    cn(
      "inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-full px-2.5 text-xs font-medium whitespace-nowrap transition-all outline-none",
      "focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50",
      active
        ? "bg-card text-foreground shadow-xs"
        : "text-muted-foreground hover:text-foreground"
    );

  const segPillClass = (active: boolean) =>
    cn(
      "inline-flex h-6 cursor-pointer items-center rounded-full px-2.5 text-[11px] font-medium whitespace-nowrap transition-all outline-none",
      "focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50",
      active
        ? "bg-card text-foreground shadow-xs"
        : "text-muted-foreground hover:text-foreground"
    );

  return (
    <header className="gm-command-deck flex shrink-0 flex-col gap-2.5 rounded-xl border border-border bg-card/90 px-3.5 py-3 shadow-xs backdrop-blur-xs">
      <form className="flex flex-wrap items-center gap-2" onSubmit={onSubmit}>
        <div
          className={cn(
            "relative flex h-9 min-w-[200px] flex-1 basis-[260px] items-center gap-2 rounded-lg bg-secondary/55 px-3 transition-all",
            "ring-1 ring-inset ring-input focus-within:bg-background focus-within:ring-2 focus-within:ring-ring"
          )}
        >
          <Search size={15} className="shrink-0 text-muted-foreground" aria-hidden="true" />
          <input
            ref={searchInputRef}
            type="text"
            className="gm-search-input min-w-0 flex-1 bg-transparent text-sm text-foreground outline-none placeholder:text-muted-foreground"
            aria-label={isTouchedMode ? t.sessiongraph.touchedSearchPlaceholder : t.sessiongraph.searchPlaceholder}
            data-dialog-fallback=""
            aria-keyshortcuts="Control+k Meta+k"
            onKeyDown={event => {
              if (event.key === "Enter" && (event.repeat || composing(event.nativeEvent))) event.preventDefault();
            }}
            placeholder={
              isTouchedMode
                ? t.sessiongraph.touchedSearchPlaceholder
                : t.sessiongraph.searchPlaceholder
            }
            value={query}
            onChange={(e) => onQueryChange(e.target.value)}
          />
          {query ? (
            <button
              type="button"
              disabled={!online}
              className="inline-flex size-6 cursor-pointer items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
              onClick={() => { onClearQuery(); searchInputRef.current?.focus(); }}
              aria-label={resolvedLocale === "zh-CN" ? "清空查询" : "Clear query"}
            >
              <X size={13} />
            </button>
          ) : (
            <kbd className="hidden shrink-0 rounded-md bg-card px-1.5 py-0.5 font-mono text-[10px] font-medium text-muted-foreground shadow-xs sm:inline-flex">
              {t.sessiongraph.searchShortcutHint}
            </kbd>
          )}
        </div>

        <div
          className="inline-flex h-9 shrink-0 items-center gap-0.5 rounded-full bg-secondary/70 p-1"
          role="group"
          aria-label={t.sessiongraph.modeLabel}
        >
          <UiTooltip content={t.sessiongraph.modeRecallHint}>
            <button
              type="button"
              disabled={!online}
              className={modeBtnClass(searchMode === "recall")}
              aria-pressed={searchMode === "recall"}
              onClick={() => onModeChange("recall")}
            >
              <Layers size={13} />
              <span>{t.sessiongraph.recallModeShort}</span>
            </button>
          </UiTooltip>
          <UiTooltip content={t.sessiongraph.modeSearchHint}>
            <button
              type="button"
              disabled={!online}
              className={modeBtnClass(searchMode === "search")}
              aria-pressed={searchMode === "search"}
              onClick={() => onModeChange("search")}
            >
              <FileText size={13} />
              <span>{t.sessiongraph.searchModeShort}</span>
            </button>
          </UiTooltip>
          <UiTooltip content={t.sessiongraph.modeTouchedHint}>
            <button
              type="button"
              disabled={!online}
              className={modeBtnClass(searchMode === "touched")}
              aria-pressed={searchMode === "touched"}
              onClick={() => onModeChange("touched")}
            >
              <FileCode2 size={13} />
              <span>{t.sessiongraph.modeTouched}</span>
            </button>
          </UiTooltip>
        </div>

        <Button type="submit" size="default" disabled={!online || searching} className="shrink-0 gm-submit-btn">
          {searching ? <RefreshCw size={14} className="animate-spin" /> : <Sparkles size={14} />}
          <span>{searching ? t.sessiongraph.searching : t.sessiongraph.searchBtn}</span>
        </Button>

        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {onToggleVault && (
            <Button
              type="button"
              variant={vaultOpen ? "secondary" : "ghost"}
              size="sm"
              onClick={onToggleVault}
              aria-pressed={vaultOpen}
              aria-label={t.sessiongraph.vault.title}
              title={t.sessiongraph.vault.title}
              className={cn(vaultOpen && "ring-1 ring-primary/35 text-foreground")}
            >
              <BookOpen size={13} />
              <span className="hidden xl:inline">{resolvedLocale === "zh-CN" ? "记忆库" : "Vault"}</span>
            </Button>
          )}
          {onOpenWizard && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={!online}
              onClick={onOpenWizard}
              aria-label={t.sessiongraph.setupSourcesBtn}
              title={t.sessiongraph.setupSourcesBtn}
            >
              <SlidersHorizontal size={13} />
              <span className="hidden xl:inline">{t.sessiongraph.setupSourcesBtn}</span>
            </Button>
          )}
          <Button
            type="button"
            variant="ghost"
            size="sm"
            disabled={!online || reindexing || syncing || (status?.needsRebuild && nodeFilter !== "local")}
            onClick={onReindex}
            aria-label={reindexing ? t.sessiongraph.reindexing : t.sessiongraph.reindexBtn}
            title={t.sessiongraph.reindexBtn}
          >
            <RefreshCw size={13} className={reindexing ? "animate-spin" : ""} />
            <span className="hidden xl:inline">
              {reindexing ? t.sessiongraph.reindexing : t.sessiongraph.reindexBtn}
            </span>
          </Button>
        </div>
      </form>

      <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border/60 pt-2">
        <div className="flex flex-wrap items-center gap-1.5">
          <SelectDropdown
            disabled={!online}
            value={sourceFilter}
            options={sourceOptions}
            onChange={onSourceChange}
            ariaLabel={t.sessiongraph.sourceLabel}
            size="sm"
            minWidth={128}
          />

          {hasWorkspaces && (
            <SelectDropdown
              disabled={!online}
              value={workspaceFilter}
              options={workspaceOptions}
              onChange={onWorkspaceChange}
              ariaLabel={t.sessiongraph.workspaceLabel}
              size="sm"
              minWidth={150}
            />
          )}

          <div
            className="inline-flex items-center gap-0.5 rounded-full bg-secondary/65 p-0.5"
            role="group"
            aria-label={t.sessiongraph.timeRangeLabel}
          >
            {timeRanges.map((item) => (
              <button
                key={item.key}
                type="button"
                disabled={!online}
                className={segPillClass(timeRange === item.key)}
                aria-pressed={timeRange === item.key}
                onClick={() => onTimeRangeChange(item.key)}
              >
                {item.label}
              </button>
            ))}
          </div>

          {searchMode === "recall" && (
            <UiTooltip content={t.sessiongraph.errorsOnlyHint}>
              <button
                type="button"
                disabled={!online}
                className={cn(
                  "inline-flex h-7 cursor-pointer items-center gap-1 rounded-full px-2.5 text-[11px] font-medium transition-all outline-none",
                  "focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50",
                  errorsOnly
                    ? "bg-destructive/15 text-destructive dark:bg-destructive/22 dark:text-red-200"
                    : "bg-secondary/65 text-muted-foreground hover:text-foreground"
                )}
                aria-pressed={errorsOnly}
                onClick={() => onErrorsOnlyChange(!errorsOnly)}
              >
                <AlertTriangle size={12} />
                <span>{t.sessiongraph.errorsOnlyToggle}</span>
              </button>
            </UiTooltip>
          )}

          {searchMode === "search" && (
            <div
              className="inline-flex items-center gap-0.5 rounded-full bg-secondary/65 p-0.5"
              role="group"
              aria-label={t.sessiongraph.roleFilterLabel}
            >
              <button
                type="button"
                disabled={!online}
                className={segPillClass(roleFilter === "")}
                aria-pressed={roleFilter === ""}
                onClick={() => onRoleChange("")}
              >
                {t.sessiongraph.roleAll}
              </button>
              {ROLE_KINDS.map((kind) => (
                <button
                  key={kind}
                  type="button"
                  disabled={!online}
                  className={segPillClass(roleFilter === kind)}
                  aria-pressed={roleFilter === kind}
                  onClick={() => onRoleChange(kind)}
                >
                  {entryKindLabel(kind)}
                </button>
              ))}
            </div>
          )}

          {hasRemoteHubs && (
            <SelectDropdown
              disabled={!online}
              value={nodeFilter}
              options={nodeOptions}
              onChange={onNodeChange}
              ariaLabel={t.sessiongraph.nodeLabel}
              size="sm"
              minWidth={142}
            />
          )}

          {hasActiveFilters && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              disabled={!online}
              onClick={onResetFilters}
              className="h-7 px-2 text-[11px] text-muted-foreground hover:text-foreground"
            >
              <RotateCcw size={11} />
              <span>{t.sessiongraph.clearFiltersBtn}</span>
            </Button>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
          <Database size={12} className="shrink-0 opacity-80" aria-hidden="true" />
          {status?.indexed ? (
            <>
              <span className="font-mono tabular-nums">
                {formatCounts(t.sessiongraph.statsIndexed, {
                  sessions: status.sessions,
                  entries: status.entries,
                  workspaces: status.workspaces,
                  size: formatBytes(status.bytes),
                })}
              </span>
              {countValue(status.digests) != null && (
                <Badge variant="secondary" className="font-mono text-[10px]">
                  {resolvedLocale === "zh-CN"
                    ? `${status.digests} 卡`
                    : `${status.digests} ${status.digests === 1 ? "card" : "cards"}`}
                </Badge>
              )}
              {Number.isInteger(status.schemaVersion) && (status.schemaVersion ?? 0) > 0 && (
                <UiTooltip content={t.sessiongraph.engineTooltip}>
                  <span className="inline-flex items-center rounded-full bg-indigo-500/12 px-2 py-0.5 font-mono text-[10px] font-medium text-indigo-700 dark:bg-indigo-400/18 dark:text-indigo-200">
                    <span className="gm-engine-pill mono">v{status.schemaVersion}</span>
                  </span>
                </UiTooltip>
              )}
            </>
          ) : (
            <span className="font-medium">
              {!online
                ? (resolvedLocale === "zh-CN" ? "离线" : "Offline")
                : statusError
                  ? (resolvedLocale === "zh-CN" ? "索引状态未知" : "Index status unknown")
                  : status
                    ? (status.needsRebuild ? t.sessiongraph.rebuildRequired : t.sessiongraph.statsNotIndexed)
                    : "—"}
            </span>
          )}
        </div>
      </div>

      {reindexNotice && <IndexFailures failures={reindexFailures} />}
      {(reindexNotice || errorMsg) && (
        <div
          className={cn(
            "flex items-center justify-between gap-2 rounded-lg px-3 py-2 text-xs font-medium",
            errorMsg
              ? "bg-destructive/12 text-destructive dark:bg-destructive/18 dark:text-red-200"
              : reindexFailures.length
                ? "bg-amber-500/12 text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
                : "bg-emerald-500/12 text-emerald-800 dark:bg-emerald-400/18 dark:text-emerald-200"
          )}
        >
          <span className="min-w-0 wrap-anywhere" role={errorMsg ? "alert" : "status"}>{errorMsg || reindexNotice}</span>
          <button
            type="button"
            className="inline-flex size-5 shrink-0 cursor-pointer items-center justify-center rounded-md opacity-75 transition-opacity hover:opacity-100 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            aria-label={t.sessiongraph.sendCloseBtn}
            onClick={onDismissNotice}
          >
            <X size={12} />
          </button>
        </div>
      )}
    </header>
  );
};
