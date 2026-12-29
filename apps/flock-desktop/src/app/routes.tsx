import { useCallback, useEffect, useLayoutEffect, useState, useSyncExternalStore, type ComponentType } from "react";
import { MessageSquare, Target, Clock, Brain, Users, Globe, Plug, Server, Sparkles, Terminal, Settings, type LucideIcon } from "lucide-react";
import { api } from "../api";
import { NAV_TABS, type NavTab } from "../contracts/desktop";
import { waitForCommandLogPage, type CommandLogFrame } from "../runtime/commandLogs";
import type { Controller } from "./controller";
import { features, operationsEnabled } from "./features";
import { RoomsPage, selectRoomItems, useRoomSnapshot, type RoomsPageProps } from "../features/rooms";
import type { CreateRoomPayload } from "../features/rooms/composer";
import { RosterPage, type RosterPageProps } from "../features/roster";
import { SchedulesPage } from "../features/schedules";
import { FederationPage, type FederationPageProps } from "../features/federation";
import { SessionGraphPage, type SessionGraphPageProps } from "../features/sessiongraph";
import { HarnessesPage } from "../features/harnesses";
import { McpPage } from "../features/mcp";
import { SkillsPage } from "../features/skills";
import { LogsPage, type LogsDataSource } from "../features/logs";
import { SettingsPage } from "../features/settings";
import { RoomsView } from "../components/RoomsView";
import { GoalsView } from "../components/GoalsView";
import { SessionGraphView } from "../components/SessionGraphView";
import { RosterView } from "../components/RosterView";
import { FederationView } from "../components/FederationView";
import { HarnessesView } from "../components/HarnessesView";
import { McpHubView } from "../components/McpHubView";
import { SkillsView } from "../components/SkillsView";
import { LogsView } from "../components/LogsView";
import { SettingsView } from "../components/SettingsView";
import type { CreateRoomRequest, SendMessageRequest } from "../types";

export interface ShellProps { model: Controller }
export const groups = ["work", "connections", "capabilities", "system"] as const;

interface Destination {
  group: typeof groups[number];
  icon: LucideIcon;
  badge?: (model: Controller) => number | string | null;
  Page: ComponentType<ShellProps>;
}

const connectionsEnabled = features.shell && features.connections;
// The global memory workbench is the default, including in the classic shell.
const queryPageEnabled = features.shell && !features.sessiongraph;

const operationsLogsDataSource: LogsDataSource = {
  getCommandLogs: (params) => api.getCommandLogs(params),
  clearCommandLogs: () => api.clearCommandLogs(),
  getDaemonLogs: (params) => api.getDaemonLogs(params),
};

export const routes: Record<NavTab, Destination> = {
  rooms: {
    group: "work", icon: MessageSquare, Page: features.shell && features.rooms ? WorkspaceRooms : LegacyRooms,
    badge: (c) => c.activeRoomsCount,
  },
  goals: { group: "work", icon: Target, Page: LegacyGoals, badge: (c) => c.goalsAttentionCount },
  schedules: { group: "work", icon: Clock, Page: Schedules, badge: (c) => c.enabledSchedulesCount },
  sessiongraph: { group: "work", icon: Brain, Page: queryPageEnabled ? SessionGraphQuery : SessionGraph },
  roster: {
    group: "connections", icon: Users,
    Page: connectionsEnabled ? ConnectionsRoster : LegacyRoster,
    badge: (c) => c.visiblePeers.length,
  },
  federation: {
    group: "connections", icon: Globe,
    Page: connectionsEnabled ? ConnectionsFederation : LegacyFederation,
    badge: (c) => c.pendingPairCount,
  },
  harnesses: { group: "connections", icon: Plug, Page: operationsEnabled ? OperationsHarnesses : LegacyHarnesses },
  mcp: { group: "capabilities", icon: Server, Page: operationsEnabled ? OperationsMcp : LegacyMcp },
  skills: { group: "capabilities", icon: Sparkles, Page: operationsEnabled ? OperationsSkills : LegacySkills },
  logs: { group: "system", icon: Terminal, Page: operationsEnabled ? OperationsLogs : LegacyLogs },
  settings: { group: "system", icon: Settings, Page: operationsEnabled ? OperationsSettings : LegacySettings, badge: (c) => c.updateInfo?.hasUpdate ? "v" + c.updateInfo.latestVersion : null },
};

