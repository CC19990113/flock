import { getHarnessLabel, getHarnessMeta, toHarnessTarget } from "../../harnesses";
import { fmt, type Messages } from "../../i18n";
import type { DispatchPreference, HarnessDetection, PeerProfile, PeerStatusSummary } from "../../types";
import type { MutationRequest } from "../assets/mutation/view";
import type { harnessMessages } from "./messages";

export type IntegrationChange = {
  action: "applyHarness" | "rollbackHarness";
  /** Omitted for a batch. Never send the aggregate "all" target. */
  id?: string;
  onlyNew?: boolean;
};
export type PeerChange =
  | { action: "skip"; id: string; enabled: boolean }
  | { action: "dispatch"; id: string; mode: DispatchPreference };
export type Change = IntegrationChange | PeerChange;

export function writableTarget(h: HarnessDetection) {
  const target = toHarnessTarget(h.id);
  // Display helpers also accept substrings and map unknown IDs to "all".
  // Only the exact IDs returned by installer detection are write targets.
  return !h.phase2 && target !== "all" && target === h.id ? target : null;
}

export function localPeer(h: HarnessDetection, peers: readonly PeerStatusSummary[] = []) {
  const target = writableTarget(h);
  if (!target) return;
  const candidates = peers.filter(peer =>
    peer.harness_kind === target && peer.endpoint.kind === "local" && peer.permissions
  );
  const defaultId = getHarnessMeta(target).defaultPeerId;
  return candidates.find(peer => peer.id === defaultId) ??
    (candidates.length === 1 ? candidates[0] : undefined);
}

// Keep the existing opt-in list. Kimi's prompt and auto flags are mutually exclusive.
const autoApprovalTargets = new Set([
  "antigravity", "chatgpt", "claude", "grok", "codebuddy_cn", "zcode", "qoder",
]);

export function supportsSkip(h: HarnessDetection) {
  return !!writableTarget(h) && autoApprovalTargets.has(h.id);
}

export function integrationRequests(change: IntegrationChange, list: readonly HarnessDetection[]) {
  const requests: MutationRequest<PeerProfile>[] = [];
  for (const h of list) {
    if (change.id !== undefined && h.id !== change.id) continue;
    if (change.onlyNew && h.applied) continue;
    const target = writableTarget(h);
    if (target && (change.action === "applyHarness" ? h.installed : h.applied)) {
      requests.push({ action: change.action, target });
    }
  }
  return requests;
}

/** Rebuild the proposed wire DTO from live inputs, including all unrelated
 * profile fields. A1 compares it with the frozen review before dispatch. */
export function reviewRequests(
  change: Change,
  list: readonly HarnessDetection[],
  peers: readonly PeerStatusSummary[] | undefined,
  t: Messages,
  m: typeof harnessMessages.en,
): MutationRequest<PeerProfile>[] {
  if (change.action !== "skip" && change.action !== "dispatch") {
    return integrationRequests(change, list);
  }
  const h = list.find(item => item.id === change.id);
  if (!h) return [];
  const peer = localPeer(h, peers);
  if (!peer) return [];
  const { id, display_name, aliases, harness_kind, capabilities, description, endpoint, permissions } = peer;
  const params: PeerProfile = {
    id, display_name, aliases, harness_kind, capabilities, description, endpoint,
    permissions: { ...permissions },
  };
  const name = getHarnessLabel(t, h.id);
  let operation: string;
  let impact: string;
  if (change.action === "skip") {
    if (!supportsSkip(h) || Boolean(permissions.skip_permissions) === change.enabled) return [];
    params.permissions.skip_permissions = change.enabled;
    operation = change.enabled ? "enableSkipPermissions" : m.restore;
    impact = change.enabled
      ? fmt(t.roster.skipPermissionsDesc, { flags: t.roster.skipPermissionsFlags[harness_kind] ?? "" })
      : fmt(m.restoreImpact, { name });
  } else {
    if (!h.supports_gui || !h.supports_cli ||
        (permissions.dispatch_preference ?? "app_first") === change.mode) return [];
    params.permissions.dispatch_preference = change.mode;
    operation = t.harnesses.dispatchModeLabel;
    impact = fmt(m.dispatchImpact, {
      name, from: t.harnesses.dispatchModes[permissions.dispatch_preference ?? "app_first"],
      mode: t.harnesses.dispatchModes[change.mode],
    });
  }
  return [{ action: "confirm", operation, target: `${name} · ${id}`, impact, params }];
}
