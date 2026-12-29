import React, { useMemo, useState } from "react";
import {
  AlertTriangle, ExternalLink, FolderSearch, Lock, Pencil, PlugZap, Plus, RefreshCw, Search, Server, Trash2, Wrench,
} from "lucide-react";
import { formatDateTime } from "../api";
import { getHarnessMeta } from "../harnesses";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { usePreferences } from "../PreferencesContext";
import type { HarnessDetection, ManagedMcpServer, McpServerView, McpTransport } from "../types";
import {
  formatSourceHarnessLabel, isExternalSourceHarness, PeerToggleMatrix, selectAssetRows,
} from "../features/assets/catalog/view";
import { McpWorkspace, type McpControls } from "../features/mcp/components/McpWorkspace";
import { summarizeTransport } from "../features/mcp/model/overview";
import { PeerAvatar, UiSwitch, UiTooltip } from "./ui";

interface McpHubViewProps {
  online: boolean;
  harnesses?: HarnessDetection[];
  peerAvatars?: Record<string, string>;
}

export const McpHubView: React.FC<McpHubViewProps> = props => (
  <McpWorkspace {...props}>{controls => <LegacyCatalog {...controls} />}</McpWorkspace>
);

function statusPillTone(status: string): string {
  const norm = status.trim().toLowerCase();
  if (norm === "running" || norm === "connected") return "green";
  if (norm === "cached") return "blue";
  if (norm === "error" || norm === "failed") return "red";
  return "slate";
}

function transportPillTone(kind: McpTransport["type"]): string {
  if (kind === "stdio") return "purple";
  if (kind === "http") return "teal";
  return "amber";
}

