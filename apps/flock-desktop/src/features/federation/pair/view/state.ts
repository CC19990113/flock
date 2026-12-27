import type {
  FederationConfigView, FederationInviteSummary, FederationStatusResponse, PairRequestsResponse,
  PeerStatusSummary, UpdateFederationConfigRequest,
} from "../../../../types";

export type Section = "computers" | "cloud" | "workspace" | "advanced";

export function resolveSection(section?: string, hubId?: string): Section {
  if (hubId) return "computers";
  if (section === "storage") return "workspace";
  return section === "cloud" || section === "workspace" || section === "advanced" ? section : "computers";
}

export function linkedMembers(peers: readonly PeerStatusSummary[], hubId: string) {
  return peers.filter(peer => peer.endpoint.kind === "remote" && peer.endpoint.remote_hub_id === hubId);
}

const validText = (value: unknown) => typeof value === "string" && !!value.trim();
const strings = (values: unknown) => Array.isArray(values) && values.every(v => typeof v === "string");

export function checkPairs(data: PairRequestsResponse, message: string) {
  if (!Array.isArray(data?.incoming) || !Array.isArray(data.outgoing) ||
      !data.incoming.every(p => validText(p?.from_node_id) && typeof p.from_name === "string" &&
        typeof p.from_url === "string" && typeof p.from_ip === "string" && typeof p.from_os === "string") ||
      !data.outgoing.every(p => validText(p?.target_node_id) && typeof p.target_name === "string" &&
        typeof p.target_url === "string" && typeof p.target_os === "string" &&
        (p.error == null || typeof p.error === "string")) ||
      ![...data.incoming, ...data.outgoing].every(p => validText(p.request_id) &&
        validText(p.verification_code) && Number.isFinite(p.created_at) &&
        Number.isFinite(p.expires_at) && ["pending", "approved", "expired", "rejected"].includes(p.status))) {
    throw new Error(message);
  }
  return data;
}

export function checkInvites(data: FederationInviteSummary[], message: string) {
  if (!Array.isArray(data) || !data.every(i => validText(i?.invite_id) &&
      Number.isFinite(i.expires_at) && typeof i.label === "string")) throw new Error(message);
  return data;
}

export function checkStatus(status: FederationStatusResponse, message: string) {
  const cfg = status?.config;
  if (!validText(cfg?.node_id) || !strings(cfg.allowed_hosts) || !strings(status.lan_urls) ||
      typeof cfg.display_name !== "string" || typeof cfg.enabled !== "boolean" ||
      typeof status.bind_addr !== "string" ||
      !Array.isArray(cfg.inbound_tokens) || !cfg.inbound_tokens.every(t => validText(t?.id) && strings(t.scopes)) ||
      !Array.isArray(status.hubs) || !status.hubs.every(h => validText(h?.id) && strings(h.fallback_urls) &&
        typeof h.url === "string" && typeof h.display_name === "string" && typeof h.peer_prefix === "string" &&
        Array.isArray(h.remote_peers) && h.remote_peers.every(p => validText(p?.id))) ||
      !Array.isArray(status.discovered_lan_nodes) ||
      !status.discovered_lan_nodes.every(n => validText(n?.node_id) && validText(n.url))) throw new Error(message);
  checkPairs({ incoming: status.pending_pair_requests, outgoing: [] }, message);
  return status;
}

export function networkFields(c: FederationConfigView) {
  return {
    display_name: c.display_name, enabled: c.enabled, listen_mode: c.listen_mode,
    discoverable: c.discoverable, allow_lan_pairing: c.allow_lan_pairing,
    external_url: c.external_url ?? "", allowed_hosts: c.allowed_hosts.join(", "),
    allow_any_tunnel_host: c.allow_any_tunnel_host, allow_remote_verify_cmd: c.allow_remote_verify_cmd,
    iroh_enabled: c.iroh_enabled ?? true, iroh_relay_mode: c.iroh_relay_mode ?? "default",
    iroh_custom_relay_url: c.iroh_custom_relay_url ?? "",
  };
}
export type NetworkDraft = Partial<ReturnType<typeof networkFields>>;

// Never write projection settings, secrets, or untouched fields from a stale snapshot.
export function networkPatch(changes: NetworkDraft): UpdateFederationConfigRequest {
  const { allowed_hosts, display_name, external_url, iroh_custom_relay_url, ...other } = changes;
  const patch: UpdateFederationConfigRequest = { ...other };
  if (display_name !== undefined) patch.display_name = display_name.trim();
  if (allowed_hosts !== undefined) patch.allowed_hosts = allowed_hosts.split(",").map(s => s.trim()).filter(Boolean);
  if (external_url !== undefined) patch.external_url = external_url.trim() || null;
  if (iroh_custom_relay_url !== undefined) patch.iroh_custom_relay_url = iroh_custom_relay_url.trim() || null;
  return patch;
}
