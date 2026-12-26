import { useCallback, useRef } from "react";
import { toast } from "sonner";
import { isTauriEnv } from "../api";
import type { Navigate, NavTab } from "../contracts/desktop";
import type { FederationPairRequest, GoalAttentionPayload } from "../types";
import { fmt, type Messages } from "../i18n";
import { getScopeId } from "./scope";

const goalToastId = (goalId: string, taskId?: string | null) =>
  taskId ? `goal-attn:${goalId}:${taskId}` : `goal-attn:${goalId}`;

function truncateToastDetail(raw: string, maxLen = 120): string {
  const oneLine = raw.replace(/\s+/g, " ").trim();
  const chars = Array.from(oneLine);
  if (chars.length <= maxLen) return oneLine;
  return `${chars.slice(0, maxLen).join("")}…`;
}

function formatGoalAttentionToast(attn: GoalAttentionPayload, t: Messages): string {
  const msg = (attn.message ?? "").trim();
  if (attn.kind === "pending_approval") {
    const colonIdx = msg.indexOf(":");
    if (colonIdx !== -1) {
      const detail = msg
        .slice(colonIdx + 1)
        .replace(/^\s*•\s*/, "")
        .trim();
      if (detail) {
        return fmt(t.goals.toastPendingApprovalWithDetail, {
          detail: truncateToastDetail(detail, 100),
        });
      }
    }
    return t.goals.toastPendingApproval;
  }
  if (attn.kind === "needs_input") {
    const marker = "needs input:";
    const idx = msg.toLowerCase().indexOf(marker);
    const detail = idx !== -1 ? msg.slice(idx + marker.length) : msg;
    return fmt(t.goals.toastNeedsInput, { detail: truncateToastDetail(detail) });
  }
  if (attn.kind === "needs_review") {
    const reviewIdx = msg.search(/\b(completed;\s*awaiting|was interrupted)\b/i);
    const detail =
      reviewIdx !== -1
        ? msg.slice(reviewIdx)
        : msg.replace(/^Task\s+\[[^\]]+\]\s+(?:"[\s\S]*?"\s*)?/i, "");
    return fmt(t.goals.toastNeedsReview, { detail: truncateToastDetail(detail) });
  }
  if (attn.kind === "completed") {
    const match = /\(([^)]+)\)\.?$/.exec(msg);
    if (match?.[1]) {
      return fmt(t.goals.toastCompleted, { detail: truncateToastDetail(match[1]) });
    }
    return t.goals.toastCompletedSimple;
  }
  if (attn.kind === "failed") {
    const marker = "failed:";
    const idx = msg.toLowerCase().indexOf(marker);
    const detail = idx !== -1 ? msg.slice(idx + marker.length) : msg;
    return fmt(t.goals.toastFailed, { detail: truncateToastDetail(detail) });
  }
  return truncateToastDetail(msg);
}

export function useNotifications(
  t: Messages, navigate: Navigate, activeTab: NavTab, selectedGoalId: string
) {
  const scopeId = getScopeId();
  const activeGoalToastsRef = useRef<Map<string, Set<string>>>(new Map());
  const dismissGoalToasts = useCallback((goalId: string) => {
    toast.dismiss(goalToastId(goalId));
    const ids = activeGoalToastsRef.current.get(goalId);
    if (ids) {
      for (const tid of ids) {
        toast.dismiss(tid);
      }
      activeGoalToastsRef.current.delete(goalId);
    }
  }, []);
  function notifyGoal(attn: GoalAttentionPayload) {
    const isActionable =
      attn.kind === "pending_approval" ||
      attn.kind === "needs_input" ||
      attn.kind === "needs_review";
    const title = `${attn.goal_title}${attn.task_title ? ` · ${attn.task_title}` : ""}`;
    const description = formatGoalAttentionToast(attn, t);
    const viewingSameGoal =
      activeTab === "goals" &&
      selectedGoalId === attn.goal_id &&
      !document.hidden &&
      document.hasFocus();
    if (viewingSameGoal) {
      dismissGoalToasts(attn.goal_id);
    } else {
      const toastId = goalToastId(attn.goal_id, attn.task_id);
      let setForGoal = activeGoalToastsRef.current.get(attn.goal_id);
      if (!setForGoal) {
        setForGoal = new Set();
        activeGoalToastsRef.current.set(attn.goal_id, setForGoal);
      }
      setForGoal.add(toastId);
      const toastFn =
        attn.kind === "failed"
          ? toast.error
          : attn.kind === "completed"
            ? toast.success
            : isActionable
              ? toast.warning
              : toast.info;
      toastFn(title, {
        id: toastId,
        description,
        duration: isActionable ? 8000 : 4500,
        action: {
          label: t.goals.toastAction,
          onClick: () => {
            dismissGoalToasts(attn.goal_id);
            navigate({ tab: "goals", goalId: attn.goal_id, taskId: attn.task_id ?? undefined });
          },
        },
      });
    }
    if (
      isActionable &&
      isTauriEnv() &&
      (document.hidden || !document.hasFocus())
    ) {
      void import("@tauri-apps/plugin-notification")
        .then(async (notif) => {
          let granted = await notif.isPermissionGranted();
          if (!granted) {
            granted = (await notif.requestPermission()) === "granted";
          }
          if (granted && scopeId === getScopeId()) {
            notif.sendNotification({
              title: `Flock · ${title}`,
              body: description,
            });
          }
        })
        .catch(() => {});
    }
  }

  function notifyPair(req: FederationPairRequest) {
    toast.info(
      fmt(t.federation.pairToastTitle, { name: req.from_name }),
      {
        description: fmt(t.federation.pairToastDesc, {
          code: req.verification_code,
          ip: req.from_ip || req.from_url,
        }),
        duration: 15000,
        action: {
          label: t.federation.viewFederationBtn,
          onClick: () => navigate({ tab: "federation", section: "computers" }),
        },
      }
    );
  }

  return { notifyGoal, notifyPair, dismissGoalToasts };
}
