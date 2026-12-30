import { act } from "react";
import { expect, it, vi } from "vitest";
import { createHost } from "../06/S2/mount";
import { useUpdates } from "../../../src/runtime/updates";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../../../src/api", () => ({ isTauriEnv: () => true }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => {} }));

it("retries a sync that failed offline once the backend returns", async () => {
  const host = createHost();
  Object.assign(host.win, { setTimeout: vi.fn(), clearTimeout: vi.fn() });
  const sync = Promise.withResolvers<unknown>();
  invoke.mockReturnValueOnce(sync.promise).mockResolvedValue({ ran: false });
  const options = {
    navigate: vi.fn(), refreshFederation: vi.fn(), refreshHarnesses: vi.fn(),
    t: {} as Parameters<typeof useUpdates>[0]["t"],
  };
  function Screen({ online }: { online: boolean }) {
    useUpdates({ ...options, online });
    return null;
  }
  await host.render(<Screen online />);
  await vi.dynamicImportSettled();
  expect(invoke).toHaveBeenCalledExactlyOnceWith("run_post_update_sync");
  await host.render(<Screen online={false} />);
  await act(async () => sync.reject(new Error("offline")));
  await host.render(<Screen online />);
  await vi.dynamicImportSettled();
  expect(invoke).toHaveBeenCalledTimes(2);
  await host.render(<Screen online={false} />);
  await host.render(<Screen online />);
  await vi.dynamicImportSettled();
  expect(invoke).toHaveBeenCalledTimes(2);
});
