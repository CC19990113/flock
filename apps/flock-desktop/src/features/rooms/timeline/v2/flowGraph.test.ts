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
  reply_to?: string,
  hop_count = 0,
): RoomItem {
  const message: ChatMessage = {
    id,
    room_id: "r1",
    from_peer,
    content,
    reply_to,
    hop_count,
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
  last_error?: string,
): DeliveryRecord {
  return {
    id,
    room_id: "r1",
    message_id,
    from_peer,
    target_peer,
    session_strategy: { kind: "auto" },
    status,
    attempts: 1,
    last_error,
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

describe("buildRoomFlowGraph", () => {
  it("returns empty graph for no items", () => {
    const graph = buildRoomFlowGraph([], [], peers, labels, "You");
    expect(graph.nodes).toEqual([]);
    expect(graph.edges).toEqual([]);
    expect(graph.width).toBe(0);
    expect(graph.height).toBe(0);
  });

  it("lays out a linear A -> B -> A chain across ranks 0, 1, 2", () => {
    const items = [
      msgItem("m1", "agent-a", "Step A1", 10),
      msgItem("m2", "agent-b", "Step B1", 20, "m1"),
      msgItem("m3", "agent-a", "Step A2", 30, "m2"),
    ];
    const graph = buildRoomFlowGraph(items, [], peers, labels, "You");
    expect(graph.nodes.map((n) => n.rank)).toEqual([0, 1, 2]);
    expect(graph.edges).toHaveLength(2);
    expect(graph.nodes[1].parents).toEqual([0]);
    expect(graph.nodes[2].parents).toEqual([1]);
    expect(graph.counts.completed).toBe(3);
  });

  it("supports explicit reply_to fork A -> C/D and diamond merge C/D -> A", () => {
    const items = [
      msgItem("a1", "agent-a", "Fan out", 10),
      msgItem("c1", "agent-c", "Branch C", 20, "a1"),
      msgItem("d1", "agent-d", "Branch D", 21, "a1"),
      msgItem("a2", "agent-a", "Merge", 30, "c1"),
    ];
    const graph = buildRoomFlowGraph(items, [], peers, labels, "You");
    expect(graph.nodes[1].rank).toBe(1);
    expect(graph.nodes[2].rank).toBe(1);
    expect(graph.nodes[1].y).toBe(graph.nodes[2].y);
    expect(graph.nodes[1].x).not.toBe(graph.nodes[2].x);
    expect(graph.nodes[0].y).toBeLessThan(graph.nodes[1].y);
    expect(graph.nodes[3].parents.sort()).toEqual([1, 2]);
    expect(graph.nodes[3].rank).toBe(2);
    expect(graph.nodes[3].y).toBeGreaterThan(graph.nodes[1].y);
  });

  it("infers parallel fork and diamond merge from deliveries without reply_to", () => {
    const items = [
      msgItem("a1", "agent-a", "Start both", 10),
      msgItem("c1", "agent-c", "C done", 20),
      msgItem("d1", "agent-d", "D done", 21),
      msgItem("a2", "agent-a", "Synthesized", 30),
    ];
    const deliveries = [
      delivery("del-1", "a1", "agent-a", "agent-c"),
      delivery("del-2", "a1", "agent-a", "agent-d"),
      delivery("del-3", "c1", "agent-c", "agent-a"),
      delivery("del-4", "d1", "agent-d", "agent-a"),
    ];
    const graph = buildRoomFlowGraph(items, deliveries, peers, labels, "You");
    expect(graph.nodes[1].parents).toEqual([0]);
    expect(graph.nodes[2].parents).toEqual([0]);
    expect(graph.nodes[1].rank).toBe(1);
    expect(graph.nodes[2].rank).toBe(1);
    expect(graph.nodes[3].parents.sort()).toEqual([1, 2]);
    expect(graph.nodes[3].rank).toBe(2);
  });

  it("lays out A -> B -> A -> C/D -> B/A with zero overlaps and clean trace", () => {
    const items = [
      msgItem("a1", "agent-a", "Kickoff", 10),
      msgItem("b1", "agent-b", "Plan", 20),
      msgItem("a2", "agent-a", "Dispatch C and D", 30),
      msgItem("c1", "agent-c", "C work", 40),
      msgItem("d1", "agent-d", "D work", 41),
      msgItem("b2", "agent-b", "B review", 50),
      msgItem("a3", "agent-a", "A summary", 51),
    ];
    const deliveries = [
      delivery("d-a1-b", "a1", "agent-a", "agent-b"),
      delivery("d-b1-a", "b1", "agent-b", "agent-a"),
      delivery("d-a2-c", "a2", "agent-a", "agent-c"),
      delivery("d-a2-d", "a2", "agent-a", "agent-d"),
      delivery("d-c1-b", "c1", "agent-c", "agent-b"),
      delivery("d-d1-b", "d1", "agent-d", "agent-b"),
      delivery("d-c1-a", "c1", "agent-c", "agent-a"),
      delivery("d-d1-a", "d1", "agent-d", "agent-a"),
    ];
    const graph = buildRoomFlowGraph(items, deliveries, peers, labels, "You");
    expect(graph.nodes).toHaveLength(7);
    expect(graph.nodes[0].rank).toBe(0);
    expect(graph.nodes[1].rank).toBe(1);
    expect(graph.nodes[2].rank).toBe(2);
    // C/D parallel side-by-side (same row y, distinct x)
    expect(graph.nodes[3].rank).toBe(3);
    expect(graph.nodes[4].rank).toBe(3);
    expect(graph.nodes[3].y).toBe(graph.nodes[4].y);
    expect(graph.nodes[3].x).not.toBe(graph.nodes[4].x);
    // B/A parallel downstream below C/D
    expect(graph.nodes[5].rank).toBe(4);
    expect(graph.nodes[6].rank).toBe(4);
    expect(graph.nodes[5].y).toBe(graph.nodes[6].y);
    expect(graph.nodes[5].x).not.toBe(graph.nodes[6].x);
    expect(graph.nodes[0].y).toBeLessThan(graph.nodes[1].y);
    expect(graph.nodes[1].y).toBeLessThan(graph.nodes[2].y);
    expect(graph.nodes[2].y).toBeLessThan(graph.nodes[3].y);
    expect(graph.nodes[3].y).toBeLessThan(graph.nodes[5].y);

    // Zero bounding-box overlap between any pair of nodes
    for (let i = 0; i < graph.nodes.length; i++) {
      for (let j = i + 1; j < graph.nodes.length; j++) {
        const a = graph.nodes[i];
        const b = graph.nodes[j];
        const overlapX = a.x < b.x + FLOW_NODE_WIDTH && a.x + FLOW_NODE_WIDTH > b.x;
        const overlapY = a.y < b.y + FLOW_NODE_HEIGHT && a.y + FLOW_NODE_HEIGHT > b.y;
        expect(overlapX && overlapY).toBe(false);
      }
    }

    // All edge paths are valid downward SVG Bézier curves ending with V segment
    for (const edge of graph.edges) {
      expect(edge.path.startsWith("M")).toBe(true);
      expect(edge.path).toContain("C");
      expect(edge.path).toMatch(/V[\d.-]+$/);
    }

    // Trace upstream & downstream from C (index 3)
    const trace = traceFlowGraph(graph.nodes, 3);
    expect([...trace.upstream].sort()).toEqual([0, 1, 2]);
    expect([...trace.downstream].sort()).toEqual([5, 6]);
  });

  it("attaches synthetic delivery frontier nodes and live streaming nodes", () => {
    const items: RoomItem[] = [
      msgItem("h1", "human", "Please check", 10),
      {
        kind: "stream",
        key: "stream-b",
        stream: {
          key: "stream-b",
          room_id: "r1",
          peer_id: "agent-b",
          session_id: "s1",
          text: "Running now",
          updated_at: 20,
          steps: [],
        },
        steps: [],
      },
    ];
    const deliveries: DeliveryRecord[] = [
      delivery("del-b", "h1", "human", "agent-b", "dispatched"),
      delivery("del-c", "h1", "human", "agent-c", "failed", "timeout"),
      delivery("del-d", "h1", "human", "agent-d", "queued"),
    ];
    const graph = buildRoomFlowGraph(items, deliveries, peers, labels, "You");
    // h1 + live stream B + synthetic failed C + synthetic delivering D
    expect(graph.nodes).toHaveLength(4);
    const streamNode = graph.nodes.find((n) => n.kind === "stream");
    expect(streamNode?.status).toBe("running");
    expect(streamNode?.parents).toEqual([0]);

    const deliveryNodes = graph.nodes.filter((n) => n.kind === "delivery");
    expect(deliveryNodes).toHaveLength(2);
    const failedNode = deliveryNodes.find((n) => n.rawPeerId === "agent-c");
    expect(failedNode?.status).toBe("failed");
    expect(failedNode?.snippet).toBe("timeout");
    expect(failedNode?.jumpKey).toBe("h1");
    const waitingNode = deliveryNodes.find((n) => n.rawPeerId === "agent-d");
    expect(waitingNode?.status).toBe("delivering");

    // Source message h1 reflects highest-priority failure status
    expect(graph.nodes[0].status).toBe("failed");
  });
});
