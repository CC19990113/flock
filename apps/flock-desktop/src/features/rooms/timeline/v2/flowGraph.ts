import type { DeliveryRecord, PeerStatusSummary } from "@/types";
import type { RoomItem } from "../../stream/view";
import type { TimelineV2Labels } from "./labels";
import { messageReceipts, requestStage, stopStatus, type StopStatus } from "./roomCoord";
import { resolveStrictSender, type ResolvedSender } from "./sender";
import { getTotalTokens, resolveMessageUsage, type MessageTokenUsage } from "./tokenUsage";

export const FLOW_NODE_WIDTH = 272;
export const FLOW_NODE_HEIGHT = 128;
const COL_GAP = 132;
const ROW_GAP = 48;
const PAD = 36;
const EDGE_MARGIN = 6;
const PORT_SPACING = 24;
const ROUTE_GAP = 20;

const ACTIVE_DELIVERY_STATUSES = new Set([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
  "remote_waiting",
]);

export type FlowNodeStatus = "running" | "failed" | "delivering" | "completed" | "sent" | "cancelled" | StopStatus
  | "pending_answer" | "pending_summary" | "partial_success" | "delivered" | "request_unconfirmed" | "received";
export type FlowNodeKind = "human" | "ai" | "system" | "stream" | "delivery";

export interface FlowNode {
  id: string;
  jumpKey: string;
  messageId?: string;
  messageIds: string[];
  stepIndex: number;
  sessionId: string | null;
  sessionIndex: number;
  peerSessionCount: number;
  turnCount: number;
  kind: FlowNodeKind;
  status: FlowNodeStatus;
  hasStreaming: boolean;
  sender: ResolvedSender;
  rawPeerId: string;
  hopCount: number;
  timestamp: number;
  snippet: string;
  tokenTotal: number;
  tokenEstimated: boolean;
  model?: string | null;
  parents: number[];
  children: number[];
  rank: number;
  x: number;
  y: number;
}

export interface FlowEdge {
  from: number;
  to: number;
  count: number;
  bidirectional: boolean;
  active: boolean;
  failed: boolean;
  inferred: boolean;
  path: string;
  labelX: number;
  labelY: number;
}

export interface RoomFlowGraph {
  nodes: FlowNode[];
  order: number[];
  edges: FlowEdge[];
  width: number;
  height: number;
  counts: Record<FlowNodeStatus, number>;
}

function normPeer(value: string | null | undefined): string {
  return (value ?? "").trim().toLowerCase();
}

