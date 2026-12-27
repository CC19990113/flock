import React, {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  Ban,
  Brain,
  Compass,
  Globe,
  MessageSquare,
  Moon,
  PanelLeftClose,
  PanelLeftOpen,
  PauseCircle,
  PlayCircle,
  Plug,
  RefreshCw,
  RotateCcw,
  Server,
  Settings,
  ShieldAlert,
  Sparkles,
  Sun,
  Target,
  Terminal,
  Users,
  WifiOff,
} from "lucide-react";
import { Popover } from "radix-ui";
import { Toaster, toast } from "sonner";
import {
  ApiError,
  api,
  formatUptime,
  getAuthToken,
  getWsUrl,
  hasAdminToken,
  initDaemonUrls,
  isTauriEnv,
  setWebSessionToken,
} from "./api";
import { usePreferences } from "./PreferencesContext";
import { fmt, type Messages } from "./i18n";
import { getHarnessLabel, getHarnessMeta } from "./harnesses";
import flockLogoUrl from "./assets/flock-logo.png";
import { HarnessesView } from "./components/HarnessesView";
import { FederationView } from "./components/FederationView";
import { GoalsView } from "./components/GoalsView";
import { LogsView } from "./components/LogsView";
import { McpHubView } from "./components/McpHubView";
import {
  OnboardingWizard,
  type OnboardingJumpTab,
} from "./components/OnboardingWizard";
import { RoomsView } from "./components/RoomsView";
import { RosterView } from "./components/RosterView";
import { SessionGraphView } from "./components/SessionGraphView";
import { SessionGraphWizard } from "./components/SessionGraphWizard";
import { SettingsView } from "./components/SettingsView";
import { SkillsView } from "./components/SkillsView";
import { UiTooltip, UiTooltipProvider } from "./components/ui/Tooltip";
import type {
  ApprovalBlockedPayload,
  ChatMessage,
  CommandLogEntry,
  DeliveryRecord,
  FederationStatusResponse,
  GoalAttentionPayload,
  GoalControlRequest,
  GoalDetail,
  HarnessDetection,
  HarnessKind,
  HealthResponse,
  LiveStreamState,
  PeerProfile,
  PeerStatusSummary,
  PostUpdateSyncResult,
  Room,
  SessionGraphProgressPayload,
  SessionGraphSetupResponse,
  SessionRef,
  StreamDeltaPayload,
  UpdateCheckResult,
  UpdateProgressPayload,
  UpdateRoomRequest,
  WorkRecordStep,
  WsUiEvent,
} from "./types";

function mergeStreamDelta(
  prev: Record<string, LiveStreamState>,
  delta: StreamDeltaPayload
): Record<string, LiveStreamState> {
  const roomId = delta.room_id?.trim();
  if (!roomId) return prev;

  const key = delta.message_id
    ? `${delta.peer_id}:msg:${delta.message_id}`
    : `${delta.peer_id}:${delta.session_id}`;
  const now = Date.now();
  const existing: LiveStreamState = prev[key] ?? {
    key,
    peer_id: delta.peer_id,
    session_id: delta.session_id,
    room_id: roomId,
    message_id: delta.message_id ?? null,
    text: "",
    steps: [],
    updated_at: now,
  };

  const kind = delta.kind ?? "text";
  let nextText = existing.text;
  const nextSteps = [...existing.steps];

  if (kind === "text") {
    nextText += delta.delta;
  } else if (kind === "thinking") {
    if (delta.delta) {
      const last = nextSteps[nextSteps.length - 1];
      if (last && last.kind === "thinking") {
        nextSteps[nextSteps.length - 1] = {
          ...last,
          text: (last.text ?? "") + delta.delta,
          time: now,
        };
      } else {
        nextSteps.push({
          seq: nextSteps.length + 1,
          time: now,
          kind: "thinking",
          text: delta.delta,
        });
      }
    }
  } else if (kind === "tool_call") {
    const callId = delta.call_id ?? null;
    const matchIdx =
      callId !== null
        ? nextSteps.findIndex((s) => s.kind === "tool_call" && s.call_id === callId)
        : -1;
    if (matchIdx !== -1) {
      const target = nextSteps[matchIdx];
      nextSteps[matchIdx] = {
        ...target,
        tool_name: delta.tool_name || target.tool_name,
        tool_input: delta.tool_input
          ? (target.tool_input ?? "") + delta.tool_input
          : target.tool_input,
        time: now,
      };
    } else {
      nextSteps.push({
        seq: nextSteps.length + 1,
        time: now,
        kind: "tool_call",
        call_id: callId,
        tool_name: delta.tool_name ?? "tool",
        tool_input: delta.tool_input ?? null,
      });
    }
  } else if (kind === "tool_result") {
    const callId = delta.call_id ?? null;
    let matchIdx =
      callId !== null
        ? nextSteps.findIndex((s) => s.kind === "tool_call" && s.call_id === callId)
        : -1;
    if (matchIdx === -1 && delta.tool_name) {
      for (let i = nextSteps.length - 1; i >= 0; i--) {
        if (
          nextSteps[i].kind === "tool_call" &&
          nextSteps[i].tool_name === delta.tool_name &&
          nextSteps[i].tool_output == null
        ) {
          matchIdx = i;
          break;
        }
      }
    }
    if (matchIdx !== -1) {
      const target = nextSteps[matchIdx];
      nextSteps[matchIdx] = {
        ...target,
        tool_output: delta.tool_output ?? target.tool_output ?? "",
        is_error: delta.is_error ?? target.is_error,
        time: now,
      };
    } else {
      nextSteps.push({
        seq: nextSteps.length + 1,
        time: now,
        kind: "tool_result",
        call_id: callId,
        tool_name: delta.tool_name ?? null,
        tool_output: delta.tool_output ?? "",
        is_error: delta.is_error ?? null,
      });
    }
  }

  return {
    ...prev,
    [key]: {
      ...existing,
      session_id: delta.session_id || existing.session_id,
      room_id: roomId,
      text: nextText,
      steps: nextSteps,
      updated_at: now,
    },
  };
}

type NavTab =
  | "rooms"
  | "goals"
  | "sessiongraph"
  | "roster"
  | "federation"
  | "harnesses"
  | "mcp"
  | "skills"
  | "logs"
  | "settings";

const TAB_ORDER: NavTab[] = [
  "rooms",
  "goals",
  "sessiongraph",
  "roster",
  "federation",
  "harnesses",
  "mcp",
  "skills",
  "logs",
  "settings",
];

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

const SIDEBAR_COLLAPSED_KEY = "flock.desktop.sidebarCollapsed.v1";
const ONBOARDING_DONE_KEY = "flock.desktop.onboardingCompleted.v1";

