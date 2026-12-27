import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  Check,
  ChevronDown,
  ChevronRight,
  Crosshair,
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
import { buildGoalDag, dagStatus, resolveGoalDetail } from "../goalDag";
import { createGoalActions } from "../goalSync";
import { resolvePeerHarnessKind } from "../harnesses";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type {
  GoalControlRequest,
  GoalDetail,
  GoalEvent,
  GoalStatus,
  GoalTask,
  PeerStatusSummary,
} from "../types";
import { PeerAvatar } from "./PeerAvatar";
import { GoalDagView, type GoalDagHandle } from "./GoalDagView";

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

const TASK_STATUS_TONE: Record<ReturnType<typeof dagStatus>, string> = {
  pending: "slate",
  unknown: "slate",
  blocked: "slate",
  locked: "slate",
  paused: "slate",
  approval: "amber",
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
  const [busyGoals, setBusyGoals] = useState(() => new Set<string>());
  const [withGoalAction] = useState(() => createGoalActions(setBusyGoals));
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const [confirmApproveKey, setConfirmApproveKey] = useState<string | null>(null);
  const [confirmCancelKey, setConfirmCancelKey] = useState<string | null>(null);
  const [confirmDeleteGoalId, setConfirmDeleteGoalId] = useState<string | null>(null);
  const [attentionCollapsed, setAttentionCollapsed] = useState<boolean>(false);
  const [expandedOutputs, setExpandedOutputs] = useState<Record<string, boolean>>({});
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const graphRef = useRef<GoalDagHandle>(null);
  const taskCards = useRef(new Map<string, HTMLDivElement>());
  const [extraEventsByGoal, setExtraEventsByGoal] = useState<
    Record<string, {
      page?: { events: GoalEvent[]; total: number; hasMore: boolean };
      request?: symbol;
    }>
  >({});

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
      if (detail.goal.status === "cancelled" || detail.goal.status === "completed") {
        continue;
      }
      if (detail.goal.status === "pending_approval") {
        items.push({
          key: `goal:${detail.goal.id}:approval`,
          kind: "pending_approval",
          detail,
        });
      }
      for (const task of detail.tasks) {
        if (!task) continue;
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
        if (d.goal.status === "cancelled" || d.goal.status === "completed") {
          return false;
        }
        return (
          d.goal.status === "pending_approval" ||
          d.goal.status === "needs_attention" ||
          d.goal.status === "failed" ||
          d.tasks.some(
            (tk) =>
              tk?.status === "needs_input" ||
              tk?.status === "needs_review" ||
              tk?.status === "failed"
          )
        );
      }
      return true;
    });
  }, [goals, filter]);

  const selectedDetail = useMemo(
    () => !selectedGoalId && !filteredGoals.length
      ? null
      : resolveGoalDetail(goals, filteredGoals, selectedGoalId),
    [goals, filteredGoals, selectedGoalId]
  );

  const graph = useMemo(() => buildGoalDag(selectedDetail?.tasks ?? []), [selectedDetail?.tasks]);

  useEffect(() => {
    setSelectedTaskId(null);
    setConfirmApproveKey(null);
    setConfirmCancelKey(null);
    setConfirmDeleteGoalId(null);
  }, [selectedDetail?.goal.id]);

  useEffect(() => {
    setSelectedTaskId((current) =>
      current && graph.nodes.some((node) => node.id === current) ? current : null,
    );
    const taskIds = new Set(graph.nodes.map((node) => node.task.id));
    setExpandedOutputs((current) => {
      const next = Object.fromEntries(Object.entries(current).filter(([id]) => taskIds.has(id)));
      return Object.keys(next).length === Object.keys(current).length ? current : next;
    });
  }, [graph]);

  // The attention panel accepts answers for every goal, including unselected ones.
  useEffect(() => {
    const waiting = new Set(attentionItems.filter((item) => item.kind === "needs_input").map((item) => item.task?.id));
    setAnswerDrafts((current) => {
      const next = Object.fromEntries(Object.entries(current).filter(([id]) => waiting.has(id)));
      return Object.keys(next).length === Object.keys(current).length ? current : next;
    });
  }, [attentionItems]);

  useEffect(() => {
    const goalIds = new Set(goals.map((detail) => detail.goal.id));
    setExtraEventsByGoal((current) => {
      const next = Object.fromEntries(Object.entries(current).filter(([id]) => goalIds.has(id)));
      return Object.keys(next).length === Object.keys(current).length ? current : next;
    });
  }, [goals]);

  const loadingEvents = !!(selectedDetail && extraEventsByGoal[selectedDetail.goal.id]?.request);
  const displayedEvents = useMemo(() => {
    if (!selectedDetail) return { events: [] as GoalEvent[], hasMore: false, total: 0 };
    const cached = extraEventsByGoal[selectedDetail.goal.id]?.page;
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
    const existing = extraEventsByGoal[goalId];
    if (existing?.request) return;
    const request = Symbol();
    setExtraEventsByGoal((prev) => ({ ...prev, [goalId]: { ...prev[goalId], request } }));
    try {
      const nextOffset = existing?.page?.events.length ?? 0;
      const page = await api.listGoalEvents(goalId, { limit: 50, offset: nextOffset });
      setExtraEventsByGoal((prev) => {
        // A deleted goal or a newer request has invalidated this response.
        if (prev[goalId]?.request !== request) return prev;
        const prevEvents = prev[goalId].page?.events ?? [];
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
          [goalId]: { page: { events: combined, total: page.total, hasMore: page.has_more } },
        };
      });
    } catch (err) {
      setExtraEventsByGoal((prev) => prev[goalId]?.request === request
        ? { ...prev, [goalId]: { page: prev[goalId].page } }
        : prev);
      toast.error(err instanceof Error ? err.message : String(err));
    }
  };

  const runAction = async (
    key: string,
    goalId: string,
    req: GoalControlRequest,
    toastMessage?: string,
    toastKind: "success" | "info" = "success"
  ) => withGoalAction(goalId, async () => {
    try {
      await onControlGoal(goalId, req);
      if (!mounted.current) return;
      if (req.action === "answer" && req.task_id) {
        const id = req.task_id;
        setAnswerDrafts((prev) => prev[id]?.trim() === req.text ? { ...prev, [id]: "" } : prev);
      }
      // A late result must not redirect the user's current selection or
      // dismiss a confirmation opened on a different goal.
      setConfirmApproveKey((prev) => prev === key ? null : prev);
      setConfirmCancelKey((prev) => prev === key ? null : prev);
      if (toastMessage) {
        if (toastKind === "info") {
          toast.info(toastMessage);
        } else {
          toast.success(toastMessage);
        }
      }
    } catch (err) {
      if (mounted.current) {
        toast.error(err instanceof Error ? err.message : String(err), {
          description: goals.find((row) => row.goal.id === goalId)?.goal.title,
        });
      }
    }
  });

  const renderInlineCancelControl = (itemKey: string, goalId: string, isBusy: boolean) => (
    <div style={{ marginLeft: "auto", display: "flex", gap: 6, alignItems: "center" }}>
      {confirmCancelKey === itemKey ? (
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
                itemKey,
                goalId,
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
          onClick={() => setConfirmCancelKey(itemKey)}
        >
          <XCircle size={12} />
          {t.goals.cancelBtn}
        </button>
      )}
    </div>
  );

  return (
    <div
      className="goals-view"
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
              const isBusy = busyGoals.has(detail.goal.id);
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
                          .filter((tk) => tk?.verify_cmd)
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
                        {renderInlineCancelControl(item.key, detail.goal.id, isBusy)}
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
                              });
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
                            });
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
                      <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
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
                        {detail.goal.status !== "failed" && renderInlineCancelControl(item.key, detail.goal.id, isBusy)}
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
      <div className="goals-split">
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
          <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
            {(["all", "active", "attention"] as const).map((f) => (
              <button
                key={f}
                type="button"
                className={`btn btn-sm ${filter === f ? "btn-primary" : ""}`}
                style={{ flex: 1, justifyContent: "center" }}
                onClick={() => {
                  setFilter(f);
                  if (f !== filter && selectedGoalId) onSelectGoal("");
                }}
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
                const done = d.tasks.filter((tk) => tk?.status === "done").length;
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
          className="card goals-detail"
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
                <div style={{ minWidth: 0, flex: "1 1 190px" }}>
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
                            disabled={busyGoals.has(selectedDetail.goal.id)}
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
                            disabled={busyGoals.has(selectedDetail.goal.id)}
                            onClick={() => setConfirmApproveKey(null)}
                          >
                            {t.goals.confirmCancelNo}
                          </button>
                        </div>
                      ) : (
                        <button
                          type="button"
                          className="btn btn-primary btn-sm"
                          disabled={busyGoals.has(selectedDetail.goal.id)}
                          onClick={() => setConfirmApproveKey(`hdr:${selectedDetail.goal.id}`)}
                        >
                          <ShieldCheck size={12} />
                          {t.goals.approveGoalBtn}
                        </button>
                      )}
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={busyGoals.has(selectedDetail.goal.id)}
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
                      disabled={busyGoals.has(selectedDetail.goal.id)}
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
                      disabled={busyGoals.has(selectedDetail.goal.id)}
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
                          disabled={busyGoals.has(selectedDetail.goal.id)}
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
                          disabled={busyGoals.has(selectedDetail.goal.id)}
                          onClick={() => setConfirmCancelKey(null)}
                        >
                          {t.goals.confirmCancelNo}
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-danger btn-sm"
                        disabled={busyGoals.has(selectedDetail.goal.id)}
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
                      <div style={{ display: "flex", gap: 6, alignItems: "center", flexWrap: "wrap" }}>
                        <span style={{ fontSize: "var(--text-xs)", color: "var(--red)" }}>
                          {t.goals.confirmDeletePrompt}
                        </span>
                        <button
                          type="button"
                          className="btn btn-danger btn-sm"
                          disabled={busyGoals.has(selectedDetail.goal.id)}
                          onClick={async () => {
                            const gid = selectedDetail.goal.id;
                            await withGoalAction(gid, async () => {
                              try {
                                await onDeleteGoal(gid);
                                if (!mounted.current) return;
                                setConfirmDeleteGoalId((prev) => prev === gid ? null : prev);
                                toast.info(t.goals.deletedGoalToast);
                              } catch (err) {
                                if (mounted.current) {
                                  toast.error(err instanceof Error ? err.message : String(err), {
                                    description: selectedDetail.goal.title,
                                  });
                                }
                              }
                            });
                          }}
                        >
                          {t.goals.confirmDeleteYes}
                        </button>
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={busyGoals.has(selectedDetail.goal.id)}
                          onClick={() => setConfirmDeleteGoalId(null)}
                        >
                          {t.goals.confirmCancelNo}
                        </button>
                      </div>
                    ) : (
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={busyGoals.has(selectedDetail.goal.id)}
                        onClick={() => setConfirmDeleteGoalId(selectedDetail.goal.id)}
                      >
                        <Trash2 size={12} />
                        {t.goals.deleteBtn}
                      </button>
                    ))}
                </div>
              </div>

              <div
                key={selectedDetail.goal.id}
                className="goals-scroll"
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

              <GoalDagView
                ref={graphRef}
                goalId={selectedDetail.goal.id}
                goalTitle={selectedDetail.goal.title}
                goalStatus={selectedDetail.goal.status}
                graph={graph}
                selectedId={selectedTaskId}
                onSelect={setSelectedTaskId}
                onOpenTask={(id) => {
                  const card = taskCards.current.get(id);
                  card?.focus({ preventScroll: true });
                  card?.scrollIntoView({ block: "start" });
                }}
              />

              {/* Task Cards */}
              <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                {graph.nodes.map((node) => {
                  const { task, id } = node;
                  const status = dagStatus(node, graph.nodes, selectedDetail.goal.status);
                  const hasOutput = Boolean(task.summary || task.verify_output);
                  const expanded = Boolean(expandedOutputs[task.id]);
                  return (
                    <div
                      key={id}
                      ref={(el) => {
                        if (el) taskCards.current.set(id, el);
                        else taskCards.current.delete(id);
                      }}
                      tabIndex={-1}
                      className={`goal-task-card${selectedTaskId === id ? " selected" : ""}`}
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
                        <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0, flexWrap: "wrap" }}>
                          <PeerAvatar
                            peerId={task.assignee_peer}
                            harnessKind={resolvePeerHarnessKind(task.assignee_peer, peers)}
                            avatarUrl={peerAvatars?.[task.assignee_peer]}
                            size={22}
                          />
                          <button type="button" className="pill slate mono goal-task-locate"
                            title={t.goals.dag.locate}
                            aria-label={`${t.goals.dag.locate} · ${task.key}`}
                            onClick={() => graphRef.current?.locate(id)}>
                            <Crosshair size={12} />[{task.key}]
                          </button>
                          <span style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>
                            {task.title}
                          </span>
                          <span className="mono" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                            @{task.assignee_peer}
                          </span>
                        </div>
                        <span className={`pill ${TASK_STATUS_TONE[status]}`}>
                          {t.goals.taskStatuses[status] ?? t.goals.taskStatuses.unknown}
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
                        {task.workspace_path && (
                          <span>
                            {t.goals.taskWorkspaceLabel}:{" "}
                            <span className="mono">{formatDisplayPath(task.workspace_path)}</span>
                          </span>
                        )}
                        {task.verify_cmd && (
                          <span className="mono">verify: `{task.verify_cmd}`</span>
                        )}
                        {task.attempt > 0 && (
                          <span>{t.goals.attemptLabel}: {task.attempt}</span>
                        )}
                        {task.retry_count > 0 && (
                          <span>{t.goals.retryLabel}: {task.retry_count}</span>
                        )}
                        {task.lease_expires_at && task.status === "running" && (
                          <span>{t.goals.leaseLabel}: {formatDateTime(task.lease_expires_at, resolvedLocale)}</span>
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
                        disabled={loadingEvents}
                        onClick={() => void handleLoadMoreEvents(selectedDetail.goal.id)}
                      >
                        {loadingEvents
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
