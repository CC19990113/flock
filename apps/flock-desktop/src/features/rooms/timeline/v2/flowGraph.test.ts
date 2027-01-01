import { describe, expect, it } from "vitest";
import type { ChatMessage, DeliveryRecord, PeerStatusSummary } from "@/types";
import type { RoomItem } from "../../stream/view";
import {
  buildRoomFlowGraph,
  cleanSnippet,
  FLOW_NODE_HEIGHT,
  FLOW_NODE_WIDTH,
  traceFlowGraph,
} from "./flowGraph";
import { getTimelineV2Labels } from "./labels";

const labels = getTimelineV2Labels("en");

function makePeer(id: string, displayName: string): PeerStatusSummary {
  return {
    id,
    display_name: displayName,
    harness_kind: "chatgpt",
    capabilities: [],
    description: "",
    endpoint: { kind: "local" },
    permissions: {
      can_be_called: true,
      can_initiate: true,
      allow_new_session: true,
      allow_reuse_session: true,
      allowed_callers: null,
      max_autonomous_hops: 5,
      debounce_ms: 0,
    },
    online: true,
    active_sessions: 1,
    queued_deliveries: 0,
  };
}

const peers: PeerStatusSummary[] = [
  makePeer("agent-a", "Agent A"),
  makePeer("agent-b", "Agent B"),
  makePeer("agent-c", "Agent C"),
  makePeer("agent-d", "Agent D"),
];

function msgItem(
  id: string,
  from_peer: string,
  content: string,
  created_at: number,
  opts?: { reply_to?: string; from_session?: string; hop_count?: number },
): RoomItem {
  const message: ChatMessage = {
    id,
    room_id: "r1",
    from_peer,
    from_session: opts?.from_session,
    content,
    reply_to: opts?.reply_to,
    hop_count: opts?.hop_count ?? 0,
    attachments: [],
    created_at,
  };
  return { kind: "message", key: id, message };
}

function delivery(
  id: string,
  message_id: string,
  from_peer: string,
  target_peer: string,
  status: DeliveryRecord["status"] = "delivered",
  opts?: { last_error?: string; target_session?: string; session_strategy?: DeliveryRecord["session_strategy"] },
): DeliveryRecord {
  return {
    id,
    room_id: "r1",
    message_id,
    from_peer,
    target_peer,
    target_session: opts?.target_session,
    session_strategy: opts?.session_strategy ?? { kind: "auto" },
    status,
    attempts: 1,
    last_error: opts?.last_error,
    created_at: 100,
    updated_at: 100,
  };
}

describe("cleanSnippet", () => {
  it("strips markdown noise and truncates long lines", () => {
    expect(cleanSnippet("### Heading\n\n**Bold** `code` [link](https://x.test)")).toBe(
      "Heading Bold code link",
    );
    expect(cleanSnippet("```ts\nconst a = 1;\n``` done")).toBe("[code] done");
    expect(cleanSnippet("x".repeat(80), 20).endsWith("…")).toBe(true);
    expect(cleanSnippet("x".repeat(80), 20).length).toBeLessThanOrEqual(20);
  });
});

