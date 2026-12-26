import { ASSET_PEERS, type AdoptMcpRequest, type DiscoveredMcpGroup } from "../../../types";
import { inferPeersFromHarnesses } from "../../assets/catalog/view";
import type { MutationGuard, MutationRequest } from "../../assets/mutation/view";

export type Adoption = Omit<AdoptMcpRequest, "dry_run">;

// The desktop DTO identifies sources and targets by harness only. A choice
// between two paths with the same harness cannot be conveyed to the Hub.
export function adoptionOptions(group: DiscoveredMcpGroup) {
  const { instances } = group;
  const unique = instances.filter(item => !item.locked && item.harness.trim() &&
    instances.filter(other => other.harness === item.harness).length === 1);
  return {
    sources: unique.map(item => item.harness),
    targets: unique.filter(item => item.takeover_supported).map(item => item.harness),
    hasTargets: instances.some(item => item.takeover_supported),
  };
}

export function initialAdoption(group: DiscoveredMcpGroup): Adoption {
  const { sources, targets } = adoptionOptions(group);
  const peers = inferPeersFromHarnesses(group.instances.map(item => item.harness));
  return {
    server_id: group.id, source_harness: targets[0] ?? sources[0] ?? "",
    enabled_peers: peers.length ? peers : [...ASSET_PEERS],
    take_over_harnesses: targets,
  };
}

export function adoptionRequest(
  group: DiscoveredMcpGroup, draft: Adoption,
): Extract<MutationRequest, { action: "adoptMcp" }> | null {
  const { sources, targets, hasTargets } = adoptionOptions(group);
  // Empty arrays trigger server-side inference. Never let deselecting the
  // final target silently opt the user back into every writable target.
  if (group.locked || group.id !== draft.server_id || !sources.includes(draft.source_harness) ||
    !draft.enabled_peers.length || (hasTargets && !draft.take_over_harnesses.length) ||
    draft.take_over_harnesses.some(id => !targets.includes(id))) return null;
  return { action: "adoptMcp", params: draft };
}

export function changeAdoption(
  guard: Pick<MutationGuard, "invalidate">, draft: Adoption, patch: Partial<Adoption>,
): Adoption | null {
  return guard.invalidate() ? { ...draft, ...patch } : null;
}
