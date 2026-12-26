import { expect, it } from "vitest";
import { selectPairQueue } from "../../../../src/features/federation/pair/model";
import { both, federation, hub, incoming, longQueue, nowMs, outgoing, snapshots } from "./cases";

const empty = { incoming: [], outgoing: [] };
const noStatusRows = { pending_pair_requests: [], hubs: [] };

it("returns an empty queue for two confirmed empty lists", () => {
  expect(selectPairQueue(empty, noStatusRows, nowMs)).toEqual([]);
});

it("retains eight requests each way with stable keys even on timestamp ties and reorder", () => {
  const { requests, expectedKeys } = longQueue;
  const reversed = {
    incoming: [...requests.incoming].reverse(),
    outgoing: [...requests.outgoing].reverse(),
  };
  const rows = selectPairQueue(reversed, noStatusRows, nowMs);
  expect(rows.map(row => row.key)).toEqual(expectedKeys);
  expect(rows).toEqual(selectPairQueue(requests, noStatusRows, nowMs));
  expect(reversed.incoming[0].request_id).toBe("7");
  expect(reversed.outgoing[0].request_id).toBe("7");
});

it("distinguishes direction on identical IDs and associates only by remote node identity", () => {
  const rows = selectPairQueue(both, federation, nowMs);
  expect(rows).toHaveLength(2);
  expect(rows[0]).toMatchObject({
    key: "incoming:shared", direction: "incoming", requestId: "shared",
    nodeId: "node-a", hubId: "hub-a", needsDecision: true,
    name: "Studio", os: "macOS", ip: "192.0.2.1", url: incoming.from_url,
    verificationCode: "000123", error: null, expiresAt: incoming.expires_at,
  });
  expect(rows[1]).toMatchObject({
    key: "outgoing:shared", direction: "outgoing", requestId: "shared",
    nodeId: "node-b", hubId: "hub-b", needsDecision: false,
    name: "Studio", os: "Windows", ip: null, url: outgoing.target_url,
    verificationCode: "000456", error: null, expiresAt: outgoing.expires_at,
  });
});

it("never guesses an ambiguous or missing Hub from matching names, URLs or Hub IDs", () => {
  const hubs = [hub, { ...hub, id: "duplicate" }, { ...hub, id: "node-b", remote_node_id: null }];
  const rows = selectPairQueue(both, { ...federation, hubs }, nowMs);
  expect(rows.map(row => row.hubId)).toEqual([null, null]);
});

it("does not turn an outgoing tracker with extra sender metadata into an approval", () => {
  const tracker = { ...outgoing, from_node_id: "node-a" };
  const rows = selectPairQueue({ ...empty, outgoing: [tracker] }, federation, nowMs);
  expect(rows).toHaveLength(2);
  expect(rows[1]).toMatchObject({ key: "outgoing:shared", hubId: "hub-b", needsDecision: false });
});

it("includes pending requests outside history without reviving a decided request", () => {
  const pending = { ...incoming, request_id: "fresh" };
  const requests = { ...empty, incoming: [{ ...incoming, status: "approved" as const }] };
  const rows = selectPairQueue(requests, {
    ...federation, pending_pair_requests: [incoming, pending, pending],
  }, nowMs);
  expect(rows.map(row => [row.key, row.status, row.needsDecision])).toEqual([
    ["incoming:fresh", "pending", true],
    ["incoming:shared", "approved", false],
  ]);
});

it("expires an incoming decision at the deadline without mutating the pending snapshot", () => {
  const rows = selectPairQueue(empty, federation, incoming.expires_at);
  expect(rows[0]).toMatchObject({ key: "incoming:shared", status: "expired", needsDecision: false });
  expect(incoming.status).toBe("pending");
});

it.each(snapshots)("maps outgoing $status at $at to $expected and retains diagnostics", ({
  status, at, expected,
}) => {
  const tracker = { ...outgoing, status, error: "No response from remote node" };
  const rows = selectPairQueue({ ...empty, outgoing: [tracker] }, noStatusRows, at);
  expect(rows[0]).toMatchObject({
    key: "outgoing:shared", status: expected, error: tracker.error, needsDecision: false,
  });
});