export const navigation = NAV_TABS.map((tab) => ({ tab, ...routes[tab] }));

type RoomRouteProps = Omit<RoomsPageProps, "store">;

function roomProps(model: Controller): RoomRouteProps {
  const {
    rooms, selectedRoomId, navigate, messages, deliveries,
    peers, sessions, approvalAlerts, paused, deliveryLock,
    handleUpdateRoom, handleDeleteRoom, handleCreateRoom, handleSendRoomMessage, handleCreateWorktree,
    handleCancelDelivery, handleRetryDelivery, peerAvatars,
    currentRoomGoal,
  } = model;
  const onCreateRoom = async (payload: CreateRoomPayload): Promise<string> => {
    const cwd = payload.cwd?.trim() || undefined;
    const wt = payload.worktree;
    const wtRepoRoot = wt ? (wt.repo_root?.trim() || wt.cwd?.trim() || cwd || "") : "";
    if (wt && !wtRepoRoot) {
      throw new Error("Repository root (or workspace cwd) is required to create a worktree.");
    }
    const req: CreateRoomRequest = {
      ...(payload.title?.trim() ? { title: payload.title.trim() } : {}),
      members: payload.members,
      ...(cwd ? { default_cwd: cwd } : {}),
      ...(wt
        ? {
            create_worktree: {
              repo_root: wtRepoRoot,
              name: wt.name.trim(),
              ...(wt.branch?.trim() ? { branch: wt.branch.trim() } : {}),
              sparse_paths: [],
              no_artifacts: false,
            },
          }
        : {}),
    };
    const room = await handleCreateRoom(req);
    const firstMessage = payload.first_message?.trim();
    if (firstMessage) {
      await handleSendRoomMessage(room.id, {
        from_peer: "human",
        room_id: room.id,
        targets: [],
        content: firstMessage,
      });
    }
    return room.id;
  };
  const onSendRoomMessage: NonNullable<RoomsPageProps["onSendRoomMessage"]> = async (roomId, body) => {
    await handleSendRoomMessage(roomId, body as SendMessageRequest);
  };
  const onCreateWorktree: NonNullable<RoomsPageProps["onCreateWorktree"]> = async (req) => {
    const view = await handleCreateWorktree({
      ...req,
      sparse_paths: [],
      no_artifacts: false,
    });
    return { id: view.record.id, path: view.record.path };
  };
  return {
    rooms, selectedRoomId, messages, deliveries, peers, sessions, approvalAlerts, paused, peerAvatars,
    onSelectRoom: roomId => navigate({ tab: "rooms", roomId }),
    onUpdateRoom: handleUpdateRoom, onDeleteRoom: handleDeleteRoom,
    onCreateRoom, onSendRoomMessage, onCreateWorktree,
    deliveryLock, onCancelDelivery: handleCancelDelivery, onRetryDelivery: handleRetryDelivery,
    goalDetail: currentRoomGoal, onOpenGoal: goalId => navigate({ tab: "goals", goalId }),
  };
}

function WorkspaceRooms({ model }: ShellProps) {
  const { roomStore, roomRead, messageReads } = model;
  const selectedRoomId = model.online && !model.sleeping ? model.selectedRoomId : "";
  const subscribe = useCallback(
    (notify: () => void) => selectedRoomId ? messageReads.subscribe(selectedRoomId, notify) : () => {},
    [messageReads, selectedRoomId],
  );
  const read = () => selectedRoomId ? messageReads.getSnapshot(selectedRoomId) : undefined;
  const messageRead = useSyncExternalStore(subscribe, read, read);
  return <RoomsPage {...roomProps(model)} store={roomStore} roomRead={roomRead} messageRead={messageRead} />;
}

function LegacyRooms({ model }: ShellProps) {
  const { roomStore, selectedRoomId, messages } = model;
  const snapshot = useRoomSnapshot(roomStore, selectedRoomId);
  const { liveStreams, recentWorkRecords, pendingMessages } = snapshot;
  // A stream can finish before React commits setMessages. Use R1's handoff
  // during that gap, and acknowledge only the actual controller list.
  const history = pendingMessages.length
    ? selectRoomItems(selectedRoomId, messages, snapshot).flatMap(item => item.kind === "message" ? [item.message] : [])
    : messages;
  useEffect(() => {
    if (pendingMessages.length) roomStore.acknowledge(selectedRoomId, messages);
  }, [roomStore, selectedRoomId, messages, pendingMessages]);
  return <RoomsView {...roomProps(model)} messages={history}
    liveStreams={liveStreams} recentWorkRecords={recentWorkRecords} />;
}

