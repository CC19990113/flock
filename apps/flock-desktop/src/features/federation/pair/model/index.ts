import type {
  FederationPairRequest,
  FederationStatusResponse,
  OutboundPairTracker,
  PairRequestsResponse,
  PairRequestStatus,
} from "../../../../types";

type PairEntry =
  | { direction: "incoming"; request: FederationPairRequest }
  | { direction: "outgoing"; request: OutboundPairTracker };

export interface PairQueueItem {
  readonly key: string;
  readonly direction: "incoming" | "outgoing";
  readonly requestId: string;
  readonly nodeId: string;
  readonly hubId: string | null;
  readonly name: string;
  readonly os: string;
  readonly url: string;
  readonly ip: string | null;
  readonly verificationCode: string;
  readonly createdAt: number;
  readonly expiresAt: number;
  readonly status: PairRequestStatus;
  readonly error: string | null;
  readonly needsDecision: boolean;
}

function priority(row: PairQueueItem): number {
  if (row.needsDecision) return 0;
  return row.status === "pending" ? 1 : 2;
}

/** Derive a single queue from same-scope snapshots. All timestamps are Unix milliseconds. */
export function selectPairQueue(
  requests: PairRequestsResponse,
  federation: Pick<FederationStatusResponse, "pending_pair_requests" | "hubs">,
  nowMs: number,
): readonly PairQueueItem[] {
  const hubByNode = new Map<string, string | null>();
  for (const { id, remote_node_id: node } of federation.hubs) {
    if (!node) continue;
    const previous = hubByNode.get(node);
    hubByNode.set(node, previous === undefined || previous === id ? id : null);
  }

  const rows = new Map<string, PairQueueItem>();
  function add({ direction, request }: PairEntry) {
    const key = `${direction}:${request.request_id}`;
    const previous = rows.get(key);
    if (previous && (previous.status !== "pending" || request.status === "pending")) return;

    const remote = direction === "incoming"
      ? {
          nodeId: request.from_node_id,
          name: request.from_name,
          os: request.from_os,
          url: request.from_url,
          ip: request.from_ip,
          error: null,
        }
      : {
          nodeId: request.target_node_id,
          name: request.target_name,
          os: request.target_os,
          url: request.target_url,
          ip: null,
          error: request.error ?? null,
        };
    const status = request.status === "pending" && request.expires_at <= nowMs
      ? "expired"
      : request.status;
    rows.set(key, {
      key,
      direction,
      requestId: request.request_id,
      ...remote,
      hubId: hubByNode.get(remote.nodeId) ?? null,
      verificationCode: request.verification_code,
      createdAt: request.created_at,
      expiresAt: request.expires_at,
      status,
      needsDecision: direction === "incoming" && status === "pending" && request.expires_at > nowMs,
    });
  }

  // Incoming history is bounded. Supplement it without reviving completed requests.
  for (const request of requests.incoming) add({ direction: "incoming", request });
  for (const request of federation.pending_pair_requests) add({ direction: "incoming", request });
  for (const request of requests.outgoing) add({ direction: "outgoing", request });

  return [...rows.values()].sort((a, b) =>
    priority(a) - priority(b) ||
    b.createdAt - a.createdAt ||
    (a.key < b.key ? -1 : a.key > b.key ? 1 : 0)
  );
}
