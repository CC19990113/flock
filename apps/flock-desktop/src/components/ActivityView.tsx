import React, { useMemo, useState } from "react";
import { Ban, Clock, Cpu, RefreshCw } from "lucide-react";
import { formatTimestamp } from "../api";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import type {
  DeliveryRecord,
  DeliveryStatus,
  RunState,
  SessionRef,
} from "../types";

interface ActivityViewProps {
  sessions: SessionRef[];
  deliveries: DeliveryRecord[];
  onCancelDelivery: (id: string) => Promise<void>;
  onRefresh: () => Promise<void>;
}

const RUN_STATE_TONE: Record<RunState, string> = {
  idle: "green",
  busy: "blue",
  waiting_approval: "amber",
  offline: "slate",
};

const DELIVERY_TONE: Record<DeliveryStatus, string> = {
  queued: "slate",
  waiting_idle: "amber",
  debouncing: "blue",
  dispatched: "accent",
  delivered: "green",
  failed: "red",
  cancelled: "slate",
};

const CANCELLABLE = new Set<DeliveryStatus>([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
]);

export const ActivityView: React.FC<ActivityViewProps> = ({
  sessions,
  deliveries,
  onCancelDelivery,
  onRefresh,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [cancellingId, setCancellingId] = useState<string | null>(null);
  const [onlyPending, setOnlyPending] = useState(false);

  const sortedSessions = useMemo(
    () => [...sessions].sort((a, b) => b.updated_at - a.updated_at),
    [sessions]
  );

  const filteredDeliveries = useMemo(() => {
    const base = onlyPending
      ? deliveries.filter((d) => CANCELLABLE.has(d.status))
      : deliveries;
    return [...base].sort((a, b) => b.updated_at - a.updated_at);
  }, [deliveries, onlyPending]);

  const handleCancel = async (id: string) => {
    setCancellingId(id);
    try {
      await onCancelDelivery(id);
    } finally {
      setCancellingId(null);
    }
  };

  return (
    <div className="page-scroll">
      {/* Live Sessions Table */}
      <section className="card">
        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            marginBottom: 12,
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: 8, fontWeight: 650 }}>
            <Cpu size={15} />
            <span>{fmt(t.activity.sessionsHeading, { count: sortedSessions.length })}</span>
          </div>
          <button type="button" className="btn btn-sm" onClick={() => void onRefresh()}>
            <RefreshCw size={13} />
            {t.activity.refresh}
          </button>
        </div>

        {sortedSessions.length === 0 ? (
          <div className="empty-state" style={{ padding: "24px 12px" }}>
            {t.activity.emptySessions}
          </div>
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>{t.activity.colState}</th>
                  <th>{t.activity.colPeer}</th>
                  <th>{t.activity.colSessionId}</th>
                  <th>{t.activity.colTitleSummary}</th>
                  <th>{t.activity.colWorkspace}</th>
                  <th>{t.activity.colUpdated}</th>
                </tr>
              </thead>
              <tbody>
                {sortedSessions.map((s) => {
                  const tone = RUN_STATE_TONE[s.run_state] ?? "slate";
                  const label = t.activity.runState[s.run_state] ?? s.run_state;
                  return (
                    <tr key={`${s.peer_id}:${s.session_id}`}>
                      <td>
                        <span className={`pill ${tone}`}>{label}</span>
                      </td>
                      <td style={{ fontWeight: 600 }}>@{s.peer_id}</td>
                      <td className="mono">{s.session_id}</td>
                      <td>
                        <div>{s.title || t.activity.untitledSession}</div>
                        {s.summary && (
                          <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                            {s.summary}
                          </div>
                        )}
                      </td>
                      <td className="mono" style={{ color: "var(--text-secondary)" }}>
                        {s.workspace_path || "—"}
                      </td>
                      <td className="mono" style={{ color: "var(--text-muted)" }}>
                        {formatTimestamp(s.updated_at, resolvedLocale)}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {/* Deliveries Queue Table */}
      <section className="card">
        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            marginBottom: 12,
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: 8, fontWeight: 650 }}>
            <Clock size={15} />
            <span>
              {fmt(t.activity.deliveryQueueHeading, {
                count: filteredDeliveries.length,
              })}
            </span>
          </div>
          <label style={{ display: "flex", alignItems: "center", gap: 6, fontSize: "var(--text-sm)", cursor: "pointer" }}>
            <input
              type="checkbox"
              checked={onlyPending}
              onChange={(e) => setOnlyPending(e.target.checked)}
            />
            {t.activity.pendingOnly}
          </label>
        </div>

        {filteredDeliveries.length === 0 ? (
          <div className="empty-state" style={{ padding: "24px 12px" }}>
            {onlyPending ? t.activity.emptyPending : t.activity.emptyDeliveries}
          </div>
        ) : (
          <div className="table-wrap">
            <table>
              <thead>
                <tr>
                  <th>{t.activity.colStatus}</th>
                  <th>{t.activity.colRoute}</th>
                  <th>{t.activity.colRoomSession}</th>
                  <th>{t.activity.colAttempts}</th>
                  <th>{t.activity.colUpdated}</th>
                  <th>{t.activity.colAction}</th>
                </tr>
              </thead>
              <tbody>
                {filteredDeliveries.map((d) => {
                  const tone = DELIVERY_TONE[d.status] ?? "slate";
                  const label = t.activity.deliveryStatus[d.status] ?? d.status;
                  const canCancel = CANCELLABLE.has(d.status);
                  return (
                    <tr key={d.id}>
                      <td>
                        <span className={`pill ${tone}`}>{label}</span>
                        {d.last_error && (
                          <div style={{ fontSize: "var(--text-xs)", color: "var(--red)", marginTop: 3 }}>
                            {d.last_error}
                          </div>
                        )}
                      </td>
                      <td>
                        <span className="mono">
                          @{d.from_peer} → @{d.target_peer}
                        </span>
                      </td>
                      <td className="mono">
                        <div>
                          {t.activity.roomPrefix} {d.room_id}
                        </div>
                        <div style={{ color: "var(--text-muted)" }}>
                          {t.activity.sessionPrefix}{" "}
                          {d.target_session || d.session_strategy.kind}
                        </div>
                      </td>
                      <td className="mono">{d.attempts}</td>
                      <td className="mono" style={{ color: "var(--text-muted)" }}>
                        {formatTimestamp(d.updated_at, resolvedLocale)}
                      </td>
                      <td>
                        {canCancel ? (
                          <button
                            type="button"
                            className="btn btn-danger btn-sm"
                            disabled={cancellingId === d.id}
                            onClick={() => void handleCancel(d.id)}
                          >
                            <Ban size={12} />
                            {cancellingId === d.id
                              ? t.activity.cancelling
                              : t.activity.cancel}
                          </button>
                        ) : (
                          <span style={{ color: "var(--text-muted)" }}>—</span>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
};