function LegacyCatalog({
  snapshot, peerAvatars, disabled, refreshing: loading, refresh, edit, remove, togglePeer,
  inspect, keepAlive, adopt, sources,
}: McpControls) {
  const { preferences, resolvedLocale: locale, t } = usePreferences();
  const uiStyle = preferences.uiStyle;
  const [query, setQuery] = useState("");
  const [filterMode, setFilterMode] = useState<"all" | "managed" | "unmanaged">("all");

  // The fallback keeps its existing layout, but uses the same row semantics as McpPage.
  const rows = useMemo(() => selectAssetRows({
    ...snapshot, gatewayTerms: [t.mcp.builtinGatewayBadge, t.mcp.builtinGatewayDesc],
  }, { query, status: filterMode }), [snapshot, query, filterMode, t]);
  const all = useMemo(() => selectAssetRows(snapshot), [snapshot]);
  const gateway = all.find(row => row.kind === "gateway");
  const builtinGatewayGroup = gateway?.data;
  const builtinGatewayPeers = gateway?.sources ?? [];
  const endpoint = builtinGatewayGroup?.instances.find(item => item.transport.type !== "stdio");
  const builtinGatewayEndpoint = endpoint ? summarizeTransport(endpoint.transport) : "http://127.0.0.1:47200/mcp";
  const showBuiltinGateway = rows.some(row => row.kind === "gateway");
  const filteredManaged = rows.flatMap(row => row.kind === "mcp" && row.managed ? [row.data] : []);
  const filteredDiscovered = rows.flatMap(row => row.kind === "mcp" && !row.managed ? [row.data] : []);
  const managedTotalCount = all.filter(row => row.managed).length;
  const unmanagedCount = all.length - managedTotalCount;
  const filteredManagedCount = filteredManaged.length + Number(showBuiltinGateway);
  const showManagedSection = filterMode !== "unmanaged";
  const showDiscoveredSection = filterMode !== "managed";
  const activeCount = all.filter(row => row.running ||
    (row.kind === "mcp" && row.managed && row.data.runtime_status.trim().toLowerCase() === "cached")).length;
  const totalToolsCount = snapshot.overview.managed.reduce((count, item) => count + item.tool_count, 0);

  const renderRuntimeBadge = (status: string) => {
    const key = status.trim().toLowerCase();
    const label = t.mcp.runtimeStatuses[key] ?? status;
    return (
      <span className={`pill ${statusPillTone(status)}`}>
        <span
          className={`dot ${
            key === "running" || key === "connected"
              ? "green"
              : key === "error" || key === "failed"
                ? "red"
                : "gray"
          }`}
        />
        {label}
      </span>
    );
  };

  const renderToolCountPill = (item: McpServerView) => {
    const countLabel =
      item.tool_count === 1
        ? fmt(t.mcp.toolCountSingular, { count: item.tool_count })
        : fmt(t.mcp.toolCount, { count: item.tool_count });
    return (
      <UiTooltip content={t.mcp.toolsInspectorTooltip} side="top">
        <button
          type="button"
          className="asset-tool-count-btn" disabled={disabled}
          onClick={() => inspect(item.server.id)}
        >
          <Wrench size={11} />
          <span>{countLabel}</span>
        </button>
      </UiTooltip>
    );
  };

  const renderManagedActions = (item: McpServerView) => {
    const srv = item.server;
    return (
      <div className="asset-card-actions">
        <button
          type="button"
          className="btn btn-sm"
          disabled={disabled}
          onClick={() => edit(srv)}
        >
          <Pencil size={12} />
          {t.mcp.edit}
        </button>
        <button
          type="button"
          className="btn btn-danger btn-sm"
          disabled={disabled}
          onClick={() => remove(srv.id)}
        >
          <Trash2 size={12} />
          {t.mcp.deleteBtn}
        </button>
      </div>
    );
  };

  const renderKeepAliveControl = (srv: ManagedMcpServer) => (
    <UiTooltip content={t.mcp.keepAliveTooltip} side="top">
      <label className="asset-keepalive-toggle">
        <span className="asset-keepalive-label">{t.mcp.keepAliveLabel}</span>
        <UiSwitch
          size="sm"
          checked={srv.keep_alive}
          disabled={disabled}
          ariaLabel={`${t.mcp.keepAliveLabel} ${srv.id}`}
          onCheckedChange={(checked) => keepAlive(srv, checked)}
        />
      </label>
    </UiTooltip>
  );

  const renderManagedItemBadges = (item: McpServerView) => (
    <div className="harness-badges">
      <span className={`pill ${transportPillTone(item.server.transport.type)}`}>
        {item.server.transport.type}
      </span>
      {renderRuntimeBadge(item.runtime_status)}
      {renderToolCountPill(item)}
      {item.stashed_harnesses.length > 0 && (
        <span className="pill slate">
          {fmt(t.mcp.stashedBadge, { count: item.stashed_harnesses.length })}
        </span>
      )}
    </div>
  );

  const renderBuiltinBadges = () => (
    <div className="harness-badges">
      <span className="pill accent">http</span>
      <span className="pill green">{t.mcp.builtinGatewayBadge}</span>
      <UiTooltip content={builtinGatewayGroup?.lock_reason ?? undefined} side="top">
        <span className="pill slate">
          <Lock size={11} />
          {t.mcp.lockedBadge}
        </span>
      </UiTooltip>
    </div>
  );

  const renderBuiltinPeers = (compact = false) => (
    <div className={`asset-peer-matrix ${compact ? "compact" : ""}`}>
      {builtinGatewayPeers.map((harnessId) => {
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
            className="asset-peer-pill active is-locked"
          >
            <PeerAvatar
              peerId={harnessId}
              harnessKind={meta.kind}
              avatarUrl={avatarUrl}
              size={15}
            />
            <span className="asset-peer-pill-label">
              {formatSourceHarnessLabel(t, harnessId)}
            </span>
          </button>
        );
      })}
    </div>
  );

  const renderBuiltinFooter = () => (
    <span className="pill slate">
      <Lock size={11} />
      {t.mcp.builtinGatewayManagedBy}
    </span>
  );

  return (
    <div className="page-scroll">
      {/* Ledger KPI Strip */}
      {uiStyle === "ledger" && (
        <div className="ledger-kpi-strip">
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(managedTotalCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.mcp.kpiManaged}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num is-live">{String(activeCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.mcp.kpiActive}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(totalToolsCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.mcp.kpiTools}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(unmanagedCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.mcp.kpiDiscovered}</div>
          </div>
        </div>
      )}

      {/* Header Toolbar */}
      <div className="card asset-header-bar">
        <div style={{ minWidth: 0 }}>
          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap", fontSize: "var(--text-lg)", fontWeight: 650 }}>
            <span>{t.mcp.headerTitle}</span>
            <span className="pill accent" style={{ fontSize: 11 }}>
              {locale === "zh-CN" ? "内置 14 工具" : "14 built-in tools"}
            </span>
            <a
              className="gm-docs-link"
              href={locale === "zh-CN"
                ? "https://cc19990113.github.io/flock/docs/tools/mcp-gateway/"
                : "https://cc19990113.github.io/flock/docs/en/tools/mcp-gateway/"}
              target="_blank"
              rel="noopener noreferrer"
              onClick={handleExternalLinkClick}
            >
              <ExternalLink size={11} aria-hidden />
              <span>{locale === "zh-CN" ? "网关文档" : "Gateway Docs"}</span>
            </a>
          </div>
          <div style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)" }}>
            {t.mcp.headerDesc}
          </div>
        </div>

        <div className="harness-toolbar-actions">
          <div className="harness-segmented" role="group" aria-label={t.mcp.kvStatus}>
            {([
              ["all", t.mcp.filterAll, all.length],
              ["managed", t.mcp.filterManaged, managedTotalCount],
              ["unmanaged", t.mcp.filterUnmanaged, unmanagedCount],
            ] as const).map(([status, label, count]) => (
              <button
                type="button"
                key={status}
                aria-pressed={filterMode === status}
                className={`harness-seg-btn ${filterMode === status ? "active" : ""}`}
                onClick={() => setFilterMode(status)}
              >
                {fmt(label, { count })}
              </button>
            ))}
          </div>

          <div className="asset-search-wrap">
            <Search size={13} className="asset-search-icon" />
            <input
              type="text"
              className="input asset-search-input" aria-label={t.mcp.searchPlaceholder}
              placeholder={t.mcp.searchPlaceholder}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>

          <button
            type="button"
            className="btn btn-sm"
            disabled={disabled}
            onClick={() => void refresh()}
          >
            <RefreshCw size={13} className={loading ? "spin" : ""} />
            {t.mcp.refreshScan}
          </button>

          <button
            type="button"
            className="btn btn-sm"
            disabled={disabled}
            onClick={() => sources()}
          >
            <FolderSearch size={13} />
            {t.mcp.externalSourcesBtn}
          </button>

          <button
            type="button"
            className="btn btn-primary btn-sm"
            disabled={disabled}
            onClick={() => edit()}
          >
            <Plus size={13} />
            {t.mcp.addMcp}
          </button>
        </div>
      </div>

      {/* Section 1: Managed MCP Gateway */}
      {showManagedSection && (
        <section className="asset-section">
          <div className="asset-section-title">
            <Server size={15} />
            <span>{fmt(t.mcp.managedHeading, { count: filteredManagedCount })}</span>
          </div>

          {!loading && filteredManagedCount === 0 ? (
            <div className="card empty-state" style={{ padding: "28px 20px" }}>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)", color: "var(--text-primary)" }}>
                {t.mcp.managedEmptyTitle}
              </div>
              <div style={{ fontSize: "var(--text-base)" }}>{t.mcp.managedEmptyDesc}</div>
            </div>
          ) : uiStyle === "ledger" ? (
            <div className="ledger-table">
              <div className="asset-ledger-head">
                <span>{t.mcp.colServer}</span>
                <span>{t.mcp.colTransportStatus}</span>
                <span>{t.mcp.colPeersMatrix}</span>
                <span style={{ textAlign: "right" }}>{t.mcp.colActions}</span>
              </div>
              {showBuiltinGateway && (
                <div key="__builtin-flock__" className="asset-ledger-row">
                  <div style={{ minWidth: 0 }}>
                    <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                      {builtinGatewayGroup?.id ?? "flock"}
                    </div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2 }}>
                      {t.mcp.builtinGatewayDesc}
                    </div>
                  </div>
                  <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                    {renderBuiltinBadges()}
                    <div className="mono asset-endpoint-text">{builtinGatewayEndpoint}</div>
                  </div>
                  <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                    {renderBuiltinPeers(true)}
                  </div>
                  <div className="asset-ledger-actions">{renderBuiltinFooter()}</div>
                </div>
              )}
              {filteredManaged.map((item) => {
                const srv = item.server;
                return (
                  <div key={srv.id} className="asset-ledger-row">
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {srv.id}
                      </div>
                      {srv.description && (
                        <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2 }}>
                          {srv.description}
                        </div>
                      )}
                      {item.last_error && (
                        <div className="asset-error-note">{item.last_error}</div>
                      )}
                    </div>

                    <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                      {renderManagedItemBadges(item)}
                      <div className="mono asset-endpoint-text">
                        {summarizeTransport(srv.transport)}
                      </div>
                    </div>

                    <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                      <PeerToggleMatrix
                        t={t}
                        compact
                        enabledPeers={srv.enabled_peers}
                        peerAvatars={peerAvatars}
                        disabled={disabled}
                        onToggle={(peerId) =>
                          togglePeer(srv, peerId)
                        }
                      />
                    </div>

                    <div className="asset-ledger-actions">
                      {renderKeepAliveControl(srv)}
                      {renderManagedActions(item)}
                    </div>
                  </div>
                );
              })}
            </div>
          ) : uiStyle === "instrument" ? (
            <div className="harness-matrix-instrument">
              {showBuiltinGateway && (
                <article key="__builtin-flock__" className="inst-card">
                  <div className="inst-head">
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {builtinGatewayGroup?.id ?? "flock"}
                      </div>
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2 }}>
                        {t.mcp.builtinGatewayDesc}
                      </div>
                    </div>
                    {renderBuiltinBadges()}
                  </div>

                  <div className="kv-table">
                    <div className="kv-row">
                      <span className="kv-key">{t.mcp.kvCommandUrl}</span>
                      <span className="kv-val">{builtinGatewayEndpoint}</span>
                    </div>
                    <div className="asset-matrix-block">
                      <div className="asset-matrix-header">
                        <span className="kv-key">{t.mcp.builtinGatewayPeersLabel}</span>
                      </div>
                      {renderBuiltinPeers(true)}
                    </div>
                  </div>

                  <div className="inst-foot">{renderBuiltinFooter()}</div>
                </article>
              )}
              {filteredManaged.map((item) => {
                const srv = item.server;
                return (
                  <article key={srv.id} className="inst-card">
                    <div className="inst-head">
                      <div style={{ minWidth: 0 }}>
                        <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                          {srv.id}
                        </div>
                        {srv.description && (
                          <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2 }}>
                            {srv.description}
                          </div>
                        )}
                      </div>
                      {renderManagedItemBadges(item)}
                    </div>

                    <div className="kv-table">
                      <div className="kv-row">
                        <span className="kv-key">{t.mcp.kvCommandUrl}</span>
                        <span className="kv-val">{summarizeTransport(srv.transport)}</span>
                      </div>
                      {item.last_used_at && (
                        <div className="kv-row">
                          <span className="kv-key">{t.mcp.kvStatus}</span>
                          <span className="kv-val">
                            {fmt(t.mcp.lastUsedLabel, {
                              time: formatDateTime(item.last_used_at, locale),
                            })}
                          </span>
                        </div>
                      )}
                      {item.last_error && (
                        <div className="asset-error-note">{item.last_error}</div>
                      )}
                      <div className="asset-matrix-block">
                        <div className="asset-matrix-header">
                          <span className="kv-key">{t.mcp.peerAccessLabel}</span>
                          {renderKeepAliveControl(srv)}
                        </div>
                        <PeerToggleMatrix
                          t={t}
                          compact
                          enabledPeers={srv.enabled_peers}
                          peerAvatars={peerAvatars}
                          disabled={disabled}
                          onToggle={(peerId) =>
                            togglePeer(srv, peerId)
                          }
                        />
                      </div>
                    </div>

                    <div className="inst-foot">{renderManagedActions(item)}</div>
                  </article>
                );
              })}
            </div>
          ) : (
            <div className="harness-matrix-graphite">
              {showBuiltinGateway && (
                <article key="__builtin-flock__" className="card graphite-card">
                  <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 10 }}>
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {builtinGatewayGroup?.id ?? "flock"}
                      </div>
                      <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)", marginTop: 2 }}>
                        {t.mcp.builtinGatewayDesc}
                      </div>
                    </div>
                    {renderBuiltinBadges()}
                  </div>

                  <div className="path-well">
                    <div className="mono asset-endpoint-text">{builtinGatewayEndpoint}</div>
                  </div>

                  <div className="asset-matrix-block">
                    <div className="asset-matrix-header">
                      <span className="field-label">{t.mcp.builtinGatewayPeersLabel}</span>
                    </div>
                    {renderBuiltinPeers(false)}
                  </div>

                  <div className="graphite-foot">{renderBuiltinFooter()}</div>
                </article>
              )}
              {filteredManaged.map((item) => {
                const srv = item.server;
                return (
                  <article key={srv.id} className="card graphite-card">
                    <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 10 }}>
                      <div style={{ minWidth: 0 }}>
                        <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                          {srv.id}
                        </div>
                        {srv.description && (
                          <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)", marginTop: 2 }}>
                            {srv.description}
                          </div>
                        )}
                      </div>
                      {renderManagedItemBadges(item)}
                    </div>

                    <div className="path-well">
                      <div className="mono asset-endpoint-text">
                        {summarizeTransport(srv.transport)}
                      </div>
                      {(item.tools_updated_at || item.last_used_at) && (
                        <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 6 }}>
                          {item.tools_updated_at
                            ? fmt(t.mcp.toolsUpdatedLabel, {
                                time: formatDateTime(item.tools_updated_at, locale),
                              })
                            : ""}
                          {item.tools_updated_at && item.last_used_at ? " · " : ""}
                          {item.last_used_at
                            ? fmt(t.mcp.lastUsedLabel, {
                                time: formatDateTime(item.last_used_at, locale),
                              })
                            : ""}
                        </div>
                      )}
                      {item.last_error && (
                        <div className="asset-error-note" style={{ marginTop: 6 }}>
                          {item.last_error}
                        </div>
                      )}
                    </div>

                    <div className="asset-matrix-block">
                      <div className="asset-matrix-header">
                        <span className="field-label">{t.mcp.peerAccessLabel}</span>
                        {renderKeepAliveControl(srv)}
                      </div>
                      <PeerToggleMatrix
                        t={t}
                        enabledPeers={srv.enabled_peers}
                        peerAvatars={peerAvatars}
                        disabled={disabled}
                        onToggle={(peerId) =>
                          togglePeer(srv, peerId)
                        }
                      />
                    </div>

                    <div className="graphite-foot">{renderManagedActions(item)}</div>
                  </article>
                );
              })}
            </div>
          )}
        </section>
      )}

      {/* Section 2: Discovered Unmanaged MCPs */}
      {showDiscoveredSection && (
        <section className="asset-section">
          <div className="asset-section-title">
            <PlugZap size={15} />
            <span>
              {fmt(t.mcp.discoveredHeading, { count: filteredDiscovered.length })}
            </span>
          </div>

          {!loading && filteredDiscovered.length === 0 ? (
            <div className="card empty-state" style={{ padding: "24px 20px" }}>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)", color: "var(--text-primary)" }}>
                {t.mcp.discoveredEmptyTitle}
              </div>
              <div style={{ fontSize: "var(--text-base)" }}>{t.mcp.discoveredEmptyDesc}</div>
            </div>
          ) : (
            <div
              className={
                uiStyle === "instrument"
                  ? "harness-matrix-instrument"
                  : uiStyle === "graphite"
                    ? "harness-matrix-graphite"
                    : "asset-discovered-stack"
              }
            >
              {filteredDiscovered.map((group) => (
                <article
                  key={group.id}
                  className={
                    uiStyle === "instrument"
                      ? "inst-card"
                      : "card graphite-card"
                  }
                >
                  <div
                    className={uiStyle === "instrument" ? "inst-head" : ""}
                    style={
                      uiStyle === "instrument"
                        ? undefined
                        : {
                            display: "flex",
                            alignItems: "flex-start",
                            justifyContent: "space-between",
                            gap: 10,
                          }
                    }
                  >
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {group.id}
                      </div>
                    </div>
                    <div className="harness-badges">
                      {group.has_conflict && (
                        <span className="pill amber">
                          <AlertTriangle size={11} />
                          {t.mcp.conflictBadge}
                        </span>
                      )}
                      {group.locked && (
                        <UiTooltip content={group.lock_reason ?? undefined} side="top">
                          <span className="pill slate">
                            <Lock size={11} />
                            {t.mcp.lockedBadge}
                          </span>
                        </UiTooltip>
                      )}
                    </div>
                  </div>

                  <div
                    className={uiStyle === "instrument" ? "kv-table" : ""}
                    style={{ display: "flex", flexDirection: "column", gap: 8, flex: 1 }}
                  >
                    {group.lock_reason && group.locked && (
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                        {group.lock_reason}
                      </div>
                    )}

                    <div className="asset-instance-list">
                      {group.instances.map((inst, idx) => {
                        const meta = getHarnessMeta(inst.harness);
                        return (
                          <div
                            key={`${inst.harness}-${inst.config_path}-${idx}`}
                            className="asset-instance-item"
                          >
                            <div className="asset-instance-top">
                              <div style={{ display: "flex", alignItems: "center", gap: 7, minWidth: 0 }}>
                                {isExternalSourceHarness(inst.harness) ? (
                                  <FolderSearch size={16} style={{ flexShrink: 0, color: "var(--accent-primary)" }} />
                                ) : (
                                  <PeerAvatar
                                    peerId={inst.harness}
                                    harnessKind={meta.kind}
                                    avatarUrl={peerAvatars?.[meta.defaultPeerId]}
                                    size={18}
                                  />
                                )}
                                <span style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>
                                  {formatSourceHarnessLabel(t, inst.harness)}
                                </span>
                                <span className={`pill ${transportPillTone(inst.transport.type)}`}>
                                  {inst.transport.type}
                                </span>
                              </div>
                              <div style={{ display: "flex", gap: 4, flexWrap: "wrap" }}>
                                {!inst.takeover_supported && (
                                  <span className="pill slate">{t.mcp.readOnlyBadge}</span>
                                )}
                                {inst.locked && (
                                  <UiTooltip content={inst.lock_reason ?? undefined} side="top">
                                    <span className="pill slate">
                                      <Lock size={10} />
                                      {t.mcp.lockedBadge}
                                    </span>
                                  </UiTooltip>
                                )}
                              </div>
                            </div>
                            <div className="mono asset-endpoint-text" style={{ marginTop: 4 }}>
                              {inst.raw_summary || summarizeTransport(inst.transport)}
                            </div>
                            <div
                              className="mono"
                              style={{ color: "var(--text-muted)", marginTop: 2, overflowWrap: "anywhere" }}
                            >
                              {inst.config_path}
                            </div>
                          </div>
                        );
                      })}
                    </div>

                    {group.diff_summary.length > 0 && (
                      <div className={`asset-diff-callout ${group.has_conflict ? "conflict" : ""}`}>
                        {group.diff_summary.map((line, i) => (
                          <div key={i} className="mono">
                            {line}
                          </div>
                        ))}
                      </div>
                    )}
                  </div>

                  <div
                    className={
                      uiStyle === "instrument" ? "inst-foot" : "graphite-foot"
                    }
                    style={{ display: "flex", justifyContent: "flex-end" }}
                  >
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      disabled={disabled || group.locked || !group.instances.length}
                      onClick={() => adopt(group)}
                    >
                      <PlugZap size={12} />
                      {t.mcp.adoptBtn}
                    </button>
                  </div>
                </article>
              ))}
            </div>
          )}
        </section>
      )}
    </div>
  );
}