export const App: React.FC = () => {
  const { t, resolvedTheme } = usePreferences();
  const tRef = useRef(t);
  tRef.current = t;
  const [activeTab, setActiveTab] = useState<NavTab>("rooms");
  const [tabDirection, setTabDirection] = useState<"down" | "up">("down");
  const navRailRef = useRef<HTMLDivElement | null>(null);
  const navItemRefs = useRef<Partial<Record<NavTab, HTMLButtonElement | null>>>({});
  const sidebarSettingsRef = useRef<HTMLButtonElement | null>(null);
  const topNavItemRefs = useRef<Partial<Record<NavTab, HTMLButtonElement | null>>>({});
  const pendingFlipRef = useRef<{
    direction: "to-top" | "to-sidebar";
    rects: Partial<Record<NavTab, DOMRect>>;
  } | null>(null);
  const navAnimTimerRef = useRef<number | null>(null);
  const [navAnimPhase, setNavAnimPhase] = useState<"to-top" | "to-sidebar" | null>(null);
  const [navIndicator, setNavIndicator] = useState<{
    top: number;
    height: number;
    ready: boolean;
  }>({ top: 0, height: 0, ready: false });
  const [online, setOnline] = useState(false);
  const [reconnecting, setReconnecting] = useState(true);
  const [authSyncing, setAuthSyncing] = useState(false);
  const [webUnlockInput, setWebUnlockInput] = useState("");
  const [webUnlockReady, setWebUnlockReady] = useState(() => isTauriEnv());
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [uptimeSecs, setUptimeSecs] = useState<number>(0);
  const [paused, setPaused] = useState(false);
  const [sleeping, setSleeping] = useState(false);
  const [idleSleepMinutes, setIdleSleepMinutes] = useState(30);
  const [sleepBusy, setSleepBusy] = useState(false);
  const sleepingRef = useRef(false);
  sleepingRef.current = sleeping;
  const wsConnectedRef = useRef(false);
  const refreshInFlightRef = useRef(false);

  const [peers, setPeers] = useState<PeerStatusSummary[]>([]);
  const [harnesses, setHarnesses] = useState<HarnessDetection[]>([]);
  const [sessions, setSessions] = useState<SessionRef[]>([]);
  const [rooms, setRooms] = useState<Room[]>([]);
  const [selectedRoomId, setSelectedRoomId] = useState<string>("");
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [deliveries, setDeliveries] = useState<DeliveryRecord[]>([]);
  const [goals, setGoals] = useState<GoalDetail[]>([]);
  const [federationStatus, setFederationStatus] = useState<FederationStatusResponse | null>(null);
  const [selectedGoalId, setSelectedGoalId] = useState<string>("");
  const [liveCommandLog, setLiveCommandLog] = useState<CommandLogEntry | null>(null);
  const [commandLogsClearSeq, setCommandLogsClearSeq] = useState<number>(0);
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
  const activeTabRef = useRef<NavTab>(activeTab);
  activeTabRef.current = activeTab;
  const selectedGoalIdRef = useRef(selectedGoalId);
  selectedGoalIdRef.current = selectedGoalId;
  const [liveStreams, setLiveStreams] = useState<Record<string, LiveStreamState>>({});
  const [recentWorkRecords, setRecentWorkRecords] = useState<Record<string, WorkRecordStep[]>>({});
  const [approvalAlerts, setApprovalAlerts] = useState<ApprovalBlockedPayload[]>([]);
  const liveStreamsRef = useRef(liveStreams);
  liveStreamsRef.current = liveStreams;

  const [togglingPause, setTogglingPause] = useState(false);
  const [queuePopoverOpen, setQueuePopoverOpen] = useState(false);
  const [queueBusyId, setQueueBusyId] = useState<string | null>(null);
  const [sgSetup, setSgSetup] = useState<SessionGraphSetupResponse | null>(null);
  const [sgSyncing, setSgSyncing] = useState(false);
  const [sgProgress, setSgProgress] = useState<SessionGraphProgressPayload | null>(null);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [wizardDismissed, setWizardDismissed] = useState(false);
  const [onboardingOpen, setOnboardingOpen] = useState<boolean>(() => {
    if (typeof window === "undefined") return false;
    try {
      return window.localStorage.getItem(ONBOARDING_DONE_KEY) !== "1";
    } catch {
      return false;
    }
  });
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckResult | null>(null);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [installingUpdate, setInstallingUpdate] = useState(false);
  const [updateProgress, setUpdateProgress] = useState<UpdateProgressPayload | null>(null);
  const [peerAvatars, setPeerAvatars] = useState<Record<string, string>>({});
  const [sidebarCollapsed, setSidebarCollapsed] = useState<boolean>(() => {
    if (typeof window === "undefined") return false;
    try {
      return window.localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === "1";
    } catch {
      return false;
    }
  });
  const setupCheckedRef = useRef(false);
  const selectedRoomRef = useRef(selectedRoomId);
  selectedRoomRef.current = selectedRoomId;
  const sidebarCollapsedRef = useRef(sidebarCollapsed);
  sidebarCollapsedRef.current = sidebarCollapsed;
  const knownHarnessesRef = useRef<Map<
    string,
    { installed: boolean; applied: boolean }
  > | null>(null);
  const promptedNewHarnessesRef = useRef<Set<string>>(new Set());
  const lastWakeDetectAtRef = useRef<number>(0);

  const getSidebarNavBtn = useCallback((tab: NavTab): HTMLButtonElement | null => {
    return tab === "settings" ? sidebarSettingsRef.current : (navItemRefs.current[tab] ?? null);
  }, []);

  const toggleSidebar = useCallback(() => {
    const currentlyCollapsed = sidebarCollapsedRef.current;
    const fromRects: Partial<Record<NavTab, DOMRect>> = {};
    for (const tab of TAB_ORDER) {
      const btn = currentlyCollapsed
        ? (topNavItemRefs.current[tab] ?? null)
        : getSidebarNavBtn(tab);
      if (btn) {
        fromRects[tab] = btn.getBoundingClientRect();
      }
    }
    const direction = currentlyCollapsed ? "to-sidebar" : "to-top";
    pendingFlipRef.current = { direction, rects: fromRects };
    setNavAnimPhase(direction);

    const next = !currentlyCollapsed;
    try {
      window.localStorage.setItem(SIDEBAR_COLLAPSED_KEY, next ? "1" : "0");
    } catch {
      // Ignore storage errors
    }
    setSidebarCollapsed(next);
  }, [getSidebarNavBtn]);

  useLayoutEffect(() => {
    const flip = pendingFlipRef.current;
    pendingFlipRef.current = null;
    if (!flip) return;

    if (navAnimTimerRef.current !== null) {
      window.clearTimeout(navAnimTimerRef.current);
      navAnimTimerRef.current = null;
    }

    if (
      typeof window !== "undefined" &&
      window.matchMedia?.("(prefers-reduced-motion: reduce)").matches
    ) {
      setNavAnimPhase(null);
      return;
    }

    if (flip.direction === "to-top") {
      TAB_ORDER.forEach((tab, idx) => {
        const el = topNavItemRefs.current[tab];
        const from = flip.rects[tab];
        if (!el || !from) return;
        const to = el.getBoundingClientRect();
        const dx = from.left - to.left;
        const dy = Math.min(Math.max(from.top - to.top, 24), 260);
        el.getAnimations?.().forEach((a) => a.cancel());
        el.animate(
          [
            {
              transform: `translate3d(${dx}px, ${dy}px, 0) scale(0.95)`,
              opacity: 0.15,
            },
            {
              transform: "translate3d(0, 0, 0) scale(1)",
              opacity: 1,
            },
          ],
          {
            duration: 360,
            delay: idx * 22,
            easing: "cubic-bezier(0.22, 1, 0.36, 1)",
            fill: "backwards",
          }
        );
      });
      navAnimTimerRef.current = window.setTimeout(() => {
        navAnimTimerRef.current = null;
        setNavAnimPhase(null);
      }, 520);
    } else {
      TAB_ORDER.forEach((tab, idx) => {
        const el = getSidebarNavBtn(tab);
        const from = flip.rects[tab];
        if (!el || !from) return;
        const to = el.getBoundingClientRect();
        const dx = from.left - to.left;
        const dy = Math.max(Math.min(from.top - to.top, -24), -260);
        el.getAnimations?.().forEach((a) => a.cancel());
        el.animate(
          [
            {
              transform: `translate3d(${dx}px, ${dy}px, 0) scale(0.95)`,
              opacity: 0.2,
            },
            {
              transform: "translate3d(0, 0, 0) scale(1)",
              opacity: 1,
            },
          ],
          {
            duration: 340,
            delay: idx * 20,
            easing: "cubic-bezier(0.22, 1, 0.36, 1)",
            fill: "backwards",
          }
        );
      });
      navAnimTimerRef.current = window.setTimeout(() => {
        navAnimTimerRef.current = null;
        setNavAnimPhase(null);
      }, 450);
    }
  }, [sidebarCollapsed, getSidebarNavBtn]);

  useEffect(() => {
    return () => {
      if (navAnimTimerRef.current !== null) {
        window.clearTimeout(navAnimTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    const onKeyDown = (ev: KeyboardEvent) => {
      if (
        (ev.metaKey || ev.ctrlKey) &&
        !ev.altKey &&
        !ev.shiftKey &&
        ev.key.toLowerCase() === "b"
      ) {
        const target = ev.target as HTMLElement | null;
        if (
          target instanceof HTMLInputElement ||
          target instanceof HTMLTextAreaElement ||
          target instanceof HTMLSelectElement ||
          target?.isContentEditable
        ) {
          return;
        }
        ev.preventDefault();
        toggleSidebar();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [toggleSidebar]);

  const switchTab = useCallback((next: NavTab) => {
    setActiveTab((prev) => {
      if (prev === next) return prev;
      const prevIdx = TAB_ORDER.indexOf(prev);
      const nextIdx = TAB_ORDER.indexOf(next);
      setTabDirection(nextIdx >= prevIdx ? "down" : "up");
      return next;
    });
  }, []);

  const refreshPeerAvatars = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const avatars = await invoke<Record<string, string>>("get_peer_avatars");
      if (avatars) {
        setPeerAvatars(avatars);
      }
    } catch {
      // Ignore outside Tauri
    }
  }, []);

  useEffect(() => {
    void refreshPeerAvatars();
  }, [refreshPeerAvatars]);

  const applyHarnessesSnapshot = useCallback(
    (det: HarnessDetection[], notifyNew: boolean) => {
      setHarnesses(det);
      const prevMap = knownHarnessesRef.current;
      const nextMap = new Map<string, { installed: boolean; applied: boolean }>();
      const newlyInstalled: HarnessDetection[] = [];

      for (const h of det) {
        nextMap.set(h.id, { installed: h.installed, applied: h.applied });
        if (!h.installed || h.applied) {
          promptedNewHarnessesRef.current.delete(h.id);
        }
        if (prevMap) {
          const prev = prevMap.get(h.id);
          if (prev && !prev.installed && h.installed) {
            newlyInstalled.push(h);
          }
        }
      }
      knownHarnessesRef.current = nextMap;

      if (newlyInstalled.length > 0) {
        void refreshPeerAvatars();
      }

      if (!notifyNew || newlyInstalled.length === 0) return;

      const unappliedNew = newlyInstalled.filter(
        (h) => !h.applied && !promptedNewHarnessesRef.current.has(h.id)
      );
      if (unappliedNew.length === 0) return;

      for (const h of unappliedNew) {
        promptedNewHarnessesRef.current.add(h.id);
      }
      const names = unappliedNew
        .map((h) => getHarnessLabel(t, h.id) || h.name)
        .join("、");
      toast.info(fmt(t.harnesses.newInstalledToastTitle, { names }), {
        description: t.harnesses.newInstalledToastDesc,
        duration: 10000,
        action: {
          label: t.harnesses.goConfigure,
          onClick: () => setActiveTab("harnesses"),
        },
      });
    },
    [refreshPeerAvatars, t]
  );

  const refreshHarnesses = useCallback(
    async (notifyNew = true) => {
      try {
        const det = await api.listHarnesses();
        applyHarnessesSnapshot(det, notifyNew);
      } catch {
        // Keep previously known harness detection state
      }
    },
    [applyHarnessesSnapshot]
  );

  const refreshFederation = useCallback(async (opts?: { checkUpdate?: boolean }) => {
    try {
      const fed = await api.getFederationStatus(opts);
      setFederationStatus(fed);
    } catch {
      // ignore when federation status unavailable
    }
  }, []);

  const refreshAll = useCallback(
    async (opts?: { includeSessions?: boolean; passive?: boolean }) => {
      if (refreshInFlightRef.current) return;
      refreshInFlightRef.current = true;
      const includeSessions = opts?.includeSessions ?? true;
      const passive = opts?.passive ?? false;
      try {
        const [h, st, rms, delivs, gls, fed] = await Promise.all([
          api.healthz(),
          api.status({ passive }),
          passive && sleepingRef.current
            ? Promise.resolve(null)
            : api.listRooms().catch(() => null),
          passive && sleepingRef.current
            ? Promise.resolve(null)
            : api.listDeliveries().catch(() => null),
          passive && sleepingRef.current
            ? Promise.resolve(null)
            : api.listGoals().catch(() => null),
          passive && sleepingRef.current
            ? Promise.resolve(null)
            : api.getFederationStatus().catch(() => null),
        ]);
        setHealth(h);
        setPaused(st.paused);
        setUptimeSecs(st.uptime_secs);
        setPeers(st.peers);
        if (typeof st.sleeping === "boolean") {
          setSleeping(st.sleeping);
        }
        if (typeof st.idle_sleep_minutes === "number") {
          setIdleSleepMinutes(st.idle_sleep_minutes);
        }
        if (rms) setRooms(rms);
        if (delivs) setDeliveries(delivs);
        if (gls) setGoals(gls);
        if (fed) setFederationStatus(fed);
        setOnline(true);
        setReconnecting(false);
        setAuthSyncing(false);

        if (includeSessions && !st.sleeping) {
          // Only query local online peers here; remote federated peers update on-demand / via WS
          // so periodic refreshes never fan out cross-machine RPC storms.
          const localOnlinePeers = st.peers.filter(
            (p) => p.endpoint.kind === "local" && p.online
          );
          if (localOnlinePeers.length > 0) {
            const sessionLists = await Promise.all(
              localOnlinePeers.map((p) =>
                api.listPeerSessions(p.id).catch(() => [] as SessionRef[])
              )
            );
            const fetchedIds = new Set(localOnlinePeers.map((p) => p.id));
            const flat = sessionLists.flat();
            setSessions((prev) => [
              ...prev.filter((s) => !fetchedIds.has(s.peer_id)),
              ...flat,
            ]);
          }
        }

        if (rms) {
          const activeFallbackRoom = rms.find((r) => !r.archived)?.id ?? "";
          const targetRoom =
            rms.length === 0
              ? ""
              : rms.some((r) => r.id === selectedRoomRef.current)
                ? selectedRoomRef.current
                : activeFallbackRoom;

          if (targetRoom !== selectedRoomRef.current) {
            setSelectedRoomId(targetRoom);
          }
          if (targetRoom && !st.sleeping) {
            const msgs = await api.listRoomMessages(targetRoom).catch(() => [] as ChatMessage[]);
            setMessages((prev) => {
              const other = prev.filter((m) => m.room_id !== targetRoom);
              return [...other, ...msgs];
            });
          }
        }
      } catch (err) {
        if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
          setAuthSyncing(true);
        } else {
          setAuthSyncing(false);
        }
        setOnline(false);
        setReconnecting(true);
      } finally {
        refreshInFlightRef.current = false;
      }
    },
    []
  );

  // Load messages when user switches rooms
  useEffect(() => {
    if (!online || !selectedRoomId) return;
    let cancelled = false;
    api
      .listRoomMessages(selectedRoomId)
      .then((msgs) => {
        if (cancelled) return;
        setMessages((prev) => {
          const other = prev.filter((m) => m.room_id !== selectedRoomId);
          return [...other, ...msgs];
        });
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [online, selectedRoomId]);

  // Initialize daemon URLs, initial fetch, and WebSocket listener
  useEffect(() => {
    let disposed = false;
    let ws: WebSocket | null = null;
    let reconnectTimer: number | null = null;
    let backoffMs = 1000;

    const connectWs = async () => {
      if (disposed) return;
      if (isTauriEnv() && (!getAuthToken() || !hasAdminToken())) {
        await initDaemonUrls();
        if (disposed) return;
      }
      try {
        ws = new WebSocket(getWsUrl());
      } catch {
        scheduleReconnect();
        return;
      }

      ws.onopen = () => {
        backoffMs = 1000;
        wsConnectedRef.current = true;
        setOnline(true);
        setReconnecting(false);
        setAuthSyncing(false);
        void refreshAll({ includeSessions: false, passive: true });
      };

      ws.onmessage = (ev) => {
        try {
          const parsed = JSON.parse(String(ev.data)) as WsUiEvent;
          switch (parsed.type) {
            case "snapshot": {
              const snap = parsed.payload;
              setPaused(snap.paused);
              setPeers(snap.peers);
              setSessions(snap.sessions);
              setRooms(snap.rooms);
              setDeliveries(snap.deliveries);
              if (snap.goals) {
                setGoals(snap.goals);
              }
              if (typeof snap.sleeping === "boolean") {
                setSleeping(snap.sleeping);
              }
              if (typeof snap.idle_sleep_minutes === "number") {
                setIdleSleepMinutes(snap.idle_sleep_minutes);
              }
              if (snap.rooms.length === 0) {
                if (selectedRoomRef.current !== "") {
                  setSelectedRoomId("");
                }
              } else if (!snap.rooms.some((r) => r.id === selectedRoomRef.current)) {
                const nextActive = snap.rooms.find((r) => !r.archived)?.id ?? "";
                setSelectedRoomId(nextActive);
              }
              break;
            }
            case "peer_updated": {
              const peer = parsed.payload;
              setPeers((prev) => {
                const idx = prev.findIndex((p) => p.id === peer.id);
                if (idx === -1) return [...prev, peer];
                const next = [...prev];
                next[idx] = peer;
                return next;
              });
              break;
            }
            case "session_updated": {
              const sess = parsed.payload;
              setSessions((prev) => {
                const idx = prev.findIndex(
                  (s) => s.peer_id === sess.peer_id && s.session_id === sess.session_id
                );
                if (idx === -1) return [sess, ...prev];
                const next = [...prev];
                next[idx] = sess;
                return next;
              });
              if (sess.run_state === "idle" || sess.run_state === "offline") {
                setLiveStreams((prev) => {
                  let changed = false;
                  const next: Record<string, LiveStreamState> = {};
                  for (const [k, s] of Object.entries(prev)) {
                    if (s.peer_id === sess.peer_id && s.session_id === sess.session_id) {
                      changed = true;
                    } else {
                      next[k] = s;
                    }
                  }
                  return changed ? next : prev;
                });
              }
              if (sess.run_state !== "waiting_approval") {
                setApprovalAlerts((prev) => {
                  const filtered = prev.filter(
                    (a) => !(a.peer_id === sess.peer_id && a.session_id === sess.session_id)
                  );
                  return filtered.length === prev.length ? prev : filtered;
                });
              }
              break;
            }
            case "sessions_batch": {
              const batch = parsed.payload;
              setSessions((prev) => [
                ...batch.sessions,
                ...prev.filter((s) => s.peer_id !== batch.peer_id),
              ]);
              const inactiveIds = new Set(
                batch.sessions
                  .filter((s) => s.run_state === "idle" || s.run_state === "offline")
                  .map((s) => s.session_id)
              );
              if (inactiveIds.size > 0) {
                setLiveStreams((prev) => {
                  let changed = false;
                  const next: Record<string, LiveStreamState> = {};
                  for (const [k, s] of Object.entries(prev)) {
                    if (s.peer_id === batch.peer_id && inactiveIds.has(s.session_id)) {
                      changed = true;
                    } else {
                      next[k] = s;
                    }
                  }
                  return changed ? next : prev;
                });
              }
              break;
            }
            case "room_updated": {
              const room = parsed.payload;
              setRooms((prev) => {
                const idx = prev.findIndex((r) => r.id === room.id);
                if (idx === -1) return [room, ...prev];
                const next = [...prev];
                next[idx] = room;
                return next;
              });
              break;
            }
            case "room_deleted": {
              const deletedId = parsed.payload.id;
              setRooms((prev) => {
                const remaining = prev.filter((r) => r.id !== deletedId);
                if (selectedRoomRef.current === deletedId) {
                  setSelectedRoomId(remaining[0]?.id ?? "");
                }
                return remaining;
              });
              setMessages((prev) => prev.filter((m) => m.room_id !== deletedId));
              break;
            }
            case "message_created": {
              const msg = parsed.payload;
              setMessages((prev) => {
                if (prev.some((m) => m.id === msg.id)) return prev;
                return [...prev, msg];
              });
              const currentStreams = liveStreamsRef.current;
              const matchedKeys: string[] = [];
              let capturedSteps: WorkRecordStep[] = [];
              for (const [k, s] of Object.entries(currentStreams)) {
                if (s.room_id === msg.room_id && s.peer_id === msg.from_peer) {
                  const sessionMatch =
                    Boolean(msg.from_session) && s.session_id === msg.from_session;
                  const replyMatch =
                    Boolean(msg.reply_to) && s.message_id === msg.reply_to;
                  if (sessionMatch || replyMatch) {
                    matchedKeys.push(k);
                    if (s.steps.length > capturedSteps.length) {
                      capturedSteps = s.steps;
                    }
                  }
                }
              }
              if (capturedSteps.length > 0) {
                setRecentWorkRecords((prev) => ({
                  ...prev,
                  [msg.id]: capturedSteps,
                }));
              }
              if (matchedKeys.length > 0) {
                setLiveStreams((prev) => {
                  const next = { ...prev };
                  for (const k of matchedKeys) delete next[k];
                  return next;
                });
              }
              setRooms((prev) => {
                const existing = prev.find((r) => r.id === msg.room_id);
                if (existing) {
                  return prev.map((r) =>
                    r.id === msg.room_id ? { ...r, updated_at: msg.created_at } : r
                  );
                }
                return [
                  {
                    id: msg.room_id,
                    title: msg.room_id,
                    created_at: msg.created_at,
                    updated_at: msg.created_at,
                  },
                  ...prev,
                ];
              });
              break;
            }
            case "delivery_updated": {
              const deliv = parsed.payload;
              setDeliveries((prev) => {
                const idx = prev.findIndex((d) => d.id === deliv.id);
                if (idx === -1) return [deliv, ...prev];
                const next = [...prev];
                next[idx] = deliv;
                return next;
              });
              break;
            }
            case "stream_delta": {
              const delta = parsed.payload;
              if (!delta.room_id?.trim()) break;
              if (delta.kind === "status" && delta.is_error === true && delta.delta.trim()) {
                toast.error(`${delta.peer_id}: ${delta.delta.trim()}`);
              }
              setLiveStreams((prev) => mergeStreamDelta(prev, delta));
              break;
            }
            case "approval_blocked": {
              if (!parsed.payload.room_id?.trim()) break;
              setApprovalAlerts((prev) => [...prev.slice(-4), parsed.payload]);
              break;
            }
            case "pause_changed": {
              setPaused(parsed.payload.paused);
              break;
            }
            case "sleep_changed": {
              setSleeping(Boolean(parsed.payload.sleeping));
              setIdleSleepMinutes(parsed.payload.idle_sleep_minutes);
              break;
            }
            case "session_graph_progress": {
              const prog = parsed.payload;
              setSgProgress(prog);
              if (prog.phase === "done" || prog.phase === "error") {
                setSgSyncing(false);
                void api
                  .sessionGraphSetup()
                  .then((st) => setSgSetup(st))
                  .catch(() => {});
              } else {
                setSgSyncing(true);
              }
              break;
            }
            case "goal_updated": {
              const detail = parsed.payload;
              setGoals((prev) => {
                const idx = prev.findIndex((g) => g.goal.id === detail.goal.id);
                if (idx === -1) return [detail, ...prev];
                const next = [...prev];
                next[idx] = detail;
                return next;
              });
              const hasAttentionTask = detail.tasks.some(
                (tk) => tk.status === "needs_input" || tk.status === "needs_review"
              );
              const terminalOrCleared =
                detail.goal.status === "cancelled" ||
                detail.goal.status === "paused" ||
                detail.goal.status === "completed" ||
                detail.goal.status === "failed" ||
                (detail.goal.status === "active" && !hasAttentionTask);
              if (terminalOrCleared) {
                dismissGoalToasts(detail.goal.id);
              }
              break;
            }
            case "goal_deleted": {
              const deletedId = parsed.payload.id;
              setGoals((prev) => prev.filter((g) => g.goal.id !== deletedId));
              setSelectedGoalId((prev) => (prev === deletedId ? "" : prev));
              dismissGoalToasts(deletedId);
              break;
            }
            case "goal_attention": {
              const attn = parsed.payload;
              const isActionable =
                attn.kind === "pending_approval" ||
                attn.kind === "needs_input" ||
                attn.kind === "needs_review";
              const title = `${attn.goal_title}${attn.task_title ? ` · ${attn.task_title}` : ""}`;
              const description = formatGoalAttentionToast(attn, tRef.current);
              const viewingSameGoal =
                activeTabRef.current === "goals" &&
                selectedGoalIdRef.current === attn.goal_id &&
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
                    label: tRef.current.goals.toastAction,
                    onClick: () => {
                      dismissGoalToasts(attn.goal_id);
                      setSelectedGoalId(attn.goal_id);
                      setActiveTab("goals");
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
                    if (granted) {
                      notif.sendNotification({
                        title: `Flock · ${title}`,
                        body: description,
                      });
                    }
                  })
                  .catch(() => {});
              }
              break;
            }
            case "command_logged": {
              if (activeTabRef.current === "logs") {
                setLiveCommandLog(parsed.payload);
              }
              break;
            }
            case "command_logs_cleared": {
              setLiveCommandLog(null);
              setCommandLogsClearSeq((c) => c + 1);
              break;
            }
            case "federation_updated": {
              void refreshFederation();
              break;
            }
            case "federation_lan_updated": {
              setFederationStatus((prev) =>
                prev ? { ...prev, discovered_lan_nodes: parsed.payload } : prev
              );
              break;
            }
            case "federation_pair_requested": {
              const req = parsed.payload;
              void refreshFederation();
              toast.info(
                fmt(tRef.current.federation.pairToastTitle, { name: req.from_name }),
                {
                  description: fmt(tRef.current.federation.pairToastDesc, {
                    code: req.verification_code,
                    ip: req.from_ip || req.from_url,
                  }),
                  duration: 15000,
                  action: {
                    label: tRef.current.federation.viewFederationBtn,
                    onClick: () => setActiveTab("federation"),
                  },
                }
              );
              break;
            }
          }
        } catch {
          // Ignore malformed frame
        }
      };

      ws.onclose = () => {
        wsConnectedRef.current = false;
        if (disposed) return;
        setOnline(false);
        setReconnecting(true);
        void api
          .healthz()
          .then(async () => {
            if (disposed) return;
            setAuthSyncing(true);
            if (isTauriEnv()) {
              await initDaemonUrls();
            }
          })
          .catch(() => {
            if (!disposed) setAuthSyncing(false);
          });
        scheduleReconnect();
      };

      ws.onerror = () => {
        ws?.close();
      };
    };

    const scheduleReconnect = () => {
      if (disposed || reconnectTimer !== null) return;
      reconnectTimer = window.setTimeout(() => {
        reconnectTimer = null;
        backoffMs = Math.min(5000, Math.round(backoffMs * 1.5));
        void connectWs();
      }, backoffMs);
    };

    initDaemonUrls().then(() => {
      if (disposed) return;
      if (!isTauriEnv()) {
        setWebUnlockReady(true);
      }
      void refreshAll({ includeSessions: true, passive: true });
      void connectWs();
    });

    // Low-power background sync: pause when hidden/sleeping, avoid full peer-session scans,
    // and back off to 60s when WebSocket push is healthy.
    let lastPollAt = Date.now();
    const pollInterval = window.setInterval(() => {
      if (document.visibilityState === "hidden" || sleepingRef.current) return;
      const minGap = wsConnectedRef.current ? 60000 : 15000;
      if (Date.now() - lastPollAt < minGap) return;
      lastPollAt = Date.now();
      void refreshAll({ includeSessions: false, passive: true });
    }, 15000);

    return () => {
      disposed = true;
      window.clearInterval(pollInterval);
      if (reconnectTimer !== null) window.clearTimeout(reconnectTimer);
      ws?.close();
    };
  }, [refreshAll]);

  const notifiedUpdateVersionRef = useRef<string | null>(null);
  const postUpdateSyncTriggeredRef = useRef(false);
  const updateInfoRef = useRef<UpdateCheckResult | null>(null);
  updateInfoRef.current = updateInfo;
  const installingUpdateRef = useRef(false);

  const handleInstallUpdate = useCallback(async (overrideInfo?: UpdateCheckResult) => {
    if (installingUpdateRef.current) return;
    const target = overrideInfo ?? updateInfoRef.current;
    if (!isTauriEnv() || !target?.downloadUrl || !target?.assetName) return;
    installingUpdateRef.current = true;
    setInstallingUpdate(true);
    setUpdateProgress({
      stage: "downloading",
      downloadedBytes: 0,
      totalBytes: target.assetSize ?? null,
      percent: 0,
      message: "Preparing download...",
    });
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const res = await invoke<{ action: string; message: string }>("download_and_install_update", {
        downloadUrl: target.downloadUrl,
        assetName: target.assetName,
        sha256Url: target.sha256Url ?? null,
      });
      toast.success(res.message);
      if (res.action !== "restarting") {
        installingUpdateRef.current = false;
        setInstallingUpdate(false);
      }
    } catch (err) {
      installingUpdateRef.current = false;
      setInstallingUpdate(false);
      setUpdateProgress(null);
      toast.error(
        fmt(tRef.current.settings.update.installFailedToast, {
          err: err instanceof Error ? err.message : String(err),
        })
      );
    }
  }, []);

  const handleCheckUpdate = useCallback(async (silent = false) => {
    if (!isTauriEnv()) return;
    setCheckingUpdate(true);
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const res = await invoke<UpdateCheckResult>("check_app_update");
      updateInfoRef.current = res;
      setUpdateInfo(res);
      if (res.hasUpdate) {
        const shouldNotify =
          !silent || notifiedUpdateVersionRef.current !== res.latestVersion;
        if (shouldNotify) {
          notifiedUpdateVersionRef.current = res.latestVersion;
          const canOneClick = Boolean(res.canInstallInApp && res.downloadUrl && res.assetName);
          toast.info(
            fmt(tRef.current.settings.update.availableToast, { version: res.latestVersion }),
            {
              duration: 12000,
              action: {
                label: canOneClick
                  ? tRef.current.settings.update.updateNowAction
                  : tRef.current.settings.update.viewUpdateAction,
                onClick: () => {
                  setActiveTab("settings");
                  if (canOneClick) {
                    void handleInstallUpdate(res);
                  }
                },
              },
            }
          );
        }
      } else if (!silent) {
        toast.success(fmt(tRef.current.settings.update.upToDateToast, { version: res.currentVersion }));
      }
    } catch (err) {
      if (!silent) {
        toast.error(
          fmt(tRef.current.settings.update.checkFailedToast, {
            err: err instanceof Error ? err.message : String(err),
          })
        );
      }
    } finally {
      setCheckingUpdate(false);
    }
  }, [handleInstallUpdate]);

  const handleOpenExternalUrl = useCallback(async (url: string) => {
    if (!url) return;
    if (isTauriEnv()) {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        await invoke("open_external_url", { url });
        return;
      } catch {
        // fallback below
      }
    }
    window.open(url, "_blank", "noopener,noreferrer");
  }, []);

  useEffect(() => {
    if (!isTauriEnv()) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;

    void import("@tauri-apps/api/event").then(({ listen }) =>
      listen<UpdateProgressPayload>("app-update-progress", (event) => {
        if (!disposed) {
          setUpdateProgress(event.payload);
        }
      }).then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlisten = fn;
        }
      })
    );

    const startupTimer = window.setTimeout(() => {
      if (!disposed) {
        void handleCheckUpdate(true);
      }
    }, 3000);

    return () => {
      disposed = true;
      window.clearTimeout(startupTimer);
      if (unlisten) unlisten();
    };
  }, [handleCheckUpdate]);

  // Refresh harness detection once when daemon comes online (instead of every 10s poll)
  // and run one-shot silent post-update `apply all` + `doctor` sync when app version changed.
  useEffect(() => {
    if (!online) return;
    lastWakeDetectAtRef.current = Date.now();
    void refreshHarnesses(true);

    if (!isTauriEnv() || postUpdateSyncTriggeredRef.current) return;
    postUpdateSyncTriggeredRef.current = true;

    let cancelled = false;
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        const res = await invoke<PostUpdateSyncResult>("run_post_update_sync");
        if (cancelled || !res?.ran) return;
        void refreshHarnesses(false);
        if (!res.applyOk) {
          toast.error(
            fmt(tRef.current.settings.update.postUpdateApplyFailedTitle, {
              version: res.currentVersion,
            }),
            {
              description: res.applyError || tRef.current.settings.update.postUpdateCheckHint,
              duration: 12000,
              action: {
                label: tRef.current.harnesses.goConfigure,
                onClick: () => setActiveTab("harnesses"),
              },
            }
          );
        } else if (!res.doctorOk && res.failedChecks.length > 0) {
          const preview = res.failedChecks.slice(0, 2).join(" · ");
          toast.warning(
            fmt(tRef.current.settings.update.postUpdateDoctorWarnTitle, {
              version: res.currentVersion,
              count: String(res.failedChecks.length),
            }),
            {
              description: `${preview} — ${tRef.current.settings.update.postUpdateCheckHint}`,
              duration: 12000,
              action: {
                label: tRef.current.harnesses.goConfigure,
                onClick: () => setActiveTab("harnesses"),
              },
            }
          );
        }
        if (res.irohUpdateTriggered) {
          const ver = res.irohUpdateTargetVersion?.replace(/^v/i, "");
          toast.info(
            ver
              ? fmt(tRef.current.federation.irohPostUpdateSyncToastVersion, { version: ver })
              : tRef.current.federation.irohPostUpdateSyncToast,
            { duration: 8000 }
          );
          void refreshFederation();
        }
      } catch {
        if (!cancelled) {
          postUpdateSyncTriggeredRef.current = false;
        }
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [online, refreshHarnesses, refreshFederation]);

  // Re-detect harnesses whenever the window is brought back into focus / un-minimized
  useEffect(() => {
    if (!online) return;
    const triggerWakeScan = () => {
      if (document.visibilityState === "hidden" || sleepingRef.current) return;
      const now = Date.now();
      if (now - lastWakeDetectAtRef.current < 5000) return;
      lastWakeDetectAtRef.current = now;
      void refreshAll({ includeSessions: false, passive: true });
      void refreshHarnesses(true);
    };
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        triggerWakeScan();
      }
    };
    window.addEventListener("focus", triggerWakeScan);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      window.removeEventListener("focus", triggerWakeScan);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [online, refreshHarnesses]);

  // First-run SessionGraph onboarding check when daemon comes online
  useEffect(() => {
    if (!online) return;
    let cancelled = false;
    api
      .sessionGraphSetup()
      .then((setup) => {
        if (cancelled) return;
        setSgSetup(setup);
        if (setup.syncing) {
          setSgSyncing(true);
        }
        if (setup.progress) {
          setSgProgress(setup.progress);
        }
        if (!setupCheckedRef.current && !onboardingOpen) {
          setupCheckedRef.current = true;
          if (!setup.initialized && !wizardDismissed) {
            setWizardOpen(true);
          }
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [online, wizardDismissed, onboardingOpen]);

  // Polling fallback while SessionGraph sync is running
  useEffect(() => {
    if (!online || !sgSyncing) return;
    let cancelled = false;
    const poll = () => {
      void api
        .sessionGraphSyncStatus()
        .then((res) => {
          if (cancelled) return;
          if (res.progress) {
            setSgProgress(res.progress);
          }
          if (!res.syncing) {
            setSgSyncing(false);
            void api
              .sessionGraphSetup()
              .then((st) => {
                if (!cancelled) setSgSetup(st);
              })
              .catch(() => {});
          }
        })
        .catch(() => {});
    };
    const timer = window.setInterval(poll, 450);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [online, sgSyncing]);

  const visiblePeers = useMemo(() => {
    if (harnesses.length === 0) return peers;
    const byKind = new Map<HarnessKind, HarnessDetection>();
    for (const h of harnesses) {
      byKind.set(getHarnessMeta(h.id).kind, h);
    }
    return peers.filter((p) => {
      if (p.endpoint.kind !== "local" || p.harness_kind === "remote") {
        return true;
      }
      const det = byKind.get(p.harness_kind);
      if (!det) return true;
      return (
        det.installed ||
        det.applied ||
        p.online ||
        p.active_sessions > 0 ||
        p.queued_deliveries > 0
      );
    });
  }, [peers, harnesses]);

  const peersOnlineCount = useMemo(
    () => visiblePeers.filter((p) => p.online).length,
    [visiblePeers]
  );

  const pendingDeliveriesCount = useMemo(
    () =>
      deliveries.filter(
        (d) =>
          d.status === "queued" ||
          d.status === "waiting_idle" ||
          d.status === "debouncing" ||
          d.status === "dispatched"
      ).length,
    [deliveries]
  );

  const queueAttentionDeliveries = useMemo(
    () =>
      deliveries
        .filter(
          (d) =>
            d.status === "queued" ||
            d.status === "waiting_idle" ||
            d.status === "debouncing" ||
            d.status === "dispatched" ||
            d.status === "failed" ||
            d.status === "cancelled"
        )
        .sort((a, b) => b.updated_at - a.updated_at)
        .slice(0, 20),
    [deliveries]
  );

  const activeRoomsCount = useMemo(
    () => rooms.filter((r) => !r.archived).length,
    [rooms]
  );

  const goalsAttentionCount = useMemo(() => {
    let count = 0;
    for (const d of goals) {
      if (d.goal.status === "cancelled" || d.goal.status === "completed") {
        continue;
      }
      if (d.goal.status === "pending_approval") count += 1;
      for (const tk of d.tasks) {
        if (
          tk.status === "needs_input" ||
          tk.status === "needs_review" ||
          tk.status === "failed"
        ) {
          count += 1;
        }
      }
    }
    return count;
  }, [goals]);

  const pendingPairCount = useMemo(
    () =>
      (federationStatus?.pending_pair_requests ?? []).filter(
        (r) => r.status === "pending"
      ).length,
    [federationStatus]
  );

  const currentRoomGoal = useMemo(() => {
    const rm = rooms.find((r) => r.id === selectedRoomId);
    if (!rm?.goal_id) return null;
    return goals.find((g) => g.goal.id === rm.goal_id) ?? null;
  }, [rooms, selectedRoomId, goals]);

  const handleControlGoal = async (goalId: string, req: GoalControlRequest) => {
    const updated = await api.controlGoal(goalId, req);
    setGoals((prev) => {
      const idx = prev.findIndex((g) => g.goal.id === updated.goal.id);
      if (idx === -1) return [updated, ...prev];
      const next = [...prev];
      next[idx] = updated;
      return next;
    });
  };

  const handleDeleteGoal = async (goalId: string) => {
    await api.deleteGoal(goalId);
    setGoals((prev) => prev.filter((g) => g.goal.id !== goalId));
    setSelectedGoalId((prev) => (prev === goalId ? "" : prev));
  };

  useLayoutEffect(() => {
    const updateIndicator = () => {
      const rail = navRailRef.current;
      const btn = navItemRefs.current[activeTab];
      if (!rail || !btn) {
        setNavIndicator((prev) => (prev.ready ? { ...prev, ready: false } : prev));
        return;
      }
      const railRect = rail.getBoundingClientRect();
      const btnRect = btn.getBoundingClientRect();
      setNavIndicator({
        top: btnRect.top - railRect.top,
        height: btn.offsetHeight,
        ready: true,
      });
    };

    updateIndicator();
    window.addEventListener("resize", updateIndicator);
    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined" && navRailRef.current) {
      ro = new ResizeObserver(updateIndicator);
      ro.observe(navRailRef.current);
    }
    return () => {
      window.removeEventListener("resize", updateIndicator);
      ro?.disconnect();
    };
  }, [activeTab, t, activeRoomsCount, goalsAttentionCount, pendingDeliveriesCount, visiblePeers.length, sidebarCollapsed, navAnimPhase]);

  const handleTogglePause = async () => {
    setTogglingPause(true);
    try {
      const res = paused ? await api.resume() : await api.pause();
      setPaused(res.paused);
      await refreshAll();
    } finally {
      setTogglingPause(false);
    }
  };

  const handleSavePeer = async (peer: PeerProfile) => {
    await api.updatePeer(peer.id, peer);
    await refreshAll();
  };

  const handleDeletePeer = async (id: string) => {
    await api.deletePeer(id);
    await refreshAll();
  };

  const handleCancelDelivery = async (id: string) => {
    await api.cancelDelivery(id);
    await refreshAll();
  };

  const handleRetryDelivery = async (id: string) => {
    await api.retryDelivery(id);
    await refreshAll();
  };

  const handleUpdateRoom = async (id: string, body: UpdateRoomRequest) => {
    await api.updateRoom(id, body);
    await refreshAll();
  };

  const handleDeleteRoom = async (id: string) => {
    await api.deleteRoom(id);
    await refreshAll();
  };

  const handleOpenWizard = () => {
    setWizardOpen(true);
  };

  const handleCloseWizard = () => {
    setWizardOpen(false);
    setWizardDismissed(true);
  };

  const handleOpenSearchFromWizard = () => {
    setWizardOpen(false);
    setWizardDismissed(true);
    switchTab("sessiongraph");
  };

  const syncPercent = useMemo(() => {
    if (!sgProgress) return 0;
    if (sgProgress.phase === "done") return 100;
    if (sgProgress.phase === "writing") return 96;
    if (sgProgress.total_sessions <= 0) return 12;
    return Math.max(
      8,
      Math.min(
        94,
        Math.round(
          (sgProgress.processed_sessions / sgProgress.total_sessions) * 86
        ) + 8
      )
    );
  }, [sgProgress]);

  const tauriEnv = isTauriEnv();
  const isMacTauri =
    tauriEnv &&
    typeof navigator !== "undefined" &&
    /Mac/i.test(navigator.platform || navigator.userAgent);
  const meta = t.app.tabs[activeTab];
  const topNavItems: Array<{
    id: NavTab;
    label: string;
    icon: React.ReactNode;
    badge?: number | null;
  }> = [
    {
      id: "rooms",
      label: t.app.tabs.rooms.nav,
      icon: <MessageSquare size={14} />,
      badge: activeRoomsCount > 0 ? activeRoomsCount : null,
    },
    {
      id: "goals",
      label: t.app.tabs.goals.nav,
      icon: <Target size={14} />,
      badge: goalsAttentionCount > 0 ? goalsAttentionCount : null,
    },
    {
      id: "sessiongraph",
      label: t.app.tabs.sessiongraph.nav,
      icon: <Brain size={14} />,
    },
    {
      id: "roster",
      label: t.app.tabs.roster.nav,
      icon: <Users size={14} />,
      badge: visiblePeers.length,
    },
    {
      id: "federation",
      label: t.app.tabs.federation.nav,
      icon: <Globe size={14} />,
      badge: pendingPairCount > 0 ? pendingPairCount : null,
    },
    {
      id: "harnesses",
      label: t.app.tabs.harnesses.nav,
      icon: <Plug size={14} />,
    },
    {
      id: "mcp",
      label: t.app.tabs.mcp.nav,
      icon: <Server size={14} />,
    },
    {
      id: "skills",
      label: t.app.tabs.skills.nav,
      icon: <Sparkles size={14} />,
    },
    {
      id: "logs",
      label: t.app.tabs.logs.nav,
      icon: <Terminal size={14} />,
    },
    {
      id: "settings",
      label: t.app.tabs.settings.nav,
      icon: <Settings size={14} />,
    },
  ];

  const showWebUnlockCard =
    !tauriEnv && webUnlockReady && (!getAuthToken() || authSyncing);

  if (showWebUnlockCard) {
    return (
      <div
        style={{
          position: "fixed",
          inset: 0,
          display: "grid",
          placeItems: "center",
          padding: 24,
          background: "var(--bg-canvas)",
          color: "var(--text-primary)",
        }}
      >
        <form
          className="card"
          style={{
            width: "100%",
            maxWidth: 440,
            display: "flex",
            flexDirection: "column",
            gap: 14,
            padding: 24,
          }}
          onSubmit={(e) => {
            e.preventDefault();
            const tok = webUnlockInput.trim();
            if (!tok) return;
            setWebSessionToken(tok, true);
            setWebUnlockInput("");
            setAuthSyncing(false);
            void refreshAll();
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <div className="brand-mark" aria-hidden="true">
              <img src={flockLogoUrl} alt="" className="brand-mark-img" draggable={false} />
            </div>
            <div>
              <div style={{ fontWeight: 700, fontSize: "var(--text-md)" }}>
                {t.app.webUnlockTitle}
              </div>
              <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                {t.app.webUnlockHint}
              </div>
            </div>
          </div>
          <div style={{ fontSize: "var(--text-sm)", color: "var(--text-secondary)", lineHeight: 1.55 }}>
            {t.app.webUnlockDesc}
          </div>
          <input
            type="password"
            className="input mono"
            placeholder={t.app.webUnlockPlaceholder}
            value={webUnlockInput}
            onChange={(e) => setWebUnlockInput(e.target.value)}
            autoFocus
          />
          <button
            type="submit"
            className="btn btn-primary"
            disabled={!webUnlockInput.trim()}
          >
            {t.app.webUnlockBtn}
          </button>
        </form>
      </div>
    );
  }

  return (
    <UiTooltipProvider>
      <div
        className={`app-shell ${isMacTauri ? "tauri-overlay" : ""} ${
          sidebarCollapsed ? "sidebar-collapsed" : ""
        } ${navAnimPhase ? `nav-anim-${navAnimPhase}` : ""}`}
      >
      <header
        className="topbar"
        data-tauri-drag-region={tauriEnv ? "" : undefined}
      >
        <div
          className="topbar-brand-slot"
          data-tauri-drag-region={tauriEnv ? "" : undefined}
        >
          <UiTooltip
            content={`${sidebarCollapsed ? t.app.expandSidebar : t.app.collapseSidebar} (${isMacTauri ? "⌘B" : "Ctrl+B"})`}
            side="bottom"
          >
            <button
              type="button"
              className="sidebar-toggle-btn"
              aria-label={sidebarCollapsed ? t.app.expandSidebar : t.app.collapseSidebar}
              aria-expanded={!sidebarCollapsed}
              onClick={toggleSidebar}
            >
              {sidebarCollapsed ? <PanelLeftOpen size={15} /> : <PanelLeftClose size={15} />}
            </button>
          </UiTooltip>
          <div
            className="brand"
            data-tauri-drag-region={tauriEnv ? "" : undefined}
          >
            <div
              className="brand-mark"
              aria-hidden="true"
              data-tauri-drag-region={tauriEnv ? "" : undefined}
            >
              <img
                src={flockLogoUrl}
                alt=""
                className="brand-mark-img"
                draggable={false}
                data-tauri-drag-region={tauriEnv ? "" : undefined}
              />
            </div>
            {!sidebarCollapsed && (
              <div
                className="brand-text"
                data-tauri-drag-region={tauriEnv ? "" : undefined}
              >
                <div
                  className="brand-title"
                  data-tauri-drag-region={tauriEnv ? "" : undefined}
                >
                  Flock
                </div>
                <div
                  className="brand-sub"
                  data-tauri-drag-region={tauriEnv ? "" : undefined}
                >
                  {health?.version ? `v${health.version}` : t.app.brandFallbackSub}
                </div>
              </div>
            )}
          </div>
        </div>

        {!sidebarCollapsed && <span className="topbar-divider" aria-hidden="true" />}

        {sidebarCollapsed ? (
          <nav className="topbar-nav" aria-label={t.app.navConsole}>
            {topNavItems.map((item) => (
              <UiTooltip key={item.id} content={item.label} side="bottom">
                <button
                  ref={(el) => {
                    topNavItemRefs.current[item.id] = el;
                  }}
                  type="button"
                  className={`topbar-nav-item ${activeTab === item.id ? "active" : ""}`}
                  onClick={() => switchTab(item.id)}
                >
                  <span className="topbar-nav-icon">{item.icon}</span>
                  <span className="topbar-nav-label">{item.label}</span>
                  {item.badge != null && (
                    <span className="nav-badge">{item.badge}</span>
                  )}
                </button>
              </UiTooltip>
            ))}
          </nav>
        ) : (
          <div
            key={activeTab}
            className="topbar-left topbar-stage"
            data-tauri-drag-region={tauriEnv ? "" : undefined}
          >
            <span className="topbar-title" data-tauri-drag-region={tauriEnv ? "" : undefined}>
              {meta.title}
            </span>
            <span
              className="topbar-sub"
              title={meta.subtitle}
              data-tauri-drag-region={tauriEnv ? "" : undefined}
            >
              {meta.subtitle}
            </span>
          </div>
        )}

        <div className="topbar-right">
          {sgSyncing && (
            <UiTooltip content={t.app.syncingPillTooltip} side="bottom">
              <button
                type="button"
                className="sync-pill"
                onClick={handleOpenWizard}
              >
                <span className="sync-pill-dot" />
                <span>{fmt(t.app.syncingPill, { pct: syncPercent })}</span>
              </button>
            </UiTooltip>
          )}
          <span className="metric-pill">
            <span className={`dot ${peersOnlineCount > 0 ? "green" : "gray"}`} />
            {fmt(t.app.onlineCount, {
              online: peersOnlineCount,
              total: visiblePeers.length,
            })}
          </span>
          <Popover.Root open={queuePopoverOpen} onOpenChange={setQueuePopoverOpen}>
            <UiTooltip content={t.app.queueTooltip} side="bottom">
              <Popover.Trigger asChild>
                <button type="button" className="metric-pill metric-pill-btn">
                  {fmt(t.app.queuedCount, { count: pendingDeliveriesCount })}
                </button>
              </Popover.Trigger>
            </UiTooltip>
            <Popover.Portal>
              <Popover.Content
                className="queue-popover"
                sideOffset={8}
                align="end"
              >
                <div className="queue-popover-head">
                  <span>{t.app.queuePopoverTitle}</span>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void refreshAll()}
                  >
                    <RefreshCw size={11} />
                    {t.app.queueRefresh}
                  </button>
                </div>
                {queueAttentionDeliveries.length === 0 ? (
                  <div className="queue-popover-empty">{t.app.queueEmpty}</div>
                ) : (
                  <div className="queue-popover-list">
                    {queueAttentionDeliveries.map((d) => {
                      const canCancel =
                        d.status === "queued" ||
                        d.status === "waiting_idle" ||
                        d.status === "debouncing" ||
                        d.status === "dispatched";
                      const canRetry =
                        d.status === "failed" || d.status === "cancelled";
                      const busy = queueBusyId === d.id;
                      return (
                        <div key={d.id} className="queue-popover-row">
                          <div className="queue-popover-row-top">
                            <span className="mono" style={{ fontWeight: 600 }}>
                              @{d.from_peer} → @{d.target_peer}
                            </span>
                            <span
                              className={`pill ${
                                d.status === "failed"
                                  ? "red"
                                  : d.status === "cancelled"
                                    ? "slate"
                                    : "blue"
                              }`}
                            >
                              {t.rooms.deliveryStatus[d.status] ?? d.status}
                            </span>
                          </div>
                          {d.last_error && (
                            <div className="queue-popover-err">{d.last_error}</div>
                          )}
                          <div className="queue-popover-actions">
                            <button
                              type="button"
                              className="btn btn-sm"
                              onClick={() => {
                                setSelectedRoomId(d.room_id);
                                switchTab("rooms");
                                setQueuePopoverOpen(false);
                              }}
                            >
                              {t.app.queueOpenRoom}
                            </button>
                            {canCancel && (
                              <button
                                type="button"
                                className="btn btn-danger btn-sm"
                                disabled={busy}
                                onClick={async () => {
                                  setQueueBusyId(d.id);
                                  try {
                                    await handleCancelDelivery(d.id);
                                  } finally {
                                    setQueueBusyId(null);
                                  }
                                }}
                              >
                                <Ban size={11} />
                                {t.app.queueCancel}
                              </button>
                            )}
                            {canRetry && (
                              <button
                                type="button"
                                className="btn btn-sm"
                                disabled={busy}
                                onClick={async () => {
                                  setQueueBusyId(d.id);
                                  try {
                                    await handleRetryDelivery(d.id);
                                  } finally {
                                    setQueueBusyId(null);
                                  }
                                }}
                              >
                                <RotateCcw size={11} />
                                {t.app.queueRetry}
                              </button>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </Popover.Content>
            </Popover.Portal>
          </Popover.Root>
          <UiTooltip content={t.app.onboardingTooltip} side="bottom">
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => setOnboardingOpen(true)}
            >
              <Compass size={13} />
              {t.app.onboardingBtn}
            </button>
          </UiTooltip>
          <UiTooltip content={t.app.killSwitchTooltip} side="bottom">
            <button
              type="button"
              className={`btn btn-sm btn-kill ${paused ? "paused" : ""}`}
              disabled={!online || togglingPause}
              onClick={() => void handleTogglePause()}
            >
              {paused ? <PlayCircle size={14} /> : <PauseCircle size={14} />}
              {paused ? t.app.resumeDeliveries : t.app.pauseDeliveries}
            </button>
          </UiTooltip>
        </div>
      </header>

      <div className="app-body">
      {/* Sidebar */}
      <aside className="sidebar" aria-hidden={sidebarCollapsed} inert={sidebarCollapsed}>
        <div className="sidebar-inner">
        <div className="nav-rail" ref={navRailRef}>
          <div
            className="nav-active-pill"
            aria-hidden="true"
            style={{
              transform: `translateY(${navIndicator.top}px)`,
              height: navIndicator.height,
              opacity: navIndicator.ready ? 1 : 0,
            }}
          />
          <div className="nav-section-label">{t.app.navConsole}</div>
          <nav className="nav-list">
            <button
              ref={(el) => {
                navItemRefs.current.rooms = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "rooms" ? "active" : ""}`}
              onClick={() => switchTab("rooms")}
            >
              <span className="nav-item-left">
                <MessageSquare size={15} />
                {t.app.tabs.rooms.nav}
              </span>
              {activeRoomsCount > 0 && (
                <span className="nav-badge">{activeRoomsCount}</span>
              )}
            </button>

            <button
              ref={(el) => {
                navItemRefs.current.goals = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "goals" ? "active" : ""}`}
              onClick={() => switchTab("goals")}
            >
              <span className="nav-item-left">
                <Target size={15} />
                {t.app.tabs.goals.nav}
              </span>
              {goalsAttentionCount > 0 && (
                <span className="nav-badge">{goalsAttentionCount}</span>
              )}
            </button>

            <button
              ref={(el) => {
                navItemRefs.current.sessiongraph = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "sessiongraph" ? "active" : ""}`}
              onClick={() => switchTab("sessiongraph")}
            >
              <span className="nav-item-left">
                <Brain size={15} />
                {t.app.tabs.sessiongraph.nav}
              </span>
            </button>

            <button
              ref={(el) => {
                navItemRefs.current.roster = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "roster" ? "active" : ""}`}
              onClick={() => switchTab("roster")}
            >
              <span className="nav-item-left">
                <Users size={15} />
                {t.app.tabs.roster.nav}
              </span>
              <span className="nav-badge">{visiblePeers.length}</span>
            </button>

            <button
              ref={(el) => {
                navItemRefs.current.federation = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "federation" ? "active" : ""}`}
              onClick={() => switchTab("federation")}
            >
              <span className="nav-item-left">
                <Globe size={15} />
                {t.app.tabs.federation.nav}
              </span>
              {pendingPairCount > 0 && (
                <span className="nav-badge">{pendingPairCount}</span>
              )}
            </button>

            <button
              ref={(el) => {
                navItemRefs.current.harnesses = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "harnesses" ? "active" : ""}`}
              onClick={() => switchTab("harnesses")}
            >
              <span className="nav-item-left">
                <Plug size={15} />
                {t.app.tabs.harnesses.nav}
              </span>
            </button>

            <button
              ref={(el) => {
                navItemRefs.current.mcp = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "mcp" ? "active" : ""}`}
              onClick={() => switchTab("mcp")}
            >
              <span className="nav-item-left">
                <Server size={15} />
                {t.app.tabs.mcp.nav}
              </span>
            </button>

            <button
              ref={(el) => {
                navItemRefs.current.skills = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "skills" ? "active" : ""}`}
              onClick={() => switchTab("skills")}
            >
              <span className="nav-item-left">
                <Sparkles size={15} />
                {t.app.tabs.skills.nav}
              </span>
            </button>

            <button
              ref={(el) => {
                navItemRefs.current.logs = el;
              }}
              type="button"
              className={`nav-item ${activeTab === "logs" ? "active" : ""}`}
              onClick={() => switchTab("logs")}
            >
              <span className="nav-item-left">
                <Terminal size={15} />
                {t.app.tabs.logs.nav}
              </span>
            </button>
          </nav>
        </div>

        <div className="sidebar-footer">
          <div className="sidebar-footer-divider" aria-hidden="true" />
          <div className="daemon-meta">
            <div className="daemon-status-row">
              <span className={`dot ${online ? (paused ? "amber" : "green") : "red"}`} />
              <span>
                {online
                  ? paused
                    ? t.app.daemonPaused
                    : t.app.daemonOnline
                  : t.app.daemonOffline}
              </span>
            </div>
            {online && health && (
              <div className="mono">
                {fmt(t.app.daemonMeta, {
                  pid: health.pid,
                  uptime: formatUptime(uptimeSecs),
                })}
              </div>
            )}
          </div>

          <button
            ref={sidebarSettingsRef}
            type="button"
            className={`nav-item sidebar-settings-btn ${activeTab === "settings" ? "active" : ""}`}
            onClick={() => switchTab("settings")}
          >
            <span className="nav-item-left">
              <Settings size={15} />
              {t.app.tabs.settings.nav}
            </span>
            {updateInfo?.hasUpdate && (
              <span className="nav-badge" style={{ background: "var(--green)", color: "#fff" }}>
                v{updateInfo.latestVersion}
              </span>
            )}
          </button>
        </div>
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="main-area">
        {!online && (
          <div className={`banner ${authSyncing ? "paused" : "offline"}`} role="status">
            <div className="banner-left">
              {authSyncing ? <ShieldAlert size={15} /> : <WifiOff size={15} />}
              {authSyncing ? (
                <span>
                  <strong>{t.app.authSyncTitle}</strong> — {t.app.authSyncDesc}
                </span>
              ) : (
                <span>
                  <strong>
                    {reconnecting ? t.app.connectingTitle : t.app.offlineTitle}
                  </strong>{" "}
                  — {t.app.offlineDescBefore}{" "}
                  <span className="mono">http://127.0.0.1:47200</span>.{" "}
                  {t.app.offlineDescMiddle}{" "}
                  <span className="mono">flock daemon</span>{" "}
                  {t.app.offlineDescAfter}
                </span>
              )}
            </div>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => void initDaemonUrls().then(() => refreshAll())}
            >
              <RefreshCw size={12} />
              {t.app.retry}
            </button>
          </div>
        )}

        {online && sleeping && (
          <div className="banner paused" role="status">
            <div className="banner-left">
              <Moon size={15} />
              <span>{t.settings.powerBannerText}</span>
            </div>
            <button
              type="button"
              className="btn btn-sm btn-primary"
              disabled={sleepBusy}
              onClick={() => {
                setSleepBusy(true);
                void api
                  .wakeDaemon()
                  .then((res) => {
                    setSleeping(res.sleeping);
                    setIdleSleepMinutes(res.idle_sleep_minutes);
                    return refreshAll({ includeSessions: true });
                  })
                  .finally(() => setSleepBusy(false));
              }}
            >
              <Sun size={12} />
              {t.settings.powerWakeNow}
            </button>
          </div>
        )}

        {online && paused && (
          <div className="banner paused" role="status">
            <div className="banner-left">
              <ShieldAlert size={15} />
              <span>
                <strong>{t.app.killSwitchBannerTitle}</strong>{" "}
                {t.app.killSwitchBannerDesc}
              </span>
            </div>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => void handleTogglePause()}
            >
              {t.app.resumeNow}
            </button>
          </div>
        )}

        <main className="content-body">
          <div key={activeTab} className={`tab-stage tab-stage-${tabDirection}`}>
            {activeTab === "rooms" && (
              <RoomsView
                rooms={rooms}
                selectedRoomId={selectedRoomId}
                onSelectRoom={setSelectedRoomId}
                messages={messages}
                deliveries={deliveries}
                peers={peers}
                sessions={sessions}
                liveStreams={liveStreams}
                recentWorkRecords={recentWorkRecords}
                approvalAlerts={approvalAlerts}
                paused={paused}
                onUpdateRoom={handleUpdateRoom}
                onDeleteRoom={handleDeleteRoom}
                onCancelDelivery={handleCancelDelivery}
                onRetryDelivery={handleRetryDelivery}
                peerAvatars={peerAvatars}
                goalDetail={currentRoomGoal}
                onOpenGoal={(gid) => {
                  setSelectedGoalId(gid);
                  switchTab("goals");
                }}
              />
            )}

            {activeTab === "goals" && (
              <GoalsView
                goals={goals}
                selectedGoalId={selectedGoalId}
                onSelectGoal={setSelectedGoalId}
                onControlGoal={handleControlGoal}
                onDeleteGoal={handleDeleteGoal}
                onOpenRoom={(rid) => {
                  setSelectedRoomId(rid);
                  switchTab("rooms");
                }}
                peers={peers}
                peerAvatars={peerAvatars}
              />
            )}

            {activeTab === "sessiongraph" && (
              <SessionGraphView
                online={online}
                syncing={sgSyncing}
                onOpenWizard={handleOpenWizard}
                remoteHubs={federationStatus?.hubs}
                rooms={rooms}
                peers={peers}
                onNavigateToRoom={(rid) => {
                  setSelectedRoomId(rid);
                  switchTab("rooms");
                }}
              />
            )}

            {activeTab === "roster" && (
              <RosterView
                peers={visiblePeers}
                harnesses={harnesses}
                onSavePeer={handleSavePeer}
                onDeletePeer={handleDeletePeer}
                peerAvatars={peerAvatars}
              />
            )}

            {activeTab === "federation" && (
              <FederationView
                online={online}
                status={federationStatus}
                peers={peers}
                onSavePeer={handleSavePeer}
                onRefresh={refreshFederation}
              />
            )}

            {activeTab === "harnesses" && (
              <HarnessesView
                online={online}
                harnesses={harnesses}
                peers={peers}
                peerAvatars={peerAvatars}
                onHarnessesUpdated={(list) => applyHarnessesSnapshot(list, false)}
                onSavePeer={handleSavePeer}
                onOpenWizard={handleOpenWizard}
              />
            )}

            {activeTab === "mcp" && (
              <McpHubView
                online={online}
                harnesses={harnesses}
                peerAvatars={peerAvatars}
              />
            )}

            {activeTab === "skills" && (
              <SkillsView online={online} peerAvatars={peerAvatars} />
            )}

            {activeTab === "logs" && (
              <LogsView
                online={online}
                liveEntry={liveCommandLog}
                clearSignal={commandLogsClearSeq}
              />
            )}

            {activeTab === "settings" && (
              <SettingsView
                currentVersion={updateInfo?.currentVersion ?? health?.version}
                updateInfo={updateInfo}
                checkingUpdate={checkingUpdate}
                installingUpdate={installingUpdate}
                updateProgress={updateProgress}
                onCheckUpdate={() => void handleCheckUpdate(false)}
                onInstallUpdate={() => void handleInstallUpdate()}
                onOpenReleaseUrl={(url) => void handleOpenExternalUrl(url)}
                onReplayOnboarding={() => setOnboardingOpen(true)}
                sleeping={sleeping}
                idleSleepMinutes={idleSleepMinutes}
                sleepBusy={sleepBusy}
                onChangeIdleSleepMinutes={(minutes) => {
                  setSleepBusy(true);
                  void api
                    .setSleepConfig(minutes)
                    .then((res) => {
                      setSleeping(res.sleeping);
                      setIdleSleepMinutes(res.idle_sleep_minutes);
                    })
                    .catch((err) => toast.error(String(err)))
                    .finally(() => setSleepBusy(false));
                }}
                onSleepDaemon={() => {
                  setSleepBusy(true);
                  void api
                    .sleepDaemon(false)
                    .then((res) => {
                      setSleeping(res.sleeping);
                      setIdleSleepMinutes(res.idle_sleep_minutes);
                    })
                    .catch((err) => toast.error(String(err)))
                    .finally(() => setSleepBusy(false));
                }}
                onWakeDaemon={() => {
                  setSleepBusy(true);
                  void api
                    .wakeDaemon()
                    .then((res) => {
                      setSleeping(res.sleeping);
                      setIdleSleepMinutes(res.idle_sleep_minutes);
                      return refreshAll({ includeSessions: true });
                    })
                    .catch((err) => toast.error(String(err)))
                    .finally(() => setSleepBusy(false));
                }}
              />
            )}
          </div>
        </main>
      </div>
      </div>

      <OnboardingWizard
        open={onboardingOpen}
        onlinePeersCount={peersOnlineCount}
        totalPeersCount={visiblePeers.length}
        integratedHarnessesCount={harnesses.filter((h) => h.applied).length}
        onSkip={() => {
          try {
            window.localStorage.setItem(ONBOARDING_DONE_KEY, "1");
          } catch {
            // ignore storage errors
          }
          setOnboardingOpen(false);
        }}
        onFinish={(jumpTo?: OnboardingJumpTab) => {
          try {
            window.localStorage.setItem(ONBOARDING_DONE_KEY, "1");
          } catch {
            // ignore storage errors
          }
          if (jumpTo) {
            setupCheckedRef.current = true;
            switchTab(jumpTo);
          }
          setOnboardingOpen(false);
        }}
      />

      <SessionGraphWizard
        isOpen={wizardOpen}
        initialSetup={sgSetup}
        syncing={sgSyncing}
        progress={sgProgress}
        onClose={handleCloseWizard}
        onOpenSearch={handleOpenSearchFromWizard}
        onSyncStarted={() => {
          setSgSyncing(true);
        }}
      />
      <Toaster
        position="top-center"
        offset={56}
        theme={resolvedTheme}
        richColors
        closeButton
        visibleToasts={2}
        expand={false}
        duration={3500}
        toastOptions={{
          style: {
            fontFamily: "var(--font-sans)",
            fontSize: "var(--text-base)",
          },
        }}
      />
      </div>
    </UiTooltipProvider>
  );
};
