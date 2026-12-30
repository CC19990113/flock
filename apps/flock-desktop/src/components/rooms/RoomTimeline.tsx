import React from "react";
import { AlertTriangle, Search, Sparkles, Target, X } from "lucide-react";
import { formatTimestamp } from "../../api";
import { roomMessages as timelineLabels } from "../../features/rooms/timeline/view/messages";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { SelectDropdown } from "../Dropdown";
import type {
  ApprovalBlockedPayload,
  ChatMessage,
  DeliveryRecord,
  GoalDetail,
  LiveStreamState,
  MessageSearchHit,
  PeerStatusSummary,
  WorkRecordStep,
} from "../../types";
import type { ChatRoom } from "./types";
import { findReplyQuote, formatDateDivider, getDateBucketKey, normalizeEpochMs, resolveSenderDisplay } from "./utils";
import { RoomMessageItem } from "./RoomMessageItem";
import { RoomStreamingCard } from "./RoomStreamingCard";

export interface RoomTimelineProps {
  timelineRef: React.RefObject<HTMLDivElement | null>;
  selectedRoomId: string;
  currentRoom: ChatRoom | null;
  roomMessages: ChatMessage[];
  activeStreams: LiveStreamState[];
  deliveriesByMessage: Map<string, DeliveryRecord[]>;
  recentWorkRecords: Record<string, WorkRecordStep[]>;
  roomApprovalAlerts: ApprovalBlockedPayload[];
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  goalDetail?: GoalDetail | null;
  onOpenGoal?: (goalId: string) => void;
  searchOpen: boolean;
  searchQuery: string;
  searchScope: "all" | "current";
  searching: boolean;
  searchHits: MessageSearchHit[] | null;
  searchError: string;
  lastSearchedQuery: string;
  onSearchQueryChange: (value: string) => void;
  onSearchScopeChange: (scope: "all" | "current") => void;
  onSearchSubmit: (e?: React.FormEvent) => void;
  onClearSearch: () => void;
  onSelectSearchHit: (roomId: string) => void;
  canReply: boolean;
  replyLabel: string;
  busyDeliveries: ReadonlySet<string>;
  highlightedMessageId: string | null;
  onReply: (msg: ChatMessage) => void;
  onCopySession: (sessionId: string) => void;
  onCopyMessage: (content: string) => void;
  onOpenInApp: (peerId: string, sessionId?: string | null) => void;
  onCancelDelivery?: (id: string) => Promise<void>;
  onRetryDelivery?: (id: string) => Promise<void>;
  onDeliveryAction: (id: string, fn?: (deliveryId: string) => Promise<void>) => void;
  onJumpToMessage: (messageId: string) => void;
  onScroll: () => void;
  onWheel: (e: React.WheelEvent<HTMLDivElement>) => void;
}

