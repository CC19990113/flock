import React from "react";
import {
  Archive,
  ArchiveRestore,
  CalendarClock,
  Check,
  Cloud,
  Copy,
  FolderGit2,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  Search,
  Trash2,
  X,
} from "lucide-react";
import { getComposerMessages, type ComposerLocale } from "../../features/rooms/composer";
import { resolvePeerHarnessKind } from "../../harnesses";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { PeerAvatar } from "../PeerAvatar";
import { SelectDropdown } from "../Dropdown";
import { UiTooltip } from "../ui/Tooltip";
import type { PeerStatusSummary } from "../../types";
import type { ChatRoom } from "./types";
import { resolvePeerAvatarUrl } from "./utils";

export interface RoomHeaderProps {
  currentRoom: ChatRoom | null;
  selectedRoomId: string;
  messageCount: number;
  streamingCount: number;
  paused: boolean;
  editingRoomTitle: boolean;
  draftRoomTitle: string;
  roomActionBusy: boolean;
  copiedRoomId: string | null;
  roomChatError: string | null;
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  searchOpen: boolean;
  inspectorOpen: boolean;
  cloudOptInCount: number;
  chatLocale: ComposerLocale;
  onStartRename: () => void;
  onDraftTitleChange: (value: string) => void;
  onSaveRename: () => void;
  onCancelRename: () => void;
  onCopyRoomId: (roomId: string) => void;
  onToggleArchive: (room: ChatRoom) => void;
  onRequestDelete: (room: ChatRoom) => void;
  onMemberChange: (peerId: string, action: "add" | "remove") => void;
  onToggleSearch: () => void;
  onToggleInspector: () => void;
  onScheduleFromRoom?: () => void;
  scheduleActionLabel?: string;
}

