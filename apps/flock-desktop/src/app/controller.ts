import { useCallback, useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState } from "react";
import { toast } from "sonner";
import { api, ApiError, getAuthToken, hasAdminToken, isTauriEnv, setWebSessionToken } from "../api";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { getHarnessLabel, getHarnessMeta } from "../harnesses";
import type { Navigate, RouteTarget } from "../contracts/desktop";
import { createResourceStore, subscribeWs, type Resource } from "../runtime";
import { rows } from "../runtime/decode";
import { bindNavigation, getScopeId, subscribeScope } from "../runtime/scope";
import { createGoalSync, validGoalDetail } from "../goalSync";
import { createCommandLogQueue } from "../runtime/commandLogs";
import { reportFailure } from "../runtime/diagnostics";
import { useHubEvents } from "./useHubEvents";
import { createDeliveryLock, createRoomStore } from "../features/rooms";
import { createRoomInteraction, memberKey, newerDelivery, type RoomInteraction } from "../features/rooms/timeline/v2/roomCoord";
import { getTimelineV2Labels } from "../features/rooms/timeline/v2/labels";
import { getRoomSummaryMessages } from "../features/rooms/summary/messages";
import { mergeRuns, sortSchedules } from "../features/schedules/model";
import { getModulesSnapshot, setModuleBusy, setModulesSnapshot } from "../features/modules/store";
import { createModuleRequests, type ModuleAction } from "../features/modules/requests";
import { selectPairQueue } from "../features/federation";
import { useNotifications } from "../runtime/notifications";
import { useUpdates } from "../runtime/updates";
import { initialSyncRun, reduceSyncRun } from "../features/sessiongraph/sync/model";
import { useSyncPoll } from "../runtime/polling";
import type {
  ApprovalBlockedPayload, ChatMessage, RoomMessagePage, DeliveryRecord, FederationStatusResponse,
  CreateRoomRequest, CreateWorktreeRequest, GoalControlRequest, GoalDetail,
  CreateScheduleRequest, ScheduledTask, ScheduleRunRecord, UpdateScheduleRequest,
  HarnessDetection, HarnessKind, HealthResponse, PeerProfile, PeerStatusSummary,
  ModuleActionRequest, ModuleActionResponse, ModuleId, ModuleStatusSnapshot,
  ResolveRoomApprovalRequest, Room, RoomApproval, HumanMessageRequest, SendMessageRequest, SessionGraphSetupResponse,
  SessionRef, SleepStatusPayload, UpdateRoomRequest, RoomSummaryWriteRequest, WorktreeStatusView, WsUiEvent,
} from "../types";
import type { ReadKey } from "./messages";
import {
  bindRoomStore, compareRoomSummary, mergeRoomList, mergeRoomMessage, updateRoomHistory, withRoomSummary, type RoomChanges,
} from "./rooms";

const ONBOARDING_DONE_KEY = "flock.desktop.onboardingCompleted.v1";
const ONBOARDING_STATE_KEY = "flock.desktop.onboardingState.v1";
const ONBOARDING_STEP_COUNT = 5;
// Allow the full configurable CLI idle window before retiring orphaned fragments.
const ROOM_STREAM_IDLE_MS = 24 * 60 * 60 * 1000;

interface HistoryWindow {
  first?: string;
  last?: string;
  hasOlder: boolean;
  expanded: boolean;
  legacyLimit?: 100 | 500;
}

type ChannelHistory = { bounds: HistoryWindow; confirmed: Set<string> };

type PageDirection = "latest" | "before" | "after";

// SQLite breaks timestamp ties by insertion order. Splice at the confirmed
// boundary, moving any WS copies into their authoritative page positions.
function mergeRoomPage(previous: ChatMessage[], roomId: string, page: ChatMessage[],
  direction: PageDirection, anchor?: string) {
  const room = previous.filter(m => m.room_id === roomId);
  const known = new Map(room.map(m => [m.id, m]));
  const rows = new Map(page.map(m => [m.id, mergeRoomMessage(known.get(m.id), m)]));
  const overlap = direction === "latest" ? room.findIndex(m => rows.has(m.id)) : -1;
  const index = room.findIndex(m => m.id === anchor);
  const split = overlap >= 0 ? overlap : index < 0 ? 0 : index + (direction === "before" ? 0 : 1);
  const keep = (m: ChatMessage) => !rows.has(m.id);
  const merged = [...room.slice(0, split).filter(keep), ...rows.values(), ...room.slice(split).filter(keep)];
  merged.sort((a, b) => a.created_at - b.created_at);
  return [...previous.filter(m => m.room_id !== roomId), ...merged];
}

// Both a timeout and an explicit retirement must settle the caller, even
// when a transport keeps a response body pending after abort().
async function readWithDeadline<T>(controller: AbortController, read: (signal: AbortSignal) => Promise<T>) {
  const { signal } = controller;
  if (signal.aborted) throw signal.reason;
  const cancelled = new Promise<never>((_, reject) => {
    signal.onabort = () => reject(signal.reason);
  });
  const timer = setTimeout(() => controller.abort(new Error("Desktop read timed out")), 30_000);
  try {
    return await Promise.race([cancelled, read(signal)]);
  } finally {
    clearTimeout(timer);
    signal.onabort = null;
  }
}

type OnboardingStatus = "dismissed" | "skipped" | "complete";
type OnboardingState = { status: OnboardingStatus; step: number };

function readOnboardingState(): OnboardingState {
  if (typeof window === "undefined") return { status: "dismissed", step: 0 };
  try {
    if (window.localStorage.getItem(ONBOARDING_DONE_KEY) === "1") {
      return { status: "complete", step: 0 };
    }
    const raw = window.localStorage.getItem(ONBOARDING_STATE_KEY);
    if (!raw) return { status: "dismissed", step: 0 };
    const parsed = JSON.parse(raw) as Partial<OnboardingState>;
    const step = parsed.step;
    if ((parsed.status === "dismissed" || parsed.status === "skipped" || parsed.status === "complete") &&
        typeof step === "number" && Number.isInteger(step) && step >= 0 && step < ONBOARDING_STEP_COUNT) {
      return { status: parsed.status, step };
    }
  } catch {
    // A malformed or unavailable preference falls back to the first-run state.
  }
  return { status: "dismissed", step: 0 };
}

