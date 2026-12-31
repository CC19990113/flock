import { act } from "react";
import { expect, it, vi } from "vitest";
import { createHost } from "../06/S2/mount";
import { useFirstMessage } from "../../../src/features/rooms/useFirstMessage";

it("keeps a failed first message with the original room and retries only the send", async () => {
  const host = createHost();
  const send = vi.fn().mockRejectedValueOnce(new Error("offline")).mockResolvedValue(undefined);
  let state!: ReturnType<typeof useFirstMessage>;
  function Screen({ id }: { id: string }) {
    state = useFirstMessage(id, send);
    return null;
  }
  await host.render(<Screen id="first" />);
  await act(async () => { await state.sendFirst("first", "Welcome"); });
  expect(state.failedText).toBe("Welcome");
  await host.render(<Screen id="second" />);
  expect(state.failedText).toBeUndefined();
  await host.render(<Screen id="first" />);
  await act(async () => { await state.sendFirst("first", state.failedText); });
  expect(send).toHaveBeenCalledTimes(2);
  expect(send).toHaveBeenLastCalledWith("first", expect.objectContaining({ content: "Welcome", room_id: "first" }));
  expect(state.failedText).toBeUndefined();
});
