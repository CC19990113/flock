import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Archive, CalendarClock, ChevronRight, Folder, GitBranch, Hash, MessageSquare, MessageSquarePlus, Settings2, Target, X } from "lucide-react";
import { api, formatTimestamp } from "../../../../api";
import { Badge, Button, IconButton, SplitPane, UiSwitch } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop, useViewState, type LegacyPageProps, type Resource } from "../../../../runtime";
import type { ChatMessage, CreateScheduleRequest, MessageSearchHit, Room, ScheduledTask } from "../../../../types";
import { getComposerMessages, NewRoomDialog, type ComposerRoom, type CreateRoomPayload } from "../../composer";
import type { RoomStore } from "../../stream/view";
import { FirstMessageError, useFirstMessage } from "../../useFirstMessage";
import { roomBinding, useRoomDraft } from "../../useRoomDraft";
import { createDeliveryLock } from "../model";
import { buildRoomSchedulePrefill } from "../../schedulePrefill";
import { ScheduleDialog } from "../../../schedules/ScheduleDialog";
import { scheduleMessages } from "../../../schedules/messages";
import { roomMessages } from "./messages";
import { RoomDetails } from "./RoomDetails";
import { Search } from "./Search";
import { Timeline } from "./Timeline";
import styles from "./Timeline.module.css";

type ReadStatus = Pick<Resource<unknown>, "status" | "refreshing" | "error" | "retry">;
export type RoomWithWorkspace = Room & ComposerRoom;
export type NewRoomPayload = CreateRoomPayload;
export type RoomsPageProps = Omit<LegacyPageProps["rooms"], "liveStreams" | "recentWorkRecords" | "rooms"> & {
  rooms: RoomWithWorkspace[];
  /** One store per desktop scope, fed and reconciled by the controller even while unmounted. */
  store: RoomStore;
  roomRead?: ReadStatus;
  messageRead?: ReadStatus;
  onCreateRoom?: (req: NewRoomPayload) => Promise<void | string>;
  onSendRoomMessage?: (roomId: string, body: {
    from_peer?: string;
    room_id?: string;
    targets: Array<{ peer_id: string; session_strategy: unknown }>;
    content: string;
    reply_to?: string;
  }) => Promise<void>;
  onCreateWorktree?: (req: {
    repo_root: string;
    name: string;
    branch?: string;
    room_id?: string;
    peer_id?: string;
  }) => Promise<{ id: string; path: string } | void>;
  onCreateSchedule?: (body: CreateScheduleRequest) => Promise<ScheduledTask | void>;
};

export function RoomsPage(props: RoomsPageProps) {
  const { scopeId } = useDesktop();
  return <Workspace key={scopeId} {...props} />;
}

