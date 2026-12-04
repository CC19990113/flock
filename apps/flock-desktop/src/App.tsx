import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  History,
  MessageSquare,
  Minimize2,
  PauseCircle,
  PlayCircle,
  Plug,
  RefreshCw,
  Settings,
  ShieldAlert,
  Users,
  WifiOff,
} from "lucide-react";
import {
  api,
  formatUptime,
  getAuthToken,
  getWsUrl,
  initDaemonUrls,
  isTauriEnv,
} from "./api";
import { usePreferences } from "./PreferencesContext";
import { getHarnessMeta, normalizeHarnessKind } from "./harnesses";
import { fmt } from "./i18n";
import { ActivityView } from "./components/ActivityView";
import { HarnessesView } from "./components/HarnessesView";
import { RoomsView, type RoomPreselect } from "./components/RoomsView";
import { RosterView } from "./components/RosterView";
import { SessionGraphView } from "./components/SessionGraphView";
import { SessionGraphWizard } from "./components/SessionGraphWizard";
import { SettingsView } from "./components/SettingsView";
import type {
  ApprovalBlockedPayload,
  ChatMessage,
  DeliveryRecord,
  HealthResponse,
  PeerProfile,
  PeerStatusSummary,
  Room,
  SessionGraphProgressPayload,
  SessionGraphSetupResponse,
  SessionRef,
  StreamDeltaPayload,
  TargetRoute,
  UpdateRoomRequest,
  WsUiEvent,
} from "./types";

type NavTab =
  | "rooms"
  | "sessiongraph"
  | "roster"
  | "harnesses"
  | "activity"
  | "settings";

