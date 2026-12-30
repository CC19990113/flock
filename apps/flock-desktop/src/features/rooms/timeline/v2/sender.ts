import { getHarnessMeta, resolvePeerHarnessKind } from "@/harnesses";
import type { HarnessKind, PeerStatusSummary } from "@/types";
import type { TimelineV2Labels } from "./labels";

export type SenderKind = "human" | "peer" | "system" | "unknown";

export interface ResolvedSender {
  kind: SenderKind;
  rawId: string;
  label: string;
  isHuman: boolean;
  isSystem: boolean;
  isUnknown: boolean;
  peer?: PeerStatusSummary;
  harnessKind: HarnessKind | null;
  isRemote: boolean;
  cliOnly: boolean;
}

const SYSTEM_SENDERS = new Set([
  "system",
  "flock",
  "goal",
  "flock-goal",
  "goal-system",
  "daemon",
  "hub",
  "scheduler",
]);

/**
 * Strict sender resolution.
 * Empty, missing, whitespace-only, unknown, or system (`flock-goal` /
 * `goal-system` / `system` / etc.) values MUST NEVER be classified as `human`.
 */
export function resolveStrictSender(
  fromPeer: string | null | undefined,
  peers: readonly PeerStatusSummary[],
  labels: Pick<TimelineV2Labels, "unknownSender" | "systemSender">,
  humanLabel: string,
): ResolvedSender {
  const raw = typeof fromPeer === "string" ? fromPeer.trim() : "";
  if (!raw) {
    return {
      kind: "unknown",
      rawId: "",
      label: labels.unknownSender,
      isHuman: false,
      isSystem: false,
      isUnknown: true,
      harnessKind: null,
      isRemote: false,
      cliOnly: false,
    };
  }

  const lower = raw.toLowerCase();
  if (lower === "human") {
    return {
      kind: "human",
      rawId: raw,
      label: humanLabel,
      isHuman: true,
      isSystem: false,
      isUnknown: false,
      harnessKind: null,
      isRemote: false,
      cliOnly: false,
    };
  }

  if (SYSTEM_SENDERS.has(lower)) {
    return {
      kind: "system",
      rawId: raw,
      label: lower === "system" ? labels.systemSender : raw,
      isHuman: false,
      isSystem: true,
      isUnknown: false,
      harnessKind: null,
      isRemote: false,
      cliOnly: false,
    };
  }

  const peerList = peers as PeerStatusSummary[];
  const peer = peerList.find((p) => p.id === raw);
  const harnessKind = resolvePeerHarnessKind(raw, peerList);
  return {
    kind: "peer",
    rawId: raw,
    label: `@${raw}`,
    isHuman: false,
    isSystem: false,
    isUnknown: false,
    peer,
    harnessKind,
    isRemote: peer?.endpoint.kind === "remote",
    cliOnly: peer?.permissions.dispatch_preference === "cli_only",
  };
}

export function resolveAvatarUrl(
  peerId: string,
  peerAvatars: Record<string, string> | undefined,
  harnessKind: HarnessKind | null,
): string | undefined {
  if (!peerAvatars || !peerId) return undefined;
  if (peerAvatars[peerId]) return peerAvatars[peerId];
  if (harnessKind) {
    const defaultId = getHarnessMeta(harnessKind).defaultPeerId;
    if (peerAvatars[defaultId]) return peerAvatars[defaultId];
  }
  return undefined;
}
