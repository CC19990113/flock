import React from "react";
import { ExternalLink } from "lucide-react";
import { resolvePeerHarnessKind } from "../../harnesses";
import { usePreferences } from "../../PreferencesContext";
import { MarkdownLite } from "../memory/MarkdownLite";
import { PeerAvatar } from "../PeerAvatar";
import { WorkRecordPanel } from "../WorkRecordPanel";
import type { LiveStreamState, PeerStatusSummary } from "../../types";
import { resolvePeerAvatarUrl } from "./utils";

export interface RoomStreamingCardProps {
  roomId: string;
  stream: LiveStreamState;
  peers: PeerStatusSummary[];
  peerAvatars?: Record<string, string>;
  onCopySession: (sessionId: string) => void;
  onOpenInApp: (peerId: string, sessionId?: string | null) => void;
}

export const RoomStreamingCard: React.FC<RoomStreamingCardProps> = ({
  roomId,
  stream,
  peers,
  peerAvatars,
  onCopySession,
  onOpenInApp,
}) => {
  const { t } = usePreferences();
  const streamPeer = peers.find((p) => p.id === stream.peer_id);
  const streamKind = resolvePeerHarnessKind(stream.peer_id, peers);
  const streamCliOnly = streamPeer?.permissions.dispatch_preference === "cli_only";

  return (
    <article className="msg-card streaming rooms-msg-card is-streaming">
      <div className="msg-card-row rooms-msg-row">
        <div className="rooms-msg-avatar-col">
          <PeerAvatar
            peerId={stream.peer_id}
            harnessKind={streamKind}
            avatarUrl={resolvePeerAvatarUrl(stream.peer_id, peerAvatars, streamKind)}
            size={32}
          />
        </div>
        <div className="msg-card-main rooms-msg-main">
          <div className="msg-head rooms-msg-head">
            <div className="msg-sender rooms-msg-sender">
              <span className="rooms-sender-name">@{stream.peer_id}</span>
              <button
                type="button"
                className="pill accent mono msg-session-copy-pill"
                title={t.sessiongraph.copySessionTooltip}
                onClick={() => onCopySession(stream.session_id)}
              >
                {stream.session_id.slice(0, 12)}
              </button>
              <span className="rooms-streaming-pill">
                <span className="rooms-streaming-dot" aria-hidden="true" />
                <span>{t.rooms.streaming}</span>
              </span>
            </div>
            <div className="msg-head-right rooms-msg-head-right">
              <button
                type="button"
                className="msg-open-btn rooms-msg-action-btn"
                title={
                  streamCliOnly
                    ? t.rooms.openInTerminalTitle
                    : t.rooms.openGuiAppTitle
                }
                onClick={() => onOpenInApp(stream.peer_id, stream.session_id)}
              >
                <ExternalLink size={11} />
                <span>{t.rooms.openInApp}</span>
              </button>
            </div>
          </div>

          {stream.steps.length > 0 && (
            <WorkRecordPanel
              roomId={roomId}
              streaming={true}
              steps={stream.steps}
            />
          )}

          {stream.text.length > 0 && (
            <div className="msg-body rooms-msg-body rooms-stream-body">
              <MarkdownLite
                text={stream.text}
                className="rooms-markdown"
                copyLabel={t.rooms.copyMessage}
                copiedLabel={t.rooms.copiedMessageToast}
              />
            </div>
          )}
        </div>
      </div>
    </article>
  );
};
