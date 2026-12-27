import { useCallback, useEffect, useLayoutEffect, useMemo, useReducer, useRef, useState } from "react";
import { toast } from "sonner";
import { api, ApiError, getAuthToken, isTauriEnv, setWebSessionToken } from "../api";
import { usePreferences } from "../PreferencesContext";
import { fmt } from "../i18n";
import { getHarnessLabel, getHarnessMeta } from "../harnesses";
import type { Navigate, RouteTarget } from "../contracts/desktop";
import { createResourceStore, subscribeWs, type Resource } from "../runtime";
import { rows } from "../runtime/decode";
import { bindNavigation, getScopeId, subscribeScope } from "../runtime/scope";
import { createCommandLogQueue } from "../runtime/commandLogs";
import { useHubEvents } from "./useHubEvents";
import { createDeliveryLock, createRoomStore } from "../features/rooms";
import { selectPairQueue } from "../features/federation";
import { useNotifications } from "../runtime/notifications";
import { useUpdates } from "../runtime/updates";
import { initialSyncRun, reduceSyncRun } from "../features/sessiongraph/sync/model";
import { useSyncPoll } from "../runtime/polling";
import type {
  ApprovalBlockedPayload, ChatMessage, DeliveryRecord, FederationStatusResponse,
  GoalControlRequest, GoalDetail, HarnessDetection, HarnessKind, HealthResponse,
  PeerProfile, PeerStatusSummary, Room, SessionGraphSetupResponse,
  SessionRef, SleepStatusPayload, UpdateRoomRequest, WsUiEvent,
} from "../types";
import type { ReadKey } from "./messages";
import { bindRoomStore } from "./rooms";

