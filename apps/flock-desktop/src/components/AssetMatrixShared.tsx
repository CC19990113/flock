import React from "react";
import { Check, Info } from "lucide-react";
import { getHarnessMeta, getHarnessShortLabel } from "../harnesses";
import type { Messages } from "../i18n";
import { ASSET_PEERS, type AssetMutationResult } from "../types";
import { PeerAvatar } from "./PeerAvatar";
import { UiTooltip } from "./ui/Tooltip";

export function toAssetPeerId(raw?: string | null): string | null {
  const meta = getHarnessMeta(raw);
  if (meta.kind === "remote") return null;
  return meta.defaultPeerId;
}

export function togglePeerInList(peers: string[], peerId: string): string[] {
  const norm = peerId.toLowerCase();
  if (peers.includes(norm)) {
    return peers.filter((p) => p !== norm);
  }
  return ASSET_PEERS.filter((p) => p === norm || peers.includes(p));
}

export function inferPeersFromHarnesses(harnesses: string[]): string[] {
  const set = new Set<string>();
  for (const h of harnesses) {
    const peer = toAssetPeerId(h);
    if (peer) set.add(peer);
  }
  return ASSET_PEERS.filter((p) => set.has(p));
}

interface PeerToggleMatrixProps {
  t: Messages;
  enabledPeers: string[];
  onToggle: (peerId: string) => void;
  disabled?: boolean;
  peerAvatars?: Record<string, string>;
  advisories?: Partial<Record<string, string>>;
  compact?: boolean;
}

/**
 * Renders the 6-harness independent toggle matrix with optional per-peer advisory indicators.
 */
export const PeerToggleMatrix: React.FC<PeerToggleMatrixProps> = ({
  t,
  enabledPeers,
  onToggle,
  disabled = false,
  peerAvatars,
  advisories,
  compact = false,
}) => {
  return (
    <div className={`asset-peer-matrix ${compact ? "compact" : ""}`}>
      {ASSET_PEERS.map((peerId) => {
        const active = enabledPeers.includes(peerId);
        const meta = getHarnessMeta(peerId);
        const label = getHarnessShortLabel(t, peerId);
        const advisory = advisories?.[peerId];
        const avatarUrl = peerAvatars?.[peerId] ?? peerAvatars?.[meta.target];

        const btn = (
          <button
            key={peerId}
            type="button"
            disabled={disabled}
            aria-pressed={active}
            className={`asset-peer-pill ${active ? "active" : ""} ${
              advisory ? "has-advisory" : ""
            }`}
            onClick={() => onToggle(peerId)}
          >
            <PeerAvatar
              peerId={peerId}
              harnessKind={meta.kind}
              avatarUrl={avatarUrl}
              size={15}
            />
            <span className="asset-peer-pill-label">{label}</span>
            {active && <Check size={11} className="asset-peer-pill-check" />}
            {advisory && (
              <span className="asset-peer-advisory-dot" aria-label={advisory}>
                <Info size={11} />
              </span>
            )}
          </button>
        );

        return advisory ? (
          <UiTooltip key={peerId} content={advisory} side="top">
            {btn}
          </UiTooltip>
        ) : (
          btn
        );
      })}
    </div>
  );
};

interface AssetMutationPreviewBodyProps {
  result: AssetMutationResult;
  actionsHeading: string;
  emptyMessage: string;
  t: Messages;
}

/**
 * Renders dry-run file actions and diff previews returned by MCP/Skill adopt & rollback endpoints.
 */
export const AssetMutationPreviewBody: React.FC<AssetMutationPreviewBodyProps> = ({
  result,
  actionsHeading,
  emptyMessage,
  t,
}) => {
  return (
    <>
      <div style={{ fontSize: "var(--text-base)", fontWeight: 500 }}>
        {result.message}
      </div>
      <div className="field-label">{actionsHeading}</div>
      {result.actions.length === 0 ? (
        <div
          className="path-well"
          style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)" }}
        >
          {emptyMessage}
        </div>
      ) : (
        <div className="asset-preview-list">
          {result.actions.map((act, idx) => (
            <div
              key={`${act.harness}-${act.path}-${idx}`}
              className="asset-preview-item"
            >
              <div className="asset-preview-head">
                <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                  <span className="pill accent">{act.action}</span>
                  <span className="pill slate">
                    {getHarnessShortLabel(t, act.harness) || act.harness}
                  </span>
                </div>
                <span className="mono" style={{ color: "var(--text-muted)" }}>
                  {act.path}
                </span>
              </div>
              {act.summary && (
                <div style={{ fontSize: "var(--text-sm)", color: "var(--text-secondary)" }}>
                  {act.summary}
                </div>
              )}
              {act.diff_preview && (
                <pre className="diff-box" style={{ margin: 0 }}>
                  {act.diff_preview}
                </pre>
              )}
            </div>
          ))}
        </div>
      )}
    </>
  );
};
