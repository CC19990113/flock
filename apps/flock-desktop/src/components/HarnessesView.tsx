import React, { useEffect, useState } from "react";
import {
  AlertCircle,
  AppWindow,
  CheckCircle2,
  Database,
  Eye,
  Play,
  RefreshCw,
  RotateCcw,
  SlidersHorizontal,
  Stethoscope,
  Terminal,
} from "lucide-react";
import { toast } from "sonner";
import { api } from "../api";
import {
  getHarnessLabel,
  getHarnessMeta,
  getHarnessRestartNotice,
  toHarnessTarget,
} from "../harnesses";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { SelectDropdown } from "./Dropdown";
import { PeerAvatar } from "./PeerAvatar";
import { ModalDialog } from "./ui/Dialog";
import { UiSwitch } from "./ui/Switch";
import { UiTooltip } from "./ui/Tooltip";
import type {
  ApplyResult,
  DispatchPreference,
  DoctorReport,
  HarnessDetection,
  HarnessTarget,
  PeerProfile,
  PeerStatusSummary,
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

export const HarnessesView: React.FC<HarnessesViewProps> = ({
  online,
  harnesses: externalHarnesses,
  peers,
  peerAvatars,
  onHarnessesUpdated,
  onSavePeer,
  onOpenWizard,
}) => {
  const { preferences, t } = usePreferences();
  const uiStyle = preferences.uiStyle;
  const resolveAvatarUrl = (hId: string, defaultPeerId: string) =>
    peerAvatars?.[hId] ?? peerAvatars?.[defaultPeerId];
  const [harnesses, setHarnesses] = useState<HarnessDetection[]>(
    externalHarnesses ?? []
  );
  const [doctor, setDoctor] = useState<DoctorReport | null>(null);
  const [loading, setLoading] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [preview, setPreview] = useState<{
    mode: "apply" | "rollback";
    result: ApplyResult;
  } | null>(null);
  const [showUndetected, setShowUndetected] = useState(false);
  const [filterMode, setFilterMode] = useState<"all" | "running" | "applied">("all");
  const detectedHarnesses = harnesses.filter((h) => h.installed || h.applied);
  const hasUnappliedDetected = detectedHarnesses.some((h) => !h.applied);
  const hasAppliedDetected = detectedHarnesses.some((h) => h.applied);
  const hiddenCount = harnesses.length - detectedHarnesses.length;
  const baseVisible = showUndetected ? harnesses : detectedHarnesses;
  const isHarnessRunning = (h: HarnessDetection) =>
    Boolean(h.running || h.running_gui || h.running_cli);
  const runningCount = baseVisible.filter(isHarnessRunning).length;
  const appliedCount = baseVisible.filter((h) => h.applied).length;
  const visibleHarnesses =
    uiStyle === "graphite" && filterMode === "running"
      ? baseVisible.filter(isHarnessRunning)
      : uiStyle === "graphite" && filterMode === "applied"
        ? baseVisible.filter((h) => h.applied)
        : baseVisible;

  const loadHarnesses = async () => {
    setLoading(true);
    try {
      const list = await api.listHarnesses();
      setHarnesses(list);
      onHarnessesUpdated?.(list);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (externalHarnesses && externalHarnesses.length > 0) {
      setHarnesses(externalHarnesses);
    }
  }, [externalHarnesses]);

  useEffect(() => {
    if (online) {
      void loadHarnesses();
    }
  }, [online]);

  const handleDryRun = async (
    target: HarnessTarget,
    mode: "apply" | "rollback"
  ) => {
    setBusyAction(`${mode}:dry:${target}`);
    try {
      const result =
        mode === "apply"
          ? await api.applyHarness(target, true)
          : await api.rollbackHarness(target, true);
      setPreview({ mode, result });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleExecute = async (
    target: HarnessTarget,
    mode: "apply" | "rollback"
  ) => {
    setBusyAction(`${mode}:exec:${target}`);
    try {
      const result =
        mode === "apply"
          ? await api.applyHarness(target, false)
          : await api.rollbackHarness(target, false);
      setPreview(null);
      toast.success(result.message);
      if (result.needs_restart) {
        toast.warning(t.harnesses.restartRequired, {
          description: getHarnessRestartNotice(t, target),
          duration: 7000,
        });
      }
      await loadHarnesses();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleDoctor = async () => {
    setBusyAction("doctor");
    try {
      const report = await api.doctorHarnesses();
      setDoctor(report);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const resolvePeerForHarness = (h: HarnessDetection): PeerStatusSummary | undefined => {
    if (!peers || peers.length === 0) return undefined;
    const meta = getHarnessMeta(h.id);
    return peers.find(
      (p) => p.id === meta.defaultPeerId || p.harness_kind === meta.kind
    );
  };

  const handleDispatchModeChange = async (
    h: HarnessDetection,
    peer: PeerStatusSummary,
    nextPref: DispatchPreference
  ) => {
    if (!onSavePeer || busyAction !== null) return;
    setBusyAction(`mode:${h.id}`);
    try {
      const cleanProfile: PeerProfile = {
        id: peer.id,
        display_name: peer.display_name,
        aliases: peer.aliases,
        harness_kind: peer.harness_kind,
        capabilities: peer.capabilities,
        description: peer.description,
        endpoint: peer.endpoint,
        permissions: {
          ...peer.permissions,
          dispatch_preference: nextPref,
        },
      };
      await onSavePeer(cleanProfile);
      const displayName = getHarnessLabel(t, h.id) || h.name;
      toast.success(
        fmt(t.harnesses.dispatchModeSaved, {
          name: displayName,
          mode: t.harnesses.dispatchModes[nextPref],
        })
      );
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleSkipPermissionsChange = async (
    h: HarnessDetection,
    peer: PeerStatusSummary,
    nextSkip: boolean
  ) => {
    if (!onSavePeer || busyAction !== null) return;
    setBusyAction(`perm:${h.id}`);
    try {
      const cleanProfile: PeerProfile = {
        id: peer.id,
        display_name: peer.display_name,
        aliases: peer.aliases,
        harness_kind: peer.harness_kind,
        capabilities: peer.capabilities,
        description: peer.description,
        endpoint: peer.endpoint,
        permissions: {
          ...peer.permissions,
          skip_permissions: nextSkip,
        },
      };
      await onSavePeer(cleanProfile);
      const displayName = getHarnessLabel(t, h.id) || h.name;
      toast.success(
        fmt(
          nextSkip
            ? t.harnesses.skipPermissionsSavedOn
            : t.harnesses.skipPermissionsSavedOff,
          { name: displayName }
        )
      );
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const supportsCliSkipPermissions = (kind: HarnessDetection["id"] | string) => {
    const k = getHarnessMeta(kind).kind;
    // Note: kimi is intentionally excluded because --prompt and --yolo/--auto are mutually exclusive
    return (
      k === "antigravity" ||
      k === "chatgpt" ||
      k === "claude" ||
      k === "grok" ||
      k === "codebuddy_cn" ||
      k === "zcode" ||
      k === "qoder"
    );
  };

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

  const renderHarnessActions = (
    h: HarnessDetection,
    target: HarnessTarget,
    peer?: PeerStatusSummary
  ) => {
    if (h.phase2) return null;
    const supportsDualMode = Boolean(h.supports_gui && h.supports_cli);
    const supportsSkip = supportsCliSkipPermissions(h.id);
    const pref: DispatchPreference =
      peer?.permissions.dispatch_preference ?? "app_first";
    const skipFlagsHint =
      t.roster.skipPermissionsFlags[getHarnessMeta(h.id).kind] ?? "";
    return (
      <div className="harness-action-row">
        {supportsSkip && peer && onSavePeer && (
          <UiTooltip
            content={fmt(t.roster.skipPermissionsDesc, { flags: skipFlagsHint })}
            side="top"
          >
            <div
              style={{
                display: "inline-flex",
                alignItems: "center",
                gap: 6,
                fontSize: "var(--text-xs)",
                color: "var(--text-muted)",
                cursor: !online || busyAction !== null ? "not-allowed" : "pointer",
                padding: "0 4px",
              }}
            >
              <label
                htmlFor={`harness-skip-${h.id}`}
                style={{
                  cursor: !online || busyAction !== null ? "not-allowed" : "pointer",
                }}
              >
                {t.harnesses.skipPermissionsLabel}
              </label>
              <UiSwitch
                id={`harness-skip-${h.id}`}
                size="sm"
                checked={Boolean(peer.permissions.skip_permissions)}
                disabled={!online || busyAction !== null}
                onCheckedChange={(checked) =>
                  void handleSkipPermissionsChange(h, peer, checked)
                }
                ariaLabel={t.harnesses.skipPermissionsLabel}
              />
            </div>
          </UiTooltip>
        )}
        {supportsDualMode && peer && onSavePeer && (
          <SelectDropdown
            size="sm"
            value={pref}
            ariaLabel={t.harnesses.dispatchModeLabel}
            minWidth={132}
            disabled={!online || busyAction !== null}
            options={[
              { value: "app_first", label: t.harnesses.dispatchModes.app_first },
              { value: "app_only", label: t.harnesses.dispatchModes.app_only },
              { value: "cli_only", label: t.harnesses.dispatchModes.cli_only },
            ]}
            onChange={(val) =>
              void handleDispatchModeChange(h, peer, val as DispatchPreference)
            }
          />
        )}
        <button
          type="button"
          className="btn btn-sm"
          onClick={() => void handleDryRun(target, "apply")}
          disabled={!online || busyAction !== null}
        >
          <Eye size={12} />
          {h.applied ? t.harnesses.viewConfig : t.harnesses.dryRunDiff}
        </button>
        {h.applied ? (
          <button
            type="button"
            className="btn btn-danger btn-sm"
            onClick={() => void handleDryRun(target, "rollback")}
            disabled={!online || busyAction !== null}
          >
            {t.harnesses.rollback}
          </button>
        ) : (
          <button
            type="button"
            className="btn btn-primary btn-sm"
            onClick={() => void handleExecute(target, "apply")}
            disabled={!online || busyAction !== null || !h.installed}
          >
            {t.harnesses.apply}
          </button>
        )}
      </div>
    );
  };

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
            disabled={!online}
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
          {uiStyle === "graphite" && (
            <div className="harness-segmented" role="group">
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "all" ? "active" : ""}`}
                onClick={() => setFilterMode("all")}
              >
                {fmt(t.harnesses.filterAll, { count: baseVisible.length })}
              </button>
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "running" ? "active" : ""}`}
                onClick={() => setFilterMode("running")}
              >
                {fmt(t.harnesses.filterRunning, { count: runningCount })}
              </button>
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "applied" ? "active" : ""}`}
                onClick={() => setFilterMode("applied")}
              >
                {fmt(t.harnesses.filterApplied, { count: appliedCount })}
              </button>
            </div>
          )}

          <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void loadHarnesses()}
            disabled={!online || loading}
          >
            <RefreshCw size={13} />
            {t.harnesses.refresh}
          </button>
          {hiddenCount > 0 && (
            <button
              type="button"
              className="btn btn-sm"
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
            onClick={() => void handleDoctor()}
            disabled={!online || busyAction !== null}
          >
            <Stethoscope size={13} />
            {t.harnesses.doctor}
          </button>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => void handleDryRun("all", "apply")}
            disabled={!online || busyAction !== null || detectedHarnesses.length === 0}
          >
            <Eye size={13} />
            {t.harnesses.previewDiffAll}
          </button>
          <button
            type="button"
            className="btn btn-primary btn-sm"
            onClick={() => void handleExecute("all", "apply")}
            disabled={!online || busyAction !== null || !hasUnappliedDetected}
          >
            <Play size={13} />
            {t.harnesses.applyAll}
          </button>
          <button
            type="button"
            className="btn btn-danger btn-sm"
            onClick={() => void handleDryRun("all", "rollback")}
            disabled={!online || busyAction !== null || !hasAppliedDetected}
          >
            <RotateCcw size={13} />
            {t.harnesses.rollbackAll}
          </button>
          </div>
        </div>
      </div>

      {/* Detected Harnesses List / Grid (style-aware) */}
      {!loading && visibleHarnesses.length === 0 ? (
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
            const target = toHarnessTarget(h.id);
            const meta = getHarnessMeta(h.id);
            const displayLabel = getHarnessLabel(t, h.id) || h.name;
            const peer = resolvePeerForHarness(h);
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
                  {renderHarnessActions(h, target, peer)}
                </div>
              </div>
            );
          })}
        </div>
      ) : uiStyle === "instrument" ? (
        <div className="harness-matrix-instrument">
          {visibleHarnesses.map((h) => {
            const target = toHarnessTarget(h.id);
            const meta = getHarnessMeta(h.id);
            const displayLabel = getHarnessLabel(t, h.id) || h.name;
            const peer = resolvePeerForHarness(h);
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
                  {renderHarnessActions(h, target, peer)}
                </div>
              </article>
            );
          })}
        </div>
      ) : (
        <div className="harness-matrix-graphite">
          {visibleHarnesses.map((h) => {
            const target = toHarnessTarget(h.id);
            const meta = getHarnessMeta(h.id);
            const displayLabel = getHarnessLabel(t, h.id) || h.name;
            const peer = resolvePeerForHarness(h);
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
                  {renderHarnessActions(h, target, peer)}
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
            <button type="button" className="btn btn-sm" onClick={() => setDoctor(null)}>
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

      {/* Dry-Run Diff Preview Modal */}
      <ModalDialog
        open={preview !== null}
        onOpenChange={(open) => {
          if (!open) setPreview(null);
        }}
        closeLabel={t.harnesses.closeDiffAria}
        title={
          preview ? (
            <span>
              {preview.mode === "apply"
                ? preview.result.changed
                  ? t.harnesses.previewTitleApply
                  : t.harnesses.previewTitleApplied
                : t.harnesses.previewTitleRollback}{" "}
              <span>{getHarnessLabel(t, preview.result.target)}</span>{" "}
              <span className="mono" style={{ color: "var(--text-muted)", fontWeight: 500 }}>
                ({preview.result.target})
              </span>
            </span>
          ) : null
        }
        footer={
          preview ? (
            <>
              <button
                type="button"
                className="btn"
                onClick={() => setPreview(null)}
              >
                {preview.result.changed ? t.harnesses.cancel : t.harnesses.close}
              </button>
              {preview.result.changed && (
                <button
                  type="button"
                  className={`btn ${preview.mode === "rollback" ? "btn-danger" : "btn-primary"}`}
                  onClick={() =>
                    void handleExecute(preview.result.target, preview.mode)
                  }
                  disabled={busyAction !== null}
                >
                  {preview.mode === "apply"
                    ? t.harnesses.confirmApply
                    : t.harnesses.confirmRollback}
                </button>
              )}
            </>
          ) : null
        }
      >
        {preview && (
          <>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <span className={`pill ${preview.result.changed ? "blue" : "slate"}`}>
                {preview.result.changed
                  ? t.harnesses.changesPending
                  : t.harnesses.upToDate}
              </span>
              {preview.result.needs_restart && (
                <span className="pill amber">{t.harnesses.requiresRestart}</span>
              )}
            </div>
            <div style={{ fontSize: "var(--text-base)" }}>{preview.result.message}</div>
            <pre className="diff-box">
              {preview.result.diff_preview || t.harnesses.noByteChanges}
            </pre>
          </>
        )}
      </ModalDialog>
    </div>
  );
};
