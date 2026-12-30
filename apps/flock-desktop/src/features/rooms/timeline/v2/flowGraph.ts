import type { DeliveryRecord, PeerStatusSummary } from "@/types";
import type { RoomItem } from "../../stream/view";
import type { TimelineV2Labels } from "./labels";
import { resolveStrictSender, type ResolvedSender } from "./sender";
import { getTotalTokens, resolveMessageUsage, type MessageTokenUsage } from "./tokenUsage";

export const FLOW_NODE_WIDTH = 228;
export const FLOW_NODE_HEIGHT = 96;
const COLUMN_GAP = 56;
const ROW_GAP = 18;
const PAD = 24;
const MAX_PARENTS = 4;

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
  stepIndex: number;
  kind: FlowNodeKind;
  status: FlowNodeStatus;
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
  path: string;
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

function linkEdge(nodes: FlowNode[], parent: number, child: number) {
  if (parent < 0 || parent >= child) return;
  if (!nodes[child].parents.includes(parent)) {
    nodes[child].parents.push(parent);
  }
  if (!nodes[parent].children.includes(child)) {
    nodes[parent].children.push(child);
  }
}

function portY(node: FlowNode, neighbors: number[], index: number): number {
  const offset = index - (neighbors.length - 1) / 2;
  return (
    node.y +
    FLOW_NODE_HEIGHT / 2 +
    offset * Math.min(18, 52 / Math.max(1, neighbors.length - 1))
  );
}

function edgePath(
  nodes: FlowNode[],
  from: number,
  to: number,
  topLaneY: number,
  outPort: number,
  inPort: number,
): string {
  const a = nodes[from];
  const b = nodes[to];
  const x = a.x + FLOW_NODE_WIDTH;
  const y = portY(a, a.children, outPort);
  const endX = b.x - 4;
  const endY = portY(b, b.parents, inPort);
  const start = `M${x} ${y}`;
  if (b.rank === a.rank + 1) {
    return `${start} C${x + 28} ${y} ${endX - 28} ${endY} ${endX - 7} ${endY} H${endX}`;
  }
  return (
    `${start} C${x + 36} ${y} ${x + 14} ${topLaneY} ${x + 44} ${topLaneY}` +
    ` H${endX - 44} C${endX - 14} ${topLaneY} ${endX - 36} ${endY} ${endX - 7} ${endY} H${endX}`
  );
}

function emptyCounts(): Record<FlowNodeStatus, number> {
  return { running: 0, failed: 0, delivering: 0, completed: 0, sent: 0 };
}