export const App: React.FC = () => {
  const { t } = usePreferences();
  const [activeTab, setActiveTab] = useState<NavTab>("rooms");
  const [online, setOnline] = useState(false);
  const [reconnecting, setReconnecting] = useState(true);
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [uptimeSecs, setUptimeSecs] = useState<number>(0);
  const [paused, setPaused] = useState(false);

  const [peers, setPeers] = useState<PeerStatusSummary[]>([]);
  const [sessions, setSessions] = useState<SessionRef[]>([]);
  const [rooms, setRooms] = useState<Room[]>([]);
  const [selectedRoomId, setSelectedRoomId] = useState<string>("default");
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [deliveries, setDeliveries] = useState<DeliveryRecord[]>([]);
  const [streamBuffers, setStreamBuffers] = useState<Record<string, StreamDeltaPayload>>({});
  const [approvalAlerts, setApprovalAlerts] = useState<ApprovalBlockedPayload[]>([]);

  const [togglingPause, setTogglingPause] = useState(false);
  const [pendingPreselect, setPendingPreselect] = useState<RoomPreselect | null>(null);
  const [sgSetup, setSgSetup] = useState<SessionGraphSetupResponse | null>(null);
  const [sgSyncing, setSgSyncing] = useState(false);
  const [sgProgress, setSgProgress] = useState<SessionGraphProgressPayload | null>(null);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [wizardDismissed, setWizardDismissed] = useState(false);
  const [peerAvatars, setPeerAvatars] = useState<Record<string, string>>({});
  const setupCheckedRef = useRef(false);
  const selectedRoomRef = useRef(selectedRoomId);
  selectedRoomRef.current = selectedRoomId;

  useEffect(() => {
    if (!isTauriEnv()) return;
    let cancelled = false;
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        const avatars = await invoke<Record<string, string>>("get_peer_avatars");
        if (!cancelled && avatars) {
          setPeerAvatars(avatars);
        }
      } catch {
        // Ignore outside Tauri
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const refreshAll = useCallback(async () => {
    try {
      const [h, st, rms, delivs] = await Promise.all([
        api.healthz(),
        api.status(),
        api.listRooms(),
        api.listDeliveries(),
      ]);
      setHealth(h);
      setPaused(st.paused);
      setUptimeSecs(st.uptime_secs);
      setPeers(st.peers);
      setRooms(rms);
      setDeliveries(delivs);
      setOnline(true);
      setReconnecting(false);

      const sessionLists = await Promise.all(
        st.peers.map((p) => api.listPeerSessions(p.id).catch(() => [] as SessionRef[]))
      );
      setSessions(sessionLists.flat());

      const activeFallbackRoom = rms.find((r) => !r.archived)?.id ?? "";
      const targetRoom =
        selectedRoomRef.current === ""
          ? ""
          : rms.some((r) => r.id === selectedRoomRef.current)
            ? selectedRoomRef.current
            : selectedRoomRef.current === "default"
              ? activeFallbackRoom
              : selectedRoomRef.current;

      if (targetRoom !== selectedRoomRef.current) {
        setSelectedRoomId(targetRoom);
      }
      if (targetRoom) {
        const msgs = await api.listRoomMessages(targetRoom).catch(() => [] as ChatMessage[]);
        setMessages((prev) => {
          const other = prev.filter((m) => m.room_id !== targetRoom);
          return [...other, ...msgs];
        });
      }
    } catch {
      setOnline(false);
      setReconnecting(true);
    }
  }, []);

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
      if (isTauriEnv() && !getAuthToken()) {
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
        setOnline(true);
        setReconnecting(false);
        void refreshAll();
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
              if (snap.rooms.length > 0 && !snap.rooms.some((r) => r.id === selectedRoomRef.current)) {
                setSelectedRoomId(snap.rooms[0].id);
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
                const key = `${sess.peer_id}:${sess.session_id}`;
                setStreamBuffers((prev) => {
                  if (!(key in prev)) return prev;
                  const next = { ...prev };
                  delete next[key];
                  return next;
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
              setStreamBuffers((prev) => {
                let changed = false;
                const next = { ...prev };
                for (const s of batch.sessions) {
                  if (s.run_state === "idle" || s.run_state === "offline") {
                    const key = `${s.peer_id}:${s.session_id}`;
                    if (key in next) {
                      delete next[key];
                      changed = true;
                    }
                  }
                }
                return changed ? next : prev;
              });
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
                  setSelectedRoomId(remaining[0]?.id ?? "default");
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
              if (msg.from_session) {
                const key = `${msg.from_peer}:${msg.from_session}`;
                setStreamBuffers((prev) => {
                  if (!(key in prev)) return prev;
                  const next = { ...prev };
                  delete next[key];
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
              const key = `${delta.peer_id}:${delta.session_id}`;
              setStreamBuffers((prev) => {
                const existing = prev[key];
                return {
                  ...prev,
                  [key]: {
                    ...delta,
                    delta: (existing?.delta ?? "") + delta.delta,
                  },
                };
              });
              break;
            }
            case "approval_blocked": {
              setApprovalAlerts((prev) => [...prev.slice(-4), parsed.payload]);
              break;
            }
            case "pause_changed": {
              setPaused(parsed.payload.paused);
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
          }
        } catch {
          // Ignore malformed frame
        }
      };

      ws.onclose = () => {
        if (disposed) return;
        setOnline(false);
        setReconnecting(true);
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
      void refreshAll();
      void connectWs();
    });

    const pollInterval = window.setInterval(() => {
      void refreshAll();
    }, 10000);

    return () => {
      disposed = true;
      window.clearInterval(pollInterval);
      if (reconnectTimer !== null) window.clearTimeout(reconnectTimer);
      ws?.close();
    };
  }, [refreshAll]);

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
        if (!setupCheckedRef.current) {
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
  }, [online, wizardDismissed]);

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

  const peersOnlineCount = useMemo(
    () => peers.filter((p) => p.online).length,
    [peers]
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

  const handleSendMessage = async (
    roomId: string,
    content: string,
    targets: TargetRoute[]
  ) => {
    const res = await api.sendRoomMessage(roomId, {
      from_peer: "human",
      room_id: roomId,
      targets,
      content,
    });
    if (res.room_id && res.room_id !== selectedRoomId) {
      setSelectedRoomId(res.room_id);
    }
    await refreshAll();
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

  const handleContinueInRoom = (hit: {
    sessionId: string;
    source: string;
    workspace?: string;
    title?: string;
  }) => {
    if (hit.source === "flock_rooms") {
      setSelectedRoomId(hit.sessionId);
      setActiveTab("rooms");
      return;
    }
    const normalizedKind = normalizeHarnessKind(hit.source);
    const meta = getHarnessMeta(normalizedKind);
    const matchedPeer =
      peers.find((p) => p.id === hit.source) ??
      peers.find((p) => p.id === meta.defaultPeerId) ??
      peers.find((p) => p.harness_kind === normalizedKind);
    setPendingPreselect({
      peerId: matchedPeer?.id ?? (normalizedKind !== "remote" ? meta.defaultPeerId : undefined),
      sessionId: hit.sessionId,
      title: hit.title,
      workspace: hit.workspace,
      nonce: Date.now(),
    });
    setActiveTab("rooms");
  };

  const handleHideToTray = async () => {
    if (!isTauriEnv()) return;
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      await invoke("hide_to_tray");
    } catch {
      // Ignore outside Tauri
    }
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
    setActiveTab("sessiongraph");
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
  const meta = t.app.tabs[activeTab];

  return (
    <div className={`app-shell ${tauriEnv ? "tauri-overlay" : ""}`}>
      {/* Sidebar */}
      <aside className="sidebar">
        {tauriEnv && <div className="sidebar-drag-strip" data-tauri-drag-region />}
        <div className="brand">
          <div className="brand-mark" aria-hidden="true">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.3" strokeLinecap="round" strokeLinejoin="round">
              <path d="M3 10l5-4 5 4" />
              <path d="M3 16l4-3 4 3" />
              <path d="M11 19l4-3 5 3" />
            </svg>
          </div>
          <div>
            <div className="brand-title">Flock</div>
            <div className="brand-sub">
              {health?.version ? `v${health.version}` : t.app.brandFallbackSub}
            </div>
          </div>
        </div>

        <div className="nav-section-label">{t.app.navConsole}</div>
        <nav className="nav-list">
          <button
            type="button"
            className={`nav-item ${activeTab === "rooms" ? "active" : ""}`}
            onClick={() => setActiveTab("rooms")}
          >
            <span className="nav-item-left">
              <MessageSquare size={15} />
              {t.app.tabs.rooms.nav}
            </span>
            <span className="nav-badge">{rooms.length}</span>
          </button>

          <button
            type="button"
            className={`nav-item ${activeTab === "sessiongraph" ? "active" : ""}`}
            onClick={() => setActiveTab("sessiongraph")}
          >
            <span className="nav-item-left">
              <History size={15} />
              {t.app.tabs.sessiongraph.nav}
            </span>
          </button>

          <button
            type="button"
            className={`nav-item ${activeTab === "roster" ? "active" : ""}`}
            onClick={() => setActiveTab("roster")}
          >
            <span className="nav-item-left">
              <Users size={15} />
              {t.app.tabs.roster.nav}
            </span>
            <span className="nav-badge">{peers.length}</span>
          </button>

          <button
            type="button"
            className={`nav-item ${activeTab === "harnesses" ? "active" : ""}`}
            onClick={() => setActiveTab("harnesses")}
          >
            <span className="nav-item-left">
              <Plug size={15} />
              {t.app.tabs.harnesses.nav}
            </span>
          </button>

          <button
            type="button"
            className={`nav-item ${activeTab === "activity" ? "active" : ""}`}
            onClick={() => setActiveTab("activity")}
          >
            <span className="nav-item-left">
              <Activity size={15} />
              {t.app.tabs.activity.nav}
            </span>
            {pendingDeliveriesCount > 0 && (
              <span className="nav-badge">{pendingDeliveriesCount}</span>
            )}
          </button>
        </nav>

        <div className="nav-section-label" style={{ marginTop: 12 }}>
          {t.app.navPreferences}
        </div>
        <nav className="nav-list">
          <button
            type="button"
            className={`nav-item ${activeTab === "settings" ? "active" : ""}`}
            onClick={() => setActiveTab("settings")}
          >
            <span className="nav-item-left">
              <Settings size={15} />
              {t.app.tabs.settings.nav}
            </span>
          </button>
        </nav>

        <div className="sidebar-footer">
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

          {isTauriEnv() && (
            <button
              type="button"
              className="btn btn-sm"
              style={{ width: "100%" }}
              onClick={() => void handleHideToTray()}
            >
              <Minimize2 size={12} />
              {t.app.hideToMenuBar}
            </button>
          )}
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="main-area">
        <header
          className="topbar"
          data-tauri-drag-region={tauriEnv ? "" : undefined}
        >
          <div className="topbar-left" data-tauri-drag-region={tauriEnv ? "" : undefined}>
            <span className="topbar-title" data-tauri-drag-region={tauriEnv ? "" : undefined}>
              {meta.title}
            </span>
            <span className="topbar-sub" data-tauri-drag-region={tauriEnv ? "" : undefined}>
              {meta.subtitle}
            </span>
          </div>

          <div className="topbar-right">
            {sgSyncing && (
              <button
                type="button"
                className="sync-pill"
                onClick={handleOpenWizard}
                title={t.app.syncingPillTooltip}
              >
                <span className="sync-pill-dot" />
                <span>{fmt(t.app.syncingPill, { pct: syncPercent })}</span>
              </button>
            )}
            <span className="metric-pill">
              <span className={`dot ${peersOnlineCount > 0 ? "green" : "gray"}`} />
              {fmt(t.app.onlineCount, {
                online: peersOnlineCount,
                total: peers.length,
              })}
            </span>
            <span className="metric-pill">
              {fmt(t.app.queuedCount, { count: pendingDeliveriesCount })}
            </span>
            <button
              type="button"
              className={`btn btn-sm btn-kill ${paused ? "paused" : ""}`}
              disabled={!online || togglingPause}
              onClick={() => void handleTogglePause()}
              title={t.app.killSwitchTooltip}
            >
              {paused ? <PlayCircle size={14} /> : <PauseCircle size={14} />}
              {paused ? t.app.resumeDeliveries : t.app.pauseDeliveries}
            </button>
          </div>
        </header>

        {!online && (
          <div className="banner offline" role="status">
            <div className="banner-left">
              <WifiOff size={15} />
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
            </div>
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => void refreshAll()}
            >
              <RefreshCw size={12} />
              {t.app.retry}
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
          {activeTab === "rooms" && (
            <RoomsView
              rooms={rooms}
              selectedRoomId={selectedRoomId}
              onSelectRoom={setSelectedRoomId}
              messages={messages}
              deliveries={deliveries}
              peers={peers}
              sessions={sessions}
              streamBuffers={streamBuffers}
              approvalAlerts={approvalAlerts}
              paused={paused}
              onSendMessage={handleSendMessage}
              onUpdateRoom={handleUpdateRoom}
              onDeleteRoom={handleDeleteRoom}
              pendingPreselect={pendingPreselect}
              peerAvatars={peerAvatars}
            />
          )}

          {activeTab === "sessiongraph" && (
            <SessionGraphView
              online={online}
              syncing={sgSyncing}
              onOpenWizard={handleOpenWizard}
              onContinueInRoom={handleContinueInRoom}
            />
          )}

          {activeTab === "roster" && (
            <RosterView
              peers={peers}
              onSavePeer={handleSavePeer}
              onDeletePeer={handleDeletePeer}
            />
          )}

          {activeTab === "harnesses" && <HarnessesView online={online} />}

          {activeTab === "activity" && (
            <ActivityView
              sessions={sessions}
              peers={peers}
              deliveries={deliveries}
              onCancelDelivery={handleCancelDelivery}
              onRetryDelivery={handleRetryDelivery}
              onRefresh={refreshAll}
            />
          )}

          {activeTab === "settings" && (
            <SettingsView online={online} onOpenWizard={handleOpenWizard} />
          )}
        </main>
      </div>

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
    </div>
  );
};
