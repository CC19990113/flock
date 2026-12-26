import { cloudTokenRequest, type cloudTarget } from "../../../../cloudKits";
import type {
  CreateFederationTokenRequest, CreateFederationTokenResponse, FederationStatusResponse,
  PeerProfile, PeerStatusSummary, UpdateFederationConfigRequest,
} from "../../../../types";
import { reduceProvision, validateProviderUrl, type ProvisionEvent, type ProvisionState } from "../model";

type Target = ReturnType<typeof cloudTarget>;

export function addressPlan(status: FederationStatusResponse, target: Target, draft: string | null) {
  const { provider, nodeId } = target;
  const configured = status.config.external_url?.trim() ?? "";
  const input = draft ?? configured;
  const validate = (raw: string) => validateProviderUrl(provider, raw, nodeId);
  const current = validate(configured);
  const address = input === configured ? current : validate(input);
  const clear = !input.trim() && !!configured;
  const changed = address.ok && address.baseUrl !== null &&
    (!current.ok || address.baseUrl !== current.baseUrl);
  let patch: UpdateFederationConfigRequest | null = null;
  if (provider === "generic" || provider === "gptbots-tool") {
    if (clear) patch = { external_url: null };
    if (address.ok && address.host !== null && (changed || !status.config.enabled ||
        !status.config.allowed_hosts.includes(address.host))) {
      patch = {
        enabled: true,
        external_url: address.baseUrl,
        allowed_hosts: [...new Set([...status.config.allowed_hosts, address.host])],
      };
    }
  }

  // A configured but invalid address must not silently fall back to a different
  // host. Only generic kits can use the Hub's actual HTTP listener without saving.
  let savedUrl = configured;
  if (!configured && provider === "generic") {
    const bind = status.bind_addr;
    const candidates = [...status.lan_urls];
    if (bind && !/^(0\.0\.0\.0|\[::\]):|:0$/.test(bind)) candidates.push("http://" + bind);
    savedUrl = candidates.find(url => validate(url).ok) ?? "";
  }
  const saved = savedUrl === configured ? current : validate(savedUrl);
  const draftUrl = !input.trim() && !configured ? undefined : input;
  const ready = saved.ok && (draftUrl === undefined || (address.ok && address.baseUrl === saved.baseUrl));
  return { input, address, patch, savedUrl, draftUrl, saved, ready };
}

export function isCloudPeer(peer: PeerStatusSummary) {
  return peer.endpoint.kind === "cloud_pull" || peer.harness_kind === "cloud";
}

type Registration =
  | { kind: "conflict" | "existing" | "unavailable" }
  | { kind: "save"; mode: "create" | "normalize"; profile: PeerProfile };

export function registrationFor(target: Target, peers: readonly PeerStatusSummary[] | undefined): Registration {
  if (!peers) return { kind: "unavailable" };
  const { nodeId, displayName, provider } = target;
  const existing = peers.find(peer => peer.id === nodeId);
  const endpoint = { kind: "cloud_pull", node_id: nodeId } as const;
  if (existing) {
    if (!isCloudPeer(existing)) return { kind: "conflict" };
    if (existing.endpoint.kind === "cloud_pull" &&
        existing.endpoint.node_id?.trim() === nodeId && !existing.endpoint.token_id) {
      return { kind: "existing" };
    }
    // Keep the latest permissions and metadata. Never post status-only fields
    // or copy a previous endpoint's credential binding into the new profile.
    const { id, display_name, aliases, harness_kind, capabilities, description, permissions } = existing;
    return { kind: "save", mode: "normalize", profile: {
      id, display_name, aliases, harness_kind, capabilities, description, permissions, endpoint,
    } };
  }
  return { kind: "save", mode: "create", profile: {
    id: nodeId, display_name: displayName, aliases: [], harness_kind: "cloud",
    capabilities: ["chat"], description: "Cloud AI (" + provider + ")", endpoint,
    permissions: {
      can_be_called: provider !== "gptbots-tool", can_initiate: true, allow_new_session: true,
      allow_reuse_session: true, allowed_callers: null, max_autonomous_hops: 8, debounce_ms: 0,
    },
  } };
}

export function registrationIntent(plan: Registration) {
  return plan.kind === "save" ? plan.mode : plan.kind;
}

interface ProvisionActions {
  issue: (request: CreateFederationTokenRequest) => Promise<CreateFederationTokenResponse>;
  deliver: (id: string, token: string) => void;
  register: (target: Target) => Promise<void>;
  publish: (state: ProvisionState) => void;
}

// Invoked by a user action, never by a render/effect. Refresh is deliberately
// outside this sequence: a failed read cannot roll back an acknowledged write.
export async function runProvision(
  previous: ProvisionState,
  event: ProvisionEvent,
  actions: ProvisionActions,
) {
  let state = reduceProvision(previous, event);
  if (state === previous || (state.phase !== "issuing" && state.phase !== "registering")) return;
  actions.publish(state);
  function advance(type: "issued" | "issueFailed" | "registered" | "registrationFailed") {
    state = reduceProvision(state, { type, scopeId: state.scopeId, requestId: state.requestId });
    actions.publish(state);
  }

  if (state.phase === "issuing") {
    let result: CreateFederationTokenResponse;
    try {
      result = await actions.issue(cloudTokenRequest(state.target));
      if (!result?.token?.trim() || !result.summary?.id ||
          result.summary.remote_node_id !== state.target.nodeId) {
        advance("issueFailed");
        return;
      }
    } catch {
      advance("issueFailed");
      return;
    }
    advance("issued");
    actions.deliver(result.summary.id, result.token);
  }
  try {
    await actions.register(state.target);
    advance("registered");
  } catch {
    advance("registrationFailed");
  }
}
