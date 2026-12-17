import React, { useEffect, useMemo, useState } from "react";
import {
  AlertCircle,
  Check,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Pause,
  Play,
  RotateCcw,
  ShieldCheck,
  Target,
  Trash2,
  XCircle,
} from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../api";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type {
  GoalControlRequest,
  GoalDetail,
  GoalEvent,
  GoalStatus,
  GoalTask,
  GoalTaskStatus,
  PeerStatusSummary,
} from "../types";
import { PeerAvatar } from "./PeerAvatar";

function formatDisplayPath(raw: string): string {
  if (!raw) return raw;
  if (raw.startsWith("\\\\?\\UNC\\")) {
    return "\\\\" + raw.slice("\\\\?\\UNC\\".length);
  }
  if (raw.startsWith("\\\\?\\") && /^[A-Za-z]:/.test(raw.slice(4))) {
    return raw.slice(4);
  }
  return raw;
}

function formatDisplayLockKey(raw: string): string {
  return raw.replace(/workspace:\\\\\?\\UNC\\/g, "workspace:\\\\").replace(/workspace:\\\\\?\\([A-Za-z]:)/g, "workspace:$1");
}

interface GoalsViewProps {
  goals: GoalDetail[];
  selectedGoalId: string;
  onSelectGoal: (goalId: string) => void;
  onControlGoal: (goalId: string, req: GoalControlRequest) => Promise<void>;
  onDeleteGoal: (goalId: string) => Promise<void>;
  onOpenRoom: (roomId: string) => void;
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
}

const GOAL_STATUS_TONE: Record<GoalStatus, string> = {
  pending_approval: "amber",
  active: "blue",
  paused: "slate",
  needs_attention: "amber",
  completed: "green",
  failed: "red",
  cancelled: "slate",
};

const TASK_STATUS_TONE: Record<GoalTaskStatus, string> = {
  pending: "slate",
  running: "blue",
  needs_input: "amber",
  needs_review: "purple",
  done: "green",
  failed: "red",
  cancelled: "slate",
};