export function cleanSnippet(text: string, maxLen = 64): string {
  const cleaned = text
    .replace(/```[\s\S]*?```/g, " [code] ")
    .replace(/`([^`]*)`/g, "$1")
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/^#{1,6}\s+/gm, "")
    .replace(/[*_~>]+/g, "")
    .replace(/\s+/g, " ")
    .trim();
  if (!cleaned) return "";
  return cleaned.length > maxLen ? `${cleaned.slice(0, maxLen - 1).trimEnd()}…` : cleaned;
}

function emptyCounts(): Record<FlowNodeStatus, number> {
  return { running: 0, failed: 0, delivering: 0, completed: 0, sent: 0, cancelled: 0,
    pending_answer: 0, pending_summary: 0, partial_success: 0, delivered: 0, request_unconfirmed: 0, received: 0,
    stopped: 0, unconfirmed: 0, already_failed: 0, already_received: 0 };
}

type Point = { x: number; y: number };
type DirectedEdge = Pick<FlowEdge, "from" | "to" | "count" | "active" | "failed" | "inferred">;

const edgeKey = (from: number, to: number) => `${from}->${to}`;
const position = ({ x, y }: Point) => `${x.toFixed(1)} ${y.toFixed(1)}`;

function roundedPath(points: Point[]): string {
  let path = `M${position(points[0])}`;
  for (let i = 1; i < points.length - 1; i++) {
    const [a, b, c] = [points[i - 1], points[i], points[i + 1]];
    const ab = Math.hypot(b.x - a.x, b.y - a.y);
    const bc = Math.hypot(c.x - b.x, c.y - b.y);
    const r = Math.min(12, ab / 2, bc / 2);
    if (!r) continue;
    const before = { x: b.x + ((a.x - b.x) / ab) * r, y: b.y + ((a.y - b.y) / ab) * r };
    const after = { x: b.x + ((c.x - b.x) / bc) * r, y: b.y + ((c.y - b.y) / bc) * r };
    path += ` L${position(before)} Q${position(b)} ${position(after)}`;
  }
  return `${path} L${position(points[points.length - 1])}`;
}

function routeRoomFlowEdges(
  nodes: readonly FlowNode[],
  edges: readonly DirectedEdge[],
  height: number,
): Pick<RoomFlowGraph, "edges" | "height"> {
  const ports = new Map<string, Array<{ index: number; start: boolean; targetY: number; forward: boolean }>>();
  const pairs = new Set(edges.map(({ from, to }) => edgeKey(from, to)));
  let topLanes = 0;
  let bottomLanes = 0;

  const routes = edges.map(({ from, to }, index) => {
    const a = nodes[from];
    const b = nodes[to];
    const diff = b.rank - a.rank;
    const vertical = diff === 0 && Math.abs(a.y - b.y) <= FLOW_NODE_HEIGHT + ROW_GAP;
    const startsRight = diff >= 0;
    const endsRight = diff <= 0;
    if (!vertical) {
      function addPort(node: number, right: boolean, start: boolean, targetY: number) {
        const key = `${node}:${right}`;
        const entries = ports.get(key) ?? [];
        entries.push({ index, start, targetY, forward: from < to });
        ports.set(key, entries);
      }
      addPort(from, startsRight, true, b.y);
      addPort(to, endsRight, false, a.y);
    }
    const y = (a.y + b.y + FLOW_NODE_HEIGHT) / 2;
    const above = y + topLanes * ROUTE_GAP <= height - y + bottomLanes * ROUTE_GAP;
    const lane = Math.abs(diff) > 1 ? (above ? ++topLanes : ++bottomLanes) : 0;
    return { diff, vertical, startsRight, endsRight, above, lane, startOffset: 0, endOffset: 0 };
  });

  // A matching tie-break keeps opposing links on separate curves.
  for (const entries of ports.values()) {
    entries.sort((a, b) => a.targetY - b.targetY || Number(b.forward) - Number(a.forward));
    const step = Math.min(PORT_SPACING, (FLOW_NODE_HEIGHT - 36) / Math.max(1, entries.length - 1));
    entries.forEach(({ index, start }, slot) => {
      const offset = (slot - (entries.length - 1) / 2) * step;
      if (start) routes[index].startOffset = offset;
      else routes[index].endOffset = offset;
    });
  }

  const topPad = topLanes * ROUTE_GAP;
  for (const node of nodes) node.y += topPad;

  return {
    height: height + (topLanes + bottomLanes) * ROUTE_GAP,
    edges: edges.map((edge, index) => {
      const { diff, vertical, startsRight, endsRight, above, lane, startOffset, endOffset } = routes[index];
      const a = nodes[edge.from];
      const b = nodes[edge.to];
      const bidirectional = pairs.has(edgeKey(edge.to, edge.from));
      let label: Point;
      let path: string;
      if (vertical) {
        const down = a.y < b.y;
        const x = a.x + FLOW_NODE_WIDTH / 2 + (bidirectional ? (down ? -18 : 18) : 0);
        const start = { x, y: a.y + (down ? FLOW_NODE_HEIGHT + EDGE_MARGIN : -EDGE_MARGIN) };
        const end = { x, y: b.y + (down ? -EDGE_MARGIN : FLOW_NODE_HEIGHT + EDGE_MARGIN) };
        label = { x, y: (start.y + end.y) / 2 };
        path = `M${position(start)} L${position(end)}`;
      } else {
        const start = {
          x: a.x + (startsRight ? FLOW_NODE_WIDTH + EDGE_MARGIN : -EDGE_MARGIN),
          y: a.y + FLOW_NODE_HEIGHT / 2 + startOffset,
        };
        const end = {
          x: b.x + (endsRight ? FLOW_NODE_WIDTH + EDGE_MARGIN : -EDGE_MARGIN),
          y: b.y + FLOW_NODE_HEIGHT / 2 + endOffset,
        };
        const midX = (start.x + end.x) / 2;
        if (Math.abs(diff) === 1) {
          // The entire curve stays in the gap between adjacent columns.
          path = `M${position(start)} C${midX} ${start.y} ${midX} ${end.y} ${position(end)}`;
          const t = bidirectional ? 0.64 : 0.5;
          const u = 1 - t;
          label = {
            x: u ** 3 * start.x + 3 * u * t * midX + t ** 3 * end.x,
            y: u ** 2 * (1 + 2 * t) * start.y + t ** 2 * (3 - 2 * t) * end.y,
          };
        } else if (diff === 0) {
          // Same-column skips pass beside the intervening cards.
          const x = start.x + (bidirectional && a.y > b.y ? 19 : 10);
          label = { x: x + 14, y: (start.y + end.y) / 2 };
          path = roundedPath([start, { x, y: start.y }, { x, y: end.y }, end]);
        } else {
          // Use an outside lane when the line needs to cross other columns.
          const y = above
            ? topPad + PAD / 2 - lane * ROUTE_GAP
            : topPad + height - PAD / 2 + lane * ROUTE_GAP;
          const x1 = start.x + (startsRight ? 38 : -38);
          const x2 = end.x + (endsRight ? 38 : -38);
          label = { x: midX, y };
          path = roundedPath([start, { x: x1, y: start.y }, { x: x1, y }, { x: x2, y }, { x: x2, y: end.y }, end]);
        }
      }
      return { ...edge, bidirectional, path, labelX: label.x, labelY: label.y };
    }),
  };
}

export function buildRoomFlowGraph(
  items: readonly RoomItem[],
  deliveries: readonly DeliveryRecord[],
  peers: readonly PeerStatusSummary[],
  labels: TimelineV2Labels,
  humanLabel: string,
): RoomFlowGraph {
  const counts = emptyCounts();
  if (items.length === 0) {
    return { nodes: [], order: [], edges: [], width: 0, height: 0, counts };
  }

  // Group deliveries by source message_id
  const deliveriesByMsg = new Map<string, DeliveryRecord[]>();
  for (const d of deliveries) {
    if (!d?.message_id) continue;
    const list = deliveriesByMsg.get(d.message_id);
    if (list) list.push(d);
    else deliveriesByMsg.set(d.message_id, [d]);
  }

  const nodes: FlowNode[] = [];
  const nodeDeliveryFlags: Array<{
    hasActive: boolean;
    lastFailed: boolean;
    lastItem: number;
    outcome?: FlowNodeStatus;
  }> = [];
  const nodesByPeer = new Map<string, number[]>();
  const nodesByPeerSession = new Map<string, number>();

  function resolveOrCreateNode(
    rawPeerId: string,
    sessionId: string | null | undefined,
    isExplicitNewSession: boolean,
    initialKind: FlowNodeKind,
  ): number {
    const peerNorm = normPeer(rawPeerId) || "__unknown__";
    const sid = sessionId?.trim() || null;
    const peerList = nodesByPeer.get(peerNorm) ?? [];

    if (sid) {
      const exactKey = `${peerNorm}::${sid}`;
      const existingExact = nodesByPeerSession.get(exactKey);
      if (existingExact !== undefined) return existingExact;

      if (!isExplicitNewSession && peerList.length > 0) {
        const latestIdx = peerList[peerList.length - 1];
        if (nodes[latestIdx].sessionId === null) {
          nodes[latestIdx].sessionId = sid;
          nodesByPeerSession.set(exactKey, latestIdx);
          return latestIdx;
        }
      }
    } else if (!isExplicitNewSession && peerList.length > 0) {
      return peerList[peerList.length - 1];
    }

    const sessionIndex = peerList.length + 1;
    const slot = sid ?? `s${sessionIndex}`;
    const sender = resolveStrictSender(rawPeerId, peers, labels, humanLabel);
    const kind: FlowNodeKind = sender.isHuman
      ? "human"
      : sender.isSystem || sender.isUnknown
        ? "system"
        : initialKind;
    const idx = nodes.length;
    const node: FlowNode = {
      id: `node:${peerNorm}:${slot}`,
      jumpKey: "",
      messageId: undefined,
      messageIds: [],
      stepIndex: idx + 1,
      sessionId: sid,
      sessionIndex,
      peerSessionCount: sessionIndex,
      turnCount: 0,
      kind,
      status: sender.isHuman ? "sent" : "completed",
      hasStreaming: false,
      sender,
      rawPeerId,
      hopCount: 0,
      timestamp: 0,
      snippet: "",
      tokenTotal: 0,
      tokenEstimated: false,
      model: null,
      parents: [],
      children: [],
      rank: 0,
      x: 0,
      y: 0,
    };
    nodes.push(node);
    nodeDeliveryFlags.push({ hasActive: false, lastFailed: false, lastItem: -1 });
    peerList.push(idx);
    nodesByPeer.set(peerNorm, peerList);
    if (sid) {
      nodesByPeerSession.set(`${peerNorm}::${sid}`, idx);
    }
    return idx;
  }

  // Track directed edges (fromNode -> toNode)
  const edgeMap = new Map<string, DirectedEdge>();
  // Track (sourceMsgId -> targetPeerNorm) edges already counted by reply items
  const countedReplyPairs = new Set<string>();

  function recordEdge(
    from: number,
    to: number,
    opts?: { countDelta?: number; active?: boolean; failed?: boolean; inferred?: boolean },
  ) {
    if (from < 0 || to < 0 || from === to) return;
    const key = `${from}->${to}`;
    const existing = edgeMap.get(key);
    const delta = opts?.countDelta ?? 1;
    const inferred = Boolean(opts?.inferred);
    if (existing) {
      if (existing.inferred === inferred) {
        existing.count += delta;
        existing.active ||= Boolean(opts?.active);
        existing.failed ||= Boolean(opts?.failed);
      } else if (!inferred) {
        existing.count = Math.max(1, delta);
        existing.active = Boolean(opts?.active);
        existing.failed = Boolean(opts?.failed);
        existing.inferred = false;
      }
    } else {
      edgeMap.set(key, {
        from,
        to,
        count: Math.max(1, delta),
        active: Boolean(opts?.active),
        failed: Boolean(opts?.failed),
        inferred,
      });
    }
  }

  // Step 1: Process chronological room items & collapse same-session nodes
  const itemToNode: number[] = [];
  const itemMsgId: Array<string | undefined> = [];
  const msgIdToItemIdx = new Map<string, number>();
  const latestItemByPeer = new Map<string, number>();
  const consumedDeliveryKeys = new Set<string>();

  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const message = item.kind === "message" ? item.message : undefined;
    const stream = item.kind === "stream" ? item.stream : undefined;
    const rawPeerId = (message ? message.from_peer : stream?.peer_id) ?? "";
    const peerNorm = normPeer(rawPeerId);
    const rawSession = stream?.session_id ?? message?.from_session ?? null;
    const rawTime = stream?.updated_at ?? message?.created_at;
    const timestamp = typeof rawTime === "number" && Number.isFinite(rawTime) ? rawTime : 0;

    const initialKind: FlowNodeKind = item.kind === "stream" ? "stream" : "ai";
    const nodeIdx = resolveOrCreateNode(rawPeerId, rawSession, false, initialKind);
    const node = nodes[nodeIdx];
    itemToNode[i] = nodeIdx;
    itemMsgId[i] = message?.id;
    if (message?.id) msgIdToItemIdx.set(message.id, i);

    // Merge metadata into this session node
    node.jumpKey = item.key;
    if (message?.id) {
      node.messageId = message.id;
      node.messageIds.push(message.id);
    }
    node.turnCount += 1;
    if (timestamp > 0 && timestamp >= node.timestamp) {
      node.timestamp = timestamp;
    }
    const rawText = stream?.text ?? message?.content ?? "";
    const cleaned = cleanSnippet(rawText);
    if (cleaned) {
      node.snippet = cleaned;
    }
    if (message?.hop_count) {
      node.hopCount = Math.max(node.hopCount, message.hop_count);
    }
    if (item.kind === "stream") {
      node.hasStreaming = true;
    } else if (node.kind === "delivery") {
      node.kind = node.sender.isHuman ? "human" : node.sender.isSystem ? "system" : "ai";
    }

    const messageWithUsage = message as
      | (typeof message & { token_usage?: MessageTokenUsage | null })
      | undefined;
    const hasExplicitUsage = Boolean(messageWithUsage?.token_usage);
    const isAiLike = node.kind === "ai" || node.kind === "stream" || item.kind === "stream";
    if (isAiLike || hasExplicitUsage) {
      const usage = resolveMessageUsage(messageWithUsage, stream?.text);
      if (usage) {
        node.tokenTotal += getTotalTokens(usage);
        if (usage.estimated) node.tokenEstimated = true;
      }
    }

    // Track per-message delivery health for this node
    if (message) {
      const msgDeliveries = messageReceipts(message, deliveriesByMsg.get(message.id));
      deliveriesByMsg.set(message.id, msgDeliveries);
      const flags = nodeDeliveryFlags[nodeIdx];
      flags.lastItem = i;
      const stage = requestStage(message);
      flags.lastFailed = stage === "unknown" && msgDeliveries.some(d => d.status === "failed");
      flags.hasActive = stage === "unknown" && msgDeliveries.some(d => ACTIVE_DELIVERY_STATUSES.has(d.status));
      flags.outcome = stage === "unconfirmed" ? "request_unconfirmed" : stage !== "unknown" ? stage
        : msgDeliveries.some(d => d.status === "cancelled") ? "cancelled" : undefined;
    }

    // Determine source parent item(s) for transition edge(s)
    const prevSelfItem = latestItemByPeer.get(peerNorm);
    const replyToId = message?.reply_to?.trim() || "";
    const explicitParentItem = replyToId ? msgIdToItemIdx.get(replyToId) : undefined;

    if (i > 0) {
      const parentItems: number[] = [];
      const addParent = (p: number) => {
        if (p >= 0 && p < i && !parentItems.includes(p)) parentItems.push(p);
      };

      if (explicitParentItem !== undefined) {
        addParent(explicitParentItem);
        // Include parallel sibling replies between prevSelfItem and i if converging
        if (prevSelfItem !== undefined && prevSelfItem < i) {
          for (let l = prevSelfItem + 1; l < i; l++) {
            if (l === explicitParentItem) continue;
            const sib = items[l];
            const sibPeer = sib.kind === "message" ? sib.message.from_peer : sib.stream.peer_id;
            if (normPeer(sibPeer) === peerNorm) continue;
            const lMsgId = itemMsgId[l];
            const deliveredToMe = Boolean(
              lMsgId &&
                (deliveriesByMsg.get(lMsgId) ?? []).some(
                  (d) => normPeer(d.target_peer) === peerNorm,
                ),
            );
            if (deliveredToMe) addParent(l);
          }
        }
      }

      if (parentItems.length === 0) {
        const start = prevSelfItem !== undefined ? prevSelfItem + 1 : 0;
        for (let p = start; p < i; p++) {
          const pMsgId = itemMsgId[p];
          if (!pMsgId) continue;
          const dKey = `${p}:${peerNorm}`;
          if (consumedDeliveryKeys.has(dKey)) continue;
          const targeted = (deliveriesByMsg.get(pMsgId) ?? []).some(
            (d) => normPeer(d.target_peer) === peerNorm,
          );
          if (targeted) addParent(p);
        }
      }

      const inferred = parentItems.length === 0;
      if (inferred) addParent(i - 1);

      for (const p of parentItems) {
        const fromNode = itemToNode[p];
        const pMsgId = itemMsgId[p];
        if (!inferred && pMsgId && peerNorm) {
          countedReplyPairs.add(`${pMsgId}::${peerNorm}`);
        }
        consumedDeliveryKeys.add(`${p}:${peerNorm}`);
        recordEdge(fromNode, nodeIdx, {
          countDelta: 1,
          active: item.kind === "stream",
          inferred,
        });
      }
    }

    if (peerNorm) latestItemByPeer.set(peerNorm, i);
  }

  // Step 2: Process DeliveryRecords to capture active/failed routes & targets without replies yet
  for (let i = 0; i < items.length; i++) {
    const pMsgId = itemMsgId[i];
    if (!pMsgId) continue;
    const fromNode = itemToNode[i];
    const msgDeliveries = deliveriesByMsg.get(pMsgId) ?? [];
    const item = items[i];
    const stage = item.kind === "message" ? requestStage(item.message) : "unknown";
    const stopped = stage === "stopped";

    for (const d of msgDeliveries) {
      const targetNorm = normPeer(d.target_peer);
      if (!targetNorm) continue;
      const isFailed = d.status === "failed";
      const isActive = !stopped && ACTIVE_DELIVERY_STATUSES.has(d.status);
      const existingSession =
        d.target_session?.trim() ||
        (d.session_strategy?.kind === "existing" ? d.session_strategy.session_id : null);
      const isExplicitNew = d.session_strategy?.kind === "new";
      const pairKey = `${pMsgId}::${targetNorm}`;
      const alreadyReplied = countedReplyPairs.has(pairKey);

      // Don't spawn a duplicate node if this delivery already resolved into a reply/stream
      const targetNode = resolveOrCreateNode(
        d.target_peer,
        existingSession,
        !alreadyReplied && isExplicitNew,
        "delivery",
      );
      const tNode = nodes[targetNode];
      // A session can span many requests. Never attach an old stop result
      // to a newer turn or link a fresh delivery to the previous request.
      const flags = nodeDeliveryFlags[targetNode];
      if (i > flags.lastItem && !tNode.hasStreaming) {
        flags.lastItem = i;
        flags.outcome = stopped ? stopStatus(d.status) : d.status === "cancelled" ? "cancelled"
          : stage !== "unknown" && d.status === "delivered" ? "received" : undefined;
        flags.lastFailed = !stopped && isFailed;
        flags.hasActive = isActive;
        if (tNode.kind === "delivery" || flags.outcome || isActive || isFailed) {
          tNode.jumpKey = item.key;
          tNode.messageId = pMsgId;
          tNode.snippet = d.last_error ? cleanSnippet(d.last_error) : isActive ? labels.board.deliveryPending : "";
          tNode.model = d.model ?? null;
          tNode.timestamp = d.updated_at || d.created_at || nodes[fromNode].timestamp;
        }
      }

      if (!alreadyReplied) {
        recordEdge(fromNode, targetNode, {
          countDelta: 1,
          active: isActive,
          failed: isFailed,
        });
      } else if (isActive || isFailed) {
        recordEdge(fromNode, targetNode, {
          countDelta: 0,
          active: isActive,
          failed: isFailed,
        });
      }
    }
  }

  // Finalize per-peer session counts & node status
  for (const [, idxs] of nodesByPeer) {
    for (const idx of idxs) {
      nodes[idx].peerSessionCount = idxs.length;
    }
  }
  for (let idx = 0; idx < nodes.length; idx++) {
    const node = nodes[idx];
    const flags = nodeDeliveryFlags[idx];
    if (node.hasStreaming) {
      node.status = "running";
    } else if (flags.lastFailed) {
      node.status = "failed";
    } else if (flags.hasActive) {
      node.status = "delivering";
    } else if (flags.outcome) {
      node.status = flags.outcome;
    } else if (node.kind === "human") {
      node.status = "sent";
    } else {
      node.status = "completed";
    }
    counts[node.status] += 1;
  }

  // Populate unique node.parents / node.children from aggregated directed edges
  const rawEdges = [...edgeMap.values()];
  for (const e of rawEdges) {
    if (!nodes[e.to].parents.includes(e.from)) nodes[e.to].parents.push(e.from);
    if (!nodes[e.from].children.includes(e.to)) nodes[e.from].children.push(e.to);
  }

  // Step 3: Cycle-safe left-to-right BFS rank assignment
  const visited = new Set<number>();
  const queue: number[] = [];
  if (nodes.length > 0) {
    // Start with the first visible speaker.
    nodes[0].rank = 0;
    visited.add(0);
    queue.push(0);
  }
  for (let i = 1; i < nodes.length; i++) {
    if (nodes[i].parents.length === 0 && !visited.has(i)) {
      nodes[i].rank = 0;
      visited.add(i);
      queue.push(i);
    }
  }
  while (queue.length > 0) {
    const cur = queue.shift()!;
    for (const next of nodes[cur].children) {
      if (!visited.has(next)) {
        visited.add(next);
        nodes[next].rank = nodes[cur].rank + 1;
        queue.push(next);
      }
    }
  }
  // Start each remaining disconnected component from its earliest visible node.
  for (let i = 0; i < nodes.length; i++) {
    if (!visited.has(i)) {
      nodes[i].rank = 0;
      visited.add(i);
      const subQueue = [i];
      while (subQueue.length > 0) {
        const cur = subQueue.shift()!;
        for (const next of nodes[cur].children) {
          if (!visited.has(next)) {
            visited.add(next);
            nodes[next].rank = nodes[cur].rank + 1;
            subQueue.push(next);
          }
        }
      }
    }
  }

  // Keep direct handoffs within each column ordered from top to bottom.
  const columns: number[][] = [];
  nodes.forEach((node, i) => {
    (columns[node.rank] ??= []).push(i);
  });

  for (const column of columns) {
    if (column.length <= 1) continue;
    const rowSet = new Set(column);
    const inDeg = new Map<number, number>();
    const intraNext = new Map<number, number[]>();
    for (const id of column) {
      inDeg.set(id, 0);
      intraNext.set(id, []);
    }
    for (const e of rawEdges) {
      if (rowSet.has(e.from) && rowSet.has(e.to)) {
        intraNext.get(e.from)!.push(e.to);
        inDeg.set(e.to, (inDeg.get(e.to) ?? 0) + 1);
      }
    }
    const ordered: number[] = [];
    const remaining = new Set(column);
    while (remaining.size > 0) {
      const ready = [...remaining].filter((id) => (inDeg.get(id) ?? 0) === 0);
      ready.sort((a, b) => nodes[a].stepIndex - nodes[b].stepIndex);
      const pick =
        ready.length > 0
          ? ready[0]
          : [...remaining].sort((a, b) => nodes[a].stepIndex - nodes[b].stepIndex)[0];
      remaining.delete(pick);
      ordered.push(pick);
      for (const nxt of intraNext.get(pick) ?? []) {
        if (remaining.has(nxt)) {
          inDeg.set(nxt, Math.max(0, (inDeg.get(nxt) ?? 0) - 1));
        }
      }
    }
    column.splice(0, column.length, ...ordered);
  }

  const order = columns.flat();
  const maxRows = columns.reduce((max, column) => Math.max(max, column.length), 0);
  const columnHeight = (size: number) => size * FLOW_NODE_HEIGHT + (size - 1) * ROW_GAP;
  const maxColHeight = columnHeight(maxRows);
  const width = PAD * 2 + columns.length * FLOW_NODE_WIDTH + (columns.length - 1) * COL_GAP;
  for (const column of columns) {
    const offsetY = (maxColHeight - columnHeight(column.length)) / 2;
    column.forEach((i, rowIdx) => {
      nodes[i].x = PAD + nodes[i].rank * (FLOW_NODE_WIDTH + COL_GAP);
      nodes[i].y = PAD + offsetY + rowIdx * (FLOW_NODE_HEIGHT + ROW_GAP);
    });
  }

  const { edges, height } = routeRoomFlowEdges(nodes, rawEdges, PAD * 2 + maxColHeight);
  return { nodes, order, edges, width, height, counts };
}

export function traceFlowGraph(
  nodes: readonly FlowNode[],
  index: number,
): { upstream: Set<number>; downstream: Set<number> } {
  const upstream = new Set<number>();
  const downstream = new Set<number>();
  if (index < 0 || index >= nodes.length) return { upstream, downstream };

  const upStack = [...nodes[index].parents];
  while (upStack.length > 0) {
    const cur = upStack.pop()!;
    if (cur === index || upstream.has(cur)) continue;
    upstream.add(cur);
    for (const p of nodes[cur].parents) upStack.push(p);
  }

  const downStack = [...nodes[index].children];
  while (downStack.length > 0) {
    const cur = downStack.pop()!;
    if (cur === index || downstream.has(cur)) continue;
    downstream.add(cur);
    for (const c of nodes[cur].children) downStack.push(c);
  }

  return { upstream, downstream };
}