function Workspace(props: RoomsPageProps) {
  const {
    rooms, selectedRoomId: id, onSelectRoom, store, peers, sessions, peerAvatars,
    goalDetail, onOpenGoal, paused, approvalAlerts, roomRead, onCancelDelivery, onRetryDelivery,
    onCreateRoom, onSendRoomMessage, onCreateWorktree,
    onCreateSchedule,
  } = props;
  const { t, resolvedLocale } = usePreferences();
  const labels = roomMessages[resolvedLocale];
  const composerLocale = resolvedLocale.startsWith("zh") ? "zh" : "en";
  const composer = getComposerMessages(composerLocale);
  const { navigate, route, online, sleeping } = useDesktop();
  const canChat = online && !sleeping;
  const [showArchived, setArchived] = useViewState("rooms", "showArchived", false);
  const [directory, setDirectory] = useState(!id);
  const { sendFirst, failedText } = useFirstMessage(id, onSendRoomMessage);
  const { draft, open: openRoomDraft, close: closeRoomDraft } = useRoomDraft(route, navigate);
  const [replies, setReplies] = useState(() => new Map<string, ChatMessage>());
  const replyTo = replies.get(id);
  const onReply = useCallback((message: ChatMessage) => {
    setReplies(current => new Map(current).set(message.room_id, message));
  }, []);
  const [details, setDetails] = useState<string | null>(null);
  const [hit, setHit] = useState<MessageSearchHit | null>(null);
  const [scheduleOpen, setScheduleOpen] = useState(false);
  const [scheduleNotice, setScheduleNotice] = useState<{ scheduleId?: string } | null>(null);
  const currentRoomIdRef = useRef(id);
  const scheduleVisit = useMemo(() => ({ active: false }), [id]);
  const [localLock] = useState(createDeliveryLock);
  const lock = props.deliveryLock ?? localLock;
  const actions = useMemo(() => ({
    lock, onCancelDelivery, onRetryDelivery,
  }), [lock, onCancelDelivery, onRetryDelivery]);
  const room = rooms.find(r => r.id === id);
  const worktreeId = room?.worktree_id?.trim();
  const defaultCwd = room?.default_cwd?.trim();
  const goal = room?.goal_id && goalDetail?.goal.id === room.goal_id ? goalDetail : null;
  const approvals = approvalAlerts.filter(a => a.room_id === id && id);
  const archivedCount = rooms.filter(r => r.archived).length;
  const ordered = rooms.filter(r => showArchived || !r.archived || r.id === id)
    .sort((a, b) => b.updated_at - a.updated_at);

  useEffect(() => {
    currentRoomIdRef.current = id;
    setDirectory(!id);
    setScheduleOpen(false);
    setScheduleNotice(null);
    if (room?.archived) setArchived(true);
  }, [id, room?.archived, setArchived]);
  useEffect(() => {
    scheduleVisit.active = true;
    return () => { scheduleVisit.active = false; };
  }, [scheduleVisit]);
  useEffect(() => {
    if (route.tab === "rooms" && route.roomId && route.roomId === id) setDirectory(false);
    if (route.tab !== "rooms" || !route.messageId || route.roomId !== id) setHit(null);
    setDetails(null);
  }, [id, route]);

  function select(next: string) {
    setDirectory(false);
    setHit(null);
    onSelectRoom(next);
  }

  function cancelReply() {
    setReplies(current => {
      // A send may finish after the user has chosen a different reply.
      if (!replyTo || current.get(id) !== replyTo) return current;
      const next = new Map(current);
      next.delete(id);
      return next;
    });
  }

  function locate(result: MessageSearchHit) {
    setHit(result);
    setDirectory(false);
    navigate({ tab: "rooms", roomId: result.message.room_id, messageId: result.message.id });
  }

  async function createRoomSchedule(body: CreateScheduleRequest) {
    const roomId = room?.id;
    const task = await (onCreateSchedule ?? api.createSchedule)(body);
    if (!scheduleVisit.active || !roomId || currentRoomIdRef.current !== roomId) return task;
    setScheduleOpen(false);
    setScheduleNotice({ scheduleId: task?.id });
    return task;
  }

  const directoryTitle = fmt(t.rooms.roomsHeading, { count: ordered.length });
  const list = <div className={styles.directory}>
    <header className={styles.directoryHead}>
      <div className={styles.directoryActions}>
        <h2>{directoryTitle}</h2>
        {onCreateRoom && <Button disabled={!canChat} title={canChat ? undefined : labels.offline}
          onClick={() => openRoomDraft("")}>
          <MessageSquarePlus size={15} aria-hidden />{composer.newRoom}
        </Button>}
      </div>
      <label className={styles.line}>
        <UiSwitch size="sm" checked={showArchived} ariaLabel={t.rooms.showArchived}
          onCheckedChange={checked => {
            setArchived(checked);
            if (!checked && room?.archived) select(rooms.find(r => !r.archived)?.id ?? "");
          }} />
        {archivedCount ? fmt(t.rooms.showArchivedCount, { count: archivedCount }) : t.rooms.showArchived}
      </label>
    </header>
    {roomRead?.status === "error" && <div role="alert" className={styles.note}>
      {roomRead.error?.message} {rooms.length > 0 && labels.stale}
      <Button busy={roomRead.refreshing} onClick={() => void roomRead.retry()}>{labels.retry}</Button>
    </div>}
    {roomRead?.status === "loading" && <p role="status" className={styles.note}>{labels.refresh}</p>}
    <div className={styles.roomList}>
      {ordered.map(entry => <RoomRow key={entry.id} room={entry} active={entry.id === id} select={select} />)}
      {!ordered.length && roomRead?.status !== "loading" && roomRead?.status !== "error" &&
        <div className={styles.empty}>{archivedCount ? t.rooms.noActiveRooms : t.rooms.emptyTitle}</div>}
    </div>
  </div>;

  const content = <div className={styles.content}>
    <header className={styles.header}>
      <div className={styles.line}>
        <Hash size={18} aria-hidden />
        <h2 className={styles.title} title={room?.title || id}>{room?.title ||
          (id ? fmt(t.rooms.roomFallbackTitle, { id }) : directoryTitle)}</h2>
        {room?.archived && <Badge>{t.rooms.archivedBadge}</Badge>}
        {!!room?.cloud_opt_in_peers?.length && <Badge tone="warning">
          {fmt(t.rooms.cloudOptInBadge, { count: room.cloud_opt_in_peers.length })}
        </Badge>}
        {room && <IconButton variant="ghost" aria-label={labels.details} title={labels.details}
          onClick={() => setDetails(id)}><Settings2 size={18} aria-hidden /></IconButton>}
        {room && <Button disabled={!canChat} title={canChat ? undefined : labels.offline}
          onClick={() => setScheduleOpen(true)}>
          <CalendarClock size={15} aria-hidden />{scheduleMessages[resolvedLocale].fromRoom}
        </Button>}
      </div>
      {(worktreeId || defaultCwd) && <div className={styles.line}>
        {worktreeId && <Badge className={styles.workspaceBadge} title={worktreeId}>
          <GitBranch size={13} aria-hidden /><span className={styles.srOnly}>{composer.worktreeName} </span>
          <code>{worktreeId}</code>
        </Badge>}
        {defaultCwd && <Badge className={styles.workspaceBadge} title={defaultCwd}>
          <Folder size={13} aria-hidden /><span className={styles.srOnly}>{composer.cwd} </span>
          <code>{defaultCwd}</code>
        </Badge>}
      </div>}
      <Search key={id} rooms={rooms} roomId={id} onHit={locate} />
      {goal && <div className={styles.line}>
        <Target size={16} aria-hidden />
        <strong>{goal.goal.title}</strong>
        <Badge>{t.goals.statuses[goal.goal.status]}</Badge>
        <span>{fmt(t.goals.roomBannerProgress, {
          done: goal.tasks.filter(task => task.status === "done").length, total: goal.tasks.length,
        })}</span>
        {goal.tasks.filter(task => task.projection).slice(0, 2).map(task =>
          <code key={task.id}>{task.projection?.projection_id}</code>)}
        <Button variant="ghost" onClick={() => onOpenGoal
          ? onOpenGoal(goal.goal.id) : navigate({ tab: "goals", goalId: goal.goal.id })}>
          {t.goals.roomBannerViewGoal}
        </Button>
      </div>}
      {paused && <Badge tone="warning">{t.rooms.killSwitchPill}</Badge>}
      {scheduleNotice && <div className={styles.line} role="status">
        <span>{scheduleMessages[resolvedLocale].createdFromRoom}</span>
        <Button variant="ghost" onClick={() => navigate({
          tab: "schedules", ...(scheduleNotice.scheduleId ? { scheduleId: scheduleNotice.scheduleId } : {}),
        })}>
          {scheduleMessages[resolvedLocale].viewSchedules}
        </Button>
        <IconButton variant="ghost" aria-label={scheduleMessages[resolvedLocale].dismissNotice}
          title={scheduleMessages[resolvedLocale].dismissNotice} onClick={() => setScheduleNotice(null)}>
          <X size={15} aria-hidden />
        </IconButton>
      </div>}
      {approvals.map((alert, index) => <div className={styles.line} role="alert" key={alert.request_id ?? index}>
        <Badge tone="warning">{t.rooms.approvalBlocked}</Badge>
        @{alert.peer_id} · {alert.session_id} · {alert.reason}
      </div>)}
      <FirstMessageError text={failedText} zh={composerLocale === "zh"} disabled={!canChat}
        retry={() => void sendFirst(id, failedText)} />
    </header>
    {room ? <Timeline key={id} store={store} room={room}
      onSendRoomMessage={onSendRoomMessage} onCreateWorktree={onCreateWorktree}
      replyTo={replyTo} onReply={onReply} onCancelReply={cancelReply}
      messages={props.messages} messageRead={props.messageRead} deliveries={props.deliveries}
      peers={peers} peerAvatars={peerAvatars} sessions={sessions}
      hit={hit} actions={actions} clear={() => select(id)} />
      : <p className={styles.empty}>{roomRead?.status === "loading" ? labels.refresh
        : roomRead?.status === "error" ? roomRead.error?.message
        : id ? labels.removed : t.rooms.emptyTitle}</p>}
  </div>;

  return <div className={styles.page} data-rooms-page="">
    <SplitPane primary={list} secondary={content}
      labels={{ primary: directoryTitle, secondary: labels.timeline }}
      activePane={directory ? "primary" : "secondary"}
      onPaneChange={pane => setDirectory(pane === "primary")} />
    {onCreateRoom && draft && <NewRoomDialog open onOpenChange={open => { if (!open) closeRoomDraft(); }}
      defaultCwd={draft.workspace}
      peers={peers} sessions={sessions} locale={composerLocale} error={canChat ? undefined : labels.offline}
      onCreateRoom={async payload => {
        if (!canChat) throw new Error(labels.offline);
        const createdRoomId = await onCreateRoom({ ...payload, ...roomBinding(draft, payload) });
        if (typeof createdRoomId === "string" && createdRoomId) {
          closeRoomDraft();
          select(createdRoomId);
          void sendFirst(createdRoomId, payload.first_message);
        }
      }} />}
    {room && details === id && <RoomDetails key={id} room={room} peers={peers}
      onUpdateRoom={props.onUpdateRoom} onDeleteRoom={props.onDeleteRoom}
      close={() => setDetails(null)} onArchived={() => {
        if (!showArchived) select(rooms.find(r => !r.archived && r.id !== id)?.id ?? "");
      }} />}
    {room && scheduleOpen && <ScheduleDialog key={room.id}
      peers={peers}
      sessions={sessions}
      rooms={rooms}
      prefill={buildRoomSchedulePrefill(room)}
      onCreateSchedule={createRoomSchedule}
      onUpdateSchedule={async () => {}}
      onClose={() => setScheduleOpen(false)}
    />}
  </div>;
}

function RoomRow({ room, active, select }: { room: Room; active: boolean; select: (id: string) => void }) {
  const { t, resolvedLocale } = usePreferences();
  const Icon = room.archived ? Archive : MessageSquare;
  return <button type="button" data-room-id={room.id} aria-current={active || undefined}
    className={styles.roomRow + " room-list-item"} onClick={() => select(room.id)}>
    <Icon size={17} aria-hidden />
    <span title={room.id}><strong>{room.title || room.id}</strong>
      <small>{room.archived && t.rooms.archivedBadge + " · "}{formatTimestamp(room.updated_at, resolvedLocale)}
        {" · "}{room.id}</small>
    </span>
    {active && <ChevronRight size={16} aria-hidden />}
  </button>;
}
