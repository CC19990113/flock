import React, { useState } from "react";
import {
  AlertCircle, AppWindow, CheckCircle2, Database, Eye, RefreshCw,
  SlidersHorizontal, Stethoscope, Terminal,
} from "lucide-react";
import { selectAssetRows } from "../features/assets/catalog/view";
import { BatchActions, HarnessActions } from "../features/harnesses/Actions";
import { localPeer } from "../features/harnesses/changes";
import { harnessMessages } from "../features/harnesses/messages";
import { useHarnessOperations } from "../features/harnesses/useHarnessOperations";
import { getHarnessLabel, getHarnessMeta } from "../harnesses";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { PeerAvatar } from "./PeerAvatar";
import { AsyncState, UiTooltip } from "./ui";
import type {
  DispatchPreference, HarnessDetection, PeerProfile, PeerStatusSummary,
} from "../types";

interface HarnessesViewProps {
  online: boolean;
  harnesses?: HarnessDetection[];
  peers?: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  onHarnessesUpdated?: (list: HarnessDetection[]) => void;
  onSavePeer?: (peer: PeerProfile) => Promise<void>;
  onOpenWizard?: () => void;
}

function parseHarnessDetails(
  details: string,
  labels: { path: string; binary: string; status: string }
): Array<{ key: string; value: string }> {
  const trimmed = details.trim();
  if (!trimmed) return [];
  const parts = trimmed.split(",").map((p) => p.trim()).filter(Boolean);
  const pathEntries: string[] = [];
  let binEntry = "";
  const flagEntries: string[] = [];

  for (const part of parts) {
    const eqIdx = part.indexOf("=");
    if (eqIdx === -1) {
      flagEntries.push(part);
      continue;
    }
    const k = part.slice(0, eqIdx).trim();
    const v = part.slice(eqIdx + 1).trim();
    if (k === "bin" || k === "binary") {
      binEntry = v;
    } else if (
      k === "config" ||
      k === "plugin_dir" ||
      k === "profile_dir" ||
      k === "gemini_home" ||
      k.endsWith("_dir") ||
      k.endsWith("_path")
    ) {
      pathEntries.push(
        k === "config" || k === "plugin_dir" || k === "profile_dir"
          ? v
          : `${k}=${v}`
      );
    } else {
      flagEntries.push(part);
    }
  }

  const rows: Array<{ key: string; value: string }> = [];
  if (pathEntries.length > 0) {
    rows.push({ key: labels.path, value: pathEntries.join(" · ") });
  }
  if (binEntry) {
    rows.push({ key: labels.binary, value: binEntry });
  }
  if (flagEntries.length > 0) {
    rows.push({ key: labels.status, value: flagEntries.join(" · ") });
  }
  if (rows.length === 0) {
    rows.push({ key: labels.status, value: trimmed });
  }
  return rows;
}