function Schedules({ model }: ShellProps) {
  const { navigate } = model;
  return (
    <SchedulesPage
      schedules={model.schedules} schedulesLoading={model.schedulesLoading} schedulesError={model.schedulesError}
      selectedScheduleId={model.selectedScheduleId} scheduleRunsById={model.scheduleRunsById}
      peers={model.peers} sessions={model.sessions} rooms={model.rooms}
      onSelectSchedule={scheduleId => navigate({ tab: "schedules", scheduleId })}
      onOpenRoom={roomId => navigate({ tab: "rooms", roomId })}
      onRefresh={model.refreshSchedules}
      onCreateSchedule={model.handleCreateSchedule} onUpdateSchedule={model.handleUpdateSchedule}
      onDeleteSchedule={model.handleDeleteSchedule} onToggleScheduleEnabled={model.handleToggleScheduleEnabled}
      onRunScheduleNow={model.handleRunScheduleNow} onLoadScheduleRuns={model.handleLoadScheduleRuns}
    />
  );
}

function LegacyGoals({ model }: ShellProps) {
  const {
    goals, selectedGoalId, navigate, handleControlGoal, handleDeleteGoal,
    peers, peerAvatars,
  } = model;
  return (
    <GoalsView
      goals={goals}
      selectedGoalId={selectedGoalId}
      onSelectGoal={(goalId) => navigate({ tab: "goals", goalId })}
      onControlGoal={handleControlGoal}
      onDeleteGoal={handleDeleteGoal}
      onOpenRoom={(roomId) => navigate({ tab: "rooms", roomId })}
      peers={peers}
      peerAvatars={peerAvatars}
    />
  );
}

function SessionGraph({ model }: ShellProps) {
  const {
    online, sgSyncing, handleOpenWizard, federationStatus,
  } = model;
  return (
    <SessionGraphView
      online={online}
      syncing={sgSyncing}
      onOpenWizard={handleOpenWizard}
      remoteHubs={federationStatus?.hubs}
      rooms={model.rooms}
      peers={model.peers}
      roomsLoading={model.roomRead.status === "loading"}
      roomsError={model.roomRead.error?.message}
      peersLoading={model.peersLoading}
      peersError={model.peersError}
      existingSessions={model.sessions}
      onNavigateToRoom={roomId => model.navigate({ tab: "rooms", roomId })}
    />
  );
}

function sessionGraphProps(model: Controller): SessionGraphPageProps {
  return {
    online: model.online,
    syncing: model.sgSyncing,
    progress: model.sgProgress,
    onOpenWizard: model.handleOpenWizard,
    remoteHubs: model.federationStatus?.hubs,
  };
}

function SessionGraphQuery({ model }: ShellProps) {
  return <SessionGraphPage {...sessionGraphProps(model)} />;
}

function connectionRosterProps(model: Controller): RosterPageProps {
  const { route } = model.desktop;
  return {
    peers: model.visiblePeers,
    harnesses: model.harnesses,
    onSavePeer: model.handleSavePeer,
    onDeletePeer: model.handleDeletePeer,
    peerAvatars: model.peerAvatars,
    peerId: route.tab === "roster" ? route.peerId : undefined,
  };
}

function ConnectionsRoster({ model }: ShellProps) {
  return <RosterPage {...connectionRosterProps(model)}
    onOpenHub={hubId => model.navigate({ tab: "federation", hubId })} />;
}

function LegacyRoster({ model }: ShellProps) {
  return <RosterView {...connectionRosterProps(model)} />;
}

function connectionFederationProps(model: Controller): FederationPageProps {
  return {
    online: model.online,
    status: model.federationStatus,
    peers: model.peers,
    onSavePeer: model.handleSavePeer,
    onRefresh: model.refreshFederation,
  };
}

function ConnectionsFederation({ model }: ShellProps) {
  return <FederationPage {...connectionFederationProps(model)} />;
}

function LegacyFederation({ model }: ShellProps) {
  return <FederationView {...connectionFederationProps(model)} />;
}

