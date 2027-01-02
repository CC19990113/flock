import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { toast } from "sonner";
import { api, hasAdminToken } from "@/api";
import { usePreferences } from "@/PreferencesContext";
import { useSettingsCenter } from "@/app/SettingsCenter";
import type { Controller } from "@/app/controller";
import { HumanComposer } from "./HumanComposer";
import { RoomControlDialog } from "./RoomControlDialog";
import { getTimelineV2Labels } from "./timeline/v2/labels";
import { usageRank } from "./timeline/v2/tokenUsage";
import { createRoomInteraction, type RoomControl, type RoomInteraction } from "./timeline/v2/roomCoord";
import type {
  ChatMessage,
  CreateRoomRequest,
  CreateScheduleRequest,
  MessageSearchHit,
  Room,
  RoomTokenUsageSummary,
} from "@/types";
import { RoomGoalDialog } from "./overview/RoomGoalDialog";
import { ScheduleDialog } from "../schedules/ScheduleDialog";
import { scheduleMessages } from "../schedules/messages";
import { buildRoomSchedulePrefill } from "./schedulePrefill";
import { orderedRoomMessages, useRoomSnapshot } from "./stream/view";
import { NewRoomDialogV2, type CreateRoomPayload } from "./composer/v2";
import { messageChannelId } from "./channels";
import { RoomsWorkspace } from "./RoomsWorkspace";
import { RoomSummaryPanel } from "./summary";
import { roomBinding, useRoomDraft } from "./useRoomDraft";
import { useRoomPeerModels } from "./useRoomPeerModels";
import { createDeliveryLock } from "./timeline/model";
import { SearchOverlay, TimelineV2 } from "./timeline/v2";

export interface ConnectedRoomsWorkspaceProps {
  model: Controller;
}

