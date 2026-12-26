import { describe, expect, it, vi } from "vitest";
import {
  createDeliveryLock, resolveHit, restoreAnchor,
} from "../../../../src/features/rooms/timeline/model";
import {
  anchorCases, expanded, historyError, otherRoomId, outside, reading, recent,
  retries, roomId, searchCases,
} from "./cases";

describe("resolveHit", () => {
  it.each(searchCases)("resolves the $rank-th newest message", ({ hit, requests, index }) => {
    const first = resolveHit(hit, recent);
    const expand = first.kind === "expand";
    expect(expand ? [first.limit] : []).toEqual(requests);
    if (expand) expect(first.roomId).toBe(roomId);

    const result = expand ? resolveHit(hit, expanded) : first;
    if (index === null) {
      expect(result.kind).toBe("standalone");
      if (result.kind !== "standalone") return;
      expect(result.limitedContext).toBe(true);
      expect(result.hit).toBe(hit);
      expect(result.hit.message.content).not.toBe(hit.snippet);
      expect(result.hit.message.attachments).toEqual([{ name: "file-501.txt" }]);
      expect(expanded.messages).toHaveLength(500);
      expect(expanded.messages.some(m => m.id === hit.message.id)).toBe(false);
    } else {
      expect(result.kind).toBe("located");
      if (result.kind !== "located") return;
      expect(result.index).toBe(index);
      expect(result.message).toBe((expand ? expanded : recent).messages[index]);
      expect(result.message.id).toBe(hit.message.id);
    }
  });

  it("prefers an already loaded message even beyond the default window", () => {
    const current = { ...outside.message, content: "Updated locally" };
    const result = resolveHit(outside, { ...recent, messages: [current, ...recent.messages] });
    expect(result).toEqual({ kind: "located", index: 0, message: current });
  });

  it("never treats a different room's same ID or 500 limit as the destination", () => {
    const foreign = { ...outside.message, room_id: otherRoomId };
    const request = { kind: "expand", roomId, limit: 500 };
    expect(resolveHit(outside, { roomId: otherRoomId, limit: 500, messages: [foreign] }))
      .toEqual(request);
    expect(resolveHit(outside, { ...recent, messages: [foreign] })).toEqual(request);
  });

  it("distinguishes a failed expansion from a confirmed short or empty history", () => {
    const failed = { ...recent, error: historyError };
    expect(resolveHit(outside, failed)).toEqual({ kind: "error", error: historyError, hit: outside });
    expect(resolveHit(searchCases[0].hit, failed).kind).toBe("located");
    expect(resolveHit(outside, { ...expanded, messages: [] })).toEqual({
      kind: "standalone", hit: outside, limitedContext: true,
    });
  });
});

describe("restoreAnchor", () => {
  const layout = { roomId, clientHeight: 400, scrollHeight: 1_000, topById: new Map([["m42", 580]]) };

  it.each(anchorCases)("keeps reading position on $event", ({ height, top, expected }) => {
    const topById = new Map([["unrelated", 900]]);
    if (top !== undefined) topById.set("m42", top);
    expect(restoreAnchor(reading, { ...layout, scrollHeight: height, topById }))
      .toEqual({ scrollTop: expected, followBottom: false });
  });

  it("follows appends only in bottom mode and can resume following explicitly", () => {
    const grown = { ...layout, scrollHeight: 1_200 };
    expect(restoreAnchor(null, layout)).toEqual({ scrollTop: 600, followBottom: true });
    expect(restoreAnchor(reading, grown).followBottom).toBe(false);
    expect(restoreAnchor(null, grown)).toEqual({ scrollTop: 800, followBottom: true });
  });

  it("isolates room anchors on a round trip, even with identical row IDs", () => {
    const other = { ...layout, roomId: otherRoomId };
    expect(restoreAnchor(reading, other)).toEqual({ scrollTop: 600, followBottom: true });
    expect(restoreAnchor({ roomId: otherRoomId, scrollTop: 90 }, other).scrollTop).toBe(90);
    expect(restoreAnchor(reading, layout)).toEqual({ scrollTop: 592.5, followBottom: false });
  });

  it("clamps the start of a row that moved above the saved viewport offset", () => {
    const anchor = { ...reading, row: { id: "m42", offset: 20 } };
    expect(restoreAnchor(anchor, { ...layout, topById: new Map([["m42", 0]]) }))
      .toEqual({ scrollTop: 0, followBottom: false });
  });
});

describe("createDeliveryLock", () => {
  it("rejects duplicate retry and cancel, while a second ID can fail and retry independently", async () => {
    const { first, second, failure, expectedWrites } = retries;
    const lock = createDeliveryLock();
    let completeFirst!: () => void;
    let failSecond!: (error: Error) => void;
    const a = new Promise<void>(resolve => { completeFirst = resolve; });
    const b = new Promise<void>((_, reject) => { failSecond = reject; });
    const retry = vi.fn((id: string) => id === first ? a : b);
    const cancel = vi.fn(async () => {});

    const pendingA = lock.run(first, retry);
    const duplicate = lock.run(first, retry);
    const conflict = lock.run(first, cancel);
    const pendingB = lock.run(second, retry);
    expect(lock.isBusy(first)).toBe(true);
    expect(lock.isBusy(second)).toBe(true);
    expect(retry).toHaveBeenCalledTimes(2);
    expect(cancel).not.toHaveBeenCalled();
    await expect(duplicate).resolves.toBe(false);
    await expect(conflict).resolves.toBe(false);

    failSecond(failure);
    await expect(pendingB).rejects.toBe(failure);
    expect(lock.isBusy(second)).toBe(false);
    expect(lock.isBusy(first)).toBe(true);
    retry.mockResolvedValueOnce(undefined);
    await expect(lock.run(second, retry)).resolves.toBe(true);
    expect(retry.mock.calls.map(([id]) => id)).toEqual(expectedWrites);
    completeFirst();
    await expect(pendingA).resolves.toBe(true);
    expect(lock.isBusy(first)).toBe(false);
  });

  it("acquires before invoking the action and releases even on a synchronous throw", async () => {
    const lock = createDeliveryLock();
    const action = vi.fn(async () => {});
    await expect(lock.run(retries.first, id => {
      void lock.run(id, action);
      throw retries.failure;
    })).rejects.toBe(retries.failure);
    expect(action).not.toHaveBeenCalled();
    await expect(lock.run(retries.first, action)).resolves.toBe(true);
    expect(action).toHaveBeenCalledExactlyOnceWith(retries.first);
  });
});
