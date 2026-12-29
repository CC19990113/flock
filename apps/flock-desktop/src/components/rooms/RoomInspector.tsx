import React from "react";
import {
  AlertTriangle,
  Archive,
  ArchiveRestore,
  Check,
  Cloud,
  Copy,
  Folder,
  FolderGit2,
  Target,
  Trash2,
  X,
} from "lucide-react";
import { getHarnessMeta, getHarnessShortLabel, resolvePeerHarnessKind } from "../../harnesses";
import { fmt } from "../../i18n";
import { usePreferences } from "../../PreferencesContext";
import { SelectDropdown } from "../Dropdown";
import { PeerAvatar } from "../PeerAvatar";
import { UiSwitch } from "../ui/Switch";
import type { GoalDetail, PeerStatusSummary } from "../../types";
import type { ChatRoom } from "./types";
import { resolvePeerAvatarUrl } from "./utils";

export interface RoomInspectorProps {
  currentRoom: ChatRoom;
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  messageCount: number;
  activeDeliveryCount: number;
  roomActionBusy: boolean;
  copiedRoomId: string | null;
  cloudPullPeers: PeerStatusSummary[];
  currentCloudOptIn: string[];
  orphanCloudOptInIds: string[];
  showCloudOptInSection: boolean;
  goalDetail?: GoalDetail | null;
  onClose: () => void;
  onCopyRoomId: (roomId: string) => void;
  onMemberChange: (peerId: string, action: "add" | "remove") => void;
  onToggleCloudOptIn: (peerId: string, enabled: boolean) => void;
  onToggleArchive: (room: ChatRoom) => void;
  onRequestDelete: (room: ChatRoom) => void;
  onOpenGoal?: (goalId: string) => void;
}

