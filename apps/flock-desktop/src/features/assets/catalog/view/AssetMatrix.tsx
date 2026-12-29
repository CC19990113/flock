import { Info } from "lucide-react";
import { getHarnessMeta, getHarnessShortLabel } from "../../../../harnesses";
import type { Messages } from "../../../../i18n";
import { ASSET_PEERS, type AssetMutationResult } from "../../../../types";
import { Badge, Button, CodeBlock, PeerAvatar, UiTooltip } from "../../../../components/ui";
import styles from "./catalog.module.css";

export function isExternalSourceHarness(raw?: string | null): boolean {
  const s = (raw ?? "").trim().toLowerCase();
  return s.startsWith("external:") || s.startsWith("custom:");
}

export function formatSourceHarnessLabel(
  t: Messages,
  raw?: string | null
): string {
  const s = (raw ?? "").trim();
  const normalized = s.toLowerCase().replace(/_/g, "-");
  if (s === "external:cursor") return "Cursor";
  if (s === "external:windsurf") return "Windsurf";
  if (s === "external:claude-desktop") return "Claude Desktop";
  if (s === "external:codebuddy") return "CodeBuddy CN";
  if (s === "external:codebuddy-cn") return "CodeBuddy CN";
  if (s === "external:zcode") return "ZCode";
  if (s === "external:qoder") return "Qoder";
  if (s === "external:kimi") return "Kimi Code";
  if (
    normalized === "external:pi" ||
    normalized === "external:pi-code" ||
    normalized === "external:pi-agent" ||
    normalized === "external:pi-coding-agent"
  ) {
    return "Pi";
  }
  if (s === "external:vscode") return "VS Code";
  if (s === "external:magpie") return "Magpie";
  if (s === "external:agents") return "~/.agents/skills";
  if (s === "external:xdg-agents") return "~/.config/agents/skills";
  if (s === "external:linked-lib") return t.externalSources.linkedLibLabel;
  if (s.startsWith("custom:")) return s.slice("custom:".length);
  if (isExternalSourceHarness(s) || getHarnessMeta(s).kind === "remote") return s;
  return getHarnessShortLabel(t, s) || s;
}

export function toAssetPeerId(raw?: string | null): string | null {
  // An external source may include a client's name but is never a distribution target.
  if (isExternalSourceHarness(raw)) return null;
  const meta = getHarnessMeta(raw);
  if (meta.kind === "remote" || meta.kind === "cloud") return null;
  return meta.defaultPeerId;
}

export function togglePeerInList(peers: string[], peerId: string): string[] {
  const norm = peerId.toLowerCase();
  if (peers.includes(norm)) {
    return peers.filter((p) => p !== norm);
  }
  const selected: string[] = ASSET_PEERS.filter((p) => p === norm || peers.includes(p));
  return [...selected, ...peers.filter(peer => !selected.includes(peer))];
}

export function inferPeersFromHarnesses(harnesses: string[]): string[] {
  const set = new Set<string>();
  for (const h of harnesses) {
    const peer = toAssetPeerId(h);
    if (peer) set.add(peer);
  }
  return ASSET_PEERS.filter((p) => set.has(p));
}

export interface PeerToggleMatrixProps {
  t: Messages;
  enabledPeers: string[];
  onToggle: (peerId: string) => void;
  disabled?: boolean;
  peerAvatars?: Record<string, string>;
  advisories?: Partial<Record<string, string>>;
  compact?: boolean;
}

export function PeerToggleMatrix({
  t, enabledPeers, onToggle, disabled = false, peerAvatars, advisories, compact = false,
}: PeerToggleMatrixProps) {
  return (
    <div className={styles.matrix} data-compact={compact}>
      {ASSET_PEERS.map(peerId => {
        const meta = getHarnessMeta(peerId);
        const label = getHarnessShortLabel(t, peerId);
        const advisory = advisories?.[peerId];
        const active = enabledPeers.includes(peerId);
        const button = (
          <Button
            key={peerId}
            disabled={disabled}
            aria-pressed={active}
            aria-label={advisory ? `${label} · ${advisory}` : label}
            variant={active ? "primary" : "default"}
            onClick={() => onToggle(peerId)}
          >
            <span aria-hidden="true">
              <PeerAvatar
                peerId={peerId}
                harnessKind={meta.kind}
                avatarUrl={peerAvatars?.[peerId] ?? peerAvatars?.[meta.target]}
                size={16}
              />
            </span>
            {label}
            {advisory && <Info size={14} aria-hidden="true" />}
          </Button>
        );
        return advisory
          ? <UiTooltip key={peerId} content={advisory} side="top">{button}</UiTooltip>
          : button;
      })}
    </div>
  );
}

export interface AssetMutationPreviewBodyProps {
  result: AssetMutationResult;
  actionsHeading: string;
  emptyMessage: string;
  t: Messages;
}

export function AssetMutationPreviewBody({
  result, actionsHeading, emptyMessage, t,
}: AssetMutationPreviewBodyProps) {
  return (
    <div className={styles.stack}>
      <strong>{result.message}</strong>
      <h3 className={styles.heading}>{actionsHeading}</h3>
      {result.actions.length === 0 ? (
        <div className={styles.note}>{emptyMessage}</div>
      ) : (
        <ol className={styles.entries}>
          {result.actions.map((action, index) => (
            <li key={`${action.harness}-${action.path}-${index}`} className={styles.entry}>
              <div className={styles.line}>
                <Badge tone="info">{action.action}</Badge>
                <Badge>{formatSourceHarnessLabel(t, action.harness)}</Badge>
              </div>
              <code className={styles.path}>{action.path}</code>
              {action.summary && <div>{action.summary}</div>}
              {action.diff_preview && <CodeBlock code={action.diff_preview} language="diff" />}
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}