function computeRank(nodes: FlowNode[], index: number): number {
  let rank = 0;
  for (const parent of nodes[index].parents) {
    rank = Math.max(rank, nodes[parent].rank + 1);
  }
  return rank;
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
  const nodeIndexByMsgId = new Map<string, number>();
  // Track which (sourceNodeIndex, targetPeerLower) deliveries already resolved into a reply/stream
  const consumedDeliveryKeys = new Set<string>();
  const latestNodeByPeer = new Map<string, number>();
  // Track reply_to source index for each node (for convergence check)
  const replySourceByIndex: Array<number | undefined> = [];

  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    const message = item.kind === "message" ? item.message : undefined;
    const stream = item.kind === "stream" ? item.stream : undefined;
    const rawPeerId = (message ? message.from_peer : stream?.peer_id) ?? "";
    const peerNorm = normPeer(rawPeerId);
    const sender = resolveStrictSender(rawPeerId, peers, labels, humanLabel);
    const rawTime = stream?.updated_at ?? message?.created_at;
    const timestamp = typeof rawTime === "number" && Number.isFinite(rawTime) ? rawTime : 0;
    const msgDeliveries = message ? deliveriesByMsg.get(message.id) ?? [] : [];

    const hasFailed = msgDeliveries.some((d) => d.status === "failed");
    const hasActive = msgDeliveries.some((d) => ACTIVE_DELIVERY_STATUSES.has(d.status));

    let kind: FlowNodeKind;
    let status: FlowNodeStatus;
    if (item.kind === "stream") {
      kind = "stream";
      status = "running";
    } else if (sender.isHuman) {
      kind = "human";
      status = hasFailed ? "failed" : hasActive ? "delivering" : "sent";
    } else if (sender.isSystem || sender.isUnknown) {
      kind = "system";
      status = hasFailed ? "failed" : hasActive ? "delivering" : "completed";
    } else {
      kind = "ai";
      status = hasFailed ? "failed" : hasActive ? "delivering" : "completed";
    }

    const messageWithUsage = message as
      | (typeof message & { token_usage?: MessageTokenUsage | null })
      | undefined;
    const hasExplicitUsage = Boolean(messageWithUsage?.token_usage);
    const isAiLike = kind === "ai" || kind === "stream";
    const usage =
      isAiLike || hasExplicitUsage
        ? resolveMessageUsage(messageWithUsage, stream?.text)
        : null;
    const tokenTotal = usage ? getTotalTokens(usage) : 0;

    const rawText = stream?.text ?? message?.content ?? "";
    const snippet = cleanSnippet(rawText);

    const node: FlowNode = {
      id: item.kind === "stream" ? `stream:${item.key}` : `msg:${message!.id}`,
      jumpKey: item.key,
      messageId: message?.id,
      stepIndex: i + 1,
      kind,
      status,
      sender,
      rawPeerId,
      hopCount: message?.hop_count ?? 0,
      timestamp,
      snippet,
      tokenTotal,
      tokenEstimated: Boolean(usage?.estimated),
      parents: [],
      children: [],
      rank: 0,
      x: 0,
      y: 0,
    };
    nodes.push(node);
    if (message?.id) nodeIndexByMsgId.set(message.id, i);

    const prevSelf = latestNodeByPeer.get(peerNorm);
    const replyToId = message?.reply_to?.trim() || "";
    const explicitParent = replyToId ? nodeIndexByMsgId.get(replyToId) : undefined;
    replySourceByIndex[i] = explicitParent;

    if (i > 0) {
      const selectedParents: number[] = [];

      const addParent = (p: number) => {
        if (p < 0 || p >= i || selectedParents.includes(p)) return;
        if (selectedParents.length < MAX_PARENTS) {
          selectedParents.push(p);
        }
      };

      // Priority 1: explicit reply_to + multi-branch convergence
      if (explicitParent !== undefined && explicitParent < i) {
        addParent(explicitParent);
        if (prevSelf !== undefined && prevSelf < i) {
          for (let l = prevSelf + 1; l < i; l++) {
            if (l === explicitParent) continue;
            if (nodes[l].children.length > 0) continue;
            if (normPeer(nodes[l].rawPeerId) === peerNorm) continue;
            const repliedToPrevSelf = replySourceByIndex[l] === prevSelf;
            const lMsgId = nodes[l].messageId;
            const deliveredToMe = Boolean(
              lMsgId &&
                (deliveriesByMsg.get(lMsgId) ?? []).some(
                  (d) => normPeer(d.target_peer) === peerNorm,
                ),
            );
            if (repliedToPrevSelf || deliveredToMe) {
              addParent(l);
            }
          }
        }
      }

      // Priority 2: inferred delivery match (recovers parallel fork & diamond merge without reply_to)
      if (selectedParents.length === 0 && item.kind === "message") {
        const start = prevSelf !== undefined ? prevSelf + 1 : 0;
        const matches: number[] = [];
        for (let p = start; p < i; p++) {
          const pMsgId = nodes[p].messageId;
          if (!pMsgId) continue;
          const dKey = `${p}:${peerNorm}`;
          if (consumedDeliveryKeys.has(dKey)) continue;
          const targeted = (deliveriesByMsg.get(pMsgId) ?? []).some(
            (d) => normPeer(d.target_peer) === peerNorm,
          );
          if (targeted) matches.push(p);
        }
        const recent = matches.slice(-MAX_PARENTS);
        for (const p of recent) addParent(p);
      }

      // Priority 3: live stream parent
      if (selectedParents.length === 0 && item.kind === "stream") {
        const start = prevSelf !== undefined ? prevSelf + 1 : 0;
        let matched = -1;
        for (let p = i - 1; p >= start; p--) {
          const pMsgId = nodes[p].messageId;
          if (!pMsgId) continue;
          const dKey = `${p}:${peerNorm}`;
          if (consumedDeliveryKeys.has(dKey)) continue;
          const targeted = (deliveriesByMsg.get(pMsgId) ?? []).some(
            (d) => normPeer(d.target_peer) === peerNorm,
          );
          if (targeted) {
            matched = p;
            break;
          }
        }
        if (matched >= 0) {
          addParent(matched);
        } else {
          // Connect to open leaves in the latest wave if 2-4, else previous node
          const prevRank = nodes[i - 1].rank;
          const wave: number[] = [];
          for (let p = start; p < i; p++) {
            if (nodes[p].rank === prevRank && nodes[p].children.length === 0) {
              wave.push(p);
            }
          }
          if (wave.length >= 2 && wave.length <= MAX_PARENTS) {
            for (const p of wave) addParent(p);
          } else {
            addParent(i - 1);
          }
        }
      }

      // Priority 4: chronological wave fallback
      if (selectedParents.length === 0) {
        const prev = i - 1;
        const start = prevSelf !== undefined ? prevSelf + 1 : 0;
        const prevRank = nodes[prev].rank;
        const wave: number[] = [];
        for (let p = start; p < i; p++) {
          if (
            nodes[p].rank === prevRank &&
            nodes[p].children.length === 0 &&
            normPeer(nodes[p].rawPeerId) !== peerNorm
          ) {
            wave.push(p);
          }
        }
        const canMergeWave =
          wave.length >= 2 &&
          wave.length <= MAX_PARENTS &&
          (sender.isHuman ||
            wave.some((w) =>
              nodes[w].parents.some((gp) => normPeer(nodes[gp].rawPeerId) === peerNorm),
            ));
        if (canMergeWave) {
          for (const p of wave) addParent(p);
        } else {
          addParent(prev);
        }
      }

      for (const p of selectedParents) {
        linkEdge(nodes, p, i);
        consumedDeliveryKeys.add(`${p}:${peerNorm}`);
      }
      node.rank = computeRank(nodes, i);
    }

    if (peerNorm) latestNodeByPeer.set(peerNorm, i);
  }

  // Step 3: Attach synthetic delivery frontier nodes for unresolved active/failed deliveries
  const baseCount = nodes.length;
  for (let p = 0; p < baseCount; p++) {
    const pMsgId = nodes[p].messageId;
    if (!pMsgId) continue;
    const msgDeliveries = deliveriesByMsg.get(pMsgId) ?? [];
    if (msgDeliveries.length === 0) continue;

    // Deduplicate per target peer, prioritizing failed > active
    const byTarget = new Map<string, DeliveryRecord>();
    for (const d of msgDeliveries) {
      if (d.status !== "failed" && !ACTIVE_DELIVERY_STATUSES.has(d.status)) continue;
      const targetNorm = normPeer(d.target_peer);
      if (!targetNorm) continue;
      // Skip if this parent already spawned a real message/stream node for target_peer
      if (consumedDeliveryKeys.has(`${p}:${targetNorm}`)) continue;
      const existing = byTarget.get(targetNorm);
      if (!existing || (existing.status !== "failed" && d.status === "failed")) {
        byTarget.set(targetNorm, d);
      }
    }

    for (const d of byTarget.values()) {
      const targetSender = resolveStrictSender(d.target_peer, peers, labels, humanLabel);
      const isFailed = d.status === "failed";
      const idx = nodes.length;
      const node: FlowNode = {
        id: `delivery:${d.id}`,
        jumpKey: nodes[p].jumpKey,
        messageId: pMsgId,
        stepIndex: idx + 1,
        kind: "delivery",
        status: isFailed ? "failed" : "delivering",
        sender: targetSender,
        rawPeerId: d.target_peer,
        hopCount: 0,
        timestamp: d.updated_at || d.created_at || nodes[p].timestamp,
        snippet: cleanSnippet(d.last_error || labels.board.deliveryPending),
        tokenTotal: 0,
        tokenEstimated: false,
        model: d.model,
        parents: [],
        children: [],
        rank: 0,
        x: 0,
        y: 0,
      };
      nodes.push(node);
      linkEdge(nodes, p, idx);
      node.rank = computeRank(nodes, idx);
    }
  }

  // Count status distribution
  for (const node of nodes) {
    counts[node.status] += 1;
  }

  // Step 4: Layered Sugiyama layout
  const columns: number[][] = [];
  nodes.forEach((node, i) => {
    (columns[node.rank] ??= []).push(i);
  });

  // Preserve chronological order as initial baseline, then 1 parent/child barycentric sweep
  const positions = new Map<number, number>();
  for (const col of columns) {
    col.forEach((i, row) => positions.set(i, row - (col.length - 1) / 2));
  }
  const sweep = (layers: number[][], direction: "parents" | "children") => {
    for (const col of layers) {
      if (col.length <= 1) continue;
      const weights = new Map<number, number>();
      for (const i of col) {
        const adj = nodes[i][direction];
        if (adj.length === 0) {
          weights.set(i, positions.get(i) ?? 0);
        } else {
          const sum = adj.reduce((acc, n) => acc + (positions.get(n) ?? 0), 0);
          weights.set(i, sum / adj.length);
        }
      }
      col.sort((a, b) => {
        const diff = (weights.get(a) ?? 0) - (weights.get(b) ?? 0);
        return Math.abs(diff) > 0.001 ? diff : a - b;
      });
      col.forEach((i, row) => positions.set(i, row - (col.length - 1) / 2));
    }
  };
  sweep(columns, "parents");
  sweep([...columns].reverse(), "children");

  const order = columns.flat();
  const maxRows = columns.reduce((max, col) => Math.max(max, col.length), 0);
  for (const col of columns) {
    col.forEach((i, row) => {
      nodes[i].x = PAD + nodes[i].rank * (FLOW_NODE_WIDTH + COLUMN_GAP);
      nodes[i].y = (row + (maxRows - col.length) / 2) * (FLOW_NODE_HEIGHT + ROW_GAP);
    });
  }

  // Sort ports consistently & allocate horizontal top lanes for long shortcut edges
  for (const node of nodes) {
    node.parents.sort((a, b) => nodes[a].rank - nodes[b].rank || nodes[a].y - nodes[b].y);
    node.children.sort((a, b) => nodes[b].rank - nodes[a].rank || nodes[a].y - nodes[b].y);
  }
  const inputPortIndex = nodes.map(
    (node) => new Map(node.parents.map((parent, idx) => [parent, idx])),
  );
  const released: number[][] = [];
  const freeLanes: number[] = [];
  let laneCount = 0;
  const links: Array<{ from: number; to: number; lane: number; outPort: number }> = [];

  columns.forEach((col, startRank) => {
    for (const lane of released[startRank] ?? []) freeLanes.push(lane);
    for (const from of col) {
      nodes[from].children.forEach((to, outPort) => {
        const endRank = nodes[to].rank;
        let lane = 0;
        if (endRank > startRank + 1) {
          lane = freeLanes.pop() ?? laneCount++;
          (released[endRank] ??= []).push(lane);
        }
        links.push({ from, to, lane, outPort });
      });
    }
  });

  const laneSpacing = Math.min(10, 96 / Math.max(1, laneCount));
  const topOffset = PAD + (laneCount > 0 ? laneCount * laneSpacing + 12 : 0);
  for (const node of nodes) {
    node.y += topOffset;
  }

  const edges: FlowEdge[] = links.map(({ from, to, lane, outPort }) => ({
    from,
    to,
    path: edgePath(
      nodes,
      from,
      to,
      PAD + lane * laneSpacing,
      outPort,
      inputPortIndex[to].get(from) ?? 0,
    ),
  }));

  const width = PAD * 2 + columns.length * (FLOW_NODE_WIDTH + COLUMN_GAP) - COLUMN_GAP;
  const height = topOffset + maxRows * (FLOW_NODE_HEIGHT + ROW_GAP) - ROW_GAP + PAD;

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
    if (upstream.has(cur)) continue;
    upstream.add(cur);
    for (const p of nodes[cur].parents) upStack.push(p);
  }

  const downStack = [...nodes[index].children];
  while (downStack.length > 0) {
    const cur = downStack.pop()!;
    if (downstream.has(cur)) continue;
    downstream.add(cur);
    for (const c of nodes[cur].children) downStack.push(c);
  }

  return { upstream, downstream };
}
