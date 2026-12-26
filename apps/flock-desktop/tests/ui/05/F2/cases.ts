import type {
  FederationPairRequest,
  OutboundPairTracker,
  PairRequestsResponse,
  RemoteHubSummary,
} from "../../../../src/types";

export const nowMs = 1_800_000_000_000;

export const incoming: FederationPairRequest = {
  request_id: "shared",
  from_node_id: "node-a",
  from_name: "Studio",
  from_os: "macOS",
  from_ip: "192.0.2.1",
  from_url: "https://studio.example",
  verification_code: "000123",
  status: "pending",
  created_at: nowMs - 500,
  expires_at: nowMs + 500,
};

export const outgoing: OutboundPairTracker = {
  request_id: "shared",
  target_node_id: "node-b",
  target_name: "Studio",
  target_os: "Windows",
  target_url: "https://studio.example",
  verification_code: "000456",
  status: "pending",
  created_at: nowMs - 100,
  expires_at: nowMs + 100,
};

export const hub: RemoteHubSummary = {
  id: "hub-a",
  remote_node_id: "node-a",
  display_name: "Studio",
  url: "https://studio.example",
  fallback_urls: [],
  has_token: false,
  token_preview: "",
  peer_prefix: "studio",
  mode: "paired",
  enabled: true,
  auto_sync_peers: true,
  online: true,
  remote_peers: [],
  created_at: nowMs - 900,
  updated_at: nowMs - 100,
};

export const both: PairRequestsResponse = { incoming: [incoming], outgoing: [outgoing] };
export const federation = {
  pending_pair_requests: [incoming],
  hubs: [hub, { ...hub, id: "hub-b", remote_node_id: "node-b" }],
};

export const longQueue = {
  requests: {
    incoming: Array.from({ length: 8 }, (_, i) => ({ ...incoming, request_id: String(i) })),
    outgoing: Array.from({ length: 8 }, (_, i) => ({ ...outgoing, request_id: String(i) })),
  },
  expectedKeys: [
    "incoming:0", "incoming:1", "incoming:2", "incoming:3",
    "incoming:4", "incoming:5", "incoming:6", "incoming:7",
    "outgoing:0", "outgoing:1", "outgoing:2", "outgoing:3",
    "outgoing:4", "outgoing:5", "outgoing:6", "outgoing:7",
  ],
};

export const snapshots = [
  { status: "pending", at: nowMs + 99, expected: "pending" },
  { status: "pending", at: nowMs + 100, expected: "expired" },
  { status: "pending", at: nowMs + 101, expected: "expired" },
  { status: "expired", at: nowMs, expected: "expired" },
  { status: "approved", at: nowMs + 101, expected: "approved" },
  { status: "rejected", at: nowMs + 101, expected: "rejected" },
] as const;