export function useDesktopController(scopeId: number) {
  const { t, resolvedLocale } = usePreferences();
  const [route, setRoute] = useState<RouteTarget>({ tab: "rooms" });
  const activeTab = route.tab;
  const [online, setOnline] = useState(false);
  const onlineRef = useRef(online);
  useLayoutEffect(() => { onlineRef.current = online; }, [online]);
  const [reconnecting, setReconnecting] = useState(true);
  const [authSyncing, setAuthSyncing] = useState(false);
  const [webUnlockReady, setWebUnlockReady] = useState(() => isTauriEnv());
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [uptimeSecs, setUptimeSecs] = useState<number>(0);
  const [localNodeId, setLocalNodeId] = useState<string>();
  const [paused, setPaused] = useState(false);
  const [sleeping, setSleeping] = useState(false);
  const [idleSleepMinutes, setIdleSleepMinutes] = useState(30);
  const [sleepBusy, setSleepBusy] = useState(false);
  const [powerError, setPowerError] = useState<string | null>(null);
  const sleepingRef = useRef(false);
  sleepingRef.current = sleeping;
  const refreshInFlightRef = useRef<{ controller: AbortController; rooms: RoomChanges } | null>(null);
  const scheduleRequest = useRef<{
    controller: AbortController;
    changes: Map<string, ScheduledTask | null>;
  } | null>(null);
  const federationRequest = useRef<{
    controller: AbortController;
    lan?: FederationStatusResponse["discovered_lan_nodes"];
  } | null>(null);
  const retire = useCallback(() => {
    refreshInFlightRef.current?.controller.abort();
    refreshInFlightRef.current = null;
  }, []);
  useLayoutEffect(() => {
    const stop = () => {
      retire();
      scheduleRequest.current?.controller.abort();
      scheduleRequest.current = null;
      federationRequest.current?.controller.abort();
      federationRequest.current = null;
    };
    const detach = subscribeScope(stop);
    return () => { detach(); stop(); };
  }, [scopeId, retire]);
  // HTTP reads may finish after a newer WS snapshot, push or explicit refresh.
  const revision = useRef({
    peers: 0, sessions: 0, deliveries: 0, goals: 0, schedules: 0, approvals: 0,
    harnesses: 0, pause: 0, sleep: 0,
  });
  const [failedReads, setFailedReads] = useState<ReadKey[]>([]);
  const markRead = useCallback((key: ReadKey, failed: boolean) => {
    setFailedReads((prev) => {
      if (prev.includes(key) === failed) return prev;
      return failed ? [...prev, key] : prev.filter((item) => item !== key);
    });
  }, []);

  const [peersLoading, setPeersLoading] = useState(true);
  const [peersError, setPeersError] = useState<string | null>(null);
  const [peers, setPeers] = useState<PeerStatusSummary[]>([]);
  const [harnesses, setHarnesses] = useState<HarnessDetection[]>([]);
  const [sessions, setSessions] = useState<SessionRef[]>([]);
  const [rooms, renderRooms] = useState<Room[]>([]);
  const roomsRef = useRef<Room[]>([]);
  const interactions = useMemo(() => new Map<string, RoomInteraction>(), [scopeId]);
  const interactionFor = useCallback((id: string) => {
    let entry = interactions.get(id);
    if (!entry) {
      entry = createRoomInteraction();
      interactions.set(id, entry);
    }
    return entry;
  }, [interactions]);
  const [roomRead, setRoomRead] = useState<Pick<Resource<Room[]>, "status" | "refreshing" | "error">>({
    status: "loading", refreshing: false, error: null,
  });
  const setRooms = useCallback((update: Room[] | ((prev: Room[]) => Room[])) => {
    const next = typeof update === "function" ? update(roomsRef.current) : update;
    if (!!next.length !== !!roomsRef.current.length) {
      setRoomRead(prev => prev.status === "empty" || prev.status === "ready"
        ? { ...prev, status: next.length ? "ready" : "empty" } : prev);
    }
    roomsRef.current = next;
    renderRooms(next);
  }, []);
  const [roomStore] = useState(() => createRoomStore());
  useLayoutEffect(() => bindRoomStore(roomStore), [roomStore]);
  const history = useRef<{
    id: string; channelId: string; refresh: () => void; cancel: () => void; loadOlder: () => Promise<void>;
  } | null>(null);
  const windows = useRef(new Map<string, Map<string, ChannelHistory>>());
  const [pageState, setPageState] = useState<(HistoryWindow & {
    roomId: string; channelId: string; loadingOlder: boolean; olderError?: Error;
  }) | null>(null);
  const [historyVersion, renewHistory] = useReducer((version: number) => version + 1, 0);
  // Invalidate synchronously: React can batch both legs of A -> B -> A.
  const summaryWriteVersion = useRef(0);
  // A create followed by a clear can leave the same visible revision as before.
  const summaryGenerations = useRef(new Map<string, number>());
  const advanceSummary = (id: string) => {
    const generations = summaryGenerations.current;
    generations.set(id, (generations.get(id) ?? 0) + 1);
  };
  const leaveRoom = useCallback(() => {
    summaryWriteVersion.current += 1;
    if (!history.current) return;
    history.current.cancel();
    renewHistory();
  }, []);
  const [selectedRoomId, renderSelection] = useState("");
  const selectedRoomRef = useRef("");
  const [selectedChannelId, renderChannel] = useState("main");
  const selectedChannelRef = useRef("main");
  const selectRoomChannel = useCallback((roomId: string, channelId: string) => {
    if (selectedRoomRef.current !== roomId || !channelId.trim() || selectedChannelRef.current === channelId) return;
    // Abort both reads immediately, including a batched main → topic → main.
    history.current?.cancel();
    selectedChannelRef.current = channelId;
    renderChannel(channelId);
    renewHistory();
  }, []);
  const setSelectedRoomId = useCallback((id: string) => {
    if (selectedRoomRef.current === id) return;
    leaveRoom();
    selectedRoomRef.current = id;
    selectedChannelRef.current = "main";
    renderChannel("main");
    renderSelection(id);
  }, [leaveRoom]);
  const [{ messages }, setMessages] = useReducer(updateRoomHistory, { messages: [], outcomes: new Map() });
  const [messageReads, setMessageReads] = useState(() => createResourceStore<{ items: ChatMessage[] }>(
    async () => { throw new Error("No room selected"); }
  ));
  const [deliveries, setDeliveries] = useState<DeliveryRecord[]>([]);
  // Queue tracks snapshot membership. Keep receipts for loaded history even
  // when the global delivery window no longer contains those IDs.
  const receipts = useRef(new Map<string, DeliveryRecord>());
  // A history page can contain receipts outside the global queue window.
  // They belong to the loaded messages without changing queue membership.
  const rememberMessageReceipts = useCallback((message: ChatMessage) => {
    for (const row of message.deliveries ?? []) {
      if (row.message_id !== message.id || row.room_id !== message.room_id) continue;
      receipts.current.set(row.id, newerDelivery(receipts.current.get(row.id), row));
    }
  }, []);
  // An ID lookup can land far outside the paged window. Retain its message
  // and receipts for stop/WS updates without advancing either history cursor.
  const rememberLocatedMessage = useCallback((message: ChatMessage) => {
    const id = message.room_id;
    if (scopeId !== getScopeId() || id !== selectedRoomRef.current || !message.id.trim()) return;
    rememberMessageReceipts(message);
    roomStore.reconcile(id, [message]);
    setMessages(previous => mergeRoomPage(previous, id, [message], "latest"));
  }, [scopeId, rememberMessageReceipts, roomStore]);
  const mergeDeliveries = useCallback((rows: DeliveryRecord[], snapshot: boolean) => {
    setMessages({ deliveries: rows });
    const updates = new Map<string, DeliveryRecord>();
    for (const row of rows) {
      const latest = newerDelivery(receipts.current.get(row.id), row);
      receipts.current.set(row.id, latest);
      updates.set(row.id, latest);
    }
    setDeliveries(prev => {
      if (snapshot) return [...updates.values()];
      const existing = new Set(prev.map(row => row.id));
      return [
        ...[...updates.values()].filter(row => !existing.has(row.id)),
        ...prev.map(d => updates.get(d.id) ?? d),
      ];
    });
  }, []);
  const roomDeliveries = useMemo(() => {
    const ids = new Set(messages.filter(m => m.room_id === selectedRoomId).map(m => m.id));
    return [...receipts.current.values()].filter(d => d.room_id === selectedRoomId && ids.has(d.message_id));
  }, [deliveries, messages, selectedRoomId]);
  useLayoutEffect(() => {
    const loaded = new Set(messages.map(m => m.id));
    const listed = new Set(deliveries.map(d => d.id));
    for (const [id, row] of receipts.current) {
      if (!listed.has(id) && !loaded.has(row.message_id)) receipts.current.delete(id);
    }
  }, [messages, deliveries]);
  const [goalSync] = useState(createGoalSync);
  const [goals, setGoals] = useState<GoalDetail[]>([]);
  const [schedules, setSchedules] = useState<ScheduledTask[]>([]);
  const schedulesRef = useRef<ScheduledTask[]>([]);
  const [schedulesLoading, setSchedulesLoading] = useState(true);
  const [schedulesError, setSchedulesError] = useState<string | null>(null);
  const [selectedScheduleId, setSelectedScheduleId] = useState("");
  const [scheduleRunsById, setScheduleRunsById] = useState<Record<string, ScheduleRunRecord[]>>({});
  const [federationStatus, setFederationStatus] = useState<FederationStatusResponse | null>(null);
  const [modules, setModules] = useState<ModuleStatusSnapshot[] | null>(null);
  const [modulesLoading, setModulesLoading] = useState(false);
  const [modulesError, setModulesError] = useState<string | null>(null);
  const [moduleActionErrors, setModuleActionErrors] = useState<Partial<Record<ModuleId, string>>>({});
  const [moduleBusyById, setModuleBusyById] = useState<Partial<Record<ModuleId, string>>>({});
  const [selectedGoalId, setSelectedGoalId] = useState<string>("");
  const [commandLogs] = useState(() => createCommandLogQueue(scopeId));
  useEffect(() => subscribeScope(commandLogs.dispose), [commandLogs]);
  const [approvalAlerts, setApprovalAlerts] = useState<ApprovalBlockedPayload[]>([]);
  const [approvals, setApprovals] = useState<RoomApproval[]>([]);
  const replaceRooms = useCallback((next: Room[], deletedId?: string) => {
    const present = new Set(next.map(room => room.id));
    const removed = new Set<string>();
    if (deletedId !== undefined) {
      // The explicit delete has already reached the stream store.
      removed.add(deletedId);
    } else {
      // A reconnect can be the first indication of a missed delete.
      for (const { id } of roomsRef.current) {
        if (present.has(id)) continue;
        removed.add(id);
        roomStore.dispatch({ type: "room_deleted", payload: { id } });
      }
    }
    if (removed.size) {
      for (const id of removed) {
        interactions.delete(id);
        windows.current.delete(id);
        summaryGenerations.current.delete(id);
      }
      for (const [id, row] of receipts.current) {
        if (removed.has(row.room_id)) receipts.current.delete(id);
      }
      setMessages({ removed });
      setApprovalAlerts(prev => prev.filter(alert => !alert.room_id || !removed.has(alert.room_id)));
    }
    setRooms(next);
    const selected = selectedRoomRef.current;
    if (deletedId !== undefined ? selected !== deletedId : present.has(selected)) return;
    const fallback = next.find(room => !room.archived)?.id ?? "";
    setSelectedRoomId(fallback);
    setRoute(prev => prev.tab === "rooms" && prev.roomId !== undefined && prev.roomId !== fallback
      ? { tab: "rooms", roomId: fallback } : prev);
  }, [roomStore, setRooms, setSelectedRoomId, interactions]);
  const [togglingPause, setTogglingPause] = useState(false);
  const [deliveryLock] = useState(createDeliveryLock);
  const writes = useRef(new Set<string>());
  const [sgSetup, setSgSetup] = useState<SessionGraphSetupResponse | null>(null);
  const [sgRun, dispatchSync] = useReducer(reduceSyncRun, initialSyncRun);
  const setupGeneration = useRef(0);
  const [setupRequest, setSetupRequest] = useState(0);
  const retrySetup = useCallback(() => {
    setSetupRequest(++setupGeneration.current);
  }, []);
  const handleSyncPending = (pending: boolean) => dispatchSync({ type: "pending", pending });
  const handleSyncStarted = (runId: string) => dispatchSync({ type: "started", runId });
  const [wizardOpen, setWizardOpen] = useState(false);
  const [wizardDismissed, setWizardDismissed] = useState(false);
  const [onboardingState, setOnboardingState] = useState<OnboardingState>(readOnboardingState);
  const [onboardingOpen, setOnboardingOpen] = useState<boolean>(() => onboardingState.status === "dismissed");
  const [peerAvatars, setPeerAvatars] = useState<Record<string, string>>({});
  const setupCheckedRef = useRef(false);
  const knownHarnessesRef = useRef<Map<
    string,
    { installed: boolean; applied: boolean }
  > | null>(null);
  const promptedNewHarnessesRef = useRef<Set<string>>(new Set());
  const lastWakeDetectAtRef = useRef<number>(0);

  const navigate = useCallback<Navigate>((target) => {
    if (scopeId !== getScopeId()) return;
    if (target.tab !== "rooms") leaveRoom();
    if (target.tab === "rooms" && target.roomId !== undefined) setSelectedRoomId(target.roomId);
    if (target.tab === "goals" && target.goalId !== undefined) setSelectedGoalId(target.goalId);
    if (target.tab === "schedules" && target.scheduleId !== undefined) setSelectedScheduleId(target.scheduleId);
    setRoute(target);
  }, [scopeId, setSelectedRoomId, leaveRoom]);
  useLayoutEffect(() => bindNavigation(navigate), [navigate]);
  const desktop = useMemo(() => ({
    scopeId, route, navigate, subscribeWs, online, paused, sleeping,
  }), [scopeId, route, navigate, online, paused, sleeping]);
  const { notifyGoal, notifyPair, dismissGoalToasts } = useNotifications(t, navigate, activeTab, selectedGoalId);

  const refreshPeerAvatars = useCallback(async () => {
    if (!isTauriEnv()) return;
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const avatars = await invoke<Record<string, string>>("get_peer_avatars");
      if (avatars) {
        setPeerAvatars(avatars);
      }
    } catch (error) {
      reportFailure("invoke", error);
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
          onClick: () => navigate({ tab: "harnesses" }),
        },
      });
    },
    [refreshPeerAvatars, t, navigate]
  );

  const refreshHarnesses = useCallback(
    async (notifyNew = true) => {
      const request = ++revision.current.harnesses;
      try {
        const det = await api.listHarnesses();
        if (request !== revision.current.harnesses || scopeId !== getScopeId()) return;
        applyHarnessesSnapshot(det, notifyNew);
        markRead("harnesses", false);
      } catch {
        if (request === revision.current.harnesses) markRead("harnesses", true);
      }
    },
    [applyHarnessesSnapshot, markRead, scopeId]
  );

  const moduleRequests = useMemo(() => createModuleRequests({
    inScope: () => scopeId === getScopeId(),
    list: controller => readWithDeadline(controller, signal => api.listModules({ signal })),
    legacy: error => error instanceof ApiError && (error.status === 404 || error.status === 405),
    onLoading: setModulesLoading,
    onRead(result) {
      setModulesError(result.status === "error" ? result.message : null);
      if (result.status === "ready") {
        setModules(result.modules);
        setModulesSnapshot(result.modules);
      } else {
        setModules(null);
        setModulesSnapshot(null, result.status);
      }
    },
    onBusy(id, kind) {
      setModuleBusy(id, !!kind);
      if (kind) setModuleActionErrors(prev => ({ ...prev, [id]: undefined }));
      setModuleBusyById(prev => ({ ...prev, [id]: kind }));
    },
  }), [scopeId]);

  useLayoutEffect(() => {
    const stop = () => {
      moduleRequests.reset();
      setModulesSnapshot(null);
    };
    const detach = subscribeScope(stop);
    return () => { detach(); stop(); };
  }, [moduleRequests]);

  const refreshModules = useCallback(async () => {
    // The coordinator publishes the read error independently of action errors.
    await moduleRequests.refresh();
  }, [moduleRequests]);

  const runModuleAction = useCallback((
    id: ModuleId,
    kind: ModuleAction,
    post: (signal: AbortSignal) => Promise<ModuleActionResponse | ModuleStatusSnapshot>,
  ) => {
    const row = getModulesSnapshot()?.find(item => item.id === id);
    if (!onlineRef.current || !row || row.installing) return Promise.resolve();
    const name = row.descriptor.display_name;
    const m: typeof t.modules & {
      actionAccepted?: string; actionTimeout?: string; actionUnconfirmed?: string;
    } = t.modules;
    return moduleRequests.run(id, kind, controller => readWithDeadline(controller, post), result => {
      if (result.status === "accepted") {
        toast.info(fmt(m.actionAccepted ?? "{name}: request accepted; checking status…", { name }));
      } else if (result.status === "complete") {
        const template = kind === "install" ? m.installSuccess
          : kind === "update" ? m.updateSuccess
          : kind === "uninstall" ? m.uninstallSuccess : m.toggleSuccess;
        toast.success(fmt(template, { name }));
      } else {
        const message = result.status === "error" ? result.message : fmt(
          result.status === "timeout"
            ? m.actionTimeout ?? "{name}: timed out waiting for completion."
            : m.actionUnconfirmed ?? "{name}: could not confirm completion. Refresh to check.",
          { name },
        );
        setModuleActionErrors(prev => ({ ...prev, [id]: message }));
        toast.error(fmt(m.actionError, { error: message }));
      }
    });
  }, [moduleRequests, t.modules]);

  const handleInstallModule = useCallback(
    (id: ModuleId, body?: ModuleActionRequest) =>
      runModuleAction(id, "install", signal => api.installModule(id, body, signal)),
    [runModuleAction],
  );

  const handleUpdateModule = useCallback(
    (id: ModuleId, body?: ModuleActionRequest) =>
      runModuleAction(id, "update", signal => api.updateModule(id, body, signal)),
    [runModuleAction],
  );

  const handleUninstallModule = useCallback(
    (id: ModuleId) => runModuleAction(id, "uninstall", async signal => {
      const expected = modules?.find(item => item.id === id);
      const current = await api.getModule(id, { signal });
      if (signal.aborted || scopeId !== getScopeId() || !onlineRef.current || !expected || current.id !== id ||
          !current.installed || current.installing || current.install_source !== expected.install_source ||
          (current.install_source !== "npm" && current.install_source !== "release")) {
        const m: typeof t.modules & { uninstallChanged?: string } = t.modules;
        throw new Error(m.uninstallChanged ?? "Module status changed. Refresh before uninstalling.");
      }
      return api.uninstallModule(id, signal);
    }),
    [runModuleAction, scopeId, modules, t.modules],
  );

  const handleToggleModuleEnabled = useCallback(
    (id: ModuleId, enabled: boolean) =>
      runModuleAction(id, enabled ? "enable" : "disable", signal =>
        enabled ? api.enableModule(id, signal) : api.disableModule(id, signal),
      ),
    [runModuleAction],
  );

  const refreshFederation = useCallback(async (opts?: { checkUpdate?: boolean }) => {
    if (scopeId !== getScopeId()) return;
    federationRequest.current?.controller.abort();
    const request: NonNullable<typeof federationRequest.current> = { controller: new AbortController() };
    federationRequest.current = request;
    const current = () => federationRequest.current === request && scopeId === getScopeId();
    try {
      const fed = await readWithDeadline(request.controller, signal => api.getFederationStatus({ ...opts, signal }));
      if (!current()) return;
      setFederationStatus(request.lan ? { ...fed, discovered_lan_nodes: request.lan } : fed);
      markRead("federation", false);
    } catch {
      if (current()) markRead("federation", true);
    } finally {
      if (federationRequest.current === request) federationRequest.current = null;
    }
  }, [markRead, scopeId]);

  const replaceSchedules = useCallback((tasks: ScheduledTask[]) => {
    const sorted = sortSchedules(tasks);
    schedulesRef.current = sorted;
    setSchedules(sorted);
    const ids = new Set(sorted.map(task => task.id));
    setSelectedScheduleId(id => ids.has(id) ? id : "");
    setScheduleRunsById(previous => {
      const removed = Object.keys(previous).filter(id => !ids.has(id));
      if (!removed.length) return previous;
      const next = { ...previous };
      for (const id of removed) delete next[id];
      return next;
    });
  }, []);

  // Independent deadline and error state keep older hubs and slow schedule
  // reads from affecting health, room history or the other lists.
  const refreshSchedules = useCallback(async () => {
    if (scopeId !== getScopeId()) return;
    scheduleRequest.current?.controller.abort();
    const controller = new AbortController();
    const changes = new Map<string, ScheduledTask | null>();
    scheduleRequest.current = { controller, changes };
    const started = revision.current.schedules;
    const current = () => scheduleRequest.current?.controller === controller && scopeId === getScopeId();
    setSchedulesLoading(true);
    try {
      const tasks = await readWithDeadline(controller, signal => api.listSchedules({ signal }));
      if (!current()) return;
      const byId = new Map(tasks.map(task => [task.id, task]));
      if (started !== revision.current.schedules) {
        for (const [id, task] of changes) {
          if (task) byId.set(id, task);
          else byId.delete(id);
        }
      }
      replaceSchedules([...byId.values()]);
      setSchedulesError(null);
    } catch (error) {
      if (current()) setSchedulesError(error instanceof Error ? error.message : String(error));
    } finally {
      if (current()) {
        scheduleRequest.current = null;
        setSchedulesLoading(false);
      }
    }
  }, [scopeId, replaceSchedules]);

  const refreshAll = useCallback(
    async (opts?: { includeSessions?: boolean; passive?: boolean }) => {
      if (scopeId !== getScopeId() || refreshInFlightRef.current) return;
      const request = new AbortController();
      const changes: RoomChanges = new Map();
      refreshInFlightRef.current = { controller: request, rooms: changes };
      const retired = () => refreshInFlightRef.current?.controller !== request || scopeId !== getScopeId();
      const includeSessions = opts?.includeSessions ?? true;
      const passive = opts?.passive ?? false;
      try {
        const skipLists = passive && sleepingRef.current;
        const started = { ...revision.current };
        const current = (key: keyof typeof started) => started[key] === revision.current[key];
        if (!skipLists) {
          setRoomRead(prev => ({ ...prev, refreshing: prev.status !== "loading" }));
          void refreshFederation();
          void refreshSchedules();
          void refreshModules();
        }
        const [h, st, roomResult, delivs, gls, pendingApprovals] = await readWithDeadline(request, signal => Promise.all([
          api.healthz({ signal }),
          api.status({ passive, signal }),
          skipLists ? null : api.listRooms({ signal }).catch((e: unknown) => e instanceof Error ? e : new Error(String(e))),
          skipLists ? null : api.listDeliveries({ signal }).catch(() => null),
          skipLists ? null : api.listGoals(undefined, { signal }).catch(() => null),
          skipLists ? null : api.listPendingApprovals({ signal }).catch(() => null),
        ]));
        if (retired()) return;
        const rms = Array.isArray(roomResult) ? mergeRoomList(roomResult, roomsRef.current, changes) : null;
        if (!skipLists) {
          markRead("rooms", !rms);
          setRoomRead({
            status: !rms ? "error" : rms.length ? "ready" : "empty",
            refreshing: false, error: roomResult instanceof Error ? roomResult : null,
          });
          if (current("deliveries")) markRead("deliveries", !delivs);
          if (current("goals")) markRead("goals", !gls);
        }
        setHealth(h);
        if (current("pause")) setPaused(st.paused);
        setUptimeSecs(st.uptime_secs);
        setLocalNodeId(st.local_node_id);
        if (current("peers")) {
          setPeers(st.peers);
          setPeersLoading(false);
          setPeersError(null);
        }
        if (current("sleep") && typeof st.sleeping === "boolean") {
          setSleeping(st.sleeping);
        }
        if (current("sleep") && typeof st.idle_sleep_minutes === "number") {
          setIdleSleepMinutes(st.idle_sleep_minutes);
        }
        if (rms) replaceRooms(rms);
        // An intervening WS update invalidates list membership, not the
        // per-ID evidence for other targets in that HTTP response.
        if (delivs) mergeDeliveries(delivs, current("deliveries"));
        if (gls && current("goals")) setGoals(goalSync.snapshot(gls));
        if (pendingApprovals && current("approvals")) setApprovals(pendingApprovals);
        setOnline(true);
        setReconnecting(false);
        setAuthSyncing(false);

        // Room history has its own lifetime. A slow peer or room must not
        // block the next health poll, and ambient WS activity cannot starve it.
        if (!skipLists && !st.sleeping && history.current?.id === selectedRoomRef.current) {
          history.current.refresh();
        }

        if (includeSessions && !st.sleeping && current("sessions") && current("peers")) {
          // Only query local online peers here; remote federated peers update on-demand / via WS
          // so periodic refreshes never fan out cross-machine RPC storms.
          const localOnlinePeers = st.peers.filter(
            (p) => p.endpoint.kind === "local" && p.online
          );
          const sessionLists = await readWithDeadline(request, signal => Promise.allSettled(
            localOnlinePeers.map((p) => api.listPeerSessions(p.id, undefined, { signal }))
          )).catch(() => null);
          if (retired() || !current("sessions") || !current("peers")) return;
          if (!sessionLists) {
            markRead("sessions", true);
            return;
          }
          const fetchedIds = new Set<string>();
          const flat = sessionLists.flatMap((result, index) => {
            const id = localOnlinePeers[index].id;
            if (result.status === "rejected" || result.value.some((s) => s.peer_id !== id)) return [];
            fetchedIds.add(id);
            return result.value;
          });
          markRead("sessions", fetchedIds.size !== localOnlinePeers.length);
          if (fetchedIds.size) setSessions((prev) => [
            ...prev.filter((s) => !fetchedIds.has(s.peer_id)),
            ...flat,
          ]);
        }
      } catch (err) {
        if (retired()) return;
        request.abort();
        const error = err instanceof Error ? err : new Error(String(err));
        setRoomRead(prev => prev.status === "loading"
          ? { status: "error", error, refreshing: false } : prev);
        if (err instanceof ApiError && (err.status === 401 || err.status === 403)) {
          setAuthSyncing(true);
        } else {
          setAuthSyncing(false);
        }
        setPeersLoading(false);
        setPeersError(err instanceof Error ? err.message : String(err));
        setOnline(false);
        setReconnecting(true);
      } finally {
        if (refreshInFlightRef.current?.controller === request) {
          refreshInFlightRef.current = null;
          setRoomRead(prev => prev.refreshing ? { ...prev, refreshing: false } : prev);
        }
      }
    },
    [markRead, replaceRooms, scopeId, refreshFederation, refreshSchedules, refreshModules, goalSync, mergeDeliveries]
  );

  // An initial WS snapshot can retire the bootstrap poll before it supplied
  // daemon metadata. Fetch only the fields missing from that snapshot.
  useEffect(() => {
    if (!online || health || !historyVersion || refreshInFlightRef.current) return;
    const controller = new AbortController();
    void readWithDeadline(controller, signal => Promise.all([api.healthz({ signal }), api.status({ passive: true, signal })]))
      .then(([info, state]) => {
        if (controller.signal.aborted || scopeId !== getScopeId()) return;
        setHealth(info);
        setUptimeSecs(state.uptime_secs);
        setLocalNodeId(state.local_node_id);
      })
      .catch(() => { /* The next passive poll retries metadata. */ });
    return () => controller.abort();
  }, [online, health, scopeId, historyVersion]);

  // Only join reads within one visit. A reconnect snapshot also starts a
  // fresh visit, even if the room ID and online state never changed.
  const readingRoom = activeTab === "rooms" && online && !sleeping && !selectedChannelId.startsWith("draft:");
  useLayoutEffect(() => {
    markRead("messages", false);
    if (!readingRoom || !selectedRoomId || scopeId !== getScopeId() ||
        selectedRoomId !== selectedRoomRef.current || selectedChannelId !== selectedChannelRef.current) return;
    const id = selectedRoomId;
    const channelId = selectedChannelId;
    let active = true;
    let pending: AbortController | undefined;
    let older: AbortController | undefined;
    let olderError: Error | undefined;
    const current = () => active && selectedRoomRef.current === id &&
      selectedChannelRef.current === channelId && scopeId === getScopeId();
    const channels = windows.current.get(id) ?? new Map<string, ChannelHistory>();
    windows.current.set(id, channels);
    const cache = channels.get(channelId) ?? {
      bounds: { hasOlder: false, expanded: false }, confirmed: new Set<string>(),
    };
    channels.set(channelId, cache);
    const { bounds, confirmed } = cache;
    const publish = () => {
      if (current()) setPageState({ ...bounds, roomId: id, channelId, loadingOlder: !!older, olderError });
    };
    publish();

    function commit(page: RoomMessagePage, direction: PageDirection, limit: 100 | 500) {
      const anchor = direction === "before" ? bounds.first : bounds.last;
      const first = page[0]?.id;
      const last = page.at(-1)?.id;
      const next = direction === "before" ? first : last;
      if (page.some(m => !m.id.trim() || m.room_id !== id || (m.channel_id ?? "main") !== channelId) ||
          (page.has_more && !next) ||
          (direction !== "latest" && next && confirmed.has(next))) {
        throw new Error("Invalid or repeated room history cursor");
      }
      if (page.length) {
        for (const row of page) {
          confirmed.add(row.id);
          rememberMessageReceipts(row);
        }
        roomStore.reconcile(id, page);
        setMessages(prev => mergeRoomPage(prev, id, page, direction, anchor));
      }
      // A short legacy poll can finish after the user expanded to 500.
      if (limit === 100 && bounds.legacyLimit === 500 && page.has_more === undefined) return;
      if (direction !== "after") {
        bounds.first = first ?? bounds.first;
        bounds.hasOlder = page.has_more ?? (limit === 100 && page.length >= limit);
        bounds.legacyLimit = page.has_more === undefined ? limit : undefined;
        bounds.expanded ||= direction === "before" || limit === 500;
      }
      if (direction !== "before") bounds.last = last ?? bounds.last;
      publish();
    }

    const reads = createResourceStore(async (key) => {
      if (!current() || key !== id) throw new Error("Room selection changed");
      const items: ChatMessage[] = [];
      do {
        const tail = bounds.last;
        const after = bounds.legacyLimit ? undefined : tail;
        pending = new AbortController();
        const limit = bounds.legacyLimit === 500 ? 500 : undefined;
        const page = await readWithDeadline(pending, signal =>
          api.listRoomMessages(id, limit, { signal, channel_id: channelId, after_message_id: after }));
        if (!current()) throw new Error("Room selection changed");
        // A Hub downgrade can silently ignore cursor parameters.
        const advancing = !!after && page.has_more !== undefined;
        commit(page, advancing ? "after" : "latest", limit ?? 100);
        items.push(...page);
        if (!limit && page.has_more === undefined && page.length >= 100 && tail &&
            !page.some(m => m.id === tail)) {
          // Missing overlap on an old Hub. Keep this window even if the
          // single bounded recovery read fails or still leaves a gap.
          await loadOlder();
        }
        if (!advancing || !page.has_more) break;
      } while (current());
      roomStore.expireBefore(Date.now() - ROOM_STREAM_IDLE_MS);
      return { items };
    }, snapshot => snapshot.items.length === 0);
    setMessageReads(reads);
    const unsubscribe = reads.subscribe(id, () => {
      if (!current()) return;
      const { status, refreshing } = reads.getSnapshot(id);
      if (!refreshing && status !== "loading") markRead("messages", status === "error");
    });
    async function loadOlder() {
      if (!current() || older || !bounds.hasOlder || !bounds.first) return;
      const before = bounds.legacyLimit ? undefined : bounds.first;
      older = new AbortController();
      olderError = undefined;
      publish();
      try {
        const page = await readWithDeadline(older, signal =>
          api.listRoomMessages(id, before ? 100 : 500, { signal, channel_id: channelId, before_message_id: before }));
        if (!current()) return;
        commit(page, before && page.has_more !== undefined ? "before" : "latest", before ? 100 : 500);
      } catch (cause) {
        olderError = cause instanceof Error ? cause : new Error(String(cause));
      } finally {
        older = undefined;
        publish();
      }
    }
    const refresh = () => { void reads.refresh(id); };
    const cancel = () => {
      if (!active) return;
      active = false;
      history.current = null;
      unsubscribe();
      pending?.abort();
      older?.abort();
      reads.dispose();
    };
    history.current = { id, channelId, refresh, cancel, loadOlder };
    const detach = subscribeScope(cancel);
    refresh();
    return () => { detach(); cancel(); };
  }, [readingRoom, selectedRoomId, selectedChannelId, historyVersion, scopeId, roomStore, markRead, rememberMessageReceipts]);

  const loadOlder = useCallback(async () => {
    if (history.current?.id === selectedRoomId && history.current.channelId === selectedChannelId) {
      await history.current.loadOlder();
    }
  }, [selectedRoomId, selectedChannelId]);
  const roomHistory = readingRoom && pageState?.roomId === selectedRoomId && pageState.channelId === selectedChannelId
    ? { ...pageState, loadOlder } : undefined;

  function applyDelivery(delivery: DeliveryRecord) {
    revision.current.deliveries++;
    mergeDeliveries([delivery], false);
  }

  // A control response and its WS echo can arrive in either order.
  // Whichever wins also owns clearing any now-obsolete attention toast.
  function applyGoalUpdate(detail: GoalDetail) {
    const next = goalSync.upsert(detail);
    if (!next) return;
    revision.current.goals++;
    setGoals(next);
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
  }

  function changeSchedule(id: string, task: ScheduledTask | null) {
    const previous = schedulesRef.current.find(item => item.id === id);
    if (task && previous && previous.updated_at > task.updated_at) return;
    revision.current.schedules++;
    scheduleRequest.current?.changes.set(id, task);
    const next = schedulesRef.current.filter(item => item.id !== id);
    if (task) next.push(task);
    replaceSchedules(next);
  }

  const recordRuns = useCallback((id: string, runs: ScheduleRunRecord[]) => {
    if (scopeId !== getScopeId() || !schedulesRef.current.some(task => task.id === id)) return;
    setScheduleRunsById(previous => ({
      ...previous, [id]: mergeRuns(previous[id] ?? [], runs.filter(run => run.schedule_id === id)),
    }));
  }, [scopeId]);

  function receive(parsed: WsUiEvent) {
    if (scopeId !== getScopeId()) return;
    switch (parsed.type) {
      case "snapshot": {
        const snap = parsed.payload;
        retire();
        history.current?.cancel();
        renewHistory();
        setOnline(true);
        setReconnecting(false);
        setAuthSyncing(false);
        const rev = revision.current;
        rev.peers++;
        rev.sessions++;
        rev.deliveries++;
        rev.pause++;
        if (snap.sleeping !== undefined) rev.sleep++;
        markRead("rooms", false);
        markRead("deliveries", false);
        markRead("sessions", false);
        setPaused(snap.paused);
        setPeers(snap.peers);
        setPeersLoading(false);
        setPeersError(null);
        setSessions(snap.sessions);
        replaceRooms(mergeRoomList(snap.rooms, roomsRef.current, new Map()));
        setRoomRead({ status: snap.rooms.length ? "ready" : "empty", refreshing: false, error: null });
        mergeDeliveries(snap.deliveries, true);
        if (snap.schedules) {
          rev.schedules++;
          scheduleRequest.current?.controller.abort();
          scheduleRequest.current = null;
          replaceSchedules(snap.schedules);
          setSchedulesLoading(false);
          setSchedulesError(null);
        }
        if (snap.goals) {
          rev.goals++;
          markRead("goals", false);
          setGoals(goalSync.snapshot(snap.goals));
        }
        if (typeof snap.sleeping === "boolean") {
          setSleeping(snap.sleeping);
        }
        if (typeof snap.idle_sleep_minutes === "number") {
          setIdleSleepMinutes(snap.idle_sleep_minutes);
        }
        break;
      }
      case "peer_updated": {
        revision.current.peers++;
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
        revision.current.sessions++;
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
        revision.current.sessions++;
        const batch = parsed.payload;
        setSessions((prev) => [
          ...batch.sessions,
          ...prev.filter((s) => s.peer_id !== batch.peer_id),
        ]);
        break;
      }
      case "room_updated": {
        const room = parsed.payload;
        refreshInFlightRef.current?.rooms.set(room.id, "replace");
        const next = [...roomsRef.current];
        const idx = next.findIndex(r => r.id === room.id);
        if (idx !== -1 && compareRoomSummary(room, next[idx]) <= 0) {
          // Even an old summary can arrive with a newer title or activity time.
          next[idx] = withRoomSummary(room, next[idx]);
        } else {
          advanceSummary(room.id);
          if (idx === -1) next.unshift(room);
          else next[idx] = room;
        }
        setRooms(next);
        break;
      }
      case "room_deleted": {
        const deletedId = parsed.payload.id;
        refreshInFlightRef.current?.rooms.set(deletedId, "replace");
        replaceRooms(roomsRef.current.filter(r => r.id !== deletedId), deletedId);
        break;
      }
      case "message_updated":
      case "message_created": {
        const msg = parsed.payload;
        rememberMessageReceipts(msg);
        const changes = refreshInFlightRef.current?.rooms;
        if (changes && !changes.has(msg.room_id)) changes.set(msg.room_id, "activity");
        setMessages((prev) => {
          const index = prev.findIndex(m => m.room_id === msg.room_id && m.id === msg.id);
          if (index >= 0) {
            const next = prev.slice();
            next[index] = mergeRoomMessage(prev[index], msg);
            return next;
          }
          return [...prev, msg];
        });
        setRooms((prev) => {
          const existing = prev.find((r) => r.id === msg.room_id);
          if (existing) {
            return prev.map((r) =>
              r.id === msg.room_id && r.updated_at < msg.created_at ? { ...r, updated_at: msg.created_at } : r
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
        applyDelivery(parsed.payload);
        break;
      }
      case "stream_delta": {
        const delta = parsed.payload;
        if (!delta.room_id?.trim()) break;
        if (delta.kind === "status" && delta.is_error === true && delta.delta.trim()) {
          toast.error(`${delta.peer_id}: ${delta.delta.trim()}`);
        }
        break;
      }
      case "approval_blocked": {
        if (!parsed.payload.room_id?.trim()) break;
        setApprovalAlerts((prev) => [...prev.slice(-4), parsed.payload]);
        break;
      }
      case "approval_requested": {
        revision.current.approvals++;
        const next = parsed.payload;
        setApprovals((prev) => {
          if (next.status !== "pending") return prev.filter((a) => a.id !== next.id);
          const idx = prev.findIndex((a) => a.id === next.id);
          if (idx === -1) return [next, ...prev];
          const copy = [...prev];
          copy[idx] = next;
          return copy;
        });
        break;
      }
      case "approval_resolved": {
        revision.current.approvals++;
        const resolved = parsed.payload;
        setApprovals((prev) => prev.filter((a) => a.id !== resolved.id));
        break;
      }
      case "pause_changed": {
        revision.current.pause++;
        setPaused(parsed.payload.paused);
        break;
      }
      case "sleep_changed": {
        revision.current.sleep++;
        setSleeping(Boolean(parsed.payload.sleeping));
        setIdleSleepMinutes(parsed.payload.idle_sleep_minutes);
        break;
      }
      case "session_graph_progress": {
        dispatchSync({ type: "push", progress: parsed.payload });
        break;
      }
      case "schedule_updated":
        changeSchedule(parsed.payload.id, parsed.payload);
        break;
      case "schedule_deleted":
        changeSchedule(parsed.payload.id, null);
        break;
      case "schedule_run_recorded":
        recordRuns(parsed.payload.schedule_id, [parsed.payload]);
        break;
      case "goal_updated": {
        applyGoalUpdate(parsed.payload);
        break;
      }
      case "goal_deleted": {
        revision.current.goals++;
        const deletedId = parsed.payload.id;
        setGoals(goalSync.remove(deletedId));
        setSelectedGoalId((prev) => (prev === deletedId ? "" : prev));
        dismissGoalToasts(deletedId);
        break;
      }
      case "goal_attention": {
        if (goalSync.acceptAttention(parsed.payload)) notifyGoal(parsed.payload);
        break;
      }
      case "command_logged":
      case "command_logs_cleared": {
        commandLogs.enqueue(parsed);
        break;
      }
      case "federation_updated": {
        void refreshFederation();
        break;
      }
      case "federation_lan_updated": {
        // A partial push supersedes only this field of the pending list.
        if (federationRequest.current) federationRequest.current.lan = parsed.payload;
        setFederationStatus((prev) =>
          prev ? { ...prev, discovered_lan_nodes: parsed.payload } : prev
        );
        break;
      }
      case "federation_pair_requested": {
        void refreshFederation();
        notifyPair(parsed.payload);
        break;
      }
    }
  }

  useHubEvents({
    retireReads: () => {
      retire();
      leaveRoom();
      federationRequest.current?.controller.abort();
      federationRequest.current = null;
      setRoomRead(prev => prev.refreshing ? { ...prev, refreshing: false } : prev);
    },
    pollModules: online && modules?.some(row => row.installing && !moduleBusyById[row.id])
      ? refreshModules : undefined,
    scopeId, sleeping, receive, refreshAll, setOnline, setReconnecting, setAuthSyncing, setWebUnlockReady,
  });
  const updates = useUpdates({ online, t, navigate, refreshHarnesses, refreshFederation });
  useEffect(() => {
    if (!online) return;
    lastWakeDetectAtRef.current = Date.now();
    void refreshHarnesses(true);
  }, [online, refreshHarnesses]);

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
  }, [online, refreshHarnesses, refreshAll]);

  // Refresh setup after a terminal push/poll, but not after restoring that
  // very same report from setup. Onboarding can close before or after either.
  const refreshedRun = useRef<string | null>(null);
  useEffect(() => {
    if (sgRun.active || !sgRun.progress || refreshedRun.current === sgRun.expectedRunId) return;
    refreshedRun.current = sgRun.expectedRunId;
    if (sgRun.progress !== sgSetup?.progress) retrySetup();
  }, [sgRun.active, sgRun.progress, sgRun.expectedRunId, sgSetup, retrySetup]);

  const progressRevision = useRef(sgRun.revision);
  useLayoutEffect(() => { progressRevision.current = sgRun.revision; }, [sgRun.revision]);
  useEffect(() => {
    if (!online) return;
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const current = () => !disposed && scopeId === getScopeId() && setupGeneration.current === setupRequest;
    async function load(attempt: number) {
      if (!current()) return;
      const revision = progressRevision.current;
      try {
        const setup = await api.sessionGraphSetup();
        if (!current()) return;
        setSgSetup(setup);
        dispatchSync({ type: "setup", setup, revision });
      } catch (reason) {
        if (!current()) return;
        dispatchSync({ type: "setupError", error: String(reason) });
        if (attempt < 3) timer = setTimeout(() => void load(attempt + 1), 1000 * 2 ** attempt);
      }
    }
    void load(0);
    return () => {
      disposed = true;
      clearTimeout(timer);
    };
  }, [online, scopeId, setupRequest]);

  useEffect(() => {
    if (!online || !sgSetup || onboardingOpen || setupCheckedRef.current) return;
    setupCheckedRef.current = true;
    if (!sgSetup.initialized && !wizardDismissed) setWizardOpen(true);
  }, [online, sgSetup, wizardDismissed, onboardingOpen]);

  useSyncPoll(online && sgRun.active, async (cancelled) => {
    const revision = sgRun.revision;
    const current = () => !cancelled() && scopeId === getScopeId();
    try {
      const { syncing, progress } = await api.sessionGraphSyncStatus();
      if (current()) dispatchSync({ type: "poll", revision, syncing, progress });
    } catch (reason) {
      if (current()) dispatchSync({ type: "pollError", revision, error: String(reason) });
    }
  });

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

  const pendingPairCount = useMemo(() => {
    if (!federationStatus?.pending_pair_requests.length) return 0;
    // The shell only owns the status snapshot. F2 loads pair history on demand.
    return selectPairQueue({ incoming: [], outgoing: [] }, federationStatus, Date.now())
      .filter(row => row.needsDecision).length;
  }, [federationStatus]);

  const currentRoomGoal = useMemo(() => {
    const rm = rooms.find((r) => r.id === selectedRoomId);
    if (!rm?.goal_id) return null;
    return goals.find((g) => g.goal.id === rm.goal_id) ?? null;
  }, [rooms, selectedRoomId, goals]);

  const enabledSchedulesCount = schedules.filter(task => task.enabled).length;

  const handleCreateSchedule = async (body: CreateScheduleRequest) => {
    const task = await api.createSchedule(body);
    if (scopeId !== getScopeId()) return task;
    changeSchedule(task.id, task);
    setSelectedScheduleId(task.id);
    return task;
  };

  const handleUpdateSchedule = async (id: string, body: UpdateScheduleRequest) => {
    const task = await api.updateSchedule(id, body);
    if (scopeId === getScopeId() && schedulesRef.current.some(item => item.id === id)) changeSchedule(id, task);
  };

  const handleToggleScheduleEnabled = (id: string, enabled: boolean) => handleUpdateSchedule(id, { enabled });

  const handleDeleteSchedule = async (id: string) => {
    await api.deleteSchedule(id);
    if (scopeId === getScopeId()) changeSchedule(id, null);
  };

  const handleRunScheduleNow = async (id: string) => {
    const { schedule, run } = await api.runScheduleNow(id);
    if (scopeId !== getScopeId() || !schedulesRef.current.some(item => item.id === id)) return;
    changeSchedule(id, schedule);
    recordRuns(id, [run]);
  };

  const handleLoadScheduleRuns = useCallback(async (id: string, signal?: AbortSignal) => {
    const runs = await api.listScheduleRuns(id, 50, { signal });
    if (!signal?.aborted) recordRuns(id, runs);
  }, [recordRuns]);

  const handleCreateRoomGoal = async (id: string, body: Parameters<typeof api.createGoal>[0]) => {
    const created = await api.createRoomGoal(id, body);
    if (!validGoalDetail(created) || created.goal.room_id !== id) {
      throw new Error("Room goal creation was not confirmed");
    }
    if (scopeId !== getScopeId()) return;
    applyGoalUpdate(created);
    refreshInFlightRef.current?.rooms.set(id, "replace");
    setRooms(prev => prev.map(room => room.id === id && !room.goal_id
      ? { ...room, goal_id: created.goal.id } : room));
  };

  const handleCreateGoal = async (body: Parameters<typeof api.createGoal>[0]) => {
    const created = await api.createGoal(body);
    if (scopeId === getScopeId()) applyGoalUpdate(created);
    return created;
  };

  const handleControlGoal = async (goalId: string, req: GoalControlRequest) => {
    const updated = await api.controlGoal(goalId, req);
    if (scopeId !== getScopeId()) return;
    applyGoalUpdate(updated);
  };

  const handleDeleteGoal = async (goalId: string) => {
    await api.deleteGoal(goalId);
    if (scopeId !== getScopeId()) return;
    revision.current.goals++;
    setGoals(goalSync.remove(goalId));
    setSelectedGoalId((prev) => (prev === goalId ? "" : prev));
    dismissGoalToasts(goalId);
  };

  async function handleTogglePause() {
    if (!online || writes.current.has("pause")) return;
    writes.current.add("pause");
    setTogglingPause(true);
    try {
      const res = paused ? await api.resume() : await api.pause();
      revision.current.pause++;
      setPaused(res.paused);
      await refreshAll();
    } catch (err) {
      toast.error(String(err));
    } finally {
      writes.current.delete("pause");
      setTogglingPause(false);
    }
  }

  async function changePower(action: () => Promise<SleepStatusPayload>, refresh = false) {
    if (!online || writes.current.has("power")) return;
    writes.current.add("power");
    setSleepBusy(true);
    setPowerError(null);
    try {
      const res = await action();
      revision.current.sleep++;
      setSleeping(res.sleeping);
      setIdleSleepMinutes(res.idle_sleep_minutes);
      if (refresh) await refreshAll({ includeSessions: true });
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setPowerError(message);
      toast.error(message);
    } finally {
      writes.current.delete("power");
      setSleepBusy(false);
    }
  }

  async function changeDelivery(id: string, action: (id: string) => Promise<DeliveryRecord>) {
    // Both room views and Queue already hold deliveryLock for this ID.
    if (!online || sleeping || scopeId !== getScopeId()) return;
    if (activeTab === "rooms") requireInteraction(receipts.current.get(id)?.room_id ?? "");
    const result = await action(id);
    if (scopeId !== getScopeId()) return;
    // A parallel delivery can finish while the first one's refresh is in flight.
    if (rows.delivery(result) && result.id === id) applyDelivery(result);
    await refreshAll();
  }
  const handleCancelDelivery = (id: string) => changeDelivery(id, api.cancelDelivery);
  const handleRetryDelivery = (id: string) => changeDelivery(id, api.retryDelivery);

  const handleResolveApproval = async (
    id: string,
    body: ResolveRoomApprovalRequest,
  ): Promise<RoomApproval> => {
    const resolved = await api.resolveApproval(id, body);
    if (scopeId === getScopeId()) {
      revision.current.approvals++;
      setApprovals((prev) => prev.filter((a) => a.id !== id));
    }
    return resolved;
  };

  const handleSavePeer = async (peer: PeerProfile) => {
    await api.updatePeer(peer.id, peer);
    await refreshAll();
  };

  const handleDeletePeer = async (id: string) => {
    await api.deletePeer(id);
    await refreshAll();
  };

  const handleUpdateRoom = async (id: string, body: UpdateRoomRequest) => {
    const before = roomsRef.current.find(r => r.id === id);
    const result = await api.updateRoom(id, body);
    if (scopeId !== getScopeId()) return;
    if (!rows.room(result) || result.id !== id) throw new Error("Room update was not confirmed");
    if (before && roomsRef.current.includes(before)) {
      refreshInFlightRef.current?.rooms.set(id, "replace");
      setRooms(prev => prev.map(room => room.id === id ? result : room));
    }
    await refreshAll();
  };

  const handleDeleteRoom = async (id: string) => {
    const before = roomsRef.current.find(r => r.id === id);
    const result = await api.deleteRoom(id);
    if (scopeId !== getScopeId()) return;
    if (result?.deleted !== true || result.id !== id) throw new Error("Room deletion was not confirmed");
    if (before && roomsRef.current.includes(before)) {
      const event = { type: "room_deleted", payload: { id } } as const;
      roomStore.dispatch(event);
      receive(event);
    }
    await refreshAll();
  };

  const writeRoomSummary = async (id: string, action: "put" | "delete", request: () => Promise<Room>) => {
    const version = ++summaryWriteVersion.current;
    const generation = summaryGenerations.current.get(id);
    const isCurrent = () => scopeId === getScopeId() && version === summaryWriteVersion.current && selectedRoomRef.current === id;
    const before = roomsRef.current.find(room => room.id === id);
    let result: Room;
    try {
      result = await request();
    } catch (reason) {
      if (!isCurrent()) return;
      throw reason;
    }
    if (!isCurrent() || generation !== summaryGenerations.current.get(id)) return;
    if (!rows.room(result) || result.id !== id || (action === "put") !== Boolean(result.summary)) {
      throw new Error(getRoomSummaryMessages(resolvedLocale).notConfirmed);
    }
    const current = roomsRef.current.find(room => room.id === id);
    if (!current || !before || compareRoomSummary(current, before) !== 0) return;
    // A confirmed DELETE on older hubs has no clear revision, unlike a versioned WS clear.
    const legacyClear = action === "delete" && result.summary_rev === undefined &&
      (current.authority_epoch ?? 0) === (result.authority_epoch ?? 0);
    if (!legacyClear && compareRoomSummary(result, current) <= 0) return;
    advanceSummary(id);
    refreshInFlightRef.current?.rooms.set(id, "replace");
    const next = current === before ? result : {
      ...withRoomSummary(current, result), updated_at: Math.max(current.updated_at, result.updated_at),
    };
    setRooms(prev => prev.map(room => room.id === id ? next : room));
  };

  const handlePutRoomSummary = (id: string, body: RoomSummaryWriteRequest) =>
    writeRoomSummary(id, "put", () => api.putRoomSummary(id, body));
  const handleDeleteRoomSummary = (id: string, baseRev: number) =>
    writeRoomSummary(id, "delete", () => api.deleteRoomSummary(id, baseRev));

  const handleCreateRoom = async (req: CreateRoomRequest): Promise<Room> => {
    const result = await api.createRoom(req);
    if (scopeId !== getScopeId()) return result;
    if (!rows.room(result)) throw new Error("Room creation was not confirmed");

    refreshInFlightRef.current?.rooms.set(result.id, "replace");
    setRooms(prev => {
      const index = prev.findIndex(room => room.id === result.id);
      if (index === -1) return [result, ...prev];
      const next = [...prev];
      next[index] = result;
      return next;
    });
    setSelectedRoomId(result.id);
    navigate({ tab: "rooms", roomId: result.id });
    void refreshAll();
    return result;
  };

  function requireInteraction(id: string) {
    const room = roomsRef.current.find(r => r.id === id);
    if (scopeId !== getScopeId() || !onlineRef.current || sleepingRef.current || !hasAdminToken() ||
        selectedRoomRef.current !== id || !room || room.archived || !interactions.get(id)?.getSnapshot().enabled) {
      throw new Error(getTimelineV2Labels(resolvedLocale).human.readOnly);
    }
    return room;
  }

  // The feature-flagged legacy room route cannot provide a confirmed human plan.
  const handleSendRoomMessage = async (_roomId: string, _body: SendMessageRequest) => {
    throw new Error(getTimelineV2Labels(resolvedLocale).human.readOnly);
  };

  const handlePreviewHumanMessage = async (id: string, body: HumanMessageRequest, signal: AbortSignal) => {
    requireInteraction(id);
    return api.previewHumanMessage(id, body, signal);
  };

  const handleStopRequest = async (roomId: string, requestId: string) => {
    requireInteraction(roomId);
    const key = `stop:${requestId}`;
    if (writes.current.has(key)) throw new Error(getTimelineV2Labels(resolvedLocale).control.pending);
    writes.current.add(key);
    try {
      const result = await api.stopRequest(requestId);
      if (result.deliveries.some(d => d.room_id !== roomId)) throw new Error("Unexpected room in stop response");
      if (scopeId === getScopeId() && interactions.has(roomId)) {
        revision.current.deliveries++;
        mergeDeliveries(result.deliveries, false);
        setMessages(prev => prev.map(message =>
          message.room_id === roomId && message.request_id === requestId
            ? { ...message, request_stopped: true } : message));
        void refreshAll();
      }
      return result;
    } finally {
      writes.current.delete(key);
    }
  };

  const handleRoomPause = async (roomId: string, next: boolean) => {
    requireInteraction(roomId);
    const key = `room-pause:${roomId}`;
    if (writes.current.has(key)) throw new Error(getTimelineV2Labels(resolvedLocale).control.pending);
    writes.current.add(key);
    try {
      const result = await (next ? api.pauseRoom(roomId) : api.resumeRoom(roomId));
      if (scopeId !== getScopeId()) return;
      interactions.get(roomId)?.setPaused(result.paused);
      void refreshAll();
    } finally {
      writes.current.delete(key);
    }
  };

  const handleSendHumanMessage = async (
    roomId: string, body: HumanMessageRequest, members: string, signal: AbortSignal,
  ) => {
    const room = requireInteraction(roomId);
    // Recheck local, fresh and current membership while the same operation
    // is in flight. The Hub also checks the preview fingerprint at commit.
    const fresh = (await api.listRooms({ signal })).find(r => r.id === roomId);
    signal.throwIfAborted();
    const current = requireInteraction(roomId);
    const state = interactions.get(roomId)?.forOperation(body.op_id)?.getSnapshot();
    if (!fresh || fresh.archived || ![room, fresh, current].every(r => memberKey(r) === members) ||
        !state?.sending || state.draft.op_id !== body.op_id || !body.preview_fingerprint?.trim()) {
      void refreshAll();
      throw new Error(getTimelineV2Labels(resolvedLocale).human.changed);
    }
    const result = await api.sendHumanMessage(roomId, body);
    if (scopeId !== getScopeId()) throw new Error("Desktop connection changed");
    for (const delivery of result.deliveries) applyDelivery(delivery);
    if (history.current?.id === roomId && history.current.channelId === result.channel_id) history.current.refresh();
    void refreshAll();
    return result;
  };

  const handleCreateWorktree = async (
    body: CreateWorktreeRequest,
  ): Promise<WorktreeStatusView> => api.createWorktree(body);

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
    navigate({ tab: "sessiongraph" });
  };

  const tauriEnv = isTauriEnv();
  const isMacTauri =
    tauriEnv &&
    typeof navigator !== "undefined" &&
    /Mac/i.test(navigator.platform || navigator.userAgent);
  const showWebUnlockCard =
    !tauriEnv && webUnlockReady && (!getAuthToken() || authSyncing);
  function unlock(token: string) {
    setWebSessionToken(token, true);
    setAuthSyncing(false);
    void refreshAll();
  }

  function persistOnboardingState(state: OnboardingState, completed: boolean) {
    setOnboardingState(state);
    if (typeof window === "undefined") return;
    try {
      window.localStorage.setItem(ONBOARDING_STATE_KEY, JSON.stringify(state));
      if (completed) window.localStorage.setItem(ONBOARDING_DONE_KEY, "1");
      else window.localStorage.removeItem(ONBOARDING_DONE_KEY);
    } catch {
      // Session-only state when storage is unavailable.
    }
  }

  function dismissOnboarding(step: number) {
    if (!Number.isInteger(step) || step < 0 || step >= ONBOARDING_STEP_COUNT) return;
    persistOnboardingState({ status: "dismissed", step }, false);
    setOnboardingOpen(false);
  }

  function skipOnboarding() {
    persistOnboardingState({ status: "skipped", step: 0 }, true);
    setOnboardingOpen(false);
  }

  function completeOnboarding() {
    persistOnboardingState({ status: "complete", step: 0 }, true);
    setOnboardingOpen(false);
  }

  function finishOnboarding(jumpTo?: RouteTarget["tab"]) {
    completeOnboarding();
    if (jumpTo) navigate({ tab: jumpTo });
  }

  return {
    desktop, activeTab, navigate, tauriEnv, isMacTauri, showWebUnlockCard, unlock,
    health, online, authSyncing, reconnecting, paused, sleeping, uptimeSecs, localNodeId, failedReads,
    togglingPause, handleTogglePause, idleSleepMinutes, sleepBusy, powerError,
    onChangeIdleSleepMinutes: (minutes: number) => changePower(() => api.setSleepConfig(minutes)),
    onSleepDaemon: () => changePower(() => api.sleepDaemon(false)),
    onWakeDaemon: () => changePower(api.wakeDaemon, true),
    refreshAll, refreshHarnesses, refreshFederation, applyHarnessesSnapshot,
    modules, modulesLoading, modulesError, moduleActionErrors, moduleBusyById, refreshModules,
    handleInstallModule, handleUpdateModule, handleUninstallModule, handleToggleModuleEnabled,
    peers, peersLoading, peersError, visiblePeers, peersOnlineCount, peerAvatars, harnesses, sessions, federationStatus,
    rooms, selectedRoomId, messages, deliveries, currentRoomGoal, roomStore, approvalAlerts, approvals,
    roomRead: { ...roomRead, retry: refreshAll }, messageReads, roomHistory, roomDeliveries,
    handleUpdateRoom, handleDeleteRoom, handleCreateRoom, handleSendRoomMessage,
    interactionFor, selectRoomChannel, rememberLocatedMessage, handlePreviewHumanMessage, handleSendHumanMessage, handleStopRequest, handleRoomPause,
    handlePutRoomSummary, handleDeleteRoomSummary,
    handleResolveApproval,
    handleCreateWorktree, handleSavePeer, handleDeletePeer,
    goals, selectedGoalId, handleCreateGoal, handleCreateRoomGoal, handleControlGoal, handleDeleteGoal,
    schedules, schedulesLoading, schedulesError, selectedScheduleId, scheduleRunsById, enabledSchedulesCount,
    refreshSchedules, handleCreateSchedule, handleUpdateSchedule, handleDeleteSchedule,
    handleToggleScheduleEnabled, handleRunScheduleNow, handleLoadScheduleRuns,
    commandLogs, activeRoomsCount, goalsAttentionCount, pendingPairCount,
    queueAttentionDeliveries, deliveryLock, pendingDeliveriesCount, handleCancelDelivery, handleRetryDelivery,
    onboardingOpen, setOnboardingOpen, onboardingStep: onboardingState.step,
    dismissOnboarding, skipOnboarding, completeOnboarding, finishOnboarding, wizardOpen, sgSetup,
    sgRun, sgSyncing: sgRun.active, sgProgress: sgRun.progress, retrySetup,
    handleSyncPending, handleSyncStarted, handleOpenWizard, handleCloseWizard,
    handleOpenSearchFromWizard, ...updates,
  };
}

export type Controller = ReturnType<typeof useDesktopController>;
