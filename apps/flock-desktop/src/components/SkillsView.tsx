import React, { useMemo, useState } from "react";
import { AlertTriangle, FileCode2, FolderSearch, Link2, Lock, RotateCcw, Search, Sparkles, Trash2 } from "lucide-react";
import { formatDateTime } from "../api";
import { getHarnessMeta } from "../harnesses";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type { ManagedSkill } from "../types";
import {
  formatSourceHarnessLabel, isExternalSourceHarness, PeerToggleMatrix, selectAssetRows,
} from "../features/assets/catalog/view";
import { SkillsWorkspace, type SkillCatalogProps } from "../features/skills/SkillsWorkspace";
import { adoptSkill, editSkill, switchPeer } from "../features/skills/model/changes";
import { PeerAvatar, UiTooltip } from "./ui";

interface SkillsViewProps {
  online: boolean;
  peerAvatars?: Record<string, string>;
}

function shortHash(hash: string): string {
  if (!hash) return "—";
  return hash.length > 10 ? hash.slice(0, 10) : hash;
}

// Keep the original card and ledger renderers available until operations retires.
// Reads, editor drafts and guarded writes are shared with the new page.
export const SkillsView: React.FC<SkillsViewProps> = props => (
  <SkillsWorkspace {...props} className="page-scroll" Catalog={LegacyLibrary} />
);