describe("buildRoomFlowGraph (cyclic session-collapsed)", () => {
  it("distinguishes the request outcome from per-target receipts and unconfirmed stops", () => {
    const item = msgItem("m", "human", "request", 10);
    if (item.kind !== "message") throw new Error("expected a message");
    item.message.request_id = "m";
    item.message.turn_id = null;
    item.message.deliveries = [
      delivery("ok", "m", "human", "agent-b", "delivered"), delivery("err", "m", "human", "agent-c", "failed"),
    ];
    for (const stage of ["pending_answer", "pending_summary", "partial_success", "failed", "unconfirmed", "delivered"] as const) {
      item.message.request_status = stage;
      const graph = buildRoomFlowGraph([item], [], peers, labels, "You");
      expect(graph.nodes.map(n => n.status)).toEqual([
        stage === "unconfirmed" ? "request_unconfirmed" : stage, "received", "failed",
      ]);
    }
    item.message.request_status = "stopped";
    expect(buildRoomFlowGraph([item], [], peers, labels, "You").nodes.map(n => n.status))
      .toEqual(["stopped", "already_received", "already_failed"]);
  });

  it("keeps per-session stop evidence after reopening even without live queue rows", () => {
    const item = msgItem("m", "human", "request", 10);
    if (item.kind !== "message") throw new Error("expected a message");
    item.message.request_stopped = true;
    item.message.deliveries = (["cancelled", "dispatched", "remote_waiting", "delivered", "failed"] as const)
      .map(status => delivery(status, "m", "human", "agent-b", status, { target_session: status }));
    const graph = buildRoomFlowGraph([item], [], peers, labels, "You");
    expect(graph.nodes.map(n => n.status)).toEqual([
      "stopped", "stopped", "unconfirmed", "unconfirmed", "already_received", "already_failed",
    ]);
    expect(graph.counts).toMatchObject({ stopped: 2, unconfirmed: 2, completed: 0, delivering: 0 });
    expect(graph.edges.some(edge => edge.active)).toBe(false);
  });

  it("never reports cancellation as completion or carries an earlier stop into a fresh request", () => {
    const earlier = msgItem("earlier", "human", "first", 10);
    const later = msgItem("later", "human", "second", 20);
    const cancelled = delivery("d1", "earlier", "human", "agent-b", "cancelled");
    const previous = buildRoomFlowGraph([earlier], [cancelled], peers, labels, "You");
    expect(previous.nodes.find(n => n.rawPeerId === "agent-b")?.status).toBe("cancelled");
    if (earlier.kind !== "message") throw new Error("expected a message");
    earlier.message.request_stopped = true;
    const fresh = buildRoomFlowGraph([earlier, later], [
      cancelled, delivery("d2", "later", "human", "agent-b", "queued"),
    ], peers, labels, "You");
    expect(fresh.nodes.find(n => n.rawPeerId === "agent-b")).toMatchObject({
      status: "delivering", jumpKey: "later",
    });
    expect(fresh.counts.stopped).toBe(0);
  });

  it("links a stopped delivery to its own turn even after an earlier reply in the same session", () => {
    const previous = msgItem("a", "human", "first", 10);
    const reply = msgItem("b", "agent-b", "first reply", 20, { from_session: "s", reply_to: "a" });
    const current = msgItem("c", "human", "next", 30);
    if (current.kind !== "message") throw new Error("expected a message");
    current.message.request_stopped = true;
    const graph = buildRoomFlowGraph([previous, reply, current], [
      delivery("a-c", "a", "human", "agent-c", "queued"),
      delivery("c-b", "c", "human", "agent-b", "dispatched", { target_session: "s" }),
    ], peers, labels, "You");
    expect(graph.nodes.find(n => n.rawPeerId === "agent-b")).toMatchObject({
      status: "unconfirmed", jumpKey: "c", messageId: "c", messageIds: ["b"],
    });
    expect(graph.nodes.find(n => n.rawPeerId === "human")?.status).toBe("stopped");
    expect(graph.nodes.find(n => n.rawPeerId === "agent-c")?.status).toBe("delivering");
  });

  it("returns empty graph for no items", () => {
    const graph = buildRoomFlowGraph([], [], peers, labels, "You");
    expect(graph.nodes).toEqual([]);
    expect(graph.edges).toEqual([]);
    expect(graph.width).toBe(0);
    expect(graph.height).toBe(0);
  });

  it("collapses A -> B -> A -> B -> A in same sessions into 2 nodes with 2 opposing arrows", () => {
    const items = [
      msgItem("a1", "agent-a", "Round 1", 10, { from_session: "sa-1" }),
      msgItem("b1", "agent-b", "Reply 1", 20, { from_session: "sb-1", reply_to: "a1" }),
      msgItem("a2", "agent-a", "Round 2", 30, { from_session: "sa-1", reply_to: "b1" }),
      msgItem("b2", "agent-b", "Reply 2", 40, { from_session: "sb-1", reply_to: "a2" }),
      msgItem("a3", "agent-a", "Done", 50, { from_session: "sa-1", reply_to: "b2" }),
    ];
    const graph = buildRoomFlowGraph(items, [], peers, labels, "You");
    expect(graph.nodes).toHaveLength(2);
    expect(graph.nodes[0].turnCount).toBe(3);
    expect(graph.nodes[0].messageIds).toEqual(["a1", "a2", "a3"]);
    expect(graph.nodes[0].jumpKey).toBe("a3");
    expect(graph.nodes[0].snippet).toBe("Done");
    expect(graph.nodes[1].turnCount).toBe(2);
    expect(graph.nodes[1].messageIds).toEqual(["b1", "b2"]);

    // 2 opposing edges: A -> B (×2) and B -> A (×2)
    expect(graph.edges).toHaveLength(2);
    const ab = graph.edges.find((e) => e.from === 0 && e.to === 1)!;
    const ba = graph.edges.find((e) => e.from === 1 && e.to === 0)!;
    expect(ab.bidirectional).toBe(true);
    expect(ba.bidirectional).toBe(true);
    expect(ab.count).toBe(2);
    expect(ba.count).toBe(2);
    expect(ab.path).not.toBe(ba.path);
  });

  it("splits into a separate node only when a peer starts a distinct new session", () => {
    const items = [
      msgItem("a1", "agent-a", "Start", 10, { from_session: "sa-1" }),
      msgItem("b1", "agent-b", "Old session", 20, { from_session: "sb-1", reply_to: "a1" }),
      msgItem("b2", "agent-b", "Brand new session", 30, { from_session: "sb-2", reply_to: "a1" }),
    ];
    const graph = buildRoomFlowGraph(items, [], peers, labels, "You");
    expect(graph.nodes).toHaveLength(3);
    const bNodes = graph.nodes.filter((n) => n.rawPeerId === "agent-b");
    expect(bNodes).toHaveLength(2);
    expect(bNodes.map((n) => n.sessionIndex)).toEqual([1, 2]);
    expect(bNodes.every((n) => n.peerSessionCount === 2)).toBe(true);
  });

  it("renders user sketch topology (a <-> b, a -> d -> c, a <-> c) left-to-right with no overlaps", () => {
    const items = [
      msgItem("a1", "agent-a", "Ask B", 10, { from_session: "sa" }),
      msgItem("b1", "agent-b", "Reply from B", 20, { from_session: "sb", reply_to: "a1" }),
      msgItem("a2", "agent-a", "Ask D and C", 30, { from_session: "sa", reply_to: "b1" }),
      msgItem("d1", "agent-d", "D forwards to C", 40, { from_session: "sd", reply_to: "a2" }),
      msgItem("c1", "agent-c", "C replies to A", 50, { from_session: "sc", reply_to: "d1" }),
      msgItem("a3", "agent-a", "A replies to C", 60, { from_session: "sa", reply_to: "c1" }),
      msgItem("c2", "agent-c", "C wraps up", 70, { from_session: "sc", reply_to: "a3" }),
    ];
    const deliveries = [
      delivery("d-a2-c", "a2", "agent-a", "agent-c", "delivered", { target_session: "sc" }),
      delivery("d-a2-d", "a2", "agent-a", "agent-d", "delivered", { target_session: "sd" }),
    ];
    const graph = buildRoomFlowGraph(items, deliveries, peers, labels, "You");
    expect(graph.nodes).toHaveLength(4);
    const nodeA = graph.nodes.find((n) => n.rawPeerId === "agent-a")!;
    const nodeB = graph.nodes.find((n) => n.rawPeerId === "agent-b")!;
    const nodeD = graph.nodes.find((n) => n.rawPeerId === "agent-d")!;
    const nodeC = graph.nodes.find((n) => n.rawPeerId === "agent-c")!;

    // A starts on the left. B, D and C stack to the right, with D above C.
    expect(nodeA.rank).toBe(0);
    expect(nodeB.rank).toBe(1);
    expect(nodeD.rank).toBe(1);
    expect(nodeC.rank).toBe(1);
    expect(nodeA.x).toBeLessThan(nodeB.x);
    expect(nodeB.x).toBe(nodeD.x);
    expect(nodeB.y).toBeLessThan(nodeD.y);
    expect(nodeD.x).toBe(nodeC.x);
    expect(nodeD.y).toBeLessThan(nodeC.y);

    // Bidirectional opposing arrows: a<->b and a<->c
    const aIdx = graph.nodes.indexOf(nodeA);
    const bIdx = graph.nodes.indexOf(nodeB);
    const dIdx = graph.nodes.indexOf(nodeD);
    const cIdx = graph.nodes.indexOf(nodeC);
    const hasEdge = (f: number, t: number) => graph.edges.find((e) => e.from === f && e.to === t);
    expect(hasEdge(aIdx, bIdx)?.bidirectional).toBe(true);
    expect(hasEdge(bIdx, aIdx)?.bidirectional).toBe(true);
    expect(hasEdge(aIdx, cIdx)?.bidirectional).toBe(true);
    expect(hasEdge(cIdx, aIdx)?.bidirectional).toBe(true);
    expect(hasEdge(aIdx, dIdx)).toBeTruthy();
    expect(hasEdge(dIdx, cIdx)).toBeTruthy();

    // Zero node bounding-box overlap
    for (let i = 0; i < graph.nodes.length; i++) {
      for (let j = i + 1; j < graph.nodes.length; j++) {
        const a = graph.nodes[i];
        const b = graph.nodes[j];
        const overlapX = a.x < b.x + FLOW_NODE_WIDTH && a.x + FLOW_NODE_WIDTH > b.x;
        const overlapY = a.y < b.y + FLOW_NODE_HEIGHT && a.y + FLOW_NODE_HEIGHT > b.y;
        expect(overlapX && overlapY).toBe(false);
      }
    }

    // traceFlowGraph terminates cleanly on cyclic graph
    const trace = traceFlowGraph(graph.nodes, aIdx);
    expect(trace.upstream.size).toBeGreaterThan(0);
    expect(trace.downstream.size).toBeGreaterThan(0);
    expect(trace.upstream.has(aIdx)).toBe(false);
    expect(trace.downstream.has(aIdx)).toBe(false);
  });

  it("marks chronology-only links as inferred and keeps explicit replies recorded", () => {
    const items = [
      msgItem("a1", "agent-a", "Start", 10, { from_session: "sa" }),
      msgItem("b1", "agent-b", "Reply", 20, { from_session: "sb", reply_to: "a1" }),
      msgItem("c1", "agent-c", "Next speaker without reply id", 30, { from_session: "sc" }),
    ];
    const graph = buildRoomFlowGraph(items, [], peers, labels, "You");
    expect(graph.edges.find((edge) => edge.from === 0 && edge.to === 1)?.inferred).toBe(false);
    expect(graph.edges.find((edge) => edge.from === 1 && edge.to === 2)?.inferred).toBe(true);
  });

  it("treats a matching delivery as recorded without a reply ID", () => {
    const items = [
      msgItem("a1", "agent-a", "Start", 10),
      msgItem("b1", "agent-b", "Worked from the delivery", 20),
    ];
    const graph = buildRoomFlowGraph(items, [delivery("d1", "a1", "agent-a", "agent-b")], peers, labels, "You");
    expect(graph.edges).toHaveLength(1);
    expect(graph.edges[0]).toMatchObject({ from: 0, to: 1, inferred: false, count: 1 });
  });

  it("routes a reply that skips a column outside the cards", () => {
    const items = [
      msgItem("a1", "agent-a", "Start", 10),
      msgItem("b1", "agent-b", "Forward", 20, { reply_to: "a1" }),
      msgItem("c1", "agent-c", "Answer", 30, { reply_to: "b1" }),
      msgItem("a2", "agent-a", "Received", 40, { reply_to: "c1" }),
    ];
    const graph = buildRoomFlowGraph(items, [], peers, labels, "You");
    expect(graph.nodes.map(({ rank }) => rank)).toEqual([0, 1, 2]);
    const returned = graph.edges.find(({ from, to }) => from === 2 && to === 0)!;
    const interveningCard = graph.nodes[1];
    expect(returned.labelY).toBeGreaterThan(0);
    expect(returned.labelY).toBeLessThan(interveningCard.y);
    expect(returned.labelX).toBeGreaterThan(interveningCard.x);
    expect(returned.labelX).toBeLessThan(interveningCard.x + FLOW_NODE_WIDTH);
  });

  it("keeps inferred turns out of the recorded handoff count", () => {
    const items = [
      msgItem("a1", "agent-a", "Start", 10),
      msgItem("b1", "agent-b", "No recorded reply", 20),
      msgItem("a2", "agent-a", "Check again", 30),
      msgItem("b2", "agent-b", "Recorded reply", 40, { reply_to: "a2" }),
      msgItem("a3", "agent-a", "Another turn", 50),
      msgItem("b3", "agent-b", "No recorded reply", 60),
    ];
    const graph = buildRoomFlowGraph(items, [], peers, labels, "You");
    expect(graph.edges.find(({ from, to }) => from === 0 && to === 1)).toMatchObject({
      inferred: false,
      count: 1,
    });
  });

  it("merges live stream into existing session node and creates delivery targets without replies", () => {
    const items: RoomItem[] = [
      msgItem("h1", "human", "Please check", 10),
      msgItem("b1", "agent-b", "Checking", 15, { from_session: "sb-1", reply_to: "h1" }),
      {
        kind: "stream",
        key: "stream-b",
        stream: {
          key: "stream-b",
          room_id: "r1",
          peer_id: "agent-b",
          session_id: "sb-1",
          text: "Running now",
          updated_at: 20,
          steps: [],
        },
        steps: [],
      },
    ];
    const deliveries: DeliveryRecord[] = [
      delivery("del-b", "h1", "human", "agent-b", "dispatched"),
      delivery("del-c", "h1", "human", "agent-c", "failed", { last_error: "timeout" }),
      delivery("del-d", "h1", "human", "agent-d", "queued"),
    ];
    const graph = buildRoomFlowGraph(items, deliveries, peers, labels, "You");
    // human + merged B (b1 + stream) + failed C + queued D = 4 nodes
    expect(graph.nodes).toHaveLength(4);
    const bNode = graph.nodes.find((n) => n.rawPeerId === "agent-b")!;
    expect(bNode.hasStreaming).toBe(true);
    expect(bNode.status).toBe("running");

    const cNode = graph.nodes.find((n) => n.rawPeerId === "agent-c")!;
    expect(cNode.status).toBe("failed");
    expect(cNode.snippet).toBe("timeout");
    expect(cNode.jumpKey).toBe("h1");

    const dNode = graph.nodes.find((n) => n.rawPeerId === "agent-d")!;
    expect(dNode.status).toBe("delivering");
  });
});
