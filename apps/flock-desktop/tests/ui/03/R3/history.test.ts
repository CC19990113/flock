import { afterEach, expect, it, vi } from "vitest";
import { api } from "../../../../src/api";
import type { MessageWorkRecordResponse } from "../../../../src/types";
import { createHistoryStore, InvalidRecord } from "../../../../src/features/rooms/record/view/history";
import { text } from "./cases";

const data = { available: true, steps: [text] };
const stores: ReturnType<typeof createHistoryStore>[] = [];
function history() {
  const store = createHistoryStore("room");
  stores.push(store);
  return store;
}
afterEach(() => {
  for (const store of stores.splice(0)) store.dispose();
});

it("reads only on demand, joins concurrent reads and retries a failed history request", async () => {
  const read = vi.spyOn(api, "getMessageWorkRecord")
    .mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce(data);
  const store = history();
  expect(read).not.toHaveBeenCalled();
  const first = store.refresh("final");
  expect(store.refresh("final")).toBe(first);
  await first;
  expect(read).toHaveBeenCalledTimes(1);
  expect(read).toHaveBeenCalledWith("room", "final");
  const failed = store.getSnapshot("final");
  expect(failed.status).toBe("error");
  expect(failed.error?.message).toBe("offline");
  await failed.retry();
  expect(store.getSnapshot("final")).toMatchObject({ status: "ready", data, error: null });
  expect(read).toHaveBeenCalledTimes(2);
});

it("preserves a confirmed empty reply and its note", async () => {
  const empty = { available: false, steps: [], note: "No source session" };
  vi.spyOn(api, "getMessageWorkRecord").mockResolvedValueOnce(empty);
  const store = history();
  await store.refresh("final");
  expect(store.getSnapshot("final")).toMatchObject({ status: "empty", data: empty });
});

it.each([
  { available: true, steps: null },
  { available: true, steps: [{ ...text, kind: "unknown" }] },
  { available: true, steps: [{ ...text, text: {} }] },
  { available: true, steps: [null] },
  { available: false, steps: [], note: 42 },
])("rejects a damaged history response without erasing the last good snapshot %#", async malformed => {
  vi.spyOn(api, "getMessageWorkRecord").mockResolvedValueOnce(data)
    .mockResolvedValueOnce(malformed as unknown as MessageWorkRecordResponse);
  const store = history();
  await store.refresh("final");
  await store.refresh("final");
  const result = store.getSnapshot("final");
  expect(result.status).toBe("error");
  expect(result.error).toBeInstanceOf(InvalidRecord);
  expect(result.data).toEqual(data);
});

it("does not deliver a late read after its record was disposed", async () => {
  let resolve!: (result: MessageWorkRecordResponse) => void;
  const delayed = new Promise<MessageWorkRecordResponse>(done => { resolve = done; });
  const read = vi.spyOn(api, "getMessageWorkRecord").mockReturnValueOnce(delayed);
  const store = history();
  const listener = vi.fn();
  store.subscribe("old", listener);
  const pending = store.refresh("old");
  await Promise.resolve();
  expect(read).toHaveBeenCalledOnce();
  store.dispose();
  listener.mockClear();
  resolve(data);
  await pending;
  expect(listener).not.toHaveBeenCalled();
});