export const RoomHeader: React.FC<RoomHeaderProps> = ({
  currentRoom,
  selectedRoomId,
  messageCount,
  streamingCount,
  paused,
  editingRoomTitle,
  draftRoomTitle,
  roomActionBusy,
  copiedRoomId,
  roomChatError,
  peers,
  peerAvatars,
  searchOpen,
  inspectorOpen,
  cloudOptInCount,
  chatLocale,
  onStartRename,
  onDraftTitleChange,
  onSaveRename,
  onCancelRename,
  onCopyRoomId,
  onToggleArchive,
  onRequestDelete,
  onMemberChange,
  onToggleSearch,
  onToggleInspector,
  onScheduleFromRoom,
  scheduleActionLabel,
}) => {
  const { t } = usePreferences();
  const chat = getComposerMessages(chatLocale);
  const shortRoomId = selectedRoomId.slice(0, 13);
  const title = currentRoom?.title || (selectedRoomId
    ? fmt(t.rooms.roomFallbackTitle, { id: shortRoomId })
    : t.app.tabs.rooms.title);
  const members = currentRoom?.members ?? [];
  const availablePeers = peers.filter(
    (peer) =>
      peer.id.trim() &&
      peer.id.trim().toLowerCase() !== "human" &&
      !members.includes(peer.id),
  );

  return (
    <header className="chat-header rooms-header">
      <div className="rooms-header-top">
        <div className="rooms-header-identity">
          {editingRoomTitle ? (
            <div className="rooms-rename-row">
              <input
                type="text"
                className="input rooms-rename-input"
                value={draftRoomTitle}
                disabled={roomActionBusy}
                autoFocus
                onChange={(e) => onDraftTitleChange(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    onSaveRename();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    onCancelRename();
                  }
                }}
              />
              <button
                type="button"
                className="btn btn-sm btn-primary"
                disabled={roomActionBusy || !draftRoomTitle.trim()}
                onClick={onSaveRename}
              >
                <Check size={12} />
                {t.rooms.renameSave}
              </button>
              <button type="button" className="btn btn-sm" onClick={onCancelRename}>
                <X size={12} />
                {t.rooms.renameCancel}
              </button>
            </div>
          ) : (
            <div className="rooms-title-row">
              <h2 className="rooms-title" title={title}>{title}</h2>
              {currentRoom?.archived && (
                <span className="pill slate">{t.rooms.archivedBadge}</span>
              )}
              {currentRoom && (
                <UiTooltip content={t.rooms.renameTitle}>
                  <button
                    type="button"
                    className="rooms-icon-btn rooms-title-edit-btn"
                    aria-label={t.rooms.renameTitle}
                    onClick={onStartRename}
                  >
                    <Pencil size={12} />
                  </button>
                </UiTooltip>
              )}
              {streamingCount > 0 && (
                <span className="rooms-streaming-pill">
                  <span className="rooms-streaming-dot" aria-hidden="true" />
                  <span>{t.rooms.streaming}</span>
                </span>
              )}
            </div>
          )}

          {selectedRoomId && (
            <div className="chat-meta-row rooms-meta-row">
              <UiTooltip content={t.rooms.copyRoomIdTooltip} side="bottom">
                <button
                  type="button"
                  className={`room-id-copy-btn ${copiedRoomId === selectedRoomId ? "copied" : ""}`}
                  title={selectedRoomId}
                  aria-label={`${t.rooms.copyRoomIdTooltip}: ${selectedRoomId}`}
                  onClick={() => onCopyRoomId(selectedRoomId)}
                >
                  <span className="room-id-copy-value">{shortRoomId}</span>
                  {copiedRoomId === selectedRoomId ? (
                    <Check size={11} className="room-id-copy-icon" />
                  ) : (
                    <Copy size={11} className="room-id-copy-icon" />
                  )}
                </button>
              </UiTooltip>
              <span className="mono chat-meta-count">
                {fmt(
                  messageCount === 1
                    ? t.rooms.messageCountSingular
                    : t.rooms.messageCount,
                  { count: messageCount },
                )}
              </span>
              {cloudOptInCount > 0 && (
                <span className="pill amber">
                  <Cloud size={11} aria-hidden="true" />
                  {fmt(t.rooms.cloudOptInBadge, { count: cloudOptInCount })}
                </span>
              )}
              {currentRoom?.worktree_id && (
                <span className="rooms-meta-chip is-accent" title={currentRoom.worktree_id}>
                  <FolderGit2 size={11} aria-hidden="true" />
                  <span className="room-chat-label">{currentRoom.worktree_id}</span>
                </span>
              )}
              {currentRoom?.default_cwd && (
                <span
                  className="rooms-meta-chip mono"
                  title={`${chat.cwd} · ${currentRoom.default_cwd}`}
                >
                  <span className="room-chat-label">{currentRoom.default_cwd}</span>
                </span>
              )}
            </div>
          )}
        </div>

        <div className="rooms-header-actions">
          {paused && <span className="pill red">{t.rooms.killSwitchPill}</span>}

          {currentRoom && onScheduleFromRoom && scheduleActionLabel && (
            <button
              type="button"
              className="btn btn-sm"
              onClick={onScheduleFromRoom}
            >
              <CalendarClock size={13} aria-hidden="true" />
              <span>{scheduleActionLabel}</span>
            </button>
          )}

          <UiTooltip content={t.rooms.toggleMessageSearch} side="bottom">
            <button
              type="button"
              className={`rooms-icon-btn ${searchOpen ? "is-active" : ""}`}
              aria-label={t.rooms.toggleMessageSearch}
              aria-pressed={searchOpen}
              onClick={onToggleSearch}
            >
              <Search size={14} />
            </button>
          </UiTooltip>

          {currentRoom && !inspectorOpen && (
            <>
              <UiTooltip
                content={currentRoom.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}
                side="bottom"
              >
                <button
                  type="button"
                  className="rooms-icon-btn"
                  aria-label={currentRoom.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}
                  disabled={roomActionBusy}
                  onClick={() => onToggleArchive(currentRoom)}
                >
                  {currentRoom.archived ? (
                    <ArchiveRestore size={14} />
                  ) : (
                    <Archive size={14} />
                  )}
                </button>
              </UiTooltip>
              <UiTooltip content={t.rooms.deleteRoom} side="bottom">
                <button
                  type="button"
                  className="rooms-icon-btn rooms-icon-btn-danger"
                  aria-label={t.rooms.deleteRoom}
                  disabled={roomActionBusy}
                  onClick={() => onRequestDelete(currentRoom)}
                >
                  <Trash2 size={14} />
                </button>
              </UiTooltip>
            </>
          )}

          {currentRoom && (
            <UiTooltip content={t.rooms.toggleInspector} side="bottom">
              <button
                type="button"
                className={`rooms-icon-btn ${inspectorOpen ? "is-active" : ""}`}
                aria-label={t.rooms.toggleInspector}
                aria-expanded={inspectorOpen}
                onClick={onToggleInspector}
              >
                {inspectorOpen ? <PanelRightClose size={15} /> : <PanelRightOpen size={15} />}
              </button>
            </UiTooltip>
          )}
        </div>
      </div>

      {currentRoom && !inspectorOpen && (members.length > 0 || availablePeers.length > 0) && (
        <div className="room-chat-members rooms-header-members" role="group" aria-label={chat.peers}>
          {members.map((peerId) => {
            const peer = peers.find((p) => p.id === peerId);
            const name = peer?.display_name?.trim() || peerId;
            const kind = resolvePeerHarnessKind(peerId, peers);
            return (
              <span key={peerId} className="pill slate rooms-member-chip" title={peerId}>
                <span className="rooms-member-avatar-wrap">
                  <PeerAvatar
                    peerId={peerId}
                    harnessKind={kind}
                    avatarUrl={resolvePeerAvatarUrl(peerId, peerAvatars, kind)}
                    size={16}
                  />
                  {peer && (
                    <span
                      className={`rooms-presence-dot ${peer.busy ? "is-busy" : peer.online ? "is-online" : "is-offline"}`}
                      aria-hidden="true"
                    />
                  )}
                </span>
                <span className="room-chat-label">{name}</span>
                <button
                  type="button"
                  className="room-row-action-btn room-chat-remove"
                  aria-label={chatLocale === "zh" ? `移除 ${name}` : `Remove ${name}`}
                  disabled={members.length <= 1 || roomActionBusy}
                  onClick={() => onMemberChange(peerId, "remove")}
                >
                  <X size={11} aria-hidden="true" />
                </button>
              </span>
            );
          })}
          {availablePeers.length > 0 && (
            <SelectDropdown
              size="sm"
              className="room-chat-label"
              ariaLabel={t.rooms.inspectorAddPeer}
              placeholder={`+ ${chat.peers}`}
              value=""
              disabled={roomActionBusy}
              onChange={(peerId) => onMemberChange(peerId, "add")}
              options={availablePeers.map((peer) => ({
                value: peer.id,
                label: peer.display_name || peer.id,
              }))}
            />
          )}
        </div>
      )}
      {currentRoom && roomChatError && (
        <div className="room-chat-error" role="alert">
          {roomChatError}
        </div>
      )}
    </header>
  );
};
