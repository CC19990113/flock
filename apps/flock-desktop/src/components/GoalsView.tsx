import React, { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  BookOpen,
  Check,
  ChevronDown,
  ChevronRight,
  Crosshair,
  ExternalLink,
  PanelRightOpen,
  Pause,
  Play,
  Plus,
  RotateCcw,
  Search,
  ShieldCheck,
  Sparkles,
  Target,
  Trash2,
  X,
  XCircle,
} from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../api";
import { WorkflowPicker } from "../features/workflows/WorkflowPicker";
import { assertDependencies } from "../features/workflows/model";
import { workflowMessage } from "../features/workflows/messages";
import { buildGoalDag, dagStatus, resolveGoalDetail, type DagStatus } from "../goalDag";
import { createGoalActions, validGoalDetail } from "../goalSync";
import { resolvePeerHarnessKind } from "../harnesses";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { cn } from "../lib/utils";
import { usePreferences } from "../PreferencesContext";
import type {
  CreateGoalRequest,
  GoalCallbackMode,
  GoalControlRequest,
  GoalDetail,
  GoalEvent,
  GoalStatus,
  GoalTask,
  GoalTaskInput,
  PeerStatusSummary,
} from "../types";
import { PeerAvatar } from "./PeerAvatar";
import { Badge } from "./ui/badge";
import { Button } from "./ui/button";
import {
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogRoot,
  DialogTitle,
} from "./ui/Dialog";
import { Input } from "./ui/input";
import { guardButtonActivation, ignoreKey, listIndex } from "./ui/keyboard";
import { Textarea } from "./ui/textarea";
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
  return raw
    .replace(/workspace:\\\\\?\\UNC\\/g, "workspace:\\\\")
    .replace(/workspace:\\\\\?\\([A-Za-z]:)/g, "workspace:$1");
}

function goalDagDocsUrl(locale: string): string {
  return locale.startsWith("zh")
    ? "https://cc19990113.github.io/flock/docs/tools/goal-dag/"
    : "https://cc19990113.github.io/flock/docs/en/tools/goal-dag/";
}

function getLocalCopy(zh: boolean) {
  return zh
    ? {
        goalsHeading: "长期目标",
        searchPlaceholder: "搜索目标、任务、节点或模型…",
        clearSearch: "清除搜索",
        noSearchMatches: "没有匹配当前搜索条件的目标。",
        newGoalBtn: "新建目标",
        createTitle: "创建长期目标",
        createSubtitle: "定义目标与 DAG 子任务依赖，可选为单个任务指定模型覆写。",
        titleLabel: "标题",
        titlePlaceholder: "例如：完成 Desktop UI 重构并验收",
        descLabel: "目标说明",
        descPlaceholder: "描述目标背景、约束和预期产出",
        acceptanceLabel: "验收标准（可选）",
        acceptancePlaceholder: "例如：tsc 0 错，相关 Vitest 全部通过",
        workspaceLabel: "工作区路径",
        workspacePlaceholder: "/path/to/repo",
        callbackModeLabel: "回调模式",
        callbackNotify: "通知（notify）",
        callbackInject: "注入房间（inject）",
        fromPeerLabel: "发起方（可选）",
        tasksHeading: "DAG 子任务",
        addTaskBtn: "添加任务",
        removeTaskBtn: "移除任务",
        taskKeyLabel: "标识 Key",
        taskTitleLabel: "任务标题",
        taskAssigneeLabel: "负责人 Peer",
        taskModelLabel: "模型（可选）",
        taskModelPlaceholder: "默认模型，可填如 gpt-5",
        taskBlockedByLabel: "依赖 Key（逗号分隔）",
        taskLockKeyLabel: "锁标识（可选）",
        taskVerifyLabel: "验证命令（可选）",
        taskWorkspaceLabel: "子工作区（可选）",
        taskInstructionLabel: "执行指令",
        createSubmit: "创建目标",
        creating: "创建中…",
        cancel: "取消",
        validationTitle: "请填写目标标题",
        validationWorkspace: "请填写工作区路径",
        validationTasks: "至少需要一个有效子任务（含 Key、标题和负责人）",
        validationDuplicateKey: "子任务 Key 重复：",
        createdToast: "已创建目标",
        detailsBtn: "详情",
        drawerTitle: "任务详情",
        modelLabel: "模型",
        modelDefault: "默认模型",
        locateInDag: "在 DAG 中定位",
        noInstruction: "暂无详细执行指令。",
        noOutput: "暂无输出或验证结果。",
        humanGate: "仅限人类审批",
        humanGateTitle: "approve / skip_verify 仅限人类执行",
        verifyCmdLabel: "验证命令",
        dagDocsShort: "DAG 文档",
        goalDagDocs: "Goal DAG 文档",
        dagDocsTitle: "查看 Goal DAG 多端任务编排文档",
        requestFailed: "目标请求失败",
        drawerClose: "关闭",
        createFailed: "创建目标失败",
      }
    : {
        goalsHeading: "Goals",
        searchPlaceholder: "Search goals, tasks, peers, or models…",
        clearSearch: "Clear search",
        noSearchMatches: "No goals match your search.",
        newGoalBtn: "New Goal",
        createTitle: "Create Long-term Goal",
        createSubtitle:
          "Define the objective and DAG tasks. Optionally override the model per task.",
        titleLabel: "Title",
        titlePlaceholder: "e.g. Finish Desktop UI migration",
        descLabel: "Objective",
        descPlaceholder: "Describe background, constraints, and expected outcome",
        acceptanceLabel: "Acceptance criteria (optional)",
        acceptancePlaceholder: "e.g. tsc clean and all Vitest checks pass",
        workspaceLabel: "Workspace path",
        workspacePlaceholder: "/path/to/repo",
        callbackModeLabel: "Callback mode",
        callbackNotify: "Notify",
        callbackInject: "Inject into room",
        fromPeerLabel: "Origin peer (optional)",
        tasksHeading: "DAG Tasks",
        addTaskBtn: "Add task",
        removeTaskBtn: "Remove task",
        taskKeyLabel: "Key",
        taskTitleLabel: "Task title",
        taskAssigneeLabel: "Assignee peer",
        taskModelLabel: "Model (optional)",
        taskModelPlaceholder: "Default model, e.g. gpt-5",
        taskBlockedByLabel: "Blocked by (comma-separated keys)",
        taskLockKeyLabel: "Lock key (optional)",
        taskVerifyLabel: "Verify command (optional)",
        taskWorkspaceLabel: "Task workspace (optional)",
        taskInstructionLabel: "Instruction",
        createSubmit: "Create goal",
        creating: "Creating…",
        cancel: "Cancel",
        validationTitle: "Goal title is required",
        validationWorkspace: "Workspace path is required",
        validationTasks: "At least one task with key, title, and assignee is required",
        validationDuplicateKey: "Duplicate task key: ",
        createdToast: "Goal created",
        detailsBtn: "Details",
        drawerTitle: "Task details",
        modelLabel: "Model",
        modelDefault: "Default model",
        locateInDag: "Locate in DAG",
        noInstruction: "No detailed instruction provided.",
        noOutput: "No summary or verification output yet.",
        humanGate: "Human gate",
        humanGateTitle: "approve / skip_verify are human-only gates",
        verifyCmdLabel: "Verify",
        dagDocsShort: "DAG Docs",
        goalDagDocs: "Goal DAG Docs",
        dagDocsTitle: "Open Goal DAG orchestration docs",
        requestFailed: "Goal request failed",
        drawerClose: "Close",
        createFailed: "Failed to create goal",
      };
}

export interface GoalsViewProps {
  goals: GoalDetail[];
  selectedGoalId: string;
  requestedTaskId?: string;
  newGoalWorkspace?: string;
  onSelectGoal: (goalId: string) => void;
  onControlGoal: (goalId: string, req: GoalControlRequest) => Promise<void>;
  onDeleteGoal: (goalId: string) => Promise<void>;
  onOpenRoom: (roomId: string) => void;
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  onCreateGoal?: (req: CreateGoalRequest) => Promise<void>;
}

const GOAL_BADGE_VARIANT: Record<GoalStatus, "warning" | "default" | "secondary" | "success" | "destructive"> = {
  pending_approval: "warning",
  active: "default",
  paused: "secondary",
  needs_attention: "warning",
  completed: "success",
  failed: "destructive",
  cancelled: "secondary",
};

const TASK_BADGE_VARIANT: Record<DagStatus, "warning" | "default" | "secondary" | "success" | "destructive"> = {
  pending: "secondary",
  unknown: "secondary",
  blocked: "secondary",
  locked: "secondary",
  paused: "secondary",
  approval: "warning",
  running: "default",
  needs_input: "warning",
  needs_review: "secondary",
  done: "success",
  failed: "destructive",
  cancelled: "secondary",
};

function taskAccentClass(status: DagStatus): string {
  switch (status) {
    case "needs_review":
      return "border-l-[3px] border-l-violet-500 bg-violet-500/[0.06]";
    case "approval":
    case "needs_input":
      return "border-l-[3px] border-l-amber-500 bg-amber-500/[0.06]";
    case "failed":
      return "border-l-[3px] border-l-destructive bg-destructive/[0.05]";
    case "running":
      return "border-l-[3px] border-l-primary bg-primary/[0.05]";
    case "done":
      return "border-l-[3px] border-l-emerald-500/80";
    default:
      return "border-l-[3px] border-l-transparent";
  }
}