export const HarnessesView: React.FC<HarnessesViewProps> = (props) => {
  const { online, peers, peerAvatars, onSavePeer, onOpenWizard } = props;
  const { preferences, resolvedLocale, t } = usePreferences();
  const uiStyle = preferences.uiStyle;
  const resolveAvatarUrl = (hId: string, defaultPeerId: string) =>
    peerAvatars?.[hId] ?? peerAvatars?.[defaultPeerId];
  const operations = useHarnessOperations(props);
  const { list: harnesses, resource, doctor, busy, disabled, review } = operations;
  const loading = resource.refreshing || resource.status === "loading";
  const [showUndetected, setShowUndetected] = useState(false);
  const [filterMode, setFilterMode] = useState<"all" | "running" | "applied">("all");
  const snapshot = { kind: "harness", harnesses } as const;
  const detectedHarnesses = selectAssetRows(snapshot, { detectedOnly: true });
  const hiddenCount = harnesses.length - detectedHarnesses.length;
  const detectedOnly = !showUndetected;
  const baseVisible = selectAssetRows(snapshot, { detectedOnly });
  const runningCount = selectAssetRows(snapshot, { detectedOnly, status: "running" }).length;
  const appliedCount = selectAssetRows(snapshot, { detectedOnly, status: "applied" }).length;
  const visibleHarnesses = selectAssetRows(snapshot, { detectedOnly, status: filterMode })
    .flatMap(row => row.kind === "harness" ? [row.data] : []);

  const renderStatusBadges = (
    h: HarnessDetection,
    pref: DispatchPreference,
    skipPermissions?: boolean
  ) => {
    const supportsDualMode = Boolean(h.supports_gui && h.supports_cli);
    return (
      <div className="harness-badges">
        {h.phase2 && <span className="pill accent">{t.harnesses.phase2Badge}</span>}
        {skipPermissions && (
          <span className="pill amber">{t.harnesses.skipPermissionsBadge}</span>
        )}
        {!h.installed && (
          <span className="pill slate">{t.harnesses.notDetectedBadge}</span>
        )}
        {!h.phase2 && (
          <span className={`pill ${h.applied ? "blue" : "amber"}`}>
            {h.applied ? t.harnesses.appliedBadge : t.harnesses.notAppliedBadge}
          </span>
        )}
        {supportsDualMode && pref === "cli_only" ? (
          h.running_cli && (
            <span className="pill teal">
              <Terminal size={11} />
              {t.harnesses.runningCliBadge}
            </span>
          )
        ) : supportsDualMode && pref === "app_only" ? (
          h.running_gui ? (
            <span className="pill green">
              <AppWindow size={11} />
              {t.harnesses.runningGuiBadge}
            </span>
          ) : (
            h.installed && (
              <span className="pill slate">
                <AppWindow size={11} />
                {t.harnesses.waitingAppBadge}
              </span>
            )
          )
        ) : supportsDualMode && h.running_gui && h.running_cli ? (
          <>
            <span className="pill green">
              <AppWindow size={11} />
              {t.harnesses.runningGuiBadge}
            </span>
            <UiTooltip content={t.harnesses.cliStandbyTooltip} side="top">
              <span className="pill slate">
                <Terminal size={11} />
                {t.harnesses.cliStandbyBadge}
              </span>
            </UiTooltip>
          </>
        ) : h.running_gui ? (
          <span className="pill green">
            <AppWindow size={11} />
            {t.harnesses.runningGuiBadge}
          </span>
        ) : h.running_cli ? (
          <span className="pill teal">
            <Terminal size={11} />
            {t.harnesses.runningCliBadge}
          </span>
        ) : (
          h.running && <span className="pill green">{t.harnesses.runningBadge}</span>
        )}
      </div>
    );
  };

  const renderHarnessActions = (h: HarnessDetection, peer?: PeerStatusSummary) => (
    <HarnessActions h={h} peer={onSavePeer ? peer : undefined} disabled={disabled} review={review} />
  );

  return (
    <div className="page-scroll">
      {/* SessionGraph Sync Sources */}
      {onOpenWizard && (
        <section className="card settings-footer-bar">
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <Database size={17} style={{ color: "var(--accent)", flexShrink: 0 }} />
            <div>
              <div style={{ fontWeight: 600 }}>{t.settings.sessiongraphTitle}</div>
              <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)" }}>
                {t.settings.sessiongraphDesc}
              </div>
            </div>
          </div>
          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || busy}
            onClick={onOpenWizard}
          >
            <SlidersHorizontal size={13} />
            {t.settings.setupSourcesBtn}
          </button>
        </section>
      )}

      {/* Ledger KPI Strip */}
      {uiStyle === "ledger" && (
        <div className="ledger-kpi-strip">
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(detectedHarnesses.length).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.harnesses.kpiDetected}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(appliedCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.harnesses.kpiApplied}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num is-live">{String(runningCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.harnesses.kpiRunning}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(hiddenCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.harnesses.kpiUndetected}</div>
          </div>
        </div>
      )}

      {/* Global Harness Actions */}
      <div
        className="card harness-header-bar"
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          flexWrap: "wrap",
          gap: 12,
        }}
      >
        <div>
          <div style={{ fontSize: "var(--text-lg)", fontWeight: 650 }}>
            {t.harnesses.headerTitle}
          </div>
          <div style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)" }}>
            {t.harnesses.headerDesc}
          </div>
        </div>

        <div className="harness-toolbar-actions">
          <div className="harness-segmented" role="group" aria-label={t.harnesses.colStatus}>
            <button
              type="button"
              className={`harness-seg-btn ${filterMode === "all" ? "active" : ""}`}
              aria-pressed={filterMode === "all"}
              disabled={busy}
              onClick={() => setFilterMode("all")}
            >
              {fmt(t.harnesses.filterAll, { count: baseVisible.length })}
            </button>
            <button
              type="button"
              className={`harness-seg-btn ${filterMode === "running" ? "active" : ""}`}
              aria-pressed={filterMode === "running"}
              disabled={busy}
              onClick={() => setFilterMode("running")}
            >
              {fmt(t.harnesses.filterRunning, { count: runningCount })}
            </button>
            <button
              type="button"
              className={`harness-seg-btn ${filterMode === "applied" ? "active" : ""}`}
              aria-pressed={filterMode === "applied"}
              disabled={busy}
              onClick={() => setFilterMode("applied")}
            >
              {fmt(t.harnesses.filterApplied, { count: appliedCount })}
            </button>
          </div>

          <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => void resource.retry()}
              disabled={!online || loading || busy}
            >
              <RefreshCw size={13} />
              {t.harnesses.refresh}
            </button>
            {hiddenCount > 0 && (
              <button
                type="button"
                className="btn btn-sm"
                disabled={busy}
                onClick={() => setShowUndetected((prev) => !prev)}
              >
                <Eye size={13} />
                {showUndetected
                  ? t.harnesses.hideUndetected
                  : fmt(t.harnesses.showUndetectedCount, { count: hiddenCount })}
              </button>
            )}
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => void operations.check()}
              disabled={!online || busy}
            >
              <Stethoscope size={13} />
              {t.harnesses.doctor}
            </button>
            <BatchActions operations={operations} />
          </div>
          <small>{harnessMessages[resolvedLocale].scope}</small>
        </div>
      </div>

      {!online && <div role="status">{harnessMessages[resolvedLocale].offline}</div>}
      {online && resource.status !== "empty" && <AsyncState resource={resource}>{() => null}</AsyncState>}
      {/* Detected Harnesses List / Grid (style-aware) */}
      {!loading && resource.status !== "error" && visibleHarnesses.length === 0 ? (
        <div
          className="card"
          style={{
            textAlign: "center",
            padding: "28px 20px",
            display: "flex",
            flexDirection: "column",
            gap: 6,
          }}
        >
          <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
            {t.harnesses.emptyTitle}
          </div>
          <div style={{ color: "var(--text-muted)", fontSize: "var(--text-base)" }}>
            {t.harnesses.emptyDesc}
          </div>
        </div>
      ) : uiStyle === "ledger" ? (
        <div className="ledger-table">
          <div className="ledger-head">
            <span>{t.harnesses.colHarness}</span>
            <span>{t.harnesses.colLedgerStatus}</span>
            <span>{t.harnesses.colLedgerPath}</span>
            <span style={{ textAlign: "right" }}>{t.harnesses.colActions}</span>
          </div>
          {visibleHarnesses.map((h) => {
            const meta = getHarnessMeta(h.id);
            const displayLabel = getHarnessLabel(t, h.id) || h.name;
            const peer = localPeer(h, peers);
            const pref: DispatchPreference =
              peer?.permissions.dispatch_preference ?? "app_first";
            return (
              <div key={h.id} className="ledger-row">
                <div className="ledger-cell-app">
                  <PeerAvatar
                    peerId={displayLabel}
                    harnessKind={meta.kind}
                    avatarUrl={resolveAvatarUrl(h.id, meta.defaultPeerId)}
                    size={32}
                  />
                  <div style={{ minWidth: 0 }}>
                    <div style={{ fontWeight: 650, fontSize: "var(--text-md)", lineHeight: 1.25 }}>
                      {displayLabel}
                    </div>
                    <div className="mono" style={{ color: "var(--text-muted)" }}>
                      {h.id}
                    </div>
                  </div>
                </div>
                <div>{renderStatusBadges(h, pref, peer?.permissions.skip_permissions)}</div>
                <div className="harness-details mono">
                  {h.details || t.harnesses.noDetails}
                </div>
                <div className="ledger-cell-actions">
                  {renderHarnessActions(h, peer)}
                </div>
              </div>
            );
          })}
        </div>
      ) : uiStyle === "instrument" ? (
        <div className="harness-matrix-instrument">
          {visibleHarnesses.map((h) => {
            const meta = getHarnessMeta(h.id);
            const displayLabel = getHarnessLabel(t, h.id) || h.name;
            const peer = localPeer(h, peers);
            const pref: DispatchPreference =
              peer?.permissions.dispatch_preference ?? "app_first";
            const kvRows = parseHarnessDetails(h.details || "", {
              path: t.harnesses.kvPath,
              binary: t.harnesses.kvBinary,
              status: t.harnesses.kvStatus,
            });
            return (
              <article key={h.id} className="inst-card">
                <div className="inst-head">
                  <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
                    <PeerAvatar
                      peerId={displayLabel}
                      harnessKind={meta.kind}
                      avatarUrl={resolveAvatarUrl(h.id, meta.defaultPeerId)}
                      size={32}
                    />
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)", lineHeight: 1.25 }}>
                        {displayLabel}
                      </div>
                      <div className="mono" style={{ color: "var(--text-muted)", marginTop: 2 }}>
                        {h.id}
                      </div>
                    </div>
                  </div>
                  {renderStatusBadges(h, pref, peer?.permissions.skip_permissions)}
                </div>
                <div className="kv-table">
                  {kvRows.length > 0 ? (
                    kvRows.map((row, idx) => (
                      <div key={idx} className="kv-row">
                        <span className="kv-key">{row.key}</span>
                        <span className="kv-val">{row.value}</span>
                      </div>
                    ))
                  ) : (
                    <div className="harness-details">{t.harnesses.noDetails}</div>
                  )}
                </div>
                <div className="inst-foot">
                  {renderHarnessActions(h, peer)}
                </div>
              </article>
            );
          })}
        </div>
      ) : (
        <div className="harness-matrix-graphite">
          {visibleHarnesses.map((h) => {
            const meta = getHarnessMeta(h.id);
            const displayLabel = getHarnessLabel(t, h.id) || h.name;
            const peer = localPeer(h, peers);
            const pref: DispatchPreference =
              peer?.permissions.dispatch_preference ?? "app_first";
            return (
              <article key={h.id} className="card graphite-card">
                <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 10 }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 12, minWidth: 0 }}>
                    <PeerAvatar
                      peerId={displayLabel}
                      harnessKind={meta.kind}
                      avatarUrl={resolveAvatarUrl(h.id, meta.defaultPeerId)}
                      size={36}
                    />
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)", lineHeight: 1.25 }}>
                        {displayLabel}
                      </div>
                      <div className="mono" style={{ color: "var(--text-muted)", marginTop: 2 }}>
                        {h.id}
                      </div>
                    </div>
                  </div>
                  {renderStatusBadges(h, pref, peer?.permissions.skip_permissions)}
                </div>

                <div className="path-well">
                  <div className="harness-details mono">
                    {h.details || t.harnesses.noDetails}
                  </div>
                </div>

                <div className="graphite-foot">
                  {renderHarnessActions(h, peer)}
                </div>
              </article>
            );
          })}
        </div>
      )}

      {/* Doctor Report */}
      {doctor && (
        <div className="card">
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", marginBottom: 10 }}>
            <div style={{ fontWeight: 650, display: "flex", alignItems: "center", gap: 7 }}>
              <Stethoscope size={15} />
              {t.harnesses.doctorReportTitle}
            </div>
            <button type="button" className="btn btn-sm" onClick={operations.closeDoctor}>
              {t.harnesses.close}
            </button>
          </div>
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>{t.harnesses.colStatus}</th>
                  <th>{t.harnesses.colCheck}</th>
                  <th>{t.harnesses.colTarget}</th>
                  <th>{t.harnesses.colDetails}</th>
                </tr>
              </thead>
              <tbody>
                {doctor.checks.map((c, idx) => (
                  <tr key={`${c.name}-${idx}`}>
                    <td>
                      <span className={`pill ${c.ok ? "green" : "red"}`}>
                        {c.ok ? <CheckCircle2 size={11} /> : <AlertCircle size={11} />}
                        {c.ok ? t.harnesses.pass : t.harnesses.fail}
                      </span>
                    </td>
                    <td style={{ fontWeight: 600 }}>{c.name}</td>
                    <td className="mono">{c.target ?? "—"}</td>
                    <td>{c.message}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      )}

      {operations.dialog}
    </div>
  );
};