function LegacyHarnesses({ model }: ShellProps) {
  const {
    online, harnesses, peers, peerAvatars, applyHarnessesSnapshot,
    handleSavePeer, handleOpenWizard,
  } = model;
  return (
    <HarnessesView
      online={online}
      harnesses={harnesses}
      peers={peers}
      peerAvatars={peerAvatars}
      onHarnessesUpdated={(list) => applyHarnessesSnapshot(list, false)}
      onSavePeer={handleSavePeer}
      onOpenWizard={handleOpenWizard}
    />
  );
}

function OperationsHarnesses({ model }: ShellProps) {
  return (
    <HarnessesPage
      online={model.online}
      harnesses={model.harnesses}
      peers={model.peers}
      peerAvatars={model.peerAvatars}
      onHarnessesUpdated={(list) => model.applyHarnessesSnapshot(list, false)}
      onSavePeer={model.handleSavePeer}
      onOpenWizard={model.handleOpenWizard}
    />
  );
}

function LegacyMcp({ model }: ShellProps) {
  const {
    online, harnesses, peerAvatars,
  } = model;
  return (
    <McpHubView
      online={online}
      harnesses={harnesses}
      peerAvatars={peerAvatars}
    />
  );
}

function OperationsMcp({ model }: ShellProps) {
  return <McpPage online={model.online} harnesses={model.harnesses} peerAvatars={model.peerAvatars} />;
}

function LegacySkills({ model }: ShellProps) {
  const {
    online, peerAvatars,
  } = model;
  return (
    <SkillsView online={online} peerAvatars={peerAvatars} />
  );
}

function OperationsSkills({ model }: ShellProps) {
  return <SkillsPage online={model.online} peerAvatars={model.peerAvatars} />;
}

function useCommandLogFrame(queue: Controller["commandLogs"], ready = true) {
  const [frame, setFrame] = useState<CommandLogFrame | null>(null);
  useEffect(() => queue.subscribe(setFrame), [queue]);
  // The child's liveEntry/clearSignal effects have run for this commit.
  useEffect(() => {
    if (ready && frame) queue.acknowledge(frame);
  }, [queue, frame, ready]);
  return ready && frame ? frame : { liveEntry: null, clearSignal: 0 };
}

function LegacyLogs({ model }: ShellProps) {
  const [ready, setReady] = useState(false);
  useLayoutEffect(() => {
    if (!ready) return waitForCommandLogPage(() => setReady(true));
  }, [ready]);
  const frame = useCommandLogFrame(model.commandLogs, ready);
  return <LogsView online={model.online} {...frame} />;
}

function OperationsLogs({ model }: ShellProps) {
  const frame = useCommandLogFrame(model.commandLogs);
  return <LogsPage online={model.online} {...frame} dataSource={operationsLogsDataSource} />;
}

function LegacySettings({ model }: ShellProps) {
  const {
    updateInfo, health, checkingUpdate, installingUpdate, updateProgress,
    handleCheckUpdate, handleInstallUpdate, handleOpenExternalUrl, setOnboardingOpen, sleeping,
    idleSleepMinutes, sleepBusy, onChangeIdleSleepMinutes, onSleepDaemon, onWakeDaemon,
  } = model;
  return (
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
      onChangeIdleSleepMinutes={onChangeIdleSleepMinutes}
      onSleepDaemon={onSleepDaemon}
      onWakeDaemon={onWakeDaemon}
    />
  );
}

function OperationsSettings({ model }: ShellProps) {
  return (
    <SettingsPage
      inDesktop={model.tauriEnv}
      currentVersion={model.updateInfo?.currentVersion ?? model.health?.version}
      updateInfo={model.updateInfo}
      checkingUpdate={model.checkingUpdate}
      installingUpdate={model.installingUpdate}
      updateProgress={model.updateProgress}
      updateError={model.updateError}
      onCheckUpdate={() => model.handleCheckUpdate(false)}
      onInstallUpdate={() => model.handleInstallUpdate()}
      onOpenReleaseUrl={model.handleOpenExternalUrl}
      onReplayOnboarding={() => model.setOnboardingOpen(true)}
      sleeping={model.sleeping}
      idleSleepMinutes={model.idleSleepMinutes}
      sleepBusy={model.sleepBusy}
      powerError={model.powerError}
      onChangeIdleSleepMinutes={model.onChangeIdleSleepMinutes}
      onSleepDaemon={model.onSleepDaemon}
      onWakeDaemon={model.onWakeDaemon}
    />
  );
}