function LegacyLibrary({ overview, disabled, open, peerAvatars }: SkillCatalogProps) {
  const { preferences, resolvedLocale: locale, t } = usePreferences();
  const uiStyle = preferences.uiStyle;
  const { managed, discovered } = overview;
  const [query, setQuery] = useState("");
  const [filterMode, setFilterMode] = useState<"all" | "managed" | "unmanaged">("all");
  const rows = selectAssetRows({ kind: "skill", overview }, { query, status: filterMode });
  const filteredManaged = rows.flatMap(row => row.kind === "skill" && row.managed ? [row.data] : []);
  const filteredDiscovered = rows.flatMap(row => row.kind === "skill" && !row.managed ? [row.data] : []);
  const showManagedSection = filterMode !== "unmanaged";
  const showDiscoveredSection = filterMode !== "managed";

  const totalDistributedLinks = useMemo(
    () => managed.reduce((sum, sk) => sum + sk.enabled_peers.length, 0),
    [managed]
  );

  const conflictCount = useMemo(
    () => discovered.filter((g) => g.has_conflict).length,
    [discovered]
  );

  const renderManagedBadges = (sk: ManagedSkill) => {
    const fileLabel =
      sk.file_count === 1
        ? fmt(t.skills.fileCountSingular, { count: sk.file_count })
        : fmt(t.skills.fileCount, { count: sk.file_count });
    return (
      <div className="harness-badges">
        <span className="pill blue">{fileLabel}</span>
        {sk.stashed_harnesses.length > 0 && (
          <span className="pill slate">
            {fmt(t.skills.stashedBadge, { count: sk.stashed_harnesses.length })}
          </span>
        )}
      </div>
    );
  };

  const renderManagedActions = (sk: ManagedSkill) => (
    <div className="asset-card-actions">
      <button
        type="button"
        className="btn btn-sm"
        disabled={disabled}
        onClick={() => open(editSkill(sk))}
      >
        <FileCode2 size={12} />
        {t.skills.editSkillMd}
      </button>
      {sk.stashed_harnesses.length > 0 && (
        <button
          type="button"
          className="btn btn-sm"
          disabled={disabled}
          onClick={() => open({ kind: "rollback", id: sk.id })}
        >
          <RotateCcw size={12} />
          {t.skills.rollback}
        </button>
      )}
      <button
        type="button"
        className="btn btn-danger btn-sm"
        disabled={disabled}
        onClick={() => open({ kind: "delete", id: sk.id })}
      >
        <Trash2 size={12} />
        {t.skills.deleteBtn}
      </button>
    </div>
  );

  return (
    <>
      {/* Ledger KPI Strip */}
      {uiStyle === "ledger" && (
        <div className="ledger-kpi-strip">
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(managed.length).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.skills.kpiManaged}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num is-live">
              {String(totalDistributedLinks).padStart(2, "0")}
            </div>
            <div className="ledger-kpi-label">{t.skills.kpiDistributed}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(discovered.length).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.skills.kpiDiscovered}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(conflictCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.skills.kpiConflicts}</div>
          </div>
        </div>
      )}

      <div className="harness-toolbar-actions">
        <div className="harness-segmented" role="group" aria-label={t.skills.headerTitle}>
          {(["all", "managed", "unmanaged"] as const).map(status => (
            <button key={status} type="button" className={`harness-seg-btn ${filterMode === status ? "active" : ""}`}
              aria-pressed={filterMode === status} onClick={() => setFilterMode(status)}>
              {status === "all" ? fmt(t.skills.filterAll, { count: managed.length + discovered.length })
                : status === "managed" ? fmt(t.skills.filterManaged, { count: managed.length })
                : fmt(t.skills.filterUnmanaged, { count: discovered.length })}
            </button>
          ))}
        </div>
        <div className="asset-search-wrap">
          <Search size={13} className="asset-search-icon" aria-hidden />
          <input type="search" className="input asset-search-input" aria-label={t.skills.searchPlaceholder}
            placeholder={t.skills.searchPlaceholder} value={query} onChange={event => setQuery(event.target.value)} />
        </div>
      </div>

      {/* Section 1: Managed Skills Library */}
      {showManagedSection && (
        <section className="asset-section">
          <div className="asset-section-title">
            <Sparkles size={15} />
            <span>{fmt(t.skills.managedHeading, { count: filteredManaged.length })}</span>
          </div>

          {filteredManaged.length === 0 ? (
            <div className="card empty-state" style={{ padding: "28px 20px" }}>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)", color: "var(--text-primary)" }}>
                {t.skills.managedEmptyTitle}
              </div>
              <div style={{ fontSize: "var(--text-base)" }}>{t.skills.managedEmptyDesc}</div>
            </div>
          ) : uiStyle === "ledger" ? (
            <div className="ledger-table">
              <div className="asset-ledger-head">
                <span>{t.skills.colSkill}</span>
                <span>{t.skills.colMeta}</span>
                <span>{t.skills.colPeersMatrix}</span>
                <span style={{ textAlign: "right" }}>{t.skills.colActions}</span>
              </div>
              {filteredManaged.map((sk) => (
                <div key={sk.id} className="asset-ledger-row">
                  <div style={{ minWidth: 0 }}>
                    <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                      {sk.name || sk.id}
                    </div>
                    {sk.name && sk.name !== sk.id && (
                      <div className="mono" style={{ color: "var(--text-muted)" }}>
                        {sk.id}
                      </div>
                    )}
                  </div>

                  <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                    {renderManagedBadges(sk)}
                    {sk.source_origin && (
                      <div className="mono" style={{ color: "var(--text-muted)", overflowWrap: "anywhere" }}>
                        {fmt(t.skills.sourceOriginLabel, { origin: sk.source_origin })}
                      </div>
                    )}
                    {sk.updated_at > 0 && (
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                        {formatDateTime(sk.updated_at, locale)}
                      </div>
                    )}
                  </div>

                  <div>
                    <PeerToggleMatrix
                      t={t}
                      compact
                      enabledPeers={sk.enabled_peers}
                      peerAvatars={peerAvatars}
                      disabled={disabled}
                      onToggle={(peerId) =>
                        open(switchPeer(sk, peerId))
                      }
                    />
                  </div>

                  <div className="asset-ledger-actions">{renderManagedActions(sk)}</div>
                </div>
              ))}
            </div>
          ) : uiStyle === "instrument" ? (
            <div className="harness-matrix-instrument">
              {filteredManaged.map((sk) => (
                <article key={sk.id} className="inst-card">
                  <div className="inst-head">
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {sk.name || sk.id}
                      </div>
                      {sk.name && sk.name !== sk.id && (
                        <div className="mono" style={{ color: "var(--text-muted)", marginTop: 2 }}>
                          {sk.id}
                        </div>
                      )}
                    </div>
                    {renderManagedBadges(sk)}
                  </div>

                  <div className="kv-table">
                    {sk.source_origin && (
                      <div className="mono" style={{ color: "var(--text-muted)", overflowWrap: "anywhere" }}>
                        {fmt(t.skills.sourceOriginLabel, { origin: sk.source_origin })}
                      </div>
                    )}
                    <div className="asset-matrix-block">
                      <span className="kv-key">{t.skills.peerAccessLabel}</span>
                      <PeerToggleMatrix
                        t={t}
                        compact
                        enabledPeers={sk.enabled_peers}
                        peerAvatars={peerAvatars}
                        disabled={disabled}
                        onToggle={(peerId) =>
                          open(switchPeer(sk, peerId))
                        }
                      />
                    </div>
                  </div>

                  <div className="inst-foot">{renderManagedActions(sk)}</div>
                </article>
              ))}
            </div>
          ) : (
            <div className="harness-matrix-graphite">
              {filteredManaged.map((sk) => (
                <article key={sk.id} className="card graphite-card">
                  <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 10 }}>
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {sk.name || sk.id}
                      </div>
                      {sk.name && sk.name !== sk.id && (
                        <div className="mono" style={{ color: "var(--text-muted)", marginTop: 2 }}>
                          {sk.id}
                        </div>
                      )}
                    </div>
                    {renderManagedBadges(sk)}
                  </div>

                  {sk.source_origin && (
                    <div className="path-well">
                      <div
                        className="mono"
                        style={{
                          color: "var(--text-muted)",
                          overflowWrap: "anywhere",
                        }}
                      >
                        {fmt(t.skills.sourceOriginLabel, { origin: sk.source_origin })}
                      </div>
                    </div>
                  )}

                  <div className="asset-matrix-block">
                    <span className="field-label">{t.skills.peerAccessLabel}</span>
                    <PeerToggleMatrix
                      t={t}
                      enabledPeers={sk.enabled_peers}
                      peerAvatars={peerAvatars}
                      disabled={disabled}
                      onToggle={(peerId) =>
                        open(switchPeer(sk, peerId))
                      }
                    />
                  </div>

                  <div className="graphite-foot">{renderManagedActions(sk)}</div>
                </article>
              ))}
            </div>
          )}
        </section>
      )}

      {/* Section 2: Discovered Unmanaged Skills */}
      {showDiscoveredSection && (
        <section className="asset-section">
          <div className="asset-section-title">
            <Search size={15} />
            <span>
              {fmt(t.skills.discoveredHeading, { count: filteredDiscovered.length })}
            </span>
          </div>

          {filteredDiscovered.length === 0 ? (
            <div className="card empty-state" style={{ padding: "24px 20px" }}>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)", color: "var(--text-primary)" }}>
                {t.skills.discoveredEmptyTitle}
              </div>
              <div style={{ fontSize: "var(--text-base)" }}>{t.skills.discoveredEmptyDesc}</div>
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
                    uiStyle === "instrument" ? "inst-card" : "card graphite-card"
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
                    <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                      {group.id}
                    </div>
                    <div className="harness-badges">
                      {group.has_conflict && (
                        <span className="pill amber">
                          <AlertTriangle size={11} />
                          {t.skills.conflictBadge}
                        </span>
                      )}
                      {group.locked && (
                        <UiTooltip content={group.lock_reason ?? undefined} side="top">
                          <span className="pill slate">
                            <Lock size={11} />
                            {t.skills.lockedBadge}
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
                        const fileLabel =
                          inst.file_count === 1
                            ? fmt(t.skills.fileCountSingular, { count: inst.file_count })
                            : fmt(t.skills.fileCount, { count: inst.file_count });
                        return (
                          <div
                            key={`${inst.harness}-${inst.path}-${idx}`}
                            className="asset-instance-item"
                          >
                            <div className="asset-instance-top">
                              <div style={{ display: "flex", alignItems: "center", gap: 7, minWidth: 0, flexWrap: "wrap" }}>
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
                                <span className="pill blue">{fileLabel}</span>
                                <span className="pill slate mono">
                                  {fmt(t.skills.hashLabel, {
                                    hash: shortHash(inst.content_hash),
                                  })}
                                </span>
                              </div>
                              <div style={{ display: "flex", gap: 4, flexWrap: "wrap", maxWidth: "100%", minWidth: 0 }}>
                                {inst.is_symlink && inst.symlink_target && (
                                  <UiTooltip content={inst.symlink_target} side="top">
                                    <span className="pill teal mono asset-symlink-pill">
                                      <Link2 size={10} />
                                      <span className="asset-symlink-text">
                                        {fmt(t.skills.symlinkBadge, {
                                          target: inst.symlink_target,
                                        })}
                                      </span>
                                    </span>
                                  </UiTooltip>
                                )}
                                {!inst.takeover_supported && (
                                  <span className="pill slate">{t.skills.readOnlyBadge}</span>
                                )}
                                {inst.locked && (
                                  <UiTooltip content={inst.lock_reason ?? undefined} side="top">
                                    <span className="pill slate">
                                      <Lock size={10} />
                                      {t.skills.lockedBadge}
                                    </span>
                                  </UiTooltip>
                                )}
                              </div>
                            </div>
                            <div
                              className="mono"
                              style={{ color: "var(--text-muted)", marginTop: 3, overflowWrap: "anywhere" }}
                            >
                              {inst.path}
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
                      onClick={() => open(adoptSkill(group))}
                    >
                      <Sparkles size={12} />
                      {t.skills.adoptBtn}
                    </button>
                  </div>
                </article>
              ))}
            </div>
          )}
        </section>
      )}
    </>
  );
}