const ONBOARDING_DONE_KEY = "flock.desktop.onboardingCompleted.v1";
const ONBOARDING_STATE_KEY = "flock.desktop.onboardingState.v1";
const ONBOARDING_STEP_COUNT = 5;
// Allow the full configurable CLI idle window before retiring orphaned fragments.
const ROOM_STREAM_IDLE_MS = 24 * 60 * 60 * 1000;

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
  const { t } = usePreferences();
  const [route, setRoute] = useState<RouteTarget>({ tab: "rooms" });
  const activeTab = route.tab;
  const [online, setOnline] = useState(false);
  const [reconnecting, setReconnecting] = useState(true);
  const [authSyncing, setAuthSyncing] = useState(false);
  const [webUnlockReady, setWebUnlockReady] = useState(() => isTauriEnv());
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [uptimeSecs, setUptimeSecs] = useState<number>(0);
  const [paused, setPaused] = useState(false);
  const [sleeping, setSleeping] = useState(false);
  const [idleSleepMinutes, setIdleSleepMinutes] = useState(30);
  const [sleepBusy, setSleepBusy] = useState(false);
  const [powerError, setPowerError] = useState<string | null>(null);
  const sleepingRef = useRef(false);
  sleepingRef.current = sleeping;
  const refreshInFlightRef = useRef<AbortController | null>(null);
  const retire = useCallback(() => {
    refreshInFlightRef.current?.abort();
    refreshInFlightRef.current = null;
  }, []);
  useLayoutEffect(() => {
    const detach = subscribeScope(retire);
    return () => { detach(); retire(); };
  }, [scopeId, retire]);
  // HTTP reads may finish after a newer WS snapshot, push or explicit refresh.
  const revision = useRef({
    peers: 0, sessions: 0, rooms: 0, deliveries: 0, goals: 0, federation: 0,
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
  const setRooms = useCallback((update: Room[] | ((prev: Room[]) => Room[])) => {
    const next = typeof update === "function" ? update(roomsRef.current) : update;
    roomsRef.current = next;
    renderRooms(next);
  }, []);
  const [roomRead, setRoomRead] = useState<Pick<Resource<Room[]>, "status" | "refreshing" | "error">>({
    status: "loading", refreshing: false, error: null,
  });
  const [roomStore] = useState(() => createRoomStore());
  useEffect(() => bindRoomStore(roomStore), [roomStore]);
  const [selectedRoomId, renderSelection] = useState("");
  const selectedRoomRef = useRef("");
  const setSelectedRoomId = useCallback((id: string) => {
    selectedRoomRef.current = id;
    renderSelection(id);
  }, []);
  const [snapshotVersion, newSnapshot] = useReducer((version: number) => version + 1, 0);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const messagesRef = useRef(messages);
  messagesRef.current = messages;
  const [messageReads, setMessageReads] = useState(() => createResourceStore<{
    before: Set<string>; items: ChatMessage[];
  }>(async () => { throw new Error("No room selected"); }));
  const history = useRef<{ id: string; refresh: () => void; cancel: () => void } | null>(null);
  const [deliveries, setDeliveries] = useState<DeliveryRecord[]>([]);
  const [goals, setGoals] = useState<GoalDetail[]>([]);
  const [federationStatus, setFederationStatus] = useState<FederationStatusResponse | null>(null);
  const [selectedGoalId, setSelectedGoalId] = useState<string>("");
  const [commandLogs] = useState(() => createCommandLogQueue(scopeId));
  useEffect(() => subscribeScope(commandLogs.dispose), [commandLogs]);
  const [approvalAlerts, setApprovalAlerts] = useState<ApprovalBlockedPayload[]>([]);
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
    if (target.tab === "rooms" && target.roomId !== undefined) setSelectedRoomId(target.roomId);
    if (target.tab === "goals" && target.goalId !== undefined) setSelectedGoalId(target.goalId);
    setRoute(target);
  }, [scopeId, setSelectedRoomId]);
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

  const refreshFederation = useCallback(async (opts?: { checkUpdate?: boolean }) => {
    const request = ++revision.current.federation;
    try {
      const fed = await api.getFederationStatus(opts);
      if (request !== revision.current.federation || scopeId !== getScopeId()) return;
      setFederationStatus(fed);
      markRead("federation", false);
    } catch {
      if (request === revision.current.federation) markRead("federation", true);
    }
  }, [markRead, scopeId]);

  const refreshAll = useCallback(
    async (opts?: { includeSessions?: boolean; passive?: boolean }) => {
      if (scopeId !== getScopeId() || refreshInFlightRef.current) return;
      const request = new AbortController();
      refreshInFlightRef.current = request;
      const retired = () => request.signal.aborted || scopeId !== getScopeId();
      const includeSessions = opts?.includeSessions ?? true;
      const passive = opts?.passive ?? false;
      try {
        const skipLists = passive && sleepingRef.current;
        const started = { ...revision.current };
        const current = (key: keyof typeof started) => started[key] === revision.current[key];
        if (!skipLists) setRoomRead(prev => ({ ...prev, refreshing: prev.status !== "loading" }));
        const [h, st, roomResult, delivs, gls] = await Promise.all([
          api.healthz({ signal: request.signal }),
          api.status({ passive, signal: request.signal }),
          skipLists ? null : api.listRooms({ signal: request.signal }).catch((e: unknown) => e instanceof Error ? e : new Error(String(e))),
          skipLists ? null : api.listDeliveries({ signal: request.signal }).catch(() => null),
          skipLists ? null : api.listGoals(undefined, { signal: request.signal }).catch(() => null),
          skipLists ? null : refreshFederation(),
        ]);
        if (retired()) return;
        const rms = Array.isArray(roomResult) ? roomResult : null;
        if (!skipLists) {
          if (current("rooms")) {
            markRead("rooms", !rms);
            setRoomRead({
              status: !rms ? "error" : rms.length ? "ready" : "empty",
              refreshing: false, error: roomResult instanceof Error ? roomResult : null,
            });
          }
          if (current("deliveries")) markRead("deliveries", !delivs);
          if (current("goals")) markRead("goals", !gls);
        }
        setHealth(h);
        if (current("pause")) setPaused(st.paused);
        setUptimeSecs(st.uptime_secs);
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
        if (rms && current("rooms")) {
          setRooms(rms);
          if (!rms.some(r => r.id === selectedRoomRef.current)) {
            setSelectedRoomId(rms.find(r => !r.archived)?.id ?? "");
          }
        }
        if (delivs && current("deliveries")) setDeliveries(delivs);
        if (gls && current("goals")) setGoals(gls);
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
          const sessionLists = await Promise.allSettled(
            localOnlinePeers.map((p) => api.listPeerSessions(p.id, undefined, { signal: request.signal }))
          );
          if (retired()) return;
          const fetchedIds = new Set<string>();
          const flat = sessionLists.flatMap((result, index) => {
            const id = localOnlinePeers[index].id;
            if (result.status === "rejected" || result.value.some((s) => s.peer_id !== id)) return [];
            fetchedIds.add(id);
            return result.value;
          });
          if (current("sessions")) markRead("sessions", fetchedIds.size !== localOnlinePeers.length);
          if (current("sessions") && fetchedIds.size) setSessions((prev) => [
            ...prev.filter((s) => !fetchedIds.has(s.peer_id)),
            ...flat,
          ]);
        }
      } catch (err) {
        if (retired()) return;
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
        if (refreshInFlightRef.current === request) {
          refreshInFlightRef.current = null;
          setRoomRead(prev => prev.refreshing ? { ...prev, refreshing: false } : prev);
        }
      }
    },
    [markRead, setRooms, setSelectedRoomId, scopeId, refreshFederation]
  );

  // An initial WS snapshot can retire the bootstrap poll before it supplied
  // daemon metadata. Fetch only the fields missing from that snapshot.
  useEffect(() => {
    if (!online || health || !snapshotVersion || refreshInFlightRef.current) return;
    const controller = new AbortController();
    const { signal } = controller;
    void Promise.all([api.healthz({ signal }), api.status({ passive: true, signal })])
      .then(([info, state]) => {
        if (signal.aborted || scopeId !== getScopeId()) return;
        setHealth(info);
        setUptimeSecs(state.uptime_secs);
      })
      .catch(() => { /* The next passive poll retries metadata. */ });
    return () => controller.abort();
  }, [online, health, scopeId, snapshotVersion]);

  // Only join reads within one visit. A reconnect snapshot also starts a
  // fresh visit, even if the room ID and online state never changed.
  const readingRoom = activeTab === "rooms" && online && !sleeping;
  useLayoutEffect(() => {
    markRead("messages", false);
    if (!readingRoom || !selectedRoomId || scopeId !== getScopeId()) return;
    const controller = new AbortController();
    const { signal } = controller;
    const reads = createResourceStore(async (id) => {
      if (signal.aborted || id !== selectedRoomId) throw new Error("Room selection changed");
      const before = new Set(messagesRef.current.filter(m => m.room_id === id).map(m => m.id));
      return { before, items: await api.listRoomMessages(id, undefined, { signal }) };
    }, snapshot => snapshot.items.length === 0);
    setMessageReads(reads);
    const accept = () => {
      if (signal.aborted || selectedRoomRef.current !== selectedRoomId || scopeId !== getScopeId()) return;
      const { status, data, refreshing } = reads.getSnapshot(selectedRoomId);
      if (refreshing || status === "loading") return;
      markRead("messages", status === "error");
      if (status === "error" || !data) return;
      roomStore.reconcile(selectedRoomId, data.items);
      roomStore.expireBefore(Date.now() - ROOM_STREAM_IDLE_MS);
      // Read pending React updates here so a WS push batched with the HTTP
      // completion is retained exactly once, even before the next render.
      const fetched = new Map(data.items.map((m) => [m.id, m]));
      setMessages((prev) => [
        ...prev.filter((m) => m.room_id !== selectedRoomId),
        ...fetched.values(),
        ...prev.filter((m) =>
          m.room_id === selectedRoomId && !data.before.has(m.id) && !fetched.has(m.id)
        ),
      ]);
    };
    const unsubscribe = reads.subscribe(selectedRoomId, accept);
    const refresh = () => { void reads.refresh(selectedRoomId); };
    const cancel = () => {
      if (signal.aborted) return;
      history.current = null;
      unsubscribe();
      controller.abort();
      reads.dispose();
    };
    history.current = { id: selectedRoomId, refresh, cancel };
    const detach = subscribeScope(cancel);
    refresh();
    return () => { detach(); cancel(); };
  }, [readingRoom, selectedRoomId, snapshotVersion, scopeId, roomStore, markRead]);

  function applyDelivery(delivery: DeliveryRecord) {
    revision.current.deliveries++;
    setDeliveries(prev => {
      const idx = prev.findIndex(d => d.id === delivery.id);
      if (idx === -1) return [delivery, ...prev];
      if (prev[idx].updated_at > delivery.updated_at) return prev;
      const next = [...prev];
      next[idx] = delivery;
      return next;
    });
  }

  function receive(parsed: WsUiEvent) {
    if (scopeId !== getScopeId()) return;
    switch (parsed.type) {
      case "snapshot": {
        const snap = parsed.payload;
        retire();
        history.current?.cancel();
        newSnapshot();
        setOnline(true);
        setReconnecting(false);
        setAuthSyncing(false);
        const rev = revision.current;
        rev.peers++;
        rev.sessions++;
        rev.rooms++;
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
        setRooms(snap.rooms);
        setRoomRead({ status: snap.rooms.length ? "ready" : "empty", refreshing: false, error: null });
        setDeliveries(snap.deliveries);
        if (snap.goals) {
          rev.goals++;
          markRead("goals", false);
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
        revision.current.rooms++;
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
        revision.current.rooms++;
        const deletedId = parsed.payload.id;
        if (history.current?.id === deletedId) history.current.cancel();
        const remaining = roomsRef.current.filter(r => r.id !== deletedId);
        setRooms(remaining);
        if (selectedRoomRef.current === deletedId) {
          setSelectedRoomId(remaining.find(r => !r.archived)?.id ?? "");
        }
        setMessages((prev) => prev.filter((m) => m.room_id !== deletedId));
        break;
      }
      case "message_created": {
        revision.current.rooms++;
        const msg = parsed.payload;
        setMessages((prev) => {
          if (prev.some((m) => m.room_id === msg.room_id && m.id === msg.id)) return prev;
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
      case "goal_updated": {
        revision.current.goals++;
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
        revision.current.goals++;
        const deletedId = parsed.payload.id;
        setGoals((prev) => prev.filter((g) => g.goal.id !== deletedId));
        setSelectedGoalId((prev) => (prev === deletedId ? "" : prev));
        dismissGoalToasts(deletedId);
        break;
      }
      case "goal_attention": {
        notifyGoal(parsed.payload);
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
        revision.current.federation++;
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
      history.current?.cancel();
      newSnapshot();
      setRoomRead(prev => prev.refreshing ? { ...prev, refreshing: false } : prev);
    },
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
    const result = await action(id);
    if (scopeId !== getScopeId()) return;
    // A parallel delivery can finish while the first one's refresh is in flight.
    if (rows.delivery(result) && result.id === id) applyDelivery(result);
    await refreshAll();
  }
  const handleCancelDelivery = (id: string) => changeDelivery(id, api.cancelDelivery);
  const handleRetryDelivery = (id: string) => changeDelivery(id, api.retryDelivery);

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
    if (before && rows.room(result) && result.id === id && roomsRef.current.includes(before)) {
      revision.current.rooms++;
      setRooms(prev => prev.map(room => room.id === id ? result : room));
    }
    await refreshAll();
  };

  const handleDeleteRoom = async (id: string) => {
    const before = roomsRef.current.find(r => r.id === id);
    const result = await api.deleteRoom(id);
    if (scopeId !== getScopeId()) return;
    if (before && result?.deleted && result.id === id && roomsRef.current.includes(before)) {
      const event = { type: "room_deleted", payload: { id } } as const;
      roomStore.dispatch(event);
      receive(event);
    }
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
    health, online, authSyncing, reconnecting, paused, sleeping, uptimeSecs, failedReads,
    togglingPause, handleTogglePause, idleSleepMinutes, sleepBusy, powerError,
    onChangeIdleSleepMinutes: (minutes: number) => changePower(() => api.setSleepConfig(minutes)),
    onSleepDaemon: () => changePower(() => api.sleepDaemon(false)),
    onWakeDaemon: () => changePower(api.wakeDaemon, true),
    refreshAll, refreshHarnesses, refreshFederation, applyHarnessesSnapshot,
    peers, peersLoading, peersError, visiblePeers, peersOnlineCount, peerAvatars, harnesses, sessions, federationStatus,
    rooms, selectedRoomId, messages, deliveries, currentRoomGoal, roomStore, approvalAlerts,
    roomRead: { ...roomRead, retry: refreshAll }, messageReads,
    handleUpdateRoom, handleDeleteRoom, handleSavePeer, handleDeletePeer,
    goals, selectedGoalId, handleControlGoal, handleDeleteGoal,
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
