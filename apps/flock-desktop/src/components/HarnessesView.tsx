import React, { useEffect, useState } from "react";
import {
  AlertCircle,
  CheckCircle2,
  Eye,
  Play,
  RefreshCw,
  RotateCcw,
  Stethoscope,
  X,
} from "lucide-react";
import { api } from "../api";
import {
  getHarnessLabel,
  getHarnessMeta,
  getHarnessRestartNotice,
  toHarnessTarget,
} from "../harnesses";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { PeerAvatar } from "./PeerAvatar";
import type {
  ApplyResult,
  DoctorReport,
  HarnessDetection,
  HarnessTarget,
} from "../types";

interface HarnessesViewProps {
  online: boolean;
  peerAvatars?: Record<string, string>;
  onHarnessesUpdated?: (list: HarnessDetection[]) => void;
}

export const HarnessesView: React.FC<HarnessesViewProps> = ({
  online,
  peerAvatars,
  onHarnessesUpdated,
}) => {
  const { t } = usePreferences();
  const resolveAvatarUrl = (hId: string, defaultPeerId: string) =>
    peerAvatars?.[hId] ?? peerAvatars?.[defaultPeerId];
  const [harnesses, setHarnesses] = useState<HarnessDetection[]>([]);
  const [doctor, setDoctor] = useState<DoctorReport | null>(null);
  const [loading, setLoading] = useState(false);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [preview, setPreview] = useState<{
    mode: "apply" | "rollback";
    result: ApplyResult;
  } | null>(null);
  const [restartPrompt, setRestartPrompt] = useState<string | null>(null);
  const [lastActionMsg, setLastActionMsg] = useState<{ id: number; text: string } | null>(null);
  const [showUndetected, setShowUndetected] = useState(false);
  const detectedHarnesses = harnesses.filter((h) => h.installed || h.applied);
  const hasUnappliedDetected = detectedHarnesses.some((h) => !h.applied);
  const hasAppliedDetected = detectedHarnesses.some((h) => h.applied);
  const hiddenCount = harnesses.length - detectedHarnesses.length;
  const visibleHarnesses = showUndetected ? harnesses : detectedHarnesses;

  useEffect(() => {
    if (!lastActionMsg) return;
    const timer = window.setTimeout(() => setLastActionMsg(null), 4000);
    return () => window.clearTimeout(timer);
  }, [lastActionMsg]);

  const loadHarnesses = async () => {
    setLoading(true);
    setError(null);
    try {
      const list = await api.listHarnesses();
      setHarnesses(list);
      onHarnessesUpdated?.(list);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  };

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
    setError(null);
    try {
      const result =
        mode === "apply"
          ? await api.applyHarness(target, true)
          : await api.rollbackHarness(target, true);
      setPreview({ mode, result });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleExecute = async (
    target: HarnessTarget,
    mode: "apply" | "rollback"
  ) => {
    setBusyAction(`${mode}:exec:${target}`);
    setError(null);
    try {
      const result =
        mode === "apply"
          ? await api.applyHarness(target, false)
          : await api.rollbackHarness(target, false);
      setPreview(null);
      setLastActionMsg({ id: Date.now(), text: result.message });
      if (result.needs_restart) {
        setRestartPrompt(getHarnessRestartNotice(t, target));
      }
      await loadHarnesses();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  const handleDoctor = async () => {
    setBusyAction("doctor");
    setError(null);
    try {
      const report = await api.doctorHarnesses();
      setDoctor(report);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyAction(null);
    }
  };

  return (
    <div className="page-scroll">
      {/* Global Harness Actions */}
      <div
        className="card"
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

      {restartPrompt && (
        <div
          className="card"
          style={{
            borderColor: "var(--amber)",
            background: "var(--amber-soft)",
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 12,
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <AlertCircle size={17} />
            <div>
              <div style={{ fontWeight: 650 }}>{t.harnesses.restartRequired}</div>
              <div style={{ fontSize: "var(--text-base)" }}>{restartPrompt}</div>
            </div>
          </div>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => setRestartPrompt(null)}
          >
            {t.harnesses.dismiss}
          </button>
        </div>
      )}

      {lastActionMsg && (
        <div
          className="card"
          style={{
            borderColor: "var(--green)",
            background: "var(--green-soft)",
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
          }}
        >
          <span>{lastActionMsg.text}</span>
          <button
            type="button"
            className="btn btn-sm"
            onClick={() => setLastActionMsg(null)}
          >
            {t.harnesses.dismiss}
          </button>
        </div>
      )}

      {error && (
        <div className="card" style={{ borderColor: "var(--red)", color: "var(--red)" }}>
          {error}
        </div>
      )}

      {/* Detected Harnesses Grid */}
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
      ) : (
        <div className="card-grid">
          {visibleHarnesses.map((h) => {
          const target = toHarnessTarget(h.id);
          const meta = getHarnessMeta(h.id);
          const displayLabel = getHarnessLabel(t, h.id) || h.name;
          return (
            <article key={h.id} className="card" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
              <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 8 }}>
                <div style={{ display: "flex", alignItems: "center", gap: 10, minWidth: 0 }}>
                  <PeerAvatar
                    peerId={displayLabel}
                    harnessKind={meta.kind}
                    avatarUrl={resolveAvatarUrl(h.id, meta.defaultPeerId)}
                    size={34}
                  />
                  <div style={{ minWidth: 0 }}>
                    <div style={{ fontWeight: 650, fontSize: "var(--text-md)", lineHeight: 1.25 }}>
                      {displayLabel}
                    </div>
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        gap: 6,
                        marginTop: 4,
                      }}
                    >
                      <span className={`pill ${meta.tone} mono`}>{h.id}</span>
                    </div>
                  </div>
                </div>
                <div style={{ display: "flex", gap: 5, flexWrap: "wrap", justifyContent: "flex-end" }}>
                  {h.phase2 && <span className="pill accent">{t.harnesses.phase2Badge}</span>}
                  {h.installed ? (
                    <span className="pill green">{t.harnesses.installedBadge}</span>
                  ) : (
                    <span className="pill slate">{t.harnesses.notDetectedBadge}</span>
                  )}
                  {!h.phase2 && (
                    <span className={`pill ${h.applied ? "blue" : "amber"}`}>
                      {h.applied ? t.harnesses.appliedBadge : t.harnesses.notAppliedBadge}
                    </span>
                  )}
                  {h.running && <span className="pill green">{t.harnesses.runningBadge}</span>}
                </div>
              </div>

              <div style={{ fontSize: "var(--text-base)", color: "var(--text-secondary)", flex: 1 }}>
                {h.details || t.harnesses.noDetails}
              </div>

              {!h.phase2 && (
                <div style={{ display: "flex", gap: 6, flexWrap: "wrap", paddingTop: 4, borderTop: "1px solid var(--border-subtle)" }}>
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
              )}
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
      {preview && (
        <div className="modal-backdrop" role="dialog" aria-modal="true">
          <div className="modal-panel">
            <div className="modal-header">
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
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => setPreview(null)}
                aria-label={t.harnesses.closeDiffAria}
              >
                <X size={14} />
              </button>
            </div>
            <div className="modal-body">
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
            </div>
            <div className="modal-footer">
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
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