export function ConnectedRoomsWorkspace({ model }: ConnectedRoomsWorkspaceProps) {
  const { resolvedLocale } = usePreferences();
  const { openSettings } = useSettingsCenter();
  const chatLocale = resolvedLocale === "zh-CN" ? "zh" : "en";

  const {
    rooms,
    selectedRoomId,
    messages,
    deliveries,
    peers,
    sessions,
    approvals,
    approvalAlerts,
    peerAvatars,
    currentRoomGoal,
    roomStore,
    roomRead,
    messageReads,
    online,
    sleeping,
    deliveryLock,
    navigate,
    handleCreateRoom,
    handleUpdateRoom,
    handleDeleteRoom,
    interactionFor,
    handlePutRoomSummary,
    handleDeleteRoomSummary,
    handleCancelDelivery,
    handleRetryDelivery,
    handleResolveApproval,
    handleCreateSchedule,
    handleUpdateSchedule,
  } = model;

  const canInteract = online && !sleeping;
  const admin = hasAdminToken();
  const canManage = canInteract && admin;

  const readOnly = useMemo(() => createRoomInteraction(), [selectedRoomId]);
  const interaction = interactionFor?.(selectedRoomId) ?? readOnly;
  const { enabled, paused: roomPaused } = useSyncExternalStore(
    interaction.subscribe, interaction.getSnapshot, interaction.getSnapshot,
  );
  const [control, setControl] = useState<{ owner: RoomInteraction; action: RoomControl }>();
  const controls = getTimelineV2Labels(resolvedLocale).control;
  const [searchHit, setSearchHit] = useState<MessageSearchHit | null>(null);

  const { draft, open: handleOpenNewRoom, close: closeRoomDraft } = useRoomDraft(model.desktop?.route, navigate);
  const [createBusy, setCreateBusy] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [highlightedRoomId, setHighlightedRoomId] = useState<string | null>(null);
  const [roomUsage, setRoomUsage] = useState<RoomTokenUsageSummary | null>(null);
  const workspaceCacheRef = useRef<Map<string, string[]>>(new Map());
  const [goalRoomId, setGoalRoomId] = useState<string | null>(null);
  const [scheduleRoom, setScheduleRoom] = useState<Room | null>(null);

  const [localLock] = useState(createDeliveryLock);
  const effectiveLock = deliveryLock ?? localLock;

  const activeRoomId = online && !sleeping ? selectedRoomId : "";
  const subscribeMsgRead = useCallback(
    (notify: () => void) => {
      if (!activeRoomId) return () => {};
      try {
        return messageReads.subscribe(activeRoomId, notify);
      } catch {
        return () => {};
      }
    },
    [messageReads, activeRoomId],
  );
  const readMsgRead = () => {
    if (!activeRoomId) return undefined;
    try {
      return messageReads.getSnapshot(activeRoomId);
    } catch {
      return undefined;
    }
  };
  const messageRead = useSyncExternalStore(subscribeMsgRead, readMsgRead, readMsgRead);

  const snapshot = useRoomSnapshot(roomStore, selectedRoomId);
  // Keep the timeline's committed input separate: useRoomItems acknowledges those DTOs.
  // Tabs also count pending handoffs and older rows resolved by a search or source link.
  const committed = useMemo(() => messages.filter(m => m.room_id === selectedRoomId), [messages, selectedRoomId]);
  const [expandedMessages, setExpandedMessages] = useState<ChatMessage[]>([]);
  const history = useMemo(
    () => orderedRoomMessages(selectedRoomId, [...expandedMessages, ...committed], snapshot.pendingMessages),
    [selectedRoomId, expandedMessages, committed, snapshot.pendingMessages],
  );

  // Clear ephemeral per-room state when switching rooms.
  useEffect(() => {
    setExpandedMessages([]);
    setGoalRoomId(null);
    setScheduleRoom(null);
    setSearchHit((prev) =>
      prev && prev.message.room_id === selectedRoomId ? prev : null,
    );
  }, [selectedRoomId]);

  // Auto-clear transient highlight pulse after locating newly created room.
  useEffect(() => {
    if (!highlightedRoomId) return;
    const timer = window.setTimeout(() => setHighlightedRoomId(null), 3200);
    return () => window.clearTimeout(timer);
  }, [highlightedRoomId]);

  const currentRoom = useMemo(
    () => rooms.find((room) => room.id === selectedRoomId) ?? null,
    [rooms, selectedRoomId],
  );

  const activeStreamRoomIds = useMemo(() => {
    const ids = new Set<string>();
    if (Object.keys(snapshot.liveStreams).length > 0 && selectedRoomId) {
      ids.add(selectedRoomId);
    }
    return ids;
  }, [snapshot.liveStreams, selectedRoomId]);

  const loadPeerWorkspaces = useCallback(async (peerId: string, signal?: AbortSignal): Promise<string[]> => {
    const cached = workspaceCacheRef.current.get(peerId);
    if (cached) return cached;
    const rows = await api.listPeerWorkspaces(peerId, { limit: 50, signal });
    const paths = rows.map((row) => row.workspace.trim()).filter(Boolean);
    workspaceCacheRef.current.set(peerId, paths);
    return paths;
  }, []);

  const { peerModelsById, modelsLoading } = useRoomPeerModels(canInteract, currentRoom?.members, peers);

  // A late provider measurement replaces an estimate without adding a row.
  // Count these upgrades once, ignoring replays and unrelated metadata.
  const usageProgress = useMemo(() =>
    history.reduce((sum, message) => sum + usageRank(message.token_usage), 0), [history]);
  useEffect(() => {
    if (!canInteract || !selectedRoomId) {
      setRoomUsage(null);
      return;
    }
    const controller = new AbortController();
    void api
      .getRoomUsage(selectedRoomId, { signal: controller.signal })
      .then((summary) => {
        if (!controller.signal.aborted) {
          setRoomUsage(summary ?? null);
        }
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          setRoomUsage(null);
        }
      });
    return () => controller.abort();
  }, [canInteract, selectedRoomId, history.length, usageProgress]);

  useEffect(() => { if (!draft) setCreateError(null); }, [draft]);

  const handleCreateRoomSubmit = useCallback(
    async (payload: CreateRoomPayload) => {
      setCreateBusy(true);
      setCreateError(null);
      try {
        const cwd = payload.cwd?.trim() || undefined;
        const wt = payload.worktree;
        const wtRepoRoot = wt
          ? wt.repo_root?.trim() || wt.cwd?.trim() || cwd || ""
          : "";
        if (wt && !wtRepoRoot) {
          throw new Error(
            resolvedLocale === "zh-CN"
              ? "创建 Worktree 需要提供仓库根目录或工作区路径。"
              : "Repository root (or workspace cwd) is required to create a worktree.",
          );
        }
        const req: CreateRoomRequest = {
          ...(payload.title?.trim() ? { title: payload.title.trim() } : {}),
          members: payload.members,
          ...(cwd ? { default_cwd: cwd } : {}),
          ...roomBinding(draft, payload),
          ...(wt
            ? {
                create_worktree: {
                  repo_root: wtRepoRoot,
                  ...(wt.path ? { path: wt.path } : {}),
                  name: wt.name.trim(),
                  ...(wt.branch?.trim() ? { branch: wt.branch.trim() } : {}),
                  sparse_paths: [],
                  no_artifacts: Boolean(wt.no_artifacts),
                },
              }
            : {}),
        };
        const created = await handleCreateRoom(req);
        closeRoomDraft();
        setHighlightedRoomId(created.id);
        navigate({ tab: "rooms", roomId: created.id });
        if (payload.first_message?.trim()) interactionFor(created.id).edit({ content: payload.first_message });
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        setCreateError(msg);
        throw err;
      } finally {
        setCreateBusy(false);
      }
    },
    [handleCreateRoom, interactionFor, draft, closeRoomDraft, navigate, resolvedLocale],
  );

  const allowed = !!interactionFor && canManage && !!currentRoom && !currentRoom.archived;
  const interactive = allowed && enabled;
  useEffect(() => { setControl(undefined); }, [interaction, interactive]);
  const openControl = useCallback((action: RoomControl) => {
    if (interactive && (action.kind !== "stop" || action.message.room_id === selectedRoomId)) {
      setControl({ owner: interaction, action });
    }
  }, [interaction, interactive, selectedRoomId]);
  const deliveryActions = useMemo(
    () => ({
      lock: effectiveLock,
      onCancelDelivery: handleCancelDelivery,
      readOnly: !interactive,
      onRetryDelivery: handleRetryDelivery,
    }),
    [effectiveLock, handleCancelDelivery, handleRetryDelivery, interactive],
  );

  const handleLocateMessage = useCallback(
    (messageId: string, hit?: MessageSearchHit) => {
      setSearchHit(hit ?? null);
      navigate({ tab: "rooms", roomId: hit?.message.room_id ?? selectedRoomId, messageId });
    },
    [navigate, selectedRoomId],
  );
  const clearLocation = useCallback(() => {
    setSearchHit(null);
    const { route } = model.desktop;
    if (route.tab === "rooms" && route.messageId) navigate({ tab: "rooms", roomId: selectedRoomId });
  }, [model.desktop, navigate, selectedRoomId]);

  return (
    <>
      <RoomsWorkspace
        rooms={rooms}
        selectedRoomId={selectedRoomId}
        messages={history}
        listRoomChannels={api.listRoomChannels}
        localNodeId={model.localNodeId}
        onLocateMessage={handleLocateMessage}
        onChannelChange={clearLocation}
        onChannelActive={model.selectRoomChannel}
        peers={peers}
        sessions={sessions}
        deliveries={deliveries}
        pendingApprovals={approvals}
        approvalAlerts={approvalAlerts}
        activeStreamRoomIds={activeStreamRoomIds}
        peerAvatars={peerAvatars}
        peerModelsById={peerModelsById}
        modelsLoading={modelsLoading}
        roomUsage={roomUsage}
        messageCount={history.length}
        goalDetail={currentRoomGoal}
        locale={resolvedLocale}
        online={online}
        sleeping={sleeping}
        canManage={admin}
        loading={roomRead.status === "loading"}
        refreshing={roomRead.refreshing}
        error={roomRead.error?.message ?? null}
        onRetry={() => void roomRead.retry()}
        highlightedRoomId={highlightedRoomId}
        onSelectRoom={(roomId) => navigate({ tab: "rooms", roomId })}
        onOpenSettings={() => openSettings("general")}
        onCreateRoomInWorkspace={handleOpenNewRoom}
        onUpdateRoom={handleUpdateRoom}
        onDeleteRoom={handleDeleteRoom}
        onOpenGoal={(goalId) => navigate({ tab: "goals", goalId })}
        onCreateRoomGoal={room => setGoalRoomId(room.id)}
        onScheduleFromRoom={(room) => setScheduleRoom(room)}
        renderSummary={({ room, jumpToMessage }) => room ? (
          <RoomSummaryPanel
            room={room}
            locale={resolvedLocale}
            disabled={!canManage}
            disabledHint={canInteract && !admin ? getTimelineV2Labels(resolvedLocale).human.admin : undefined}
            messages={history}
            onJumpToMessage={jumpToMessage}
            onSave={handlePutRoomSummary}
            onDelete={handleDeleteRoomSummary}
          />
        ) : null}
        renderSearchBar={({ channelId, searchOpen, setSearchOpen, jumpToMessage }) => (
          <SearchOverlay
            key={JSON.stringify([selectedRoomId, channelId])}
            channelId={channelId}
            rooms={rooms}
            roomId={currentRoom?.id ?? ""}
            peers={peers}
            open={searchOpen}
            onOpenChange={setSearchOpen}
            onHit={(hit) => {
              jumpToMessage(hit.message.id, hit);
              setSearchOpen(false);
            }}
          />
        )}
        renderTimeline={({ searchOpen, setSearchOpen, channelId, channelMessageCount, channelMemberIds,
          sendTarget, onChannelSent, jumpToMessage, revealMessageChannel }) => {
          const channel = interaction.forChannel(channelId, channelMemberIds, !!sendTarget.channel_peers);
          function reply(message: ChatMessage, supplement = false) {
            if (message.room_id !== selectedRoomId || messageChannelId(message) !== channelId) return;

            channel.edit({
              reply_to: message.id, targets: undefined,
              supplement_request_id: supplement ? message.request_id ?? undefined : undefined,
              ...(supplement ? { reply_strategy: message.targets?.length === 1 ? "single" : "all" } : {}),
            });
          }
          return currentRoom ? (
            <TimelineV2
              key={currentRoom.id}
              store={roomStore}
              room={currentRoom}
              rooms={rooms}
              messages={committed}
              onHistoryExpanded={setExpandedMessages}
              onLocatedMessage={model.rememberLocatedMessage}
              channelId={channelId}
              channelMessageCount={channelMessageCount}
              onRevealMessageChannel={revealMessageChannel}
              onJumpToMessage={jumpToMessage}
              messageRead={messageRead}
              pagedHistory={!!model.selectRoomChannel}
              roomHistory={model.roomHistory}
              deliveries={model.roomDeliveries ?? deliveries}
              peers={peers}
              sessions={sessions}
              peerAvatars={peerAvatars}
              approvals={approvals}
              onResolveApproval={interactive ? handleResolveApproval : undefined}
              actions={deliveryActions}
              hit={searchHit}
              onHit={hit => jumpToMessage(hit.message.id, hit)}
              onClearHit={clearLocation}
              onStopRequest={interactive ? openControl : undefined}
              onReply={interactive ? message => reply(message) : undefined}
              onSupplement={interactive ? message => reply(message, true) : undefined}
              searchOpen={searchOpen}
              onSearchOpenChange={setSearchOpen}
              hideSearchOverlay
              composer={
                <>
                  {interactive && <div className="mb-2 flex flex-wrap items-center justify-end gap-3 text-xs">
                    {roomPaused !== undefined && <span className="mr-auto text-muted-foreground">
                      {controls.lastAction} · {controls.done[roomPaused ? "pause" : "resume"]}
                    </span>}
                    {(["pause", "resume"] as const).map(kind => (
                      <button key={kind} type="button" className="rounded-md border border-border px-2 py-1 hover:bg-muted"
                        onClick={() => openControl({ kind })}>{controls.title[kind]}</button>
                    ))}
                  </div>}
                  <HumanComposer
                    room={currentRoom}
                    interaction={channel}
                    channelMemberIds={channelMemberIds}
                    sendTarget={sendTarget}
                    onChannelSent={id => {
                      interaction.forChannel(id, channelMemberIds);
                      onChannelSent(id);
                    }}
                    sessions={sessions}
                    peers={peers}
                    peerModelsById={peerModelsById}
                    modelsLoading={modelsLoading}
                    allowed={allowed}
                    locale={resolvedLocale}
                    onPreview={model.handlePreviewHumanMessage}
                    onSend={model.handleSendHumanMessage}
                  />
                </>
              }
            />
          ) : (
            <div className="flex h-full flex-col items-center justify-center gap-3 px-6 text-center">
              <div className="text-sm font-medium text-foreground">
                {resolvedLocale === "zh-CN"
                  ? "选择一个房间开始协作"
                  : "Select a room to start collaborating"}
              </div>
              <p className="max-w-sm text-xs text-muted-foreground">
                {resolvedLocale === "zh-CN"
                  ? "在左侧工作区中选择已有对话，或点击 + 新建一个多智能体房间。"
                  : "Pick an existing conversation from the sidebar, or click + to start a new room."}
              </p>
              <button
                type="button"
                disabled={!canManage}
                onClick={() => handleOpenNewRoom("")}
                className="inline-flex h-8 cursor-pointer items-center rounded-lg bg-primary px-3 text-xs font-medium text-primary-foreground transition-colors hover:bg-primary/90 disabled:cursor-not-allowed disabled:opacity-50"
              >
                {resolvedLocale === "zh-CN" ? "新建房间" : "New Room"}
              </button>
            </div>
          );
        }}
      />

      {interactive && currentRoom && control?.owner === interaction && (
        <RoomControlDialog
          action={control.action}
          room={currentRoom}
          locale={resolvedLocale}
          messages={history}
          deliveries={[...deliveries, ...(model.roomDeliveries ?? [])]}
          onStop={model.handleStopRequest}
          onPause={model.handleRoomPause}
          onClose={() => setControl(undefined)}
        />
      )}

      {draft && canManage && <NewRoomDialogV2
        open
        onOpenChange={open => { if (!open && !createBusy) closeRoomDraft(); }}
        peers={peers}
        sessions={sessions}
        loadPeerWorkspaces={loadPeerWorkspaces}
        defaultCwd={draft.workspace}
        onCreateRoom={handleCreateRoomSubmit}
        locale={chatLocale}
        busy={createBusy}
        error={createError}
      />}

      {currentRoom && currentRoom.id === goalRoomId && (
        <RoomGoalDialog key={currentRoom.id} room={currentRoom} messages={history} zh={resolvedLocale === "zh-CN"}
          disabled={!canManage || !!currentRoom.archived || !!currentRoom.goal_id}
          onClose={() => setGoalRoomId(null)} onCreate={model.handleCreateRoomGoal} />
      )}

      {scheduleRoom && canManage && (
        <ScheduleDialog
          prefill={buildRoomSchedulePrefill(scheduleRoom)}
          peers={peers}
          sessions={sessions}
          rooms={rooms}
          onClose={() => setScheduleRoom(null)}
          onCreateSchedule={async (body: CreateScheduleRequest) => {
            const task = await handleCreateSchedule(body);
            const labels = scheduleMessages[resolvedLocale];
            toast.success(labels.createdFromRoom, {
              action: {
                label: labels.viewSchedules,
                onClick: () => navigate({ tab: "schedules", scheduleId: task.id }),
              },
            });
            return task;
          }}
          onUpdateSchedule={handleUpdateSchedule}
        />
      )}
    </>
  );
}