export const RoomTimeline: React.FC<RoomTimelineProps> = ({
  timelineRef,
  selectedRoomId,
  currentRoom,
  roomMessages,
  activeStreams,
  deliveriesByMessage,
  recentWorkRecords,
  roomApprovalAlerts,
  peers,
  peerAvatars,
  goalDetail,
  onOpenGoal,
  searchOpen,
  searchQuery,
  searchScope,
  searching,
  searchHits,
  searchError,
  lastSearchedQuery,
  onSearchQueryChange,
  onSearchScopeChange,
  onSearchSubmit,
  onClearSearch,
  onSelectSearchHit,
  canReply,
  replyLabel,
  busyDeliveries,
  highlightedMessageId,
  onReply,
  onCopySession,
  onCopyMessage,
  onOpenInApp,
  onCancelDelivery,
  onRetryDelivery,
  onDeliveryAction,
  onJumpToMessage,
  onScroll,
  onWheel,
}) => {
  const { t, resolvedLocale } = usePreferences();

  return (
    <>
      {searchOpen && (
        <form onSubmit={onSearchSubmit} className="rooms-search-bar">
          <div className="rooms-search-input-wrap">
            <Search size={13} className="rooms-search-icon" aria-hidden="true" />
            <input
              type="text"
              className="input rooms-search-input"
              placeholder={t.rooms.searchPlaceholder}
              aria-label={t.rooms.searchPlaceholder}
              value={searchQuery}
              onChange={(e) => onSearchQueryChange(e.target.value)}
            />
          </div>
          <SelectDropdown
            size="sm"
            ariaLabel={timelineLabels[resolvedLocale].scope}
            value={searchScope}
            options={
              selectedRoomId
                ? [
                    { value: "all", label: t.rooms.searchAllRooms },
                    { value: "current", label: t.rooms.searchCurrentRoom },
                  ]
                : [{ value: "all", label: t.rooms.searchAllRooms }]
            }
            onChange={(val) => onSearchScopeChange(val as "all" | "current")}
            minWidth={112}
          />
          <button
            type="submit"
            className="btn btn-sm"
            disabled={searching || !searchQuery.trim()}
          >
            {t.rooms.searchBtn}
          </button>
          {searchHits !== null && (
            <button type="button" className="btn btn-sm" onClick={onClearSearch}>
              <X size={12} />
              {t.rooms.clearSearch}
            </button>
          )}
        </form>
      )}

      {goalDetail && currentRoom?.goal_id === goalDetail.goal.id && (
        <div className="rooms-goal-banner">
          <div className="rooms-goal-banner-left">
            <Target size={13} aria-hidden="true" />
            <span className="rooms-goal-title">{goalDetail.goal.title}</span>
            <span className="pill slate">
              {t.goals.statuses[goalDetail.goal.status] ?? goalDetail.goal.status}
            </span>
            <span className="rooms-goal-progress">
              {fmt(t.goals.roomBannerProgress, {
                done: goalDetail.tasks.filter((tk) => tk.status === "done").length,
                total: goalDetail.tasks.length,
              })}
            </span>
            {goalDetail.tasks.some((tk) => tk.projection) && (
              <span className="pill amber mono">
                {goalDetail.tasks
                  .filter((tk) => tk.projection)
                  .map((tk) => tk.projection?.projection_id)
                  .filter(Boolean)
                  .slice(0, 2)
                  .join(", ")}
              </span>
            )}
          </div>
          {onOpenGoal && (
            <button
              type="button"
              className="btn btn-sm"
              onClick={() => onOpenGoal(goalDetail.goal.id)}
            >
              {t.goals.roomBannerViewGoal}
            </button>
          )}
        </div>
      )}

      {searchError && (
        <div className="ui-error rooms-search-error" role="alert">
          {searchError} {searchHits && timelineLabels[resolvedLocale].stale}
        </div>
      )}

      {searchHits !== null && (
        <div className="rooms-search-results">
          <div className="rooms-search-results-head">
            {fmt(t.rooms.searchResultsHeading, { count: searchHits.length })}
          </div>
          {searchHits.length === 0 ? (
            <div className="rooms-search-empty">
              {fmt(t.rooms.searchEmpty, { query: lastSearchedQuery })}
            </div>
          ) : (
            searchHits.map((hit) => {
              const hitSender = resolveSenderDisplay(hit.message.from_peer, peers, t);
              return (
                <div
                  key={JSON.stringify([hit.message.room_id, hit.message.id])}
                  className="rooms-search-hit"
                >
                  <div className="rooms-search-hit-body">
                    <div className="rooms-search-hit-meta">
                      <span className="pill slate mono">{hit.message.room_id}</span>
                      <span className="rooms-search-hit-sender">{hitSender.label}</span>
                      <span className="mono rooms-msg-time">
                        {formatTimestamp(hit.message.created_at, resolvedLocale)}
                      </span>
                    </div>
                    <div className="rooms-search-hit-snippet">
                      {hit.snippet || hit.message.content}
                    </div>
                  </div>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => onSelectSearchHit(hit.message.room_id)}
                  >
                    {t.rooms.jumpToRoom}
                  </button>
                </div>
              );
            })
          )}
        </div>
      )}

      {roomApprovalAlerts.length > 0 && (
        <div className="banner offline">
          <div className="banner-left">
            <AlertTriangle size={15} />
            <span>
              <strong>{t.rooms.approvalBlocked}</strong>{" "}
              {roomApprovalAlerts[roomApprovalAlerts.length - 1].peer_id} (
              <span className="mono">
                {roomApprovalAlerts[roomApprovalAlerts.length - 1].session_id}
              </span>
              ) — {roomApprovalAlerts[roomApprovalAlerts.length - 1].reason}
            </span>
          </div>
        </div>
      )}

      <div
        ref={timelineRef}
        className="chat-timeline rooms-timeline"
        onScroll={onScroll}
        onWheel={onWheel}
      >
        {!selectedRoomId || (roomMessages.length === 0 && activeStreams.length === 0) ? (
          <div key={selectedRoomId || "__empty__"} className="empty-state detail-stage rooms-empty">
            <span className="rooms-empty-icon" aria-hidden="true">
              <Sparkles size={22} />
            </span>
            <div className="rooms-empty-title">
              {selectedRoomId ? t.rooms.emptyTitle : t.rooms.emptySelectRoom}
            </div>
            <p className="rooms-empty-hint">
              {selectedRoomId ? t.rooms.emptyTimelineHint : t.rooms.emptySelectRoomHint}
            </p>
          </div>
        ) : (
          <div key={selectedRoomId} className="detail-stage rooms-feed">
            {roomMessages.map((msg, index) => {
              const prev = index > 0 ? roomMessages[index - 1] : null;
              const dateKey = getDateBucketKey(msg.created_at);
              const prevDateKey = prev ? getDateBucketKey(prev.created_at) : null;
              const showDateDivider = dateKey !== prevDateKey;
              const sameSenderWindow =
                !showDateDivider &&
                prev !== null &&
                prev.from_peer === msg.from_peer &&
                (prev.from_session ?? "") === (msg.from_session ?? "") &&
                Math.abs(normalizeEpochMs(msg.created_at) - normalizeEpochMs(prev.created_at)) <= 180_000;
              const quote = findReplyQuote(roomMessages, msg);
              const msgDeliveries = deliveriesByMessage.get(msg.id) ?? [];

              return (
                <React.Fragment key={msg.id}>
                  {showDateDivider && (
                    <div className="rooms-date-divider" role="separator">
                      <span>{formatDateDivider(msg.created_at, resolvedLocale, t)}</span>
                    </div>
                  )}
                  <RoomMessageItem
                    roomId={selectedRoomId}
                    msg={msg}
                    deliveries={msgDeliveries}
                    quote={quote}
                    peers={peers}
                    peerAvatars={peerAvatars}
                    workRecordSteps={recentWorkRecords[msg.id]}
                    canReply={canReply}
                    groupedWithPrev={sameSenderWindow && !quote}
                    highlighted={highlightedMessageId === msg.id}
                    busyDeliveries={busyDeliveries}
                    replyLabel={replyLabel}
                    onReply={onReply}
                    onCopySession={onCopySession}
                    onCopyMessage={onCopyMessage}
                    onOpenInApp={onOpenInApp}
                    onCancelDelivery={onCancelDelivery}
                    onRetryDelivery={onRetryDelivery}
                    onDeliveryAction={onDeliveryAction}
                    onJumpToMessage={onJumpToMessage}
                  />
                </React.Fragment>
              );
            })}

            {activeStreams.map((stream) => (
              <RoomStreamingCard
                key={stream.key}
                roomId={selectedRoomId}
                stream={stream}
                peers={peers}
                peerAvatars={peerAvatars}
                onCopySession={onCopySession}
                onOpenInApp={onOpenInApp}
              />
            ))}
          </div>
        )}
      </div>
    </>
  );
};
