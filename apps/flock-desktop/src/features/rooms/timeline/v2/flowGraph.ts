import type { DeliveryRecord, PeerStatusSummary } from "@/types";
import type { RoomItem } from "../../stream/view";
import type { TimelineV2Labels } from "./labels";
import { resolveStrictSender, type ResolvedSender } from "./sender";
import { getTotalTokens, resolveMessageUsage, type MessageTokenUsage } from "./tokenUsage";

export const FLOW_NODE_WIDTH = 224;
export const FLOW_NODE_HEIGHT = 96;
const COL_GAP = 64;
const ROW_GAP = 86;
const PAD = 36;
const BIDIRECTIONAL_OFFSET = 10;
const EDGE_MARGIN = 4;

const ACTIVE_DELIVERY_STATUSES = new Set([
  "queued",
  "waiting_idle",
  "debouncing",
  "dispatched",
  "remote_waiting",
]);

export type FlowNodeStatus = "running" | "failed" | "delivering" | "completed" | "sent";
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
  return { running: 0, failed: 0, delivering: 0, completed: 0, sent: 0 };
}

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

function clipRayToBox(
  ox: number,
  oy: number,
  dx: number,
  dy: number,
  bx: number,
  by: number,
  bw: number,
  bh: number,
  margin: number,
): { x: number; y: number } {
  const tX = dx > 1e-6 ? (bx + bw - ox) / dx : dx < -1e-6 ? (bx - ox) / dx : Infinity;
  const tY = dy > 1e-6 ? (by + bh - oy) / dy : dy < -1e-6 ? (by - oy) / dy : Infinity;
  const t = Math.max(0, Math.min(tX, tY));
  return { x: ox + dx * (t + margin), y: oy + dy * (t + margin) };
}