export const RoomInspector: React.FC<RoomInspectorProps> = ({
  currentRoom,
  peers,
  peerAvatars,
  messageCount,
  activeDeliveryCount,
  roomActionBusy,
  copiedRoomId,
  cloudPullPeers,
  currentCloudOptIn,
  orphanCloudOptInIds,
  showCloudOptInSection,
  goalDetail,
  onClose,
  onCopyRoomId,
  onMemberChange,
  onToggleCloudOptIn,
  onToggleArchive,
  onRequestDelete,
  onOpenGoal,
}) => {
  const { t } = usePreferences();
  const members = currentRoom.members ?? [];
  const availablePeers = peers.filter(
    (peer) =>
      peer.id.trim() &&
      peer.id.trim().toLowerCase() !== "human" &&
      !members.includes(peer.id),
  );

  return (
    <aside className="rooms-inspector" aria-label={t.rooms.inspectorTitle}>
      <div className="pane-header rooms-inspector-head">
        <span>{t.rooms.inspectorTitle}</span>
        <button
          type="button"
          className="rooms-icon-btn"
          aria-label={t.rooms.cancel}
          onClick={onClose}
        >
          <X size={14} />
        </button>
      </div>

      <div className="rooms-inspector-scroll">
        {/* Overview Card */}
        <section className="rooms-bento-card">
          <div className="rooms-bento-label">{t.rooms.inspectorOverview}</div>
          <div className="rooms-inspector-room-title">{currentRoom.title || currentRoom.id}</div>
          <button
            type="button"
            className={`room-id-copy-btn rooms-inspector-id ${copiedRoomId === currentRoom.id ? "copied" : ""}`}
            onClick={() => onCopyRoomId(currentRoom.id)}
            title={t.rooms.copyRoomIdTooltip}
          >
            <span className="room-id-copy-value">{currentRoom.id}</span>
            {copiedRoomId === currentRoom.id ? <Check size={11} /> : <Copy size={11} />}
          </button>

          <div className="rooms-kpi-grid">
            <div className="rooms-kpi">
              <span className="rooms-kpi-val">{messageCount}</span>
              <span className="rooms-kpi-key">{t.rooms.kpiMessages}</span>
            </div>
            <div className="rooms-kpi">
              <span className="rooms-kpi-val">{members.length}</span>
              <span className="rooms-kpi-key">{t.rooms.kpiPeers}</span>
            </div>
            <div className="rooms-kpi">
              <span className={`rooms-kpi-val ${activeDeliveryCount > 0 ? "is-accent" : ""}`}>
                {activeDeliveryCount}
              </span>
              <span className="rooms-kpi-key">{t.rooms.kpiQueued}</span>
            </div>
          </div>
        </section>

        {/* Workspace Card */}
        <section className="rooms-bento-card">
          <div className="rooms-bento-label">{t.rooms.inspectorWorkspace}</div>
          <div className="rooms-kv-row">
            <Folder size={13} className="rooms-kv-icon" aria-hidden="true" />
            <span className="mono rooms-kv-value" title={currentRoom.default_cwd || undefined}>
              {currentRoom.default_cwd || t.rooms.inspectorNoCwd}
            </span>
          </div>
          <div className="rooms-kv-row">
            <FolderGit2 size={13} className="rooms-kv-icon" aria-hidden="true" />
            <span className="mono rooms-kv-value" title={currentRoom.worktree_id || undefined}>
              {currentRoom.worktree_id || t.rooms.inspectorNoWorktree}
            </span>
          </div>
        </section>

        {/* Linked Goal Card */}
        {goalDetail && currentRoom.goal_id === goalDetail.goal.id && (
          <section className="rooms-bento-card is-accent-tint">
            <div className="rooms-bento-label">
              <Target size={12} aria-hidden="true" />
              <span>{goalDetail.goal.title}</span>
            </div>
            <div className="rooms-inspector-goal-meta">
              <span className="pill slate">
                {t.goals.statuses[goalDetail.goal.status] ?? goalDetail.goal.status}
              </span>
              <span>
                {fmt(t.goals.roomBannerProgress, {
                  done: goalDetail.tasks.filter((tk) => tk.status === "done").length,
                  total: goalDetail.tasks.length,
                })}
              </span>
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
          </section>
        )}

        {/* Participants Card */}
        <section className="rooms-bento-card">
          <div className="rooms-bento-head">
            <span className="rooms-bento-label">
              {fmt(t.rooms.inspectorParticipants, { count: members.length })}
            </span>
          </div>

          {members.length === 0 ? (
            <div className="rooms-bento-muted">{t.rooms.inspectorNoMembers}</div>
          ) : (
            <ul className="rooms-participant-list">
              {members.map((peerId) => {
                const peer = peers.find((p) => p.id === peerId);
                const name = peer?.display_name?.trim() || peerId;
                const kind = resolvePeerHarnessKind(peerId, peers);
                const meta = getHarnessMeta(kind);
                const statusLabel = peer?.busy
                  ? t.rooms.inspectorBusy
                  : peer?.online
                    ? t.rooms.inspectorOnline
                    : t.rooms.inspectorOffline;

                return (
                  <li key={peerId} className="rooms-participant-row">
                    <div className="rooms-participant-main">
                      <span className="rooms-member-avatar-wrap">
                        <PeerAvatar
                          peerId={peerId}
                          harnessKind={kind}
                          avatarUrl={resolvePeerAvatarUrl(peerId, peerAvatars, kind)}
                          size={28}
                        />
                        <span
                          className={`rooms-presence-dot is-lg ${peer?.busy ? "is-busy" : peer?.online ? "is-online" : "is-offline"}`}
                          title={statusLabel}
                          aria-label={statusLabel}
                        />
                      </span>
                      <div className="rooms-participant-info">
                        <span className="rooms-participant-name">{name}</span>
                        <div className="rooms-participant-tags">
                          <span className="mono rooms-participant-id">@{peerId}</span>
                          <span className={`pill ${meta.tone}`}>
                            {getHarnessShortLabel(t, kind)}
                          </span>
                          {peer?.endpoint.kind === "remote" && (
                            <span className="pill teal">{t.rooms.inspectorRemote}</span>
                          )}
                        </div>
                      </div>
                    </div>
                    <button
                      type="button"
                      className="room-row-action-btn"
                      aria-label={fmt(t.rooms.inspectorRemovePeer, { peer: name })}
                      disabled={members.length <= 1 || roomActionBusy}
                      onClick={() => onMemberChange(peerId, "remove")}
                    >
                      <X size={12} aria-hidden="true" />
                    </button>
                  </li>
                );
              })}
            </ul>
          )}

          {availablePeers.length > 0 && (
            <SelectDropdown
              size="sm"
              ariaLabel={t.rooms.inspectorAddPeer}
              placeholder={`+ ${t.rooms.inspectorAddPeer}`}
              value=""
              disabled={roomActionBusy}
              onChange={(peerId) => onMemberChange(peerId, "add")}
              options={availablePeers.map((peer) => ({
                value: peer.id,
                label: peer.display_name || peer.id,
              }))}
            />
          )}
        </section>

        {/* Cloud Opt-In Card */}
        {showCloudOptInSection && (
          <section className="rooms-bento-card is-warning-tint">
            <div className="rooms-bento-label">
              <Cloud size={12} aria-hidden="true" />
              <span>{t.rooms.cloudOptInTitle}</span>
            </div>
            <div className="rooms-cloud-warning">
              <AlertTriangle size={12} className="rooms-cloud-warning-icon" aria-hidden="true" />
              <span>{t.rooms.cloudOptInWarning}</span>
            </div>

            <div className="rooms-cloud-list">
              {cloudPullPeers.map((peer) => {
                const checked = currentCloudOptIn.includes(peer.id);
                const switchId = `room-cloud-optin-${currentRoom.id}-${peer.id}`;
                return (
                  <div key={peer.id} className="rooms-cloud-row">
                    <label htmlFor={switchId} className="rooms-cloud-peer">
                      <PeerAvatar peerId={peer.id} harnessKind="cloud" size={20} />
                      <span className="rooms-cloud-peer-text">
                        <strong>{peer.display_name || peer.id}</strong>
                        <span className="mono">@{peer.id}</span>
                      </span>
                    </label>
                    <UiSwitch
                      id={switchId}
                      checked={checked}
                      disabled={roomActionBusy}
                      onCheckedChange={(next) => onToggleCloudOptIn(peer.id, next)}
                      ariaLabel={fmt(t.rooms.cloudOptInToggleAria, { peer: peer.id })}
                    />
                  </div>
                );
              })}

              {orphanCloudOptInIds.map((peerId) => {
                const switchId = `room-cloud-optin-${currentRoom.id}-${peerId}`;
                return (
                  <div key={peerId} className="rooms-cloud-row">
                    <label htmlFor={switchId} className="rooms-cloud-peer mono">
                      <strong>@{peerId}</strong>
                    </label>
                    <UiSwitch
                      id={switchId}
                      checked
                      disabled={roomActionBusy}
                      onCheckedChange={(next) => onToggleCloudOptIn(peerId, next)}
                      ariaLabel={fmt(t.rooms.cloudOptInToggleAria, { peer: peerId })}
                    />
                  </div>
                );
              })}
            </div>
          </section>
        )}

        {/* Danger Zone */}
        <section className="rooms-bento-card">
          <div className="rooms-bento-label">{t.rooms.inspectorDangerZone}</div>
          <div className="rooms-danger-actions">
            <button
              type="button"
              className="btn btn-sm"
              disabled={roomActionBusy}
              onClick={() => onToggleArchive(currentRoom)}
            >
              {currentRoom.archived ? <ArchiveRestore size={12} /> : <Archive size={12} />}
              <span>{currentRoom.archived ? t.rooms.unarchiveRoom : t.rooms.archiveRoom}</span>
            </button>
            <button
              type="button"
              className="btn btn-danger btn-sm"
              disabled={roomActionBusy}
              onClick={() => onRequestDelete(currentRoom)}
            >
              <Trash2 size={12} />
              <span>{t.rooms.deleteRoom}</span>
            </button>
          </div>
        </section>
      </div>
    </aside>
  );
};