function GoalConfirmation({
  action,
  open,
  busy,
  onOpenChange,
  onConfirm,
}: {
  action: "approve" | "cancel" | "delete";
  open: boolean;
  busy: boolean;
  onOpenChange: (open: boolean) => void;
  onConfirm: () => void;
}) {
  const {
    t: { goals },
  } = usePreferences();
  const trigger = useRef<HTMLButtonElement>(null);
  const wasOpen = useRef(false);
  const approve = action === "approve";
  const [label, prompt, yes] = approve
    ? [goals.approveGoalBtn, goals.confirmApprovePrompt, goals.confirmApproveYes]
    : action === "delete"
      ? [goals.deleteBtn, goals.confirmDeletePrompt, goals.confirmDeleteYes]
      : [goals.cancelBtn, goals.confirmCancelPrompt, goals.confirmCancelYes];
  const Icon = approve ? ShieldCheck : action === "delete" ? Trash2 : XCircle;

  useLayoutEffect(() => {
    if (wasOpen.current && !open && !busy && document.activeElement === document.body) {
      trigger.current?.focus();
    }
    wasOpen.current = open;
  }, [open, busy]);

  return (
    <>
      <Button
        ref={trigger}
        variant={approve ? "default" : action === "cancel" ? "destructive" : "secondary"}
        size="sm"
        disabled={busy}
        className={cn(
          "h-7 gap-1.5 rounded-lg px-2.5 text-xs",
          open && "hidden"
        )}
        onClick={() => onOpenChange(true)}
      >
        <Icon className="size-3.5" aria-hidden="true" />
        <span>{label}</span>
      </Button>
      {open && (
        <div
          role="group"
          aria-label={prompt}
          aria-busy={busy}
          className="flex flex-wrap items-center gap-1.5"
          onKeyDown={(event) => {
            if (event.key !== "Escape" || ignoreKey(event) || event.repeat || busy) return;
            event.preventDefault();
            event.stopPropagation();
            onOpenChange(false);
          }}
        >
          <span
            className={cn(
              "text-xs",
              approve
                ? "font-semibold text-amber-700 dark:text-amber-300"
                : "text-destructive"
            )}
          >
            {prompt}
          </span>
          <Button
            variant={approve ? "default" : "destructive"}
            size="sm"
            disabled={busy}
            className="h-7 gap-1 rounded-lg px-2.5 text-xs"
            onClick={onConfirm}
          >
            {approve && <ShieldCheck className="size-3" aria-hidden="true" />}
            <span>{yes}</span>
          </Button>
          <Button
            variant="secondary"
            size="sm"
            disabled={busy}
            autoFocus
            className="h-7 rounded-lg px-2.5 text-xs"
            onClick={() => onOpenChange(false)}
          >
            {goals.confirmCancelNo}
          </Button>
        </div>
      )}
    </>
  );
}

function LoopDetails({ task, zh }: { task: GoalTask; zh: boolean }) {
  const run = task.loop;
  if (!run) return null;
  const limit = run.max_rounds + (run.extra_rounds ?? 0);
  const rotation = run.rotation.map((slot) =>
    [slot.peer, slot.role, slot.model].filter(Boolean).join(" · ")
  ).join(" → ");
  return (
    <div className="my-1 grid gap-1 break-words text-xs">
      <strong>
        Loop · {run.completed_rounds}/{limit} {zh ? "轮已完成" : "rounds completed"} · {run.max_duration_secs + (run.extra_seconds ?? 0)}s
        {" · "}{run.stop_reason || (task.status === "running" ? run.phase : task.status)}
      </strong>
      <span>{rotation || task.assignee_peer} · {run.fresh_session ? (zh ? "新会话" : "New session") : (zh ? "沿用会话" : "Reuse session")}</span>
      <span>{zh ? "停滞上限" : "Stagnant cycles"} {run.stagnant_cycles}/{run.max_stagnant_rounds} · {zh ? "交接字数" : "Handoff limit"} {run.max_handoff_chars}</span>
      {run.stop_file && <code>stop_file = {run.stop_file}</code>}
      {run.deadline && task.status === "running" && <span>{zh ? "截止时间" : "Deadline"} {new Date(run.deadline).toLocaleString()}</span>}
      {(run.handoff || run.trajectory.length > 0) && (
        <details>
          <summary className="cursor-pointer">{zh ? "轮次记录与最新交接" : "History and latest handoff"}</summary>
          <pre className="max-h-48 overflow-auto whitespace-pre-wrap">{run.trajectory.join("\n")}{"\n"}{run.handoff}</pre>
        </details>
      )}
    </div>
  );
}

interface DraftTask {
  loop?: GoalTaskInput["loop"];
  rotation?: string;
  id: string;
  key: string;
  title: string;
  assignee_peer: string;
  model: string;
  blocked_by: string;
  lock_key: string;
  verify_cmd: string;
  workspace_path: string;
  instruction: string;
}

function makeDraftTask(index: number, defaultPeer: string): DraftTask {
  return {
    id: `draft-${Date.now()}-${index}`,
    key: `T${index}`,
    title: "",
    assignee_peer: defaultPeer,
    model: "",
    blocked_by: "",
    lock_key: "",
    verify_cmd: "",
    workspace_path: "",
    instruction: "",
  };
}