function segmentIntersectsRect(
  x1: number,
  y1: number,
  x2: number,
  y2: number,
  rx: number,
  ry: number,
  rw: number,
  rh: number,
): boolean {
  let t0 = 0;
  let t1 = 1;
  const dx = x2 - x1;
  const dy = y2 - y1;
  const checks: Array<[number, number]> = [
    [-dx, x1 - rx],
    [dx, rx + rw - x1],
    [-dy, y1 - ry],
    [dy, ry + rh - y1],
  ];
  for (const [p, q] of checks) {
    if (Math.abs(p) < 1e-8) {
      if (q < 0) return false;
    } else {
      const r = q / p;
      if (p < 0) {
        if (r > t1) return false;
        if (r > t0) t0 = r;
      } else {
        if (r < t0) return false;
        if (r < t1) t1 = r;
      }
    }
  }
  return t0 <= t1;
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
  const nodeDeliveryFlags: Array<{ hasActive: boolean; hasFailed: boolean; lastFailed: boolean }> = [];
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
    nodeDeliveryFlags.push({ hasActive: false, hasFailed: false, lastFailed: false });
    peerList.push(idx);
    nodesByPeer.set(peerNorm, peerList);
    if (sid) {
      nodesByPeerSession.set(`${peerNorm}::${sid}`, idx);
    }
    return idx;
  }

  // Track directed edges (fromNode -> toNode)
  const edgeMap = new Map<
    string,
    { from: number; to: number; count: number; active: boolean; failed: boolean }
  >();
  // Track (sourceMsgId -> targetPeerNorm) edges already counted by reply items
  const countedReplyPairs = new Set<string>();

  function recordEdge(
    from: number,
    to: number,
    opts?: { countDelta?: number; active?: boolean; failed?: boolean },
  ) {
    if (from < 0 || to < 0 || from === to) return;
    const key = `${from}->${to}`;
    const existing = edgeMap.get(key);
    const delta = opts?.countDelta ?? 1;
    if (existing) {
      existing.count += delta;
      if (opts?.active) existing.active = true;
      if (opts?.failed) existing.failed = true;
    } else {
      edgeMap.set(key, {
        from,
        to,
        count: Math.max(1, delta),
        active: Boolean(opts?.active),
        failed: Boolean(opts?.failed),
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
      const msgDeliveries = deliveriesByMsg.get(message.id) ?? [];
      if (msgDeliveries.length > 0) {
        const failed = msgDeliveries.some((d) => d.status === "failed");
        const active = msgDeliveries.some((d) => ACTIVE_DELIVERY_STATUSES.has(d.status));
        if (failed) nodeDeliveryFlags[nodeIdx].hasFailed = true;
        if (active) nodeDeliveryFlags[nodeIdx].hasActive = true;
        nodeDeliveryFlags[nodeIdx].lastFailed = failed;
      } else {
        nodeDeliveryFlags[nodeIdx].lastFailed = false;
      }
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

      if (parentItems.length === 0) {
        addParent(i - 1);
      }

      for (const p of parentItems) {
        const fromNode = itemToNode[p];
        const pMsgId = itemMsgId[p];
        if (pMsgId && peerNorm) {
          countedReplyPairs.add(`${pMsgId}::${peerNorm}`);
        }
        consumedDeliveryKeys.add(`${p}:${peerNorm}`);
        recordEdge(fromNode, nodeIdx, {
          countDelta: 1,
          active: item.kind === "stream",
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

    for (const d of msgDeliveries) {
      const targetNorm = normPeer(d.target_peer);
      if (!targetNorm) continue;
      const isFailed = d.status === "failed";
      const isActive = ACTIVE_DELIVERY_STATUSES.has(d.status);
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
      if (!tNode.jumpKey) {
        tNode.jumpKey = items[i].key;
        tNode.messageId = pMsgId;
      }
      if (!tNode.snippet && d.last_error) {
        tNode.snippet = cleanSnippet(d.last_error);
      } else if (!tNode.snippet && isActive) {
        tNode.snippet = labels.board.deliveryPending;
      }
      if (!tNode.model && d.model) {
        tNode.model = d.model;
      }
      if (tNode.timestamp === 0) {
        tNode.timestamp = d.updated_at || d.created_at || nodes[fromNode].timestamp;
      }
      if (tNode.kind === "delivery") {
        if (isFailed) nodeDeliveryFlags[targetNode].hasFailed = true;
        if (isActive) nodeDeliveryFlags[targetNode].hasActive = true;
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
    } else if (flags.hasActive && node.kind === "delivery") {
      node.status = "delivering";
    } else if (flags.hasFailed && (node.kind === "delivery" || flags.lastFailed)) {
      node.status = "failed";
    } else if (flags.hasActive) {
      node.status = "delivering";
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

  // Step 3: Cycle-safe top-to-bottom BFS rank assignment
  const visited = new Set<number>();
  const queue: number[] = [];
  if (nodes.length > 0) {
    // Prefer root node 0 (first speaker / coordinator) so `a` always sits on top row!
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
  // Any disconnected cyclic component starts cleanly below rank 0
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

  // Group into rows & order horizontally using intra-row directed edges (e.g., d -> c puts d LEFT of c)
  const rows: number[][] = [];
  nodes.forEach((node, i) => {
    (rows[node.rank] ??= []).push(i);
  });

  for (const row of rows) {
    if (row.length <= 1) continue;
    const rowSet = new Set(row);
    const inDeg = new Map<number, number>();
    const intraNext = new Map<number, number[]>();
    for (const id of row) {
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
    const remaining = new Set(row);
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
    row.splice(0, row.length, ...ordered);
  }

  const order = rows.flat();
  const maxCols = rows.reduce((max, row) => Math.max(max, row.length), 0);
  const maxRowWidth = maxCols * FLOW_NODE_WIDTH + Math.max(0, maxCols - 1) * COL_GAP;
  for (const row of rows) {
    const rowWidth = row.length * FLOW_NODE_WIDTH + Math.max(0, row.length - 1) * COL_GAP;
    row.forEach((i, colIdx) => {
      nodes[i].x = PAD + (maxRowWidth - rowWidth) / 2 + colIdx * (FLOW_NODE_WIDTH + COL_GAP);
      nodes[i].y = PAD + nodes[i].rank * (FLOW_NODE_HEIGHT + ROW_GAP);
    });
  }

  // Step 4: Build clean box-clipped straight, parallel-opposing, & obstacle-avoiding SVG edge paths
  const edges: FlowEdge[] = rawEdges.map((e) => {
    const bidirectional = edgeMap.has(`${e.to}->${e.from}`);
    const a = nodes[e.from];
    const b = nodes[e.to];
    const acx = a.x + FLOW_NODE_WIDTH / 2;
    const acy = a.y + FLOW_NODE_HEIGHT / 2;
    const bcx = b.x + FLOW_NODE_WIDTH / 2;
    const bcy = b.y + FLOW_NODE_HEIGHT / 2;
    const dx = bcx - acx;
    const dy = bcy - acy;
    const dist = Math.hypot(dx, dy) || 1;
    const ux = dx / dist;
    const uy = dy / dist;
    // Right-hand perpendicular normal (reversing from/to automatically flips side!)
    const nx = -uy;
    const ny = ux;
    const shift = bidirectional ? BIDIRECTIONAL_OFFSET : 0;

    const aOx = clamp(acx + nx * shift, a.x + 18, a.x + FLOW_NODE_WIDTH - 18);
    const aOy = clamp(acy + ny * shift, a.y + 16, a.y + FLOW_NODE_HEIGHT - 16);
    const bOx = clamp(bcx + nx * shift, b.x + 18, b.x + FLOW_NODE_WIDTH - 18);
    const bOy = clamp(bcy + ny * shift, b.y + 16, b.y + FLOW_NODE_HEIGHT - 16);

    const start = clipRayToBox(aOx, aOy, ux, uy, a.x, a.y, FLOW_NODE_WIDTH, FLOW_NODE_HEIGHT, EDGE_MARGIN);
    const end = clipRayToBox(bOx, bOy, -ux, -uy, b.x, b.y, FLOW_NODE_WIDTH, FLOW_NODE_HEIGHT, EDGE_MARGIN + 2);

    // Check if straight segment cuts across any intermediate card
    let blocked = false;
    for (let k = 0; k < nodes.length; k++) {
      if (k === e.from || k === e.to) continue;
      if (
        segmentIntersectsRect(
          start.x,
          start.y,
          end.x,
          end.y,
          nodes[k].x - 6,
          nodes[k].y - 6,
          FLOW_NODE_WIDTH + 12,
          FLOW_NODE_HEIGHT + 12,
        )
      ) {
        blocked = true;
        break;
      }
    }

    const midX = (start.x + end.x) / 2;
    const midY = (start.y + end.y) / 2;
    let cx = midX;
    let cy = midY;
    if (blocked) {
      // Curve smoothly outward around obstacle (prefer below for horizontal same-row skips)
      const bow = 68;
      if (Math.abs(dy) < 1) {
        cx = midX;
        cy = Math.max(a.y, b.y) + FLOW_NODE_HEIGHT + bow;
      } else {
        const sign = nx >= 0 ? 1 : -1;
        cx = midX + nx * sign * bow;
        cy = midY + ny * sign * bow;
      }
    } else if (bidirectional) {
      cx = midX + nx * 8;
      cy = midY + ny * 8;
    }

    const path = `M${start.x.toFixed(1)} ${start.y.toFixed(1)} Q${cx.toFixed(1)} ${cy.toFixed(1)} ${end.x.toFixed(1)} ${end.y.toFixed(1)}`;
    const labelX = 0.25 * start.x + 0.5 * cx + 0.25 * end.x;
    const labelY = 0.25 * start.y + 0.5 * cy + 0.25 * end.y;

    return {
      from: e.from,
      to: e.to,
      count: e.count,
      bidirectional,
      active: e.active,
      failed: e.failed,
      path,
      labelX,
      labelY,
    };
  });

  const width = maxRowWidth + PAD * 2;
  const maxBottomEdge = edges.reduce((m, e) => Math.max(m, e.labelY + 24), 0);
  const height = Math.max(
    PAD * 2 + rows.length * (FLOW_NODE_HEIGHT + ROW_GAP) - ROW_GAP,
    maxBottomEdge + PAD,
  );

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