export const GoalsView: React.FC<GoalsViewProps> = ({
  goals,
  selectedGoalId,
  onSelectGoal,
  onControlGoal,
  onDeleteGoal,
  onOpenRoom,
  peers,
  peerAvatars,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const [filter, setFilter] = useState<"all" | "active" | "attention">("all");
  const [answerDrafts, setAnswerDrafts] = useState<Record<string, string>>({});
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [confirmApproveKey, setConfirmApproveKey] = useState<string | null>(null);
  const [confirmCancelKey, setConfirmCancelKey] = useState<string | null>(null);
  const [confirmDeleteGoalId, setConfirmDeleteGoalId] = useState<string | null>(null);
  const [attentionCollapsed, setAttentionCollapsed] = useState<boolean>(false);
  const [expandedOutputs, setExpandedOutputs] = useState<Record<string, boolean>>({});
  const [extraEventsByGoal, setExtraEventsByGoal] = useState<
    Record<string, { events: GoalEvent[]; total: number; hasMore: boolean }>
  >({});
  const [loadingEventsGoalId, setLoadingEventsGoalId] = useState<string | null>(null);

  const peerHarnessMap = useMemo(() => {
    const map = new Map<string, PeerStatusSummary>();
    for (const p of peers) map.set(p.id, p);
    return map;
  }, [peers]);

  const attentionItems = useMemo(() => {
    const items: Array<{
      key: string;
      kind: "pending_approval" | "needs_input" | "needs_review" | "failed";
      detail: GoalDetail;
      task?: GoalTask;
    }> = [];
    for (const detail of goals) {
      if (detail.goal.status === "pending_approval") {
        items.push({
          key: `goal:${detail.goal.id}:approval`,
          kind: "pending_approval",
          detail,
        });
      }
      for (const task of detail.tasks) {
        if (
          task.status === "needs_input" ||
          task.status === "needs_review" ||
          task.status === "failed"
        ) {
          items.push({
            key: `task:${task.id}:${task.status}`,
            kind: task.status,
            detail,
            task,
          });
        }
      }
    }
    return items;
  }, [goals]);

  const filteredGoals = useMemo(() => {
    return goals.filter((d) => {
      if (filter === "active") {
        return d.goal.status === "active" || d.goal.status === "pending_approval";
      }
      if (filter === "attention") {
        return (
          d.goal.status === "pending_approval" ||
          d.goal.status === "needs_attention" ||
          d.goal.status === "failed" ||
          d.tasks.some(
            (tk) =>
              tk.status === "needs_input" ||
              tk.status === "needs_review" ||
              tk.status === "failed"
          )
        );
      }
      return true;
    });
  }, [goals, filter]);

  const selectedDetail = useMemo(
    () =>
      goals.find((d) => d.goal.id === selectedGoalId) ??
      filteredGoals[0] ??
      goals[0] ??
      null,
    [goals, filteredGoals, selectedGoalId]
  );

  useEffect(() => {
    setConfirmApproveKey(null);
    setConfirmCancelKey(null);
  }, [selectedDetail?.goal.id]);

  const displayedEvents = useMemo(() => {
    if (!selectedDetail) return { events: [] as GoalEvent[], hasMore: false, total: 0 };
    const cached = extraEventsByGoal[selectedDetail.goal.id];
    if (!cached) {
      const recent = selectedDetail.recent_events;
      const shown = recent.slice(0, 8);
      return {
        events: shown,
        hasMore: recent.length > 8 || recent.length >= 30,
        total: recent.length,
      };
    }
    const merged = new Map<string, GoalEvent>();
    for (const ev of selectedDetail.recent_events) merged.set(ev.id, ev);
    for (const ev of cached.events) {
      if (!merged.has(ev.id)) merged.set(ev.id, ev);
    }
    const events = Array.from(merged.values()).sort((a, b) => b.created_at - a.created_at);
    return {
      events,
      hasMore: cached.hasMore,
      total: Math.max(cached.total, events.length),
    };
  }, [selectedDetail, extraEventsByGoal]);

  const handleLoadMoreEvents = async (goalId: string) => {
    setLoadingEventsGoalId(goalId);
    try {
      const existing = extraEventsByGoal[goalId];
      const nextOffset = existing ? existing.events.length : 0;
      const page = await api.listGoalEvents(goalId, { limit: 50, offset: nextOffset });
      setExtraEventsByGoal((prev) => {
        const prevEvents = prev[goalId]?.events ?? [];
        const seen = new Set(prevEvents.map((e) => e.id));
        const combined = [...prevEvents];
        for (const ev of page.events) {
          if (!seen.has(ev.id)) {
            seen.add(ev.id);
            combined.push(ev);
          }
        }
        return {
          ...prev,
          [goalId]: {
            events: combined,
            total: page.total,
            hasMore: page.has_more,
          },
        };
      });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setLoadingEventsGoalId(null);
    }
  };

  const runAction = async (
    key: string,
    goalId: string,
    req: GoalControlRequest,
    toastMessage?: string,
    toastKind: "success" | "info" = "success"
  ) => {
    setBusyKey(key);
    try {
      await onControlGoal(goalId, req);
      if (req.action === "approve") {
        setConfirmApproveKey(null);
      }
      if (req.action === "cancel") {
        setConfirmCancelKey(null);
        setFilter("all");
        onSelectGoal(goalId);
      }
      if (toastMessage) {
        if (toastKind === "info") {
          toast.info(toastMessage);
        } else {
          toast.success(toastMessage);
        }
      }
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <div
      style={{
        display: "flex",
        flexDirection: "column",
        height: "100%",
        overflow: "hidden",
        padding: 16,
        gap: 14,
      }}
    >
      {/* Top Attention Section (Quiet by default: hidden when empty, collapsible with sticky header) */}
      {attentionItems.length > 0 && (
        <section
          className="card"
          style={{
            padding: 0,
            borderColor: "var(--amber)",
            background: "var(--amber-soft)",
            maxHeight: attentionCollapsed ? undefined : "min(36vh, 320px)",
            overflowY: attentionCollapsed ? "hidden" : "auto",
            flexShrink: 0,
          }}
        >
          <div
            style={{
              position: "sticky",
              top: 0,
              zIndex: 2,
              background: "var(--amber-soft)",
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
              padding: "10px 12px",
              borderBottom: attentionCollapsed ? "none" : "1px solid var(--border-subtle)",
            }}
          >
            <div
              style={{
                display: "flex",
                alignItems: "center",
                gap: 8,
                fontWeight: 600,
                fontSize: "var(--text-sm)",
              }}
            >
              <AlertCircle size={15} />
              <span>
                {t.goals.attentionHeading} ({attentionItems.length})
              </span>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => setAttentionCollapsed((v) => !v)}
            >
              {attentionCollapsed ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
              {attentionCollapsed ? t.goals.expandAttentionBtn : t.goals.collapseAttentionBtn}
            </button>
          </div>
          {!attentionCollapsed && (
          <div style={{ display: "flex", flexDirection: "column", gap: 8, padding: 12 }}>
            {attentionItems.map((item) => {
              const { detail, task, kind } = item;
              const isBusy = busyKey === item.key;
              return (
                <div
                  key={item.key}
                  className="card"
                  style={{
                    padding: 10,
                    background: "var(--bg-elevated)",
                    display: "flex",
                    flexDirection: "column",
                    gap: 8,
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 8,
                      flexWrap: "wrap",
                    }}
                  >
                    <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                      <span
                        className={`pill ${
                          kind === "failed"
                            ? "red"
                            : kind === "needs_review"
                              ? "purple"
                              : "amber"
                        }`}
                      >
                        {kind === "pending_approval"
                          ? t.goals.statuses.pending_approval
                          : t.goals.taskStatuses[kind]}
                      </span>
                      <button
                        type="button"
                        style={{
                          background: "none",
                          border: "none",
                          padding: 0,
                          fontWeight: 600,
                          color: "var(--text-primary)",
                          cursor: "pointer",
                        }}
                        onClick={() => onSelectGoal(detail.goal.id)}
                      >
                        {detail.goal.title}
                        {task ? ` · [${task.key}] ${task.title}` : ""}
                      </button>
                    </div>
                    <button
                      type="button"
                      className="btn btn-sm"
                      onClick={() => onOpenRoom(detail.goal.room_id)}
                    >
                      <ExternalLink size={11} />
                      {t.goals.openRoomBtn}
                    </button>
                  </div>

                  {kind === "pending_approval" && (
                    <>
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
                        {t.goals.verifyHeading} ({formatDisplayPath(detail.goal.workspace_path || detail.goal.canonical_workspace)}):
                      </div>
                      <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                        {detail.tasks
                          .filter((tk) => tk.verify_cmd)
                          .map((tk) => (
                            <div
                              key={tk.id}
                              className="mono"
                              style={{
                                fontSize: "var(--text-xs)",
                                padding: "4px 8px",
                                borderRadius: 6,
                                background: "var(--bg-subtle)",
                              }}
                            >
                              [{tk.key}] {tk.verify_cmd}
                            </div>
                          ))}
                      </div>
                      <div
                        style={{
                          display: "flex",
                          gap: 8,
                          flexWrap: "wrap",
                          alignItems: "center",
                        }}
                      >
                        {confirmApproveKey === item.key ? (
                          <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                            <span style={{ fontSize: "var(--text-xs)", color: "var(--amber)", fontWeight: 600 }}>
                              {t.goals.confirmApprovePrompt}
                            </span>
                            <button
                              type="button"
                              className="btn btn-primary btn-sm"
                              disabled={isBusy}
                              onClick={() =>
                                void runAction(
                                  item.key,
                                  detail.goal.id,
                                  { action: "approve" },
                                  t.goals.approvedGoalToast
                                )
                              }
                            >
                              <ShieldCheck size={12} />
                              {t.goals.confirmApproveYes}
                            </button>
                            <button
                              type="button"
                              className="btn btn-sm"
                              disabled={isBusy}
                              onClick={() => setConfirmApproveKey(null)}
                            >
                              {t.goals.confirmCancelNo}
                            </button>
                          </div>
                        ) : (
                          <button
                            type="button"
                            className="btn btn-primary btn-sm"
                            disabled={isBusy}
                            onClick={() => setConfirmApproveKey(item.key)}
                          >
                            <ShieldCheck size={12} />
                            {t.goals.approveGoalBtn}
                          </button>
                        )}
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={isBusy}
                          onClick={() =>
                            void runAction(
                              item.key,
                              detail.goal.id,
                              { action: "skip_verify" },
                              t.goals.skippedVerifyToast
                            )
                          }
                        >
                          <Play size={12} />
                          {t.goals.skipVerifyBtn}
                        </button>
                        <div style={{ marginLeft: "auto", display: "flex", gap: 6, alignItems: "center" }}>
                          {confirmCancelKey === item.key ? (
                            <>
                              <span style={{ fontSize: "var(--text-xs)", color: "var(--red)" }}>
                                {t.goals.confirmCancelPrompt}
                              </span>
                              <button
                                type="button"
                                className="btn btn-danger btn-sm"
                                disabled={isBusy}
                                onClick={() =>
                                  void runAction(
                                    item.key,
                                    detail.goal.id,
                                    { action: "cancel" },
                                    t.goals.cancelledGoalToast,
                                    "info"
                                  )
                                }
                              >
                                {t.goals.confirmCancelYes}
                              </button>
                              <button
                                type="button"
                                className="btn btn-sm"
                                disabled={isBusy}
                                onClick={() => setConfirmCancelKey(null)}
                              >
                                {t.goals.confirmCancelNo}
                              </button>
                            </>
                          ) : (
                            <button
                              type="button"
                              className="btn btn-danger btn-sm"
                              disabled={isBusy}
                              onClick={() => setConfirmCancelKey(item.key)}
                            >
                              <XCircle size={12} />
                              {t.goals.cancelBtn}
                            </button>
                          )}
                        </div>
                      </div>
                    </>
                  )}

                  {kind === "needs_input" && task && (
                    <>
                      <div style={{ fontSize: "var(--text-sm)", whiteSpace: "pre-wrap" }}>
                        {task.question}
                      </div>
                      <div style={{ display: "flex", gap: 8 }}>
                        <input
                          type="text"
                          className="input"
                          style={{ flex: 1, height: 30, fontSize: "var(--text-sm)" }}
                          placeholder={t.goals.answerPlaceholder}
                          value={answerDrafts[task.id] ?? ""}
                          onChange={(e) =>
                            setAnswerDrafts((prev) => ({
                              ...prev,
                              [task.id]: e.target.value,
                            }))
                          }
                          onKeyDown={(e) => {
                            if (
                              (e.metaKey || e.ctrlKey) &&
                              e.key === "Enter" &&
                              !e.nativeEvent.isComposing &&
                              e.keyCode !== 229 &&
                              !isBusy
                            ) {
                              const text = (answerDrafts[task.id] ?? "").trim();
                              if (!text) return;
                              e.preventDefault();
                              void runAction(item.key, detail.goal.id, {
                                action: "answer",
                                task_id: task.id,
                                text,
                              }).then(() =>
                                setAnswerDrafts((prev) => ({ ...prev, [task.id]: "" }))
                              );
                            }
                          }}
                        />
                        <button
                          type="button"
                          className="btn btn-primary btn-sm"
                          disabled={isBusy || !(answerDrafts[task.id] ?? "").trim()}
                          onClick={() => {
                            const text = (answerDrafts[task.id] ?? "").trim();
                            if (!text) return;
                            void runAction(item.key, detail.goal.id, {
                              action: "answer",
                              task_id: task.id,
                              text,
                            }).then(() =>
                              setAnswerDrafts((prev) => ({ ...prev, [task.id]: "" }))
                            );
                          }}
                        >
                          {t.goals.answerBtn}
                        </button>
                      </div>
                    </>
                  )}

                  {(kind === "needs_review" || kind === "failed") && task && (
                    <>
                      {(task.verify_output || task.summary) && (
                        <pre
                          className="mono"
                          style={{
                            margin: 0,
                            fontSize: "var(--text-xs)",
                            maxHeight: 96,
                            overflow: "auto",
                            padding: 8,
                            borderRadius: 6,
                            background: "var(--bg-subtle)",
                            whiteSpace: "pre-wrap",
                          }}
                        >
                          {task.verify_output || task.summary}
                        </pre>
                      )}
                      <div style={{ display: "flex", gap: 8 }}>
                        {kind === "needs_review" && (
                          <button
                            type="button"
                            className="btn btn-primary btn-sm"
                            disabled={isBusy}
                            onClick={() =>
                              void runAction(item.key, detail.goal.id, {
                                action: "approve",
                                task_id: task.id,
                              })
                            }
                          >
                            <Check size={12} />
                            {t.goals.approveTaskBtn}
                          </button>
                        )}
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={isBusy}
                          onClick={() =>
                            void runAction(item.key, detail.goal.id, {
                              action: "retry",
                              task_id: task.id,
                            })
                          }
                        >
                          <RotateCcw size={12} />
                          {t.goals.retryTaskBtn}
                        </button>
                      </div>
                    </>
                  )}
                </div>
              );
            })}
          </div>
          )}
        </section>
      )}

      {/* Main Split Area */}
      <div
        style={{
          display: "grid",
          gridTemplateColumns: "310px minmax(0, 1fr)",
          gap: 14,
          flex: 1,
          minHeight: 0,
        }}
      >
        {/* Left List */}
        <aside
          className="card"
          style={{
            display: "flex",
            flexDirection: "column",
            minHeight: 0,
            overflow: "hidden",
            padding: 10,
            gap: 10,
          }}
        >
          <div style={{ display: "flex", gap: 6 }}>
            {(["all", "active", "attention"] as const).map((f) => (
              <button
                key={f}
                type="button"
                className={`btn btn-sm ${filter === f ? "btn-primary" : ""}`}
                style={{ flex: 1, justifyContent: "center" }}
                onClick={() => setFilter(f)}
              >
                {f === "all"
                  ? t.goals.filterAll
                  : f === "active"
                    ? t.goals.filterActive
                    : t.goals.filterAttention}
              </button>
            ))}
          </div>

          <div style={{ flex: 1, overflowY: "auto", display: "flex", flexDirection: "column", gap: 6 }}>
            {filteredGoals.length === 0 ? (
              <div
                style={{
                  padding: 18,
                  fontSize: "var(--text-sm)",
                  color: "var(--text-muted)",
                  textAlign: "center",
                  lineHeight: 1.5,
                }}
              >
                <Target size={22} style={{ marginBottom: 8, opacity: 0.5 }} />
                <div>{t.goals.emptyList}</div>
              </div>
            ) : (
              filteredGoals.map((d) => {
                const done = d.tasks.filter((tk) => tk.status === "done").length;
                const active = selectedDetail?.goal.id === d.goal.id;
                const originPeer = peerHarnessMap.get(d.goal.origin_peer);
                return (
                  <button
                    key={d.goal.id}
                    type="button"
                    onClick={() => onSelectGoal(d.goal.id)}
                    style={{
                      textAlign: "left",
                      padding: 10,
                      borderRadius: 10,
                      border: `1px solid ${active ? "var(--accent)" : "var(--border-subtle)"}`,
                      background: active ? "var(--accent-soft)" : "var(--bg-elevated)",
                      cursor: "pointer",
                      display: "flex",
                      flexDirection: "column",
                      gap: 6,
                    }}
                  >
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        gap: 8,
                      }}
                    >
                      <span
                        style={{
                          fontWeight: 600,
                          fontSize: "var(--text-sm)",
                          color: "var(--text-primary)",
                          overflow: "hidden",
                          textOverflow: "ellipsis",
                          whiteSpace: "nowrap",
                        }}
                      >
                        {d.goal.title}
                      </span>
                      <span className={`pill ${GOAL_STATUS_TONE[d.goal.status]}`}>
                        {t.goals.statuses[d.goal.status] ?? d.goal.status}
                      </span>
                    </div>
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        fontSize: "var(--text-xs)",
                        color: "var(--text-muted)",
                      }}
                    >
                      <span style={{ display: "inline-flex", alignItems: "center", gap: 5 }}>
                        <PeerAvatar
                          peerId={d.goal.origin_peer}
                          harnessKind={originPeer?.harness_kind}
                          avatarUrl={peerAvatars?.[d.goal.origin_peer]}
                          isHuman={d.goal.origin_peer === "human"}
                          size={16}
                        />
                        <span>@{d.goal.origin_peer}</span>
                      </span>
                      <span>
                        {fmt(t.goals.progressLabel, { done, total: d.tasks.length })}
                      </span>
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </aside>

        {/* Right Detail */}
        <section
          className="card"
          style={{
            display: "flex",
            flexDirection: "column",
            minHeight: 0,
            overflow: "hidden",
            padding: 16,
            gap: 14,
          }}
        >
          {!selectedDetail ? (
            <div
              style={{
                flex: 1,
                display: "flex",
                alignItems: "center",
                justifyContent: "center",
                color: "var(--text-muted)",
                fontSize: "var(--text-sm)",
              }}
            >
              {t.goals.selectPrompt}
            </div>
          ) : (
            <>
              <div
                style={{
                  display: "flex",
                  justifyContent: "space-between",
                  alignItems: "flex-start",
                  gap: 12,
                  flexWrap: "wrap",
                  paddingBottom: 12,
                  borderBottom: "1px solid var(--border-subtle)",
                  flexShrink: 0,
                }}
              >
                <div style={{ minWidth: 0, flex: 1 }}>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <h2 style={{ margin: 0, fontSize: "var(--text-lg)" }}>
                      {selectedDetail.goal.title}
                    </h2>
                    <span className={`pill ${GOAL_STATUS_TONE[selectedDetail.goal.status]}`}>
                      {t.goals.statuses[selectedDetail.goal.status] ??
                        selectedDetail.goal.status}
                    </span>
                  </div>
                  <div
                    className="mono"
                    style={{
                      marginTop: 6,
                      fontSize: "var(--text-xs)",
                      color: "var(--text-muted)",
                    }}
                  >
                    {t.goals.originLabel}: @{selectedDetail.goal.origin_peer} ·{" "}
                    {t.goals.workspaceLabel}: {formatDisplayPath(selectedDetail.goal.workspace_path)}
                  </div>
                </div>

                <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => onOpenRoom(selectedDetail.goal.room_id)}
                  >
                    <ExternalLink size={12} />
                    {t.goals.openRoomBtn}
                  </button>
                  {selectedDetail.goal.status === "pending_approval" && (
                    <>
                      {confirmApproveKey === `hdr:${selectedDetail.goal.id}` ? (
                        <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                          <span style={{ fontSize: "var(--text-xs)", color: "var(--amber)", fontWeight: 600 }}>
                            {t.goals.confirmApprovePrompt}
                          </span>
                          <button
                            type="button"
                            className="btn btn-primary btn-sm"
                            disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                            onClick={() =>
                              void runAction(
                                `hdr:${selectedDetail.goal.id}`,
                                selectedDetail.goal.id,
                                { action: "approve" },
                                t.goals.approvedGoalToast
                              )
                            }
                          >
                            <ShieldCheck size={12} />
                            {t.goals.confirmApproveYes}
                          </button>
                          <button
                            type="button"
                            className="btn btn-sm"
                            disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                            onClick={() => setConfirmApproveKey(null)}
                          >
                            {t.goals.confirmCancelNo}
                          </button>
                        </div>
                      ) : (
                        <button
                          type="button"
                          className="btn btn-primary btn-sm"
                          disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                          onClick={() => setConfirmApproveKey(`hdr:${selectedDetail.goal.id}`)}
                        >
                          <ShieldCheck size={12} />
                          {t.goals.approveGoalBtn}
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                        onClick={() =>
                          void runAction(
                            `hdr:${selectedDetail.goal.id}`,
                            selectedDetail.goal.id,
                            { action: "skip_verify" },
                            t.goals.skippedVerifyToast
                          )
                        }
                      >
                        <Play size={12} />
                        {t.goals.skipVerifyBtn}
                      </button>
                    </>
                  )}
                  {(selectedDetail.goal.status === "active" ||
                    selectedDetail.goal.status === "needs_attention") && (
                    <button
                      type="button"
                      className="btn btn-sm"
                      disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                      onClick={() =>
                        void runAction(
                          `hdr:${selectedDetail.goal.id}`,
                          selectedDetail.goal.id,
                          { action: "pause" }
                        )
                      }
                    >
                      <Pause size={12} />
                      {t.goals.pauseBtn}
                    </button>
                  )}
                  {selectedDetail.goal.status === "paused" && (
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                      onClick={() =>
                        void runAction(
                          `hdr:${selectedDetail.goal.id}`,
                          selectedDetail.goal.id,
                          { action: "resume" }
                        )
                      }
                    >
                      <Play size={12} />
                      {t.goals.resumeBtn}
                    </button>
                  )}
                  {selectedDetail.goal.status !== "completed" &&
                    selectedDetail.goal.status !== "cancelled" &&
                    selectedDetail.goal.status !== "failed" &&
                    (confirmCancelKey === `hdr:${selectedDetail.goal.id}` ? (
                      <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                        <span style={{ fontSize: "var(--text-xs)", color: "var(--red)" }}>
                          {t.goals.confirmCancelPrompt}
                        </span>
                        <button
                          type="button"
                          className="btn btn-danger btn-sm"
                          disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                          onClick={() =>
                            void runAction(
                              `hdr:${selectedDetail.goal.id}`,
                              selectedDetail.goal.id,
                              { action: "cancel" },
                              t.goals.cancelledGoalToast,
                              "info"
                            )
                          }
                        >
                          {t.goals.confirmCancelYes}
                        </button>
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                          onClick={() => setConfirmCancelKey(null)}
                        >
                          {t.goals.confirmCancelNo}
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-danger btn-sm"
                        disabled={busyKey === `hdr:${selectedDetail.goal.id}`}
                        onClick={() => setConfirmCancelKey(`hdr:${selectedDetail.goal.id}`)}
                      >
                        <XCircle size={12} />
                        {t.goals.cancelBtn}
                      </button>
                    ))}
                  {(selectedDetail.goal.status === "completed" ||
                    selectedDetail.goal.status === "cancelled" ||
                    selectedDetail.goal.status === "failed") &&
                    (confirmDeleteGoalId === selectedDetail.goal.id ? (
                      <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                        <span style={{ fontSize: "var(--text-xs)", color: "var(--red)" }}>
                          {t.goals.confirmDeletePrompt}
                        </span>
                        <button
                          type="button"
                          className="btn btn-danger btn-sm"
                          disabled={busyKey === `del:${selectedDetail.goal.id}`}
                          onClick={async () => {
                            const gid = selectedDetail.goal.id;
                            setBusyKey(`del:${gid}`);
                            try {
                              await onDeleteGoal(gid);
                              setConfirmDeleteGoalId(null);
                              toast.info(t.goals.deletedGoalToast);
                            } catch (err) {
                              toast.error(err instanceof Error ? err.message : String(err));
                            } finally {
                              setBusyKey(null);
                            }
                          }}
                        >
                          {t.goals.confirmDeleteYes}
                        </button>
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={busyKey === `del:${selectedDetail.goal.id}`}
                          onClick={() => setConfirmDeleteGoalId(null)}
                        >
                          {t.goals.confirmCancelNo}
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={busyKey === `del:${selectedDetail.goal.id}`}
                        onClick={() => setConfirmDeleteGoalId(selectedDetail.goal.id)}
                      >
                        <Trash2 size={12} />
                        {t.goals.deleteBtn}
                      </button>
                    ))}
                </div>
              </div>

              <div
                style={{
                  flex: 1,
                  minHeight: 0,
                  overflowY: "auto",
                  display: "flex",
                  flexDirection: "column",
                  gap: 14,
                  paddingRight: 2,
                }}
              >
                <div
                  style={{
                    padding: 10,
                    borderRadius: 8,
                    background: "var(--bg-subtle)",
                    fontSize: "var(--text-sm)",
                    whiteSpace: "pre-wrap",
                    lineHeight: 1.55,
                  }}
                >
                  <div
                    style={{
                      fontSize: "var(--text-xs)",
                      fontWeight: 600,
                      color: "var(--text-muted)",
                      marginBottom: 4,
                    }}
                  >
                    {t.goals.objectiveLabel}
                  </div>
                  {selectedDetail.goal.description}
                </div>
                {selectedDetail.goal.acceptance && (
                  <div
                    style={{
                      padding: 10,
                      borderRadius: 8,
                      background: "var(--bg-subtle)",
                      fontSize: "var(--text-xs)",
                      whiteSpace: "pre-wrap",
                      lineHeight: 1.5,
                    }}
                  >
                    <strong>{t.goals.acceptanceLabel}: </strong>
                    {selectedDetail.goal.acceptance}
                  </div>
                )}

              {/* Task Cards */}
              <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                {selectedDetail.tasks.map((task) => {
                  const assignee = peerHarnessMap.get(task.assignee_peer);
                  const hasOutput = Boolean(task.summary || task.verify_output);
                  const expanded = Boolean(expandedOutputs[task.id]);
                  return (
                    <div
                      key={task.id}
                      style={{
                        padding: 12,
                        borderRadius: 10,
                        border: "1px solid var(--border-subtle)",
                        background: "var(--bg-elevated)",
                        display: "flex",
                        flexDirection: "column",
                        gap: 8,
                      }}
                    >
                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          justifyContent: "space-between",
                          gap: 8,
                          flexWrap: "wrap",
                        }}
                      >
                        <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0 }}>
                          <PeerAvatar
                            peerId={task.assignee_peer}
                            harnessKind={assignee?.harness_kind}
                            avatarUrl={peerAvatars?.[task.assignee_peer]}
                            size={22}
                          />
                          <span className="pill slate mono">[{task.key}]</span>
                          <span style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>
                            {task.title}
                          </span>
                          <span className="mono" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                            @{task.assignee_peer}
                          </span>
                        </div>
                        <span className={`pill ${TASK_STATUS_TONE[task.status]}`}>
                          {t.goals.taskStatuses[task.status] ?? task.status}
                        </span>
                      </div>

                      <div
                        style={{
                          display: "flex",
                          alignItems: "center",
                          gap: 8,
                          flexWrap: "wrap",
                          fontSize: "var(--text-xs)",
                          color: "var(--text-muted)",
                        }}
                      >
                        {task.blocked_by.length > 0 && (
                          <span>
                            {t.goals.blockedByLabel}:{" "}
                            <span className="mono">{task.blocked_by.join(", ")}</span>
                          </span>
                        )}
                        {task.lock_key && (
                          <span>
                            {t.goals.lockLabel}:{" "}
                            <span className="mono">{formatDisplayLockKey(task.lock_key)}</span>
                          </span>
                        )}
                        {task.verify_cmd && (
                          <span className="mono">verify: `{task.verify_cmd}`</span>
                        )}
                      </div>

                      {task.instruction && (
                        <div
                          style={{
                            padding: "8px 10px",
                            borderRadius: 6,
                            background: "var(--bg-subtle)",
                            fontSize: "var(--text-xs)",
                            whiteSpace: "pre-wrap",
                            lineHeight: 1.5,
                          }}
                        >
                          <strong>{t.goals.instructionLabel}：</strong>
                          {task.instruction}
                        </div>
                      )}

                      {hasOutput && (
                        <div>
                          <button
                            type="button"
                            className="btn btn-sm"
                            onClick={() =>
                              setExpandedOutputs((prev) => ({
                                ...prev,
                                [task.id]: !prev[task.id],
                              }))
                            }
                          >
                            {expanded ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                            {task.verify_output ? t.goals.verifyOutputLabel : t.goals.summaryLabel}
                          </button>
                          {expanded && (
                            <pre
                              className="mono"
                              style={{
                                marginTop: 6,
                                marginBottom: 0,
                                padding: 8,
                                borderRadius: 6,
                                background: "var(--bg-subtle)",
                                fontSize: "var(--text-xs)",
                                whiteSpace: "pre-wrap",
                                maxHeight: 180,
                                overflow: "auto",
                              }}
                            >
                              {[task.summary, task.verify_output].filter(Boolean).join("\n\n")}
                            </pre>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>

              {displayedEvents.events.length > 0 && (
                <div style={{ marginTop: 4 }}>
                  <div
                    style={{
                      fontSize: "var(--text-xs)",
                      fontWeight: 600,
                      color: "var(--text-muted)",
                      marginBottom: 6,
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                    }}
                  >
                    <span>
                      {t.goals.eventsHeading} ({displayedEvents.events.length}
                      {displayedEvents.total > displayedEvents.events.length
                        ? ` / ${displayedEvents.total}`
                        : ""}
                      )
                    </span>
                  </div>
                  <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                    {displayedEvents.events.map((ev) => (
                      <div
                        key={ev.id}
                        style={{
                          fontSize: "var(--text-xs)",
                          color: "var(--text-secondary)",
                          display: "flex",
                          justifyContent: "space-between",
                          gap: 8,
                        }}
                      >
                        <span>
                          <span className="mono">[{ev.kind}]</span> {ev.detail}
                        </span>
                        <span className="mono" style={{ color: "var(--text-muted)", flexShrink: 0 }}>
                          {formatDateTime(ev.created_at, resolvedLocale)}
                        </span>
                      </div>
                    ))}
                  </div>
                  {displayedEvents.hasMore && (
                    <div style={{ marginTop: 8 }}>
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={loadingEventsGoalId === selectedDetail.goal.id}
                        onClick={() => void handleLoadMoreEvents(selectedDetail.goal.id)}
                      >
                        {loadingEventsGoalId === selectedDetail.goal.id
                          ? t.goals.loadingEventsLabel
                          : t.goals.loadMoreEventsBtn}
                      </button>
                    </div>
                  )}
                </div>
              )}
              </div>
            </>
          )}
        </section>
      </div>
    </div>
  );
};
