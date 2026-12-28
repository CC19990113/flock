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
import { composing } from "../ui/keyboard";
import { UiTooltip } from "../ui/Tooltip";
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
  reindexNotice, syncing, reindexFailures = [],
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
  statusError, vaultOpen, onToggleVault,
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

  return (
    <header className="gm-command-deck">
      <form className="gm-search-row" onSubmit={onSubmit}>
        <div className="gm-search-box">
          <Search size={15} className="gm-search-icon" />
          <input
            ref={searchInputRef}
            type="text"
            className="gm-search-input"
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
              className="gm-search-clear"
              onClick={() => { onClearQuery(); searchInputRef.current?.focus(); }}
              aria-label={resolvedLocale === "zh-CN" ? "清空查询" : "Clear query"}
            >
              <X size={13} />
            </button>
          ) : (
            <kbd className="gm-kbd mono">{t.sessiongraph.searchShortcutHint}</kbd>
          )}
        </div>

        <div className="gm-mode-seg" role="group" aria-label={t.sessiongraph.modeLabel}>
          <UiTooltip content={t.sessiongraph.modeRecallHint}>
            <button
              type="button"
              disabled={!online}
              className={`gm-mode-btn ${searchMode === "recall" ? "active" : ""}`}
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
              className={`gm-mode-btn ${searchMode === "search" ? "active" : ""}`}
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
              className={`gm-mode-btn ${searchMode === "touched" ? "active" : ""}`}
              aria-pressed={searchMode === "touched"}
              onClick={() => onModeChange("touched")}
            >
              <FileCode2 size={13} />
              <span>{t.sessiongraph.modeTouched}</span>
            </button>
          </UiTooltip>
        </div>

        <button
          type="submit"
          className="btn btn-primary gm-submit-btn"
          disabled={!online || searching}
        >
          {searching ? <RefreshCw size={14} className="spin" /> : <Sparkles size={14} />}
          <span>{searching ? t.sessiongraph.searching : t.sessiongraph.searchBtn}</span>
        </button>

        <div className="gm-deck-actions">
          {onToggleVault && (
            <button type="button" className="btn btn-sm" onClick={onToggleVault}
              aria-pressed={vaultOpen} aria-label={t.sessiongraph.vault.title} title={t.sessiongraph.vault.title}>
              <BookOpen size={13} />
              <span className="gm-hide-narrow">{resolvedLocale === "zh-CN" ? "记忆库" : "Vault"}</span>
            </button>
          )}
          {onOpenWizard && (
            <button
              type="button"
              className="btn btn-sm"
              disabled={!online}
              onClick={onOpenWizard}
              aria-label={t.sessiongraph.setupSourcesBtn}
              title={t.sessiongraph.setupSourcesBtn}
            >
              <SlidersHorizontal size={13} />
              <span className="gm-hide-narrow">{t.sessiongraph.setupSourcesBtn}</span>
            </button>
          )}
          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || reindexing || syncing}
            onClick={onReindex}
            aria-label={reindexing ? t.sessiongraph.reindexing : t.sessiongraph.reindexBtn}
            title={t.sessiongraph.reindexBtn}
          >
            <RefreshCw size={13} className={reindexing ? "spin" : ""} />
            <span className="gm-hide-narrow">
              {reindexing ? t.sessiongraph.reindexing : t.sessiongraph.reindexBtn}
            </span>
          </button>
        </div>
      </form>

      <div className="gm-filter-strip">
        <div className="gm-filters-left">
          <SelectDropdown
            disabled={!online}
            value={sourceFilter}
            options={sourceOptions}
            onChange={onSourceChange}
            ariaLabel={t.sessiongraph.sourceLabel}
            minWidth={128}
          />

          {hasWorkspaces && (
            <SelectDropdown
              disabled={!online}
              value={workspaceFilter}
              options={workspaceOptions}
              onChange={onWorkspaceChange}
              ariaLabel={t.sessiongraph.workspaceLabel}
              minWidth={150}
            />
          )}

          <div className="gm-time-pills" role="group" aria-label={t.sessiongraph.timeRangeLabel}>
            {timeRanges.map((item) => (
              <button
                key={item.key}
                type="button"
                disabled={!online}
                className={`gm-time-pill ${timeRange === item.key ? "active" : ""}`}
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
                className={`gm-error-toggle ${errorsOnly ? "active" : ""}`}
                aria-pressed={errorsOnly}
                onClick={() => onErrorsOnlyChange(!errorsOnly)}
              >
                <AlertTriangle size={12} />
                <span>{t.sessiongraph.errorsOnlyToggle}</span>
              </button>
            </UiTooltip>
          )}

          {searchMode === "search" && (
            <div className="gm-time-pills" role="group" aria-label={t.sessiongraph.roleFilterLabel}>
              <button
                type="button"
                disabled={!online}
                className={`gm-time-pill ${roleFilter === "" ? "active" : ""}`}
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
                  className={`gm-time-pill ${roleFilter === kind ? "active" : ""}`}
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
              minWidth={142}
            />
          )}

          {hasActiveFilters && (
            <button type="button" disabled={!online} className="gm-reset-btn" onClick={onResetFilters}>
              <RotateCcw size={11} />
              <span>{t.sessiongraph.clearFiltersBtn}</span>
            </button>
          )}
        </div>

        <div className="gm-telemetry">
          <Database size={12} style={{ flexShrink: 0 }} />
          {status?.indexed ? (
            <>
              <span className="gm-telemetry-text mono">
                {formatCounts(t.sessiongraph.statsIndexed, {
                  sessions: status.sessions,
                  entries: status.entries,
                  workspaces: status.workspaces,
                  size: formatBytes(status.bytes),
                })}
              </span>
              {countValue(status.digests) != null && (
                <span className="gm-digest-chip mono">
                  {resolvedLocale === "zh-CN"
                    ? `${status.digests} 卡`
                    : `${status.digests} ${status.digests === 1 ? "card" : "cards"}`}
                </span>
              )}
              {Number.isInteger(status.schemaVersion) && (status.schemaVersion ?? 0) > 0 && (
                <UiTooltip content={t.sessiongraph.engineTooltip}>
                  <span className="gm-engine-pill mono">v{status.schemaVersion}</span>
                </UiTooltip>
              )}
            </>
          ) : (
            <span className="gm-telemetry-text">
              {!online ? (resolvedLocale === "zh-CN" ? "离线" : "Offline") : statusError ? (resolvedLocale === "zh-CN" ? "索引状态未知" : "Index status unknown")
                : status ? t.sessiongraph.statsNotIndexed : "—"}
            </span>
          )}
        </div>
      </div>

      {reindexNotice && <IndexFailures failures={reindexFailures} />}
      {(reindexNotice || errorMsg) && (
        <div className={`gm-notice-bar ${errorMsg ? "error" : reindexFailures.length ? "gm-remote-warn" : "ok"}`}>
          <span role={errorMsg ? "alert" : "status"}>{errorMsg || reindexNotice}</span>
          <button
            type="button"
            className="gm-notice-close"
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