export const GoalsView: React.FC<GoalsViewProps> = ({
  goals: suppliedGoals,
  selectedGoalId,
  requestedTaskId,
  newGoalWorkspace,
  onSelectGoal,
  onControlGoal,
  onDeleteGoal,
  onOpenRoom,
  peers,
  peerAvatars,
  onCreateGoal,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const zh = resolvedLocale.startsWith("zh");
  const copy = useMemo(() => getLocalCopy(zh), [zh]);
  const goals = useMemo(() => suppliedGoals.filter(validGoalDetail), [suppliedGoals]);
  const id = useId();
  const lastFocus = useRef<HTMLElement | null>(null);
  const list = useRef<HTMLElement>(null);
  const showError = (error: unknown, description?: string) => {
    const message =
      error instanceof Error ? error.message : typeof error === "string" ? error : "";
    toast.error(message || copy.requestFailed, { description });
  };

  const [filter, setFilter] = useState<"all" | "active" | "attention">("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [answerDrafts, setAnswerDrafts] = useState<Record<string, string>>({});
  const [busyGoals, setBusyGoals] = useState(() => new Set<string>());
  const [withGoalAction] = useState(() => createGoalActions(setBusyGoals));
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const [prompt, setPrompt] = useState<{
    action: "approve" | "cancel" | "delete";
    key: string;
  } | null>(null);
  const [attentionCollapsed, setAttentionCollapsed] = useState<boolean>(false);
  const [expandedOutputs, setExpandedOutputs] = useState<Record<string, boolean>>({});
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [drawerTaskId, setDrawerTaskId] = useState<string | null>(null);
  const [createOpen, setCreateOpen] = useState(false);
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [draftTitle, setDraftTitle] = useState("");
  const [draftDesc, setDraftDesc] = useState("");
  const [draftAcceptance, setDraftAcceptance] = useState("");
  const [usesWorkflow, setUsesWorkflow] = useState(false);
  const [draftWorkspace, setDraftWorkspace] = useState("");
  const [draftCallback, setDraftCallback] = useState<GoalCallbackMode>("notify");
  const [draftOriginPeer, setDraftOriginPeer] = useState("human");
  const [draftTasks, setDraftTasks] = useState<DraftTask[]>(() => [
    makeDraftTask(1, peers[0]?.id ?? ""),
  ]);

  const graphRef = useRef<GoalDagHandle>(null);
  const taskCards = useRef(new Map<string, HTMLDivElement>());
  const [extraEventsByGoal, setExtraEventsByGoal] = useState<
    Record<
      string,
      {
        page?: { events: GoalEvent[]; total: number; hasMore: boolean };
        request?: symbol;
      }
    >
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
            key: JSON.stringify([
              detail.goal.id,
              task.id,
              task.status,
              task.attempt,
              task.retry_count,
              task.question,
            ]),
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
    const needle = searchQuery.trim().toLowerCase();
    return goals.filter((d) => {
      if (filter === "active") {
        if (d.goal.status !== "active" && d.goal.status !== "pending_approval") {
          return false;
        }
      } else if (filter === "attention") {
        if (d.goal.status === "cancelled" || d.goal.status === "completed") {
          return false;
        }
        const needsAttention =
          d.goal.status === "pending_approval" ||
          d.goal.status === "needs_attention" ||
          d.goal.status === "failed" ||
          d.tasks.some(
            (tk) =>
              tk?.status === "needs_input" ||
              tk?.status === "needs_review" ||
              tk?.status === "failed"
          );
        if (!needsAttention) return false;
      }
      if (!needle) return true;
      const inGoal = [
        d.goal.title,
        d.goal.description,
        d.goal.origin_peer,
        d.goal.workspace_path,
      ].some((field) => field?.toLowerCase().includes(needle));
      if (inGoal) return true;
      return d.tasks.some((tk) =>
        [tk?.key, tk?.title, tk?.assignee_peer, tk?.model].some((field) =>
          field?.toLowerCase().includes(needle)
        )
      );
    });
  }, [goals, filter, searchQuery]);

  const selectedDetail = useMemo(
    () =>
      !selectedGoalId && !filteredGoals.length
        ? null
        : resolveGoalDetail(goals, filteredGoals, selectedGoalId),
    [goals, filteredGoals, selectedGoalId]
  );

  const goalTabStop =
    filteredGoals.find((detail) => detail === selectedDetail) ?? filteredGoals[0];
  const graph = useMemo(
    () => buildGoalDag(selectedDetail?.tasks ?? []),
    [selectedDetail?.tasks]
  );

  useEffect(() => {
    setSelectedTaskId(null);
    setDrawerTaskId(null);
    setPrompt(null);
  }, [selectedDetail?.goal.id]);

  // Consume the navigation once so closing a drawer or switching settings sections
  // cannot reopen it on the next snapshot. A missing target must never open a fallback task.
  useEffect(() => {
    if (newGoalWorkspace) {
      setDraftWorkspace(newGoalWorkspace);
      setCreateOpen(true);
    } else if (requestedTaskId) {
      const node = selectedDetail?.goal.id === selectedGoalId
        ? graph.nodes.find(item => item.task.id === requestedTaskId) : undefined;
      if (node) {
        setSelectedTaskId(node.id);
        setDrawerTaskId(node.id);
      }
    } else return;
    onSelectGoal(selectedGoalId);
  }, [newGoalWorkspace, requestedTaskId, selectedDetail?.goal.id, selectedGoalId, graph, onSelectGoal]);

  useEffect(() => {
    setSelectedTaskId((current) =>
      current && graph.nodes.some((node) => node.id === current) ? current : null
    );
    setDrawerTaskId((current) =>
      current && graph.nodes.some((node) => node.id === current) ? current : null
    );
    const taskIds = new Set(graph.nodes.map((node) => node.task.id));
    setExpandedOutputs((current) => {
      const next = Object.fromEntries(
        Object.entries(current).filter(([taskId]) => taskIds.has(taskId))
      );
      return Object.keys(next).length === Object.keys(current).length ? current : next;
    });
  }, [graph]);

  // The attention panel accepts answers for every goal, including unselected ones.
  useEffect(() => {
    const waiting = new Set(
      attentionItems.filter((item) => item.kind === "needs_input" || item.task?.loop).map((item) => item.key)
    );
    setAnswerDrafts((current) => {
      const next = Object.fromEntries(
        Object.entries(current).filter(([k]) => waiting.has(k))
      );
      return Object.keys(next).length === Object.keys(current).length ? current : next;
    });
  }, [attentionItems]);

  useEffect(() => {
    const goalIds = new Set(goals.map((detail) => detail.goal.id));
    setExtraEventsByGoal((current) => {
      const next = Object.fromEntries(
        Object.entries(current).filter(([gid]) => goalIds.has(gid))
      );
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
    setExtraEventsByGoal((prev) => ({
      ...prev,
      [goalId]: { ...prev[goalId], request },
    }));
    try {
      const nextOffset = existing?.page?.events.length ?? 0;
      const page = await api.listGoalEvents(goalId, { limit: 50, offset: nextOffset });
      setExtraEventsByGoal((prev) => {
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
          [goalId]: {
            page: { events: combined, total: page.total, hasMore: page.has_more },
          },
        };
      });
    } catch (err) {
      setExtraEventsByGoal((prev) =>
        prev[goalId]?.request === request
          ? { ...prev, [goalId]: { page: prev[goalId].page } }
          : prev
      );
      showError(err);
    }
  };

  const runAction = async (
    key: string,
    goalId: string,
    req: GoalControlRequest,
    toastMessage?: string,
    toastKind: "success" | "info" = "success"
  ) =>
    withGoalAction(goalId, async () => {
      try {
        await onControlGoal(goalId, req);
        if (!mounted.current) return;
        if (req.action === "answer" && req.task_id) {
          setAnswerDrafts((prev) =>
            prev[key]?.trim() === req.text ? { ...prev, [key]: "" } : prev
          );
        }
        setPrompt((prev) => (prev?.key === key ? null : prev));
        if (toastMessage) {
          if (toastKind === "info") toast.info(toastMessage);
          else toast.success(toastMessage);
        }
      } catch (err) {
        if (mounted.current) {
          showError(err, goals.find((row) => row.goal.id === goalId)?.goal.title);
        }
      }
    });

  function confirmation(action: "approve" | "cancel", key: string, goalId: string) {
    const approve = action === "approve";
    return (
      <GoalConfirmation
        key={key}
        action={action}
        busy={busyGoals.has(goalId)}
        open={prompt?.action === action && prompt.key === key}
        onOpenChange={(open) => setPrompt(open ? { action, key } : null)}
        onConfirm={() =>
          void runAction(
            key,
            goalId,
            { action },
            approve ? t.goals.approvedGoalToast : t.goals.cancelledGoalToast,
            approve ? "success" : "info"
          )
        }
      />
    );
  }

  function retryGuidance(task: GoalTask, key: string) {
    if (!task.loop) return null;
    return (
      <label className="grid w-full gap-1 text-xs">
        <span>{zh ? "重试后清空停滞记录，追加" : "Retry resets stagnation and adds"} {task.loop.max_rounds} {zh ? "轮" : "rounds"} + {task.loop.max_duration_secs}s</span>
        <Textarea
          value={answerDrafts[key] || ""}
          onChange={(e) => setAnswerDrafts((prev) => ({ ...prev, [key]: e.target.value }))}
          placeholder={zh ? "补充指令（可选）" : "Additional instructions (optional)"}
          className="min-h-14 text-xs"
        />
      </label>
    );
  }

  function changeLoop(row: DraftTask, values: Partial<GoalTaskInput["loop"]>) {
    setDraftTasks((prev) => prev.map((item) => item.id === row.id
      ? { ...item, loop: { enabled: true, ...item.loop, ...values } } : item));
  }

  function resetCreateDialog() {
    setUsesWorkflow(false);
    setDraftTitle("");
    setDraftDesc("");
    setDraftAcceptance("");
    setDraftWorkspace(selectedDetail?.goal.workspace_path ?? "");
    setDraftCallback("notify");
    setDraftOriginPeer("human");
    setDraftTasks([makeDraftTask(1, peers[0]?.id ?? "")]);
    setCreateError(null);
  }

  function openCreateDialog() {
    resetCreateDialog();
    setCreateOpen(true);
  }

  async function handleSubmitCreate(event: React.FormEvent) {
    event.preventDefault();
    if (creating) return;
    const title = draftTitle.trim();
    const workspacePath = draftWorkspace.trim();
    if (!title) {
      setCreateError(copy.validationTitle);
      return;
    }
    if (!workspacePath) {
      setCreateError(copy.validationWorkspace);
      return;
    }
    const prepared: GoalTaskInput[] = [];
    const seenKeys = new Set<string>();
    for (const row of draftTasks) {
      const key = row.key.trim();
      const taskTitle = row.title.trim();
      const assignee = row.assignee_peer.trim();
      if (!key || !taskTitle || !assignee) continue;
      if (seenKeys.has(key)) {
        setCreateError(`${copy.validationDuplicateKey}${key}`);
        return;
      }
      seenKeys.add(key);
      const blocked = row.blocked_by
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
      const taskInput: GoalTaskInput = {
        key,
        title: taskTitle,
        instruction: row.instruction.trim() || taskTitle,
        assignee_peer: assignee,
        ...(blocked.length > 0 ? { blocked_by: blocked } : {}),
        ...(row.lock_key.trim() ? { lock_key: row.lock_key.trim() } : {}),
        ...(row.verify_cmd.trim() ? { verify_cmd: row.verify_cmd.trim() } : {}),
        ...(row.workspace_path.trim() ? { workspace_path: row.workspace_path.trim() } : {}),
        ...(row.model.trim() ? { model: row.model.trim() } : {}),
      };
      if (row.loop?.enabled) {
        const rotation = (row.rotation || "").split("\n").filter((line) => line.trim()).map((line) => {
          const [peer, role, model, ...extra] = line.split("|").map((s) => s.trim());
          return { peer: extra.length ? "" : peer, role, model: model || undefined };
        });
        if (rotation.some((slot) => !slot.peer)) {
          setCreateError(zh ? "轮转格式为 peer | 角色 | 模型，每行一个" : "Use peer | role | model, one per line");
          return;
        }
        taskInput.loop = { ...row.loop, rotation };
      }
      prepared.push(taskInput);
    }
    if (!prepared.length) {
      setCreateError(copy.validationTasks);
      return;
    }

    if (usesWorkflow) {
      if (prepared.length !== draftTasks.length) {
        setCreateError(zh ? "请为每个步骤填写标识、标题和负责人" : "Each step needs a key, title and assignee.");
        return;
      }
      try {
        assertDependencies(prepared);
      } catch (error) {
        setCreateError(workflowMessage(error, zh));
        return;
      }
    }

    const req: CreateGoalRequest = {
      title,
      description: draftDesc.trim() || title,
      ...(draftAcceptance.trim() ? { acceptance: draftAcceptance.trim() } : {}),
      workspace_path: workspacePath,
      callback_mode: draftCallback,
      ...(draftOriginPeer.trim() ? { from_peer: draftOriginPeer.trim() } : {}),
      tasks: prepared,
    };

    setCreateError(null);
    setCreating(true);
    try {
      if (onCreateGoal) {
        await onCreateGoal(req);
      } else {
        const created = await api.createGoal(req);
        if (mounted.current && created?.goal?.id) {
          onSelectGoal(created.goal.id);
        }
      }
      if (!mounted.current) return;
      toast.success(copy.createdToast, { description: title });
      setCreateOpen(false);
    } catch (err) {
      if (mounted.current) {
        const msg =
          err instanceof Error ? err.message : typeof err === "string" ? err : copy.createFailed;
        setCreateError(msg);
      }
    } finally {
      if (mounted.current) setCreating(false);
    }
  }

  const drawerNode = useMemo(
    () => (drawerTaskId ? graph.nodes.find((node) => node.id === drawerTaskId) ?? null : null),
    [drawerTaskId, graph.nodes]
  );

  // A live update can remove a focused prompt, graph or the entire selected goal.
  useLayoutEffect(() => {
    if (
      lastFocus.current &&
      !lastFocus.current.isConnected &&
      document.activeElement === document.body
    ) {
      const aside = list.current;
      (
        aside?.querySelector<HTMLElement>('[aria-current="true"]') ??
        aside?.querySelector<HTMLElement>('[aria-pressed="true"]')
      )?.focus();
    }
  });

  const peerListId = `${id}-peers`;

  return (
    <div
      className="goals-view @container flex h-full flex-col gap-3.5 overflow-hidden p-4 [overflow-wrap:anywhere]"
      onKeyDownCapture={guardButtonActivation}
      onFocusCapture={(event) => {
        lastFocus.current = event.target as HTMLElement;
      }}
    >
      {/* Top Attention Section (Quiet by default: hidden when empty, collapsible with sticky header) */}
      {attentionItems.length > 0 && (
        <section
          className={cn(
            "card shrink-0 rounded-xl border border-amber-500/35 bg-amber-500/[0.08] p-0 shadow-xs dark:bg-amber-400/[0.09]",
            attentionCollapsed ? "overflow-hidden" : "max-h-[min(36vh,320px)] overflow-y-auto"
          )}
        >
          <div
            className={cn(
              "sticky top-0 z-10 flex items-center justify-between gap-2 bg-amber-500/[0.12] px-3 py-2.5 backdrop-blur-sm dark:bg-[#2a2213]/90",
              !attentionCollapsed && "border-b border-amber-500/20"
            )}
          >
            <div className="flex items-center gap-2 text-xs font-semibold text-amber-900 dark:text-amber-200">
              <AlertCircle className="size-4 shrink-0" aria-hidden="true" />
              <span>
                {t.goals.attentionHeading} ({attentionItems.length})
              </span>
            </div>
            <Button
              variant="ghost"
              size="sm"
              className="h-7 gap-1 rounded-lg px-2 text-xs text-amber-900 hover:bg-amber-500/15 dark:text-amber-200"
              aria-expanded={!attentionCollapsed}
              aria-controls={attentionCollapsed ? undefined : id + "-attention"}
              onClick={() => setAttentionCollapsed((v) => !v)}
            >
              {attentionCollapsed ? (
                <ChevronRight className="size-3.5" aria-hidden="true" />
              ) : (
                <ChevronDown className="size-3.5" aria-hidden="true" />
              )}
              <span>
                {attentionCollapsed
                  ? t.goals.expandAttentionBtn
                  : t.goals.collapseAttentionBtn}
              </span>
            </Button>
          </div>

          {!attentionCollapsed && (
            <div id={id + "-attention"} className="flex flex-col gap-2 p-3">
              {attentionItems.map((item) => {
                const { detail, task, kind } = item;
                const isBusy = busyGoals.has(detail.goal.id);
                return (
                  <div
                    key={item.key}
                    className="card flex flex-col gap-2 rounded-xl border-0 bg-card p-3 shadow-xs"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex flex-wrap items-center gap-2">
                        <Badge
                          variant={
                            kind === "failed"
                              ? "destructive"
                              : kind === "needs_review"
                                ? "secondary"
                                : "warning"
                          }
                          className={cn(
                            kind === "needs_review" &&
                              "bg-violet-500/15 text-violet-700 dark:text-violet-300"
                          )}
                        >
                          {kind === "pending_approval"
                            ? t.goals.statuses.pending_approval
                            : t.goals.taskStatuses[kind]}
                        </Badge>
                        {(kind === "pending_approval" || kind === "needs_review") && (
                          <Badge variant="outline" title={copy.humanGateTitle} className="gap-1">
                            <ShieldCheck className="size-3" aria-hidden="true" />
                            <span>{copy.humanGate}</span>
                          </Badge>
                        )}
                        <button
                          type="button"
                          className="cursor-pointer border-0 bg-transparent p-0 text-left text-sm font-semibold text-foreground hover:text-primary focus-visible:outline-none focus-visible:underline"
                          onClick={() => onSelectGoal(detail.goal.id)}
                        >
                          {detail.goal.title}
                          {task ? ` · [${task.key}] ${task.title}` : ""}
                        </button>
                      </div>
                      <Button
                        variant="secondary"
                        size="sm"
                        className="h-7 gap-1 rounded-lg px-2.5 text-xs"
                        onClick={() => onOpenRoom(detail.goal.room_id)}
                      >
                        <ExternalLink className="size-3" aria-hidden="true" />
                        <span>{t.goals.openRoomBtn}</span>
                      </Button>
                    </div>

                    {kind === "pending_approval" && (
                      <>
                        <div className="text-xs text-muted-foreground">
                          {t.goals.verifyHeading} (
                          {formatDisplayPath(
                            detail.goal.workspace_path || detail.goal.canonical_workspace
                          )}
                          ):
                        </div>
                        <div className="flex flex-col gap-1">
                          {detail.tasks
                            .filter((tk) => tk?.verify_cmd || tk?.loop)
                            .map((tk) => (
                              <div
                                key={tk.id}
                                className="rounded-md bg-secondary/75 px-2.5 py-1 font-mono text-xs text-foreground"
                              >
                                [{tk.key}] {tk.verify_cmd || (zh ? "无验收命令" : "No verification command")}
                                <LoopDetails task={tk} zh={zh} />
                              </div>
                            ))}
                        </div>
                        <div className="flex flex-wrap items-center gap-2">
                          {confirmation("approve", item.key, detail.goal.id)}
                          <Button
                            variant="secondary"
                            size="sm"
                            disabled={isBusy}
                            className="h-7 gap-1 rounded-lg px-2.5 text-xs"
                            onClick={() =>
                              void runAction(
                                item.key,
                                detail.goal.id,
                                { action: "skip_verify" },
                                t.goals.skippedVerifyToast
                              )
                            }
                          >
                            <Play className="size-3" aria-hidden="true" />
                            <span>{t.goals.skipVerifyBtn}</span>
                          </Button>
                          <div className="ml-auto">
                            {confirmation("cancel", item.key, detail.goal.id)}
                          </div>
                        </div>
                      </>
                    )}

                    {kind === "needs_input" && task && (
                      <>
                        <div className="whitespace-pre-wrap text-sm text-foreground">
                          {task.question}
                        </div>
                        <div className="flex gap-2">
                          <Input
                            type="text"
                            className="input h-8 flex-1 text-xs"
                            aria-label={
                              task.question || task.title || t.goals.answerPlaceholder
                            }
                            aria-keyshortcuts="Control+Enter Meta+Enter"
                            placeholder={t.goals.answerPlaceholder}
                            value={answerDrafts[item.key] ?? ""}
                            onChange={(e) =>
                              setAnswerDrafts((prev) => ({
                                ...prev,
                                [item.key]: e.target.value,
                              }))
                            }
                            onKeyDown={(e) => {
                              if (
                                (e.metaKey || e.ctrlKey) &&
                                e.key === "Enter" &&
                                !ignoreKey(e) &&
                                !e.repeat &&
                                !e.shiftKey &&
                                !e.altKey &&
                                !isBusy
                              ) {
                                const text = (answerDrafts[item.key] ?? "").trim();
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
                          <Button
                            size="sm"
                            disabled={isBusy || !(answerDrafts[item.key] ?? "").trim()}
                            className="h-8 rounded-lg px-3 text-xs"
                            onClick={() => {
                              const text = (answerDrafts[item.key] ?? "").trim();
                              if (!text) return;
                              void runAction(item.key, detail.goal.id, {
                                action: "answer",
                                task_id: task.id,
                                text,
                              });
                            }}
                          >
                            {t.goals.answerBtn}
                          </Button>
                        </div>
                      </>
                    )}

                    {(kind === "needs_review" || kind === "failed") && task && (
                      <>
                        {(task.verify_output || task.summary) && (
                          <pre className="m-0 max-h-24 overflow-auto whitespace-pre-wrap rounded-md bg-secondary/75 p-2 font-mono text-xs text-foreground">
                            {task.verify_output || task.summary}
                          </pre>
                        )}
                        <div className="flex flex-wrap items-center gap-2">
                          <LoopDetails task={task} zh={zh} />
                          {task.loop && retryGuidance(task, item.key)}
                          {kind === "needs_review" && (
                            <Button
                              size="sm"
                              disabled={isBusy}
                              className="h-7 gap-1 rounded-lg px-2.5 text-xs"
                              onClick={() =>
                                void runAction(item.key, detail.goal.id, {
                                  action: "approve",
                                  task_id: task.id,
                                })
                              }
                            >
                              <Check className="size-3" aria-hidden="true" />
                              <span>{t.goals.approveTaskBtn}</span>
                            </Button>
                          )}
                          <Button
                            variant="secondary"
                            size="sm"
                            disabled={isBusy}
                            className="h-7 gap-1 rounded-lg px-2.5 text-xs"
                            onClick={() =>
                              void runAction(item.key, detail.goal.id, {
                                action: "retry",
                                task_id: task.id,
                                ...(task.loop ? { text: answerDrafts[item.key]?.trim() } : {}),
                              })
                            }
                          >
                            <RotateCcw className="size-3" aria-hidden="true" />
                            <span>{t.goals.retryTaskBtn}</span>
                          </Button>
                          {detail.goal.status !== "failed" && (
                            <div className="ml-auto">
                              {confirmation("cancel", item.key, detail.goal.id)}
                            </div>
                          )}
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
      <div className="goals-split grid min-h-0 flex-1 grid-cols-[clamp(240px,29%,320px)_minmax(0,1fr)] gap-3.5 @max-[600px]:grid-cols-1 @max-[600px]:grid-rows-[minmax(0,min(180px,36%))_minmax(0,1fr)] @max-[600px]:gap-2">
        {/* Left List */}
        <aside
          ref={list}
          className="card flex min-h-0 flex-col gap-2.5 overflow-hidden rounded-xl border border-border bg-sidebar/75 p-2.5 shadow-xs"
        >
          <div className="flex items-center justify-between gap-2 px-0.5">
            <div className="flex items-center gap-1.5 text-xs font-semibold text-foreground">
              <Target className="size-3.5 text-primary" aria-hidden="true" />
              <span>{copy.goalsHeading}</span>
              <span className="rounded-full bg-secondary px-1.5 py-px text-[11px] font-medium tabular-nums text-muted-foreground">
                {filteredGoals.length}
              </span>
            </div>
            <Button
              variant="secondary"
              size="sm"
              className="h-7 gap-1 rounded-lg px-2 text-xs"
              onClick={openCreateDialog}
            >
              <Plus className="size-3.5" aria-hidden="true" />
              <span>{copy.newGoalBtn}</span>
            </Button>
          </div>

          <div className="relative flex items-center">
            <Search
              className="pointer-events-none absolute left-2.5 size-3.5 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              type="search"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder={copy.searchPlaceholder}
              aria-label={copy.searchPlaceholder}
              className="h-8 rounded-lg bg-card/80 pl-8 pr-7 text-xs shadow-none [&::-webkit-search-cancel-button]:hidden"
            />
            {searchQuery && (
              <button
                type="button"
                aria-label={copy.clearSearch}
                title={copy.clearSearch}
                onClick={() => setSearchQuery("")}
                className="absolute right-1.5 inline-flex size-5 cursor-pointer items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground"
              >
                <X className="size-3" aria-hidden="true" />
              </button>
            )}
          </div>

          <div className="grid grid-cols-3 gap-1 rounded-lg bg-secondary/75 p-0.5">
            {(["all", "active", "attention"] as const).map((f) => {
              const pressed = filter === f;
              return (
                <button
                  key={f}
                  type="button"
                  aria-pressed={pressed}
                  onClick={() => {
                    setFilter(f);
                    if (f !== filter && selectedGoalId) onSelectGoal("");
                  }}
                  className={cn(
                    "inline-flex h-7 cursor-pointer items-center justify-center rounded-md px-2 text-xs font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                    pressed
                      ? "bg-card text-foreground shadow-xs"
                      : "text-muted-foreground hover:text-foreground"
                  )}
                >
                  {f === "all"
                    ? t.goals.filterAll
                    : f === "active"
                      ? t.goals.filterActive
                      : t.goals.filterAttention}
                </button>
              );
            })}
          </div>

          <div className="flex flex-1 flex-col gap-1.5 overflow-y-auto pr-0.5">
            {filteredGoals.length === 0 ? (
              <div
                role="status"
                className="flex flex-col items-center px-4 py-6 text-center text-xs leading-relaxed text-muted-foreground"
              >
                <Target className="mb-2 size-5 opacity-45" aria-hidden="true" />
                <div>
                  {searchQuery.trim() ? copy.noSearchMatches : t.goals.emptyList}
                </div>
                <a
                  href={goalDagDocsUrl(resolvedLocale)}
                  target="_blank"
                  rel="noopener noreferrer"
                  onClick={handleExternalLinkClick}
                  className="mt-2.5 inline-flex items-center gap-1 rounded-full bg-card px-2.5 py-1 text-[11px] font-medium text-primary shadow-xs ring-1 ring-border transition-colors hover:bg-primary/10 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                >
                  <BookOpen className="size-3" aria-hidden="true" />
                  <span>{copy.goalDagDocs}</span>
                </a>
              </div>
            ) : (
              filteredGoals.map((d, index) => {
                const done = d.tasks.filter((tk) => tk?.status === "done").length;
                const active = selectedDetail?.goal.id === d.goal.id;
                const originPeer = peerHarnessMap.get(d.goal.origin_peer);
                return (
                  <button
                    key={d.goal.id}
                    type="button"
                    id={id + "-goal-" + index}
                    aria-current={active}
                    tabIndex={d === goalTabStop ? 0 : -1}
                    onKeyDown={(event) => {
                      if (
                        ignoreKey(event) ||
                        event.ctrlKey ||
                        event.metaKey ||
                        event.shiftKey ||
                        event.altKey
                      ) {
                        return;
                      }
                      const next = listIndex(event.key, index, filteredGoals.length);
                      if (next === undefined) return;
                      event.preventDefault();
                      event.stopPropagation();
                      document.getElementById(id + "-goal-" + next)?.focus();
                      onSelectGoal(filteredGoals[next].goal.id);
                    }}
                    onClick={() => onSelectGoal(d.goal.id)}
                    className={cn(
                      "flex cursor-pointer flex-col gap-1.5 rounded-xl p-2.5 text-left transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                      active
                        ? "bg-primary/12 text-foreground shadow-xs ring-1 ring-primary/35 dark:bg-primary/18"
                        : "bg-transparent text-foreground hover:bg-card/70"
                    )}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate text-[13px] font-semibold text-foreground">
                        {d.goal.title}
                      </span>
                      <Badge variant={GOAL_BADGE_VARIANT[d.goal.status]} className="px-1.5 py-0 text-[10px]">
                        {t.goals.statuses[d.goal.status] ?? d.goal.status}
                      </Badge>
                    </div>
                    <div className="flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
                      <span className="inline-flex min-w-0 items-center gap-1.5">
                        <PeerAvatar
                          peerId={d.goal.origin_peer}
                          harnessKind={originPeer?.harness_kind}
                          avatarUrl={peerAvatars?.[d.goal.origin_peer]}
                          isHuman={d.goal.origin_peer === "human"}
                          size={15}
                        />
                        <span className="truncate">@{d.goal.origin_peer}</span>
                      </span>
                      <span className="shrink-0 tabular-nums">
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
          aria-label={selectedDetail?.goal.title}
          className="card goals-detail flex min-h-0 flex-col gap-3.5 overflow-hidden rounded-xl border border-border bg-card p-4 shadow-xs"
        >
          {!selectedDetail ? (
            <div className="flex flex-1 flex-col items-center justify-center gap-2 text-center text-sm text-muted-foreground">
              <Target className="size-7 opacity-35" aria-hidden="true" />
              <span>{t.goals.selectPrompt}</span>
            </div>
          ) : (
            <>
              <div className="flex max-h-[46%] shrink-0 flex-wrap items-start justify-between gap-3 overflow-auto border-b border-border pb-3">
                <div className="min-w-0 flex-[1_1_200px]">
                  <div className="flex flex-wrap items-center gap-2">
                    <h2 className="m-0 text-lg font-semibold tracking-tight text-foreground">
                      {selectedDetail.goal.title}
                    </h2>
                    <Badge variant={GOAL_BADGE_VARIANT[selectedDetail.goal.status]}>
                      {t.goals.statuses[selectedDetail.goal.status] ??
                        selectedDetail.goal.status}
                    </Badge>
                    <a
                      href={goalDagDocsUrl(resolvedLocale)}
                      target="_blank"
                      rel="noopener noreferrer"
                      onClick={handleExternalLinkClick}
                      title={copy.dagDocsTitle}
                      className="inline-flex items-center gap-1 rounded-full bg-secondary/75 px-2.5 py-0.5 text-[11px] font-medium text-primary transition-colors hover:bg-primary/15 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    >
                      <BookOpen className="size-3" aria-hidden="true" />
                      <span>{copy.dagDocsShort}</span>
                    </a>
                  </div>
                  <div className="mt-1.5 font-mono text-xs text-muted-foreground">
                    {t.goals.originLabel}: @{selectedDetail.goal.origin_peer} ·{" "}
                    {t.goals.workspaceLabel}:{" "}
                    {formatDisplayPath(selectedDetail.goal.workspace_path)}
                  </div>
                </div>

                <div className="flex flex-wrap items-center gap-1.5">
                  <Button
                    variant="secondary"
                    size="sm"
                    className="h-7 gap-1.5 rounded-lg px-2.5 text-xs"
                    onClick={() => onOpenRoom(selectedDetail.goal.room_id)}
                  >
                    <ExternalLink className="size-3.5" aria-hidden="true" />
                    <span>{t.goals.openRoomBtn}</span>
                  </Button>
                  {selectedDetail.goal.status === "pending_approval" && (
                    <>
                      {confirmation(
                        "approve",
                        "hdr:" + selectedDetail.goal.id,
                        selectedDetail.goal.id
                      )}
                      <Button
                        variant="secondary"
                        size="sm"
                        disabled={busyGoals.has(selectedDetail.goal.id)}
                        className="h-7 gap-1.5 rounded-lg px-2.5 text-xs"
                        onClick={() =>
                          void runAction(
                            `hdr:${selectedDetail.goal.id}`,
                            selectedDetail.goal.id,
                            { action: "skip_verify" },
                            t.goals.skippedVerifyToast
                          )
                        }
                      >
                        <Play className="size-3" aria-hidden="true" />
                        <span>{t.goals.skipVerifyBtn}</span>
                      </Button>
                    </>
                  )}
                  {(selectedDetail.goal.status === "active" ||
                    selectedDetail.goal.status === "needs_attention") && (
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={busyGoals.has(selectedDetail.goal.id)}
                      className="h-7 gap-1.5 rounded-lg px-2.5 text-xs"
                      onClick={() =>
                        void runAction(
                          `hdr:${selectedDetail.goal.id}`,
                          selectedDetail.goal.id,
                          { action: "pause" }
                        )
                      }
                    >
                      <Pause className="size-3" aria-hidden="true" />
                      <span>{t.goals.pauseBtn}</span>
                    </Button>
                  )}
                  {selectedDetail.goal.status === "paused" && (
                    <Button
                      size="sm"
                      disabled={busyGoals.has(selectedDetail.goal.id)}
                      className="h-7 gap-1.5 rounded-lg px-2.5 text-xs"
                      onClick={() =>
                        void runAction(
                          `hdr:${selectedDetail.goal.id}`,
                          selectedDetail.goal.id,
                          { action: "resume" }
                        )
                      }
                    >
                      <Play className="size-3" aria-hidden="true" />
                      <span>{t.goals.resumeBtn}</span>
                    </Button>
                  )}
                  {selectedDetail.goal.status !== "completed" &&
                    selectedDetail.goal.status !== "cancelled" &&
                    selectedDetail.goal.status !== "failed" &&
                    confirmation(
                      "cancel",
                      "hdr:" + selectedDetail.goal.id,
                      selectedDetail.goal.id
                    )}
                  {(selectedDetail.goal.status === "completed" ||
                    selectedDetail.goal.status === "cancelled" ||
                    selectedDetail.goal.status === "failed") && (
                    <GoalConfirmation
                      key={selectedDetail.goal.id}
                      action="delete"
                      busy={busyGoals.has(selectedDetail.goal.id)}
                      open={
                        prompt?.action === "delete" &&
                        prompt.key === selectedDetail.goal.id
                      }
                      onOpenChange={(open) =>
                        setPrompt(
                          open ? { action: "delete", key: selectedDetail.goal.id } : null
                        )
                      }
                      onConfirm={async () => {
                        const gid = selectedDetail.goal.id;
                        await withGoalAction(gid, async () => {
                          try {
                            await onDeleteGoal(gid);
                            if (!mounted.current) return;
                            setPrompt((prev) =>
                              prev?.action === "delete" && prev.key === gid ? null : prev
                            );
                            toast.info(t.goals.deletedGoalToast);
                          } catch (err) {
                            if (mounted.current) {
                              showError(err, selectedDetail.goal.title);
                            }
                          }
                        });
                      }}
                    />
                  )}
                </div>
              </div>

              <div
                key={selectedDetail.goal.id}
                className="goals-scroll flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto pr-0.5 [&>*]:shrink-0"
              >
                <div className="rounded-lg bg-secondary/55 px-3 py-2.5 text-sm leading-relaxed whitespace-pre-wrap text-foreground">
                  <div className="mb-1 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
                    {t.goals.objectiveLabel}
                  </div>
                  {selectedDetail.goal.description}
                </div>
                {selectedDetail.goal.acceptance && (
                  <div className="rounded-lg bg-secondary/45 px-3 py-2 text-xs leading-relaxed whitespace-pre-wrap text-foreground">
                    <strong className="text-muted-foreground">
                      {t.goals.acceptanceLabel}:{" "}
                    </strong>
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
                  onOpenTask={(taskKeyId) => {
                    const card = taskCards.current.get(taskKeyId);
                    card?.focus({ preventScroll: true });
                    card?.scrollIntoView({ block: "start" });
                    setDrawerTaskId(taskKeyId);
                  }}
                />

                {/* Task Cards */}
                <div className="flex flex-col gap-2">
                  {graph.nodes.map((node) => {
                    const { task, id: nodeId } = node;
                    const status = dagStatus(
                      node,
                      graph.nodes,
                      selectedDetail.goal.status
                    );
                    const hasOutput = Boolean(task.summary || task.verify_output);
                    const expanded = Boolean(expandedOutputs[task.id]);
                    return (
                      <div
                        key={nodeId}
                        ref={(el) => {
                          if (el) taskCards.current.set(nodeId, el);
                          else taskCards.current.delete(nodeId);
                        }}
                        tabIndex={-1}
                        role="group"
                        aria-label={task.title || task.key}
                        className={cn(
                          "goal-task-card flex scroll-mt-1 flex-col gap-2 rounded-xl bg-secondary/40 p-3 transition-colors hover:bg-secondary/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
                          taskAccentClass(status),
                          selectedTaskId === nodeId && "ring-2 ring-primary"
                        )}
                      >
                        <div className="flex flex-wrap items-center justify-between gap-2">
                          <div className="flex min-w-0 flex-wrap items-center gap-2">
                            <PeerAvatar
                              peerId={task.assignee_peer}
                              harnessKind={resolvePeerHarnessKind(task.assignee_peer, peers)}
                              avatarUrl={peerAvatars?.[task.assignee_peer]}
                              size={22}
                            />
                            <button
                              type="button"
                              title={t.goals.dag.locate}
                              aria-label={`${t.goals.dag.locate} · ${task.key}`}
                              onClick={() => graphRef.current?.locate(nodeId)}
                              className="inline-flex max-w-full cursor-pointer items-center gap-1 rounded-full bg-card/85 px-2 py-0.5 font-mono text-[11px] font-medium text-foreground shadow-xs transition-colors hover:bg-primary/15 hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                            >
                              <Crosshair className="size-3 shrink-0" aria-hidden="true" />
                              <span>[{task.key}]</span>
                            </button>
                            <span className="text-sm font-semibold text-foreground">
                              {task.title}
                            </span>
                            <span className="font-mono text-xs text-muted-foreground">
                              @{task.assignee_peer}
                            </span>
                            {task.model && (
                              <Badge
                                variant="secondary"
                                className="gap-1 bg-violet-500/12 font-mono text-[10px] text-violet-700 dark:text-violet-300"
                                title={`${copy.modelLabel}: ${task.model}`}
                              >
                                <Sparkles className="size-2.5" aria-hidden="true" />
                                <span>{task.model}</span>
                              </Badge>
                            )}
                          </div>
                          <div className="flex items-center gap-1.5">
                            <Button
                              variant="ghost"
                              size="sm"
                              className="h-6 gap-1 rounded-md px-2 text-[11px] text-muted-foreground hover:text-foreground"
                              onClick={() => {
                                setSelectedTaskId(nodeId);
                                setDrawerTaskId(nodeId);
                              }}
                            >
                              <PanelRightOpen className="size-3" aria-hidden="true" />
                              <span>{copy.detailsBtn}</span>
                            </Button>
                            <Badge
                              variant={TASK_BADGE_VARIANT[status]}
                              className={cn(
                                status === "needs_review" &&
                                  "bg-violet-500/15 text-violet-700 dark:text-violet-300"
                              )}
                            >
                              {t.goals.taskStatuses[status] ??
                                t.goals.taskStatuses.unknown}
                            </Badge>
                          </div>
                        </div>

                        <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground">
                          {task.blocked_by.length > 0 && (
                            <span
                              title={`${t.goals.blockedByLabel} (blocked_by): ${task.blocked_by.join(", ")}`}
                              className="rounded-full bg-card/75 px-2 py-0.5 font-medium"
                            >
                              {`${t.goals.blockedByLabel} (blocked_by): `}
                              <span className="font-mono text-foreground">
                                {task.blocked_by.join(", ")}
                              </span>
                            </span>
                          )}
                          {task.lock_key && (
                            <span
                              title={`${t.goals.lockLabel} (lock_key): ${formatDisplayLockKey(task.lock_key)}`}
                              className="rounded-full bg-card/75 px-2 py-0.5 font-medium"
                            >
                              {`${t.goals.lockLabel} (lock_key): `}
                              <span className="font-mono text-foreground">
                                {formatDisplayLockKey(task.lock_key)}
                              </span>
                            </span>
                          )}
                          {task.workspace_path && (
                            <span className="rounded-full bg-card/75 px-2 py-0.5 font-medium">
                              {t.goals.taskWorkspaceLabel}:{" "}
                              <span className="font-mono text-foreground">
                                {formatDisplayPath(task.workspace_path)}
                              </span>
                            </span>
                          )}
                          <LoopDetails task={task} zh={zh} />
                          {task.verify_cmd && (
                            <span
                              title={`${copy.verifyCmdLabel} (verify_cmd): ${task.verify_cmd}`}
                              className="rounded-full bg-card/75 px-2 py-0.5 font-medium"
                            >
                              {`${copy.verifyCmdLabel} (verify_cmd): `}
                              <span className="font-mono text-foreground">
                                {task.verify_cmd}
                              </span>
                            </span>
                          )}
                          {task.attempt > 0 && (
                            <span className="tabular-nums">
                              {t.goals.attemptLabel}: {task.attempt}
                            </span>
                          )}
                          {task.retry_count > 0 && (
                            <span className="tabular-nums">
                              {t.goals.retryLabel}: {task.retry_count}
                            </span>
                          )}
                          {!!task.lease_expires_at && task.status === "running" && (
                            <span className="tabular-nums">
                              {t.goals.leaseLabel}:{" "}
                              {formatDateTime(task.lease_expires_at, resolvedLocale)}
                            </span>
                          )}
                        </div>

                        {task.instruction && (
                          <div className="rounded-lg bg-background/60 px-2.5 py-2 text-xs leading-relaxed whitespace-pre-wrap text-foreground">
                            <strong>{t.goals.instructionLabel}：</strong>
                            {task.instruction}
                          </div>
                        )}

                        {hasOutput && (
                          <div>
                            <Button
                              variant="ghost"
                              size="sm"
                              aria-expanded={expanded}
                              className="h-7 gap-1 rounded-lg px-2 text-xs text-muted-foreground hover:text-foreground"
                              onClick={() =>
                                setExpandedOutputs((prev) => ({
                                  ...prev,
                                  [task.id]: !prev[task.id],
                                }))
                              }
                            >
                              {expanded ? (
                                <ChevronDown className="size-3.5" aria-hidden="true" />
                              ) : (
                                <ChevronRight className="size-3.5" aria-hidden="true" />
                              )}
                              <span>
                                {task.verify_output
                                  ? t.goals.verifyOutputLabel
                                  : t.goals.summaryLabel}
                              </span>
                            </Button>
                            {expanded && (
                              <pre className="mt-1.5 mb-0 max-h-44 overflow-auto whitespace-pre-wrap rounded-lg bg-background/70 p-2.5 font-mono text-xs text-foreground">
                                {[task.summary, task.verify_output]
                                  .filter(Boolean)
                                  .join("\n\n")}
                              </pre>
                            )}
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>

                {/* Events Timeline */}
                {displayedEvents.events.length > 0 && (
                  <div className="mt-1">
                    <div className="mb-1.5 flex items-center justify-between text-xs font-semibold text-muted-foreground">
                      <span role="status" aria-busy={loadingEvents}>
                        {t.goals.eventsHeading} ({displayedEvents.events.length}
                        {displayedEvents.total > displayedEvents.events.length
                          ? ` / ${displayedEvents.total}`
                          : ""}
                        )
                      </span>
                    </div>
                    <div className="flex flex-col gap-1">
                      {displayedEvents.events.map((ev) => (
                        <div
                          key={ev.id}
                          className="flex justify-between gap-2 rounded-md bg-secondary/30 px-2.5 py-1.5 text-xs text-muted-foreground"
                        >
                          <span className="min-w-0 text-foreground/90">
                            <span className="font-mono text-primary">[{ev.kind}]</span>{" "}
                            {ev.detail}
                          </span>
                          <span className="shrink-0 font-mono tabular-nums text-muted-foreground">
                            {formatDateTime(ev.created_at, resolvedLocale)}
                          </span>
                        </div>
                      ))}
                    </div>
                    {displayedEvents.hasMore && (
                      <div className="mt-2">
                        <Button
                          variant="secondary"
                          size="sm"
                          disabled={loadingEvents}
                          className="h-7 rounded-lg px-2.5 text-xs"
                          onClick={() =>
                            void handleLoadMoreEvents(selectedDetail.goal.id)
                          }
                        >
                          {loadingEvents
                            ? t.goals.loadingEventsLabel
                            : t.goals.loadMoreEventsBtn}
                        </Button>
                      </div>
                    )}
                  </div>
                )}
              </div>
            </>
          )}
        </section>
      </div>

      {/* Create Goal Dialog */}
      {createOpen && (
      <DialogRoot open onOpenChange={(next) => !creating && setCreateOpen(next)}>
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>{copy.createTitle}</DialogTitle>
            <DialogDescription>{copy.createSubtitle}</DialogDescription>
          </DialogHeader>

          <WorkflowPicker
            zh={zh}
            disabled={creating}
            peerListId={peerListId}
            confirmReplace={!!draftAcceptance || draftTasks.length !== 1 || draftTasks.some(row =>
              row.key !== "T1" || row.assignee_peer !== (peers[0]?.id ?? "") || row.title ||
              row.model || row.blocked_by || row.lock_key || row.verify_cmd || row.workspace_path ||
              row.instruction || row.loop || row.rotation
            )}
            onApply={({ acceptance, tasks }) => {
              setUsesWorkflow(true);
              setDraftAcceptance(acceptance ?? "");
              setDraftTasks(tasks.map((task, index) => ({
                ...makeDraftTask(index + 1, task.assignee_peer),
                key: task.key,
                title: task.title,
                instruction: task.instruction,
                blocked_by: task.blocked_by?.join(", ") ?? "",
                model: task.model ?? "",
              })));
              setCreateError(null);
            }}
          />

          <form
            onSubmit={(e) => void handleSubmitCreate(e)}
            onKeyDown={e => {
              if (usesWorkflow && e.key === "Enter" && !e.nativeEvent.isComposing &&
                (e.target as HTMLElement).tagName === "INPUT") e.preventDefault();
            }}
            className="flex flex-col gap-4"
          >
            <datalist id={peerListId}>
              {peers.map((p) => (
                <option key={p.id} value={p.id} />
              ))}
            </datalist>

            <div className="grid gap-3 sm:grid-cols-2">
              <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground sm:col-span-2">
                <span>{copy.titleLabel}</span>
                <Input
                  value={draftTitle}
                  onChange={(e) => setDraftTitle(e.target.value)}
                  placeholder={copy.titlePlaceholder}
                  required
                />
              </label>

              <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground sm:col-span-2">
                <span>{copy.descLabel}</span>
                <Textarea
                  value={draftDesc}
                  onChange={(e) => setDraftDesc(e.target.value)}
                  placeholder={copy.descPlaceholder}
                  className="min-h-18"
                />
              </label>

              <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground sm:col-span-2">
                <span>{copy.acceptanceLabel}</span>
                <Input
                  value={draftAcceptance}
                  onChange={(e) => setDraftAcceptance(e.target.value)}
                  placeholder={copy.acceptancePlaceholder}
                />
              </label>

              <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                <span>{copy.workspaceLabel}</span>
                <Input
                  value={draftWorkspace}
                  onChange={(e) => setDraftWorkspace(e.target.value)}
                  placeholder={copy.workspacePlaceholder}
                  className="font-mono text-xs"
                  required
                />
              </label>

              <div className="grid grid-cols-2 gap-2">
                <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                  <span>{copy.callbackModeLabel}</span>
                  <select
                    value={draftCallback}
                    onChange={(e) => setDraftCallback(e.target.value as GoalCallbackMode)}
                    className="h-9 rounded-md border border-input bg-background/60 px-2.5 text-xs text-foreground outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/35"
                  >
                    <option value="notify">{copy.callbackNotify}</option>
                    <option value="inject">{copy.callbackInject}</option>
                  </select>
                </label>

                <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                  <span>{copy.fromPeerLabel}</span>
                  <Input
                    list={peerListId}
                    value={draftOriginPeer}
                    onChange={(e) => setDraftOriginPeer(e.target.value)}
                    placeholder="human"
                    className="font-mono text-xs"
                  />
                </label>
              </div>
            </div>

            <div className="flex flex-col gap-2.5">
              <div className="flex items-center justify-between">
                <span className="text-xs font-semibold text-foreground">
                  {copy.tasksHeading} ({draftTasks.length})
                </span>
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  className="h-7 gap-1 rounded-lg px-2.5 text-xs"
                  onClick={() =>
                    setDraftTasks((prev) => [
                      ...prev,
                      makeDraftTask(prev.length + 1, peers[0]?.id ?? ""),
                    ])
                  }
                >
                  <Plus className="size-3.5" aria-hidden="true" />
                  <span>{copy.addTaskBtn}</span>
                </Button>
              </div>

              <div className="flex flex-col gap-2.5">
                {draftTasks.map((row, idx) => (
                  <div
                    key={row.id}
                    className="flex flex-col gap-2 rounded-xl bg-secondary/45 p-3"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-mono text-xs font-semibold text-primary">
                        #{idx + 1} {row.key.trim() || "—"}
                      </span>
                      {draftTasks.length > 1 && (
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon-xs"
                          aria-label={copy.removeTaskBtn}
                          title={copy.removeTaskBtn}
                          className="size-6 text-muted-foreground hover:text-destructive"
                          onClick={() =>
                            setDraftTasks((prev) => prev.filter((item) => item.id !== row.id))
                          }
                        >
                          <Trash2 className="size-3.5" aria-hidden="true" />
                        </Button>
                      )}
                    </div>

                    <div className="grid gap-2 sm:grid-cols-2">
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground">
                        <span>{copy.taskKeyLabel}</span>
                        <Input
                          value={row.key}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id ? { ...item, key: e.target.value } : item
                              )
                            )
                          }
                          className="h-8 font-mono text-xs"
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground">
                        <span>{copy.taskTitleLabel}</span>
                        <Input
                          value={row.title}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id ? { ...item, title: e.target.value } : item
                              )
                            )
                          }
                          className="h-8 text-xs"
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground">
                        <span>{copy.taskAssigneeLabel}</span>
                        <Input
                          list={peerListId}
                          value={row.assignee_peer}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id
                                  ? { ...item, assignee_peer: e.target.value }
                                  : item
                              )
                            )
                          }
                          className="h-8 font-mono text-xs"
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground">
                        <span>{copy.taskModelLabel}</span>
                        <Input
                          value={row.model}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id ? { ...item, model: e.target.value } : item
                              )
                            )
                          }
                          placeholder={copy.taskModelPlaceholder}
                          className="h-8 font-mono text-xs"
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground">
                        <span>{copy.taskBlockedByLabel}</span>
                        <Input
                          value={row.blocked_by}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id
                                  ? { ...item, blocked_by: e.target.value }
                                  : item
                              )
                            )
                          }
                          placeholder="T1, T2"
                          className="h-8 font-mono text-xs"
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground">
                        <span>{copy.taskLockKeyLabel}</span>
                        <Input
                          value={row.lock_key}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id
                                  ? { ...item, lock_key: e.target.value }
                                  : item
                              )
                            )
                          }
                          className="h-8 font-mono text-xs"
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground">
                        <span>{copy.taskVerifyLabel}</span>
                        <Input
                          value={row.verify_cmd}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id
                                  ? { ...item, verify_cmd: e.target.value }
                                  : item
                              )
                            )
                          }
                          className="h-8 font-mono text-xs"
                        />
                      </label>
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground">
                        <span>{copy.taskWorkspaceLabel}</span>
                        <Input
                          value={row.workspace_path}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id
                                  ? { ...item, workspace_path: e.target.value }
                                  : item
                              )
                            )
                          }
                          className="h-8 font-mono text-xs"
                        />
                      </label>
                      <fieldset className="grid gap-2 rounded-lg border p-3 text-xs sm:col-span-2 sm:grid-cols-2">
                        <label className="flex items-center gap-2 sm:col-span-2">
                          <input type="checkbox" checked={!!row.loop?.enabled} onChange={(e) => changeLoop(row, { enabled: e.target.checked })} />
                          {zh ? "启用多轮执行（Loop）" : "Enable Loop"}
                        </label>
                        {row.loop?.enabled && <>
                          {([
                            ["max_rounds", zh ? "轮数上限" : "Max rounds", 20, 256],
                            ["max_duration_secs", zh ? "时长上限（秒）" : "Time limit (seconds)", 7200, 86400],
                            ["max_stagnant_rounds", zh ? "停滞周期上限" : "Stagnant cycles", 3, 256],
                            ["max_handoff_chars", zh ? "交接字数上限" : "Handoff characters", 16384, 65536],
                          ] as const).map(([field, label, fallback, max]) => (
                            <label key={field} className="grid gap-1">{label}
                              <Input type="number" min={1} max={max} required value={row.loop?.[field] ?? fallback}
                                onChange={(e) => changeLoop(row, { [field]: Number(e.target.value) })} />
                            </label>
                          ))}
                          <label className="grid gap-1">{zh ? "停止文件（相对路径）" : "Stop file (relative path)"}
                            <Input value={row.loop.stop_file ?? ""} placeholder="STOP"
                              onChange={(e) => changeLoop(row, { stop_file: e.target.value || undefined })} />
                          </label>
                          <label className="flex items-center gap-2">
                            <input type="checkbox" checked={row.loop.fresh_session ?? true} onChange={(e) => changeLoop(row, { fresh_session: e.target.checked })} />
                            {zh ? "每轮新建会话" : "New session each round"}
                          </label>
                          <label className="grid gap-1 sm:col-span-2">
                            {zh ? "轮转（可选，每行填写 peer | 角色 | 模型）" : "Rotation (optional, one peer | role | model per line)"}
                            <Textarea value={row.rotation ?? ""} placeholder={row.assignee_peer}
                              onChange={(e) => setDraftTasks((prev) => prev.map((item) => item.id === row.id
                                ? { ...item, rotation: e.target.value } : item))} />
                          </label>
                        </>}
                      </fieldset>
                      <label className="flex flex-col gap-1 text-[11px] font-medium text-muted-foreground sm:col-span-2">
                        <span>{copy.taskInstructionLabel}</span>
                        <Textarea
                          value={row.instruction}
                          onChange={(e) =>
                            setDraftTasks((prev) =>
                              prev.map((item) =>
                                item.id === row.id
                                  ? { ...item, instruction: e.target.value }
                                  : item
                              )
                            )
                          }
                          className="min-h-14 text-xs"
                        />
                      </label>
                    </div>
                  </div>
                ))}
              </div>
            </div>

            {createError && (
              <div
                role="alert"
                className="rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive"
              >
                {createError}
              </div>
            )}

            <DialogFooter>
              <Button
                type="button"
                variant="secondary"
                disabled={creating}
                onClick={() => setCreateOpen(false)}
              >
                {copy.cancel}
              </Button>
              <Button type="submit" disabled={creating}>
                {creating ? copy.creating : copy.createSubmit}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </DialogRoot>
      )}

      {/* Task Detail Slide-over Drawer */}
      {drawerNode && selectedDetail && (
      <DialogRoot
        open
        onOpenChange={(open) => {
          if (!open) setDrawerTaskId(null);
        }}
      >
        <DialogContent className="top-0 right-0 left-auto h-full max-h-screen w-full max-w-md translate-x-0 translate-y-0 gap-4 overflow-y-auto rounded-none border-y-0 border-r-0 border-l border-border bg-card p-5 shadow-2xl sm:max-w-lg">
          {drawerNode && selectedDetail && (() => {
            const { task, id: nodeId } = drawerNode;
            const status = dagStatus(
              drawerNode,
              graph.nodes,
              selectedDetail.goal.status
            );
            const isBusy = busyGoals.has(selectedDetail.goal.id);
            const answerKey = JSON.stringify([
              selectedDetail.goal.id,
              task.id,
              task.status,
              task.attempt,
              task.retry_count,
              task.question,
            ]);
            return (
              <div className="flex flex-col gap-4">
                <DialogHeader className="pr-8">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="rounded-md bg-secondary px-2 py-0.5 font-mono text-xs font-semibold text-foreground">
                      [{task.key}]
                    </span>
                    <Badge
                      variant={TASK_BADGE_VARIANT[status]}
                      className={cn(
                        status === "needs_review" &&
                          "bg-violet-500/15 text-violet-700 dark:text-violet-300"
                      )}
                    >
                      {t.goals.taskStatuses[status] ?? t.goals.taskStatuses.unknown}
                    </Badge>
                  </div>
                  <DialogTitle className="mt-1 text-base">
                    {task.title || task.key}
                  </DialogTitle>
                  <DialogDescription className="text-xs">
                    {copy.drawerTitle} · {selectedDetail.goal.title}
                  </DialogDescription>
                </DialogHeader>

                <div className="flex flex-wrap items-center gap-2 rounded-xl bg-secondary/45 p-3 text-xs">
                  <PeerAvatar
                    peerId={task.assignee_peer}
                    harnessKind={resolvePeerHarnessKind(task.assignee_peer, peers)}
                    avatarUrl={peerAvatars?.[task.assignee_peer]}
                    size={26}
                  />
                  <div className="flex flex-col gap-0.5">
                    <span className="font-mono font-semibold text-foreground">
                      @{task.assignee_peer}
                    </span>
                    <span className="inline-flex items-center gap-1 text-[11px] text-muted-foreground">
                      <Sparkles className="size-3 text-violet-500" aria-hidden="true" />
                      <span>
                        {copy.modelLabel}:{" "}
                        <span className="font-mono text-foreground">
                          {task.model || copy.modelDefault}
                        </span>
                      </span>
                    </span>
                  </div>
                </div>

                <div className="flex flex-col gap-2 text-xs">
                  {task.blocked_by.length > 0 && (
                    <div className="flex justify-between gap-2 rounded-lg bg-secondary/35 px-3 py-2">
                      <span className="text-muted-foreground">
                        {t.goals.blockedByLabel}
                      </span>
                      <span className="font-mono text-foreground">
                        {task.blocked_by.join(", ")}
                      </span>
                    </div>
                  )}
                  {task.lock_key && (
                    <div className="flex justify-between gap-2 rounded-lg bg-secondary/35 px-3 py-2">
                      <span className="text-muted-foreground">{t.goals.lockLabel}</span>
                      <span className="font-mono text-foreground">
                        {formatDisplayLockKey(task.lock_key)}
                      </span>
                    </div>
                  )}
                  {task.workspace_path && (
                    <div className="flex justify-between gap-2 rounded-lg bg-secondary/35 px-3 py-2">
                      <span className="text-muted-foreground">
                        {t.goals.taskWorkspaceLabel}
                      </span>
                      <span className="truncate font-mono text-foreground">
                        {formatDisplayPath(task.workspace_path)}
                      </span>
                    </div>
                  )}
                  <LoopDetails task={task} zh={zh} />
                  {task.loop && (task.status === "failed" || task.status === "needs_review") && retryGuidance(task, answerKey)}
                  {task.verify_cmd && (
                    <div className="flex flex-col gap-1 rounded-lg bg-secondary/35 px-3 py-2">
                      <span className="text-muted-foreground">{copy.verifyCmdLabel}</span>
                      <code className="font-mono text-foreground">{task.verify_cmd}</code>
                    </div>
                  )}
                  <div className="flex flex-wrap gap-3 px-1 text-[11px] text-muted-foreground tabular-nums">
                    <span>
                      {t.goals.attemptLabel}: {task.attempt}
                    </span>
                    <span>
                      {t.goals.retryLabel}: {task.retry_count}
                    </span>
                    {!!task.lease_expires_at && task.status === "running" && (
                      <span>
                        {t.goals.leaseLabel}:{" "}
                        {formatDateTime(task.lease_expires_at, resolvedLocale)}
                      </span>
                    )}
                  </div>
                </div>

                {task.status === "needs_input" && task.question && (
                  <div className="flex flex-col gap-2 rounded-xl bg-amber-500/10 p-3">
                    <div className="whitespace-pre-wrap text-xs font-medium text-foreground">
                      {task.question}
                    </div>
                    <div className="flex gap-2">
                      <Input
                        value={answerDrafts[answerKey] ?? ""}
                        placeholder={t.goals.answerPlaceholder}
                        className="h-8 flex-1 text-xs"
                        onChange={(e) =>
                          setAnswerDrafts((prev) => ({
                            ...prev,
                            [answerKey]: e.target.value,
                          }))
                        }
                      />
                      <Button
                        size="sm"
                        disabled={isBusy || !(answerDrafts[answerKey] ?? "").trim()}
                        onClick={() => {
                          const text = (answerDrafts[answerKey] ?? "").trim();
                          if (!text) return;
                          void runAction(answerKey, selectedDetail.goal.id, {
                            action: "answer",
                            task_id: task.id,
                            text,
                          });
                        }}
                      >
                        {t.goals.answerBtn}
                      </Button>
                    </div>
                  </div>
                )}

                <div className="flex flex-col gap-1.5">
                  <div className="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
                    {t.goals.instructionLabel}
                  </div>
                  <div className="rounded-lg bg-secondary/45 p-3 text-xs leading-relaxed whitespace-pre-wrap text-foreground">
                    {task.instruction || copy.noInstruction}
                  </div>
                </div>

                <div className="flex flex-col gap-1.5">
                  <div className="text-[11px] font-semibold uppercase tracking-wide text-muted-foreground">
                    {task.verify_output ? t.goals.verifyOutputLabel : t.goals.summaryLabel}
                  </div>
                  <pre className="m-0 max-h-60 overflow-auto whitespace-pre-wrap rounded-lg bg-secondary/45 p-3 font-mono text-xs text-foreground">
                    {[task.summary, task.verify_output].filter(Boolean).join("\n\n") ||
                      copy.noOutput}
                  </pre>
                </div>

                <div className="flex flex-wrap items-center gap-2 border-t border-border pt-3">
                  <Button
                    variant="secondary"
                    size="sm"
                    className="gap-1.5 text-xs"
                    onClick={() => {
                      setDrawerTaskId(null);
                      graphRef.current?.locate(nodeId);
                    }}
                  >
                    <Crosshair className="size-3.5" aria-hidden="true" />
                    <span>{copy.locateInDag}</span>
                  </Button>
                  <Button
                    variant="secondary"
                    size="sm"
                    className="gap-1.5 text-xs"
                    onClick={() => onOpenRoom(selectedDetail.goal.room_id)}
                  >
                    <ExternalLink className="size-3.5" aria-hidden="true" />
                    <span>{t.goals.openRoomBtn}</span>
                  </Button>
                  {task.status === "needs_review" && (
                    <Button
                      size="sm"
                      disabled={isBusy}
                      className="gap-1.5 text-xs"
                      onClick={() =>
                        void runAction(answerKey, selectedDetail.goal.id, {
                          action: "approve",
                          task_id: task.id,
                        })
                      }
                    >
                      <Check className="size-3.5" aria-hidden="true" />
                      <span>{t.goals.approveTaskBtn}</span>
                    </Button>
                  )}
                  {(task.status === "needs_review" || task.status === "failed") && (
                    <Button
                      variant="secondary"
                      size="sm"
                      disabled={isBusy}
                      className="gap-1.5 text-xs"
                      onClick={() =>
                        void runAction(answerKey, selectedDetail.goal.id, {
                          action: "retry",
                          task_id: task.id,
                          ...(task.loop ? { text: answerDrafts[answerKey]?.trim() } : {}),
                        })
                      }
                    >
                      <RotateCcw className="size-3.5" aria-hidden="true" />
                      <span>{t.goals.retryTaskBtn}</span>
                    </Button>
                  )}
                  <Button
                    variant="ghost"
                    size="sm"
                    className="ml-auto text-xs"
                    onClick={() => setDrawerTaskId(null)}
                  >
                    {copy.drawerClose}
                  </Button>
                </div>
              </div>
            );
          })()}
        </DialogContent>
      </DialogRoot>
      )}
    </div>
  );
};
