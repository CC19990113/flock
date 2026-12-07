import React, { useEffect, useMemo, useState } from "react";
import { Ban, Clock, Cpu, RefreshCw, RotateCcw, Search, X } from "lucide-react";
import { api, formatTimestamp } from "../api";
import { getHarnessMeta, getHarnessShortLabel, resolvePeerHarnessKind } from "../harnesses";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { UiSwitch } from "./ui/Switch";
import type {
  DeliveryRecord,
  DeliveryStatus,
  PeerStatusSummary,
  RunState,
  SessionRef,
} from "../types";

interface ActivityViewProps {
  sessions: SessionRef[];
  peers: PeerStatusSummary[];
  deliveries: DeliveryRecord[];
  onCancelDelivery: (id: string) => Promise<void>;
  onRetryDelivery: (id: string) => Promise<void>;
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

const RETRYABLE = new Set<DeliveryStatus>(["failed", "cancelled"]);

export const ActivityView: React.FC<ActivityViewProps> = ({
  sessions,
  peers,
  deliveries,
  onCancelDelivery,
  onRetryDelivery,
  onRefresh,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [cancellingId, setCancellingId] = useState<string | null>(null);
  const [retryingId, setRetryingId] = useState<string | null>(null);
  const [onlyPending, setOnlyPending] = useState(false);
  const [sessionQuery, setSessionQuery] = useState("");
  const [workspaceFilter, setWorkspaceFilter] = useState("");
  const [serverFilteredSessions, setServerFilteredSessions] = useState<SessionRef[] | null>(
    null
  );

  const hasSessionFilter =
    sessionQuery.trim().length > 0 || workspaceFilter.trim().length > 0;

  useEffect(() => {
    if (!hasSessionFilter || peers.length === 0) {
      setServerFilteredSessions(null);
      return;
    }
    let cancelled = false;
    const timer = window.setTimeout(() => {
      void Promise.all(
        peers.map((p) =>
          api
            .listPeerSessions(p.id, {
              query: sessionQuery.trim() || undefined,
              workspace_path: workspaceFilter.trim() || undefined,
              limit: 50,
            })
            .catch(() => [] as SessionRef[])
        )
      ).then((lists) => {
        if (!cancelled) {
          setServerFilteredSessions(lists.flat());
        }
      });
    }, 220);

    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [hasSessionFilter, peers, sessionQuery, workspaceFilter]);

  const sortedSessions = useMemo(() => {
    const q = sessionQuery.trim().toLowerCase();
    const ws = workspaceFilter.trim().toLowerCase();
    const base = serverFilteredSessions ?? sessions;
    const filtered = base.filter((s) => {
      if (ws && !(s.workspace_path ?? "").toLowerCase().includes(ws)) {
        return false;
      }
      if (q) {
        const hay = [s.session_id, s.title ?? "", s.summary ?? "", s.workspace_path ?? "", s.peer_id]
          .join("\n")
          .toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    return [...filtered].sort((a, b) => b.updated_at - a.updated_at);
  }, [sessions, serverFilteredSessions, sessionQuery, workspaceFilter]);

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

  const handleRetry = async (id: string) => {
    setRetryingId(id);
    try {
      await onRetryDelivery(id);
    } finally {
      setRetryingId(null);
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

        <div
          style={{
            display: "flex",
            flexWrap: "wrap",
            gap: 8,
            marginBottom: 12,
            alignItems: "center",
          }}
        >
          <div style={{ position: "relative", flex: "1 1 220px" }}>
            <Search
              size={13}
              style={{
                position: "absolute",
                left: 9,
                top: "50%",
                transform: "translateY(-50%)",
                color: "var(--text-muted)",
                pointerEvents: "none",
              }}
            />
            <input
              type="text"
              className="input"
              style={{ width: "100%", paddingLeft: 28 }}
              placeholder={t.activity.searchSessionsPlaceholder}
              value={sessionQuery}
              onChange={(e) => setSessionQuery(e.target.value)}
            />
          </div>
          <input
            type="text"
            className="input"
            style={{ flex: "1 1 200px" }}
            placeholder={t.activity.workspaceFilterPlaceholder}
            value={workspaceFilter}
            onChange={(e) => setWorkspaceFilter(e.target.value)}
          />
          {hasSessionFilter && (
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => {
                setSessionQuery("");
                setWorkspaceFilter("");
              }}
            >
              <X size={12} />
              {t.activity.clearFilters}
            </button>
          )}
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
                  const peerKind = resolvePeerHarnessKind(s.peer_id, peers);
                  const peerMeta = getHarnessMeta(peerKind);
                  return (
                    <tr key={`${s.peer_id}:${s.session_id}`}>
                      <td>
                        <span className={`pill ${tone}`}>{label}</span>
                      </td>
                      <td>
                        <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                          <span style={{ fontWeight: 600 }}>@{s.peer_id}</span>
                          <span className={`pill ${peerMeta.tone}`}>
                            {getHarnessShortLabel(t, peerKind)}
                          </span>
                        </div>
                      </td>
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
          <label style={{ display: "flex", alignItems: "center", gap: 8, fontSize: "var(--text-sm)", cursor: "pointer" }}>
            <UiSwitch
              size="sm"
              checked={onlyPending}
              onCheckedChange={setOnlyPending}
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
                  const canRetry = RETRYABLE.has(d.status);
                  return (
                    <tr key={d.id}>
                      <td>
                        <span className={`pill ${tone}`}>{label}</span>
                        {d.next_retry_at && canCancel && (
                          <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 3 }}>
                            {fmt(t.activity.nextRetryAt, {
                              time: formatTimestamp(d.next_retry_at, resolvedLocale),
                            })}
                          </div>
                        )}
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
                        ) : canRetry ? (
                          <button
                            type="button"
                            className="btn btn-sm"
                            disabled={retryingId === d.id}
                            onClick={() => void handleRetry(d.id)}
                          >
                            <RotateCcw size={12} />
                            {retryingId === d.id
                              ? t.activity.retrying
                              : t.activity.retry}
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
