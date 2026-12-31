import { expect, it, vi } from "vitest";
import { createHost } from "../06/S2/mount";
import { api } from "../../../src/api";
import { useRoomPeerModels } from "../../../src/features/rooms/useRoomPeerModels";

vi.mock("../../../src/api", () => ({ api: { getPeerModels: vi.fn() } }));

it("backs off per peer across room changes and caches a recovered peer", async () => {
  const host = createHost();
  let now = 1000;
  const clock = vi.spyOn(Date, "now").mockImplementation(() => now);
  const fetchModels = vi.mocked(api.getPeerModels);
  const result = {} as Awaited<ReturnType<typeof api.getPeerModels>>;
  fetchModels.mockRejectedValueOnce(new Error("offline")).mockResolvedValue(result);

  function Room({ members }: { members: string[] }) {
    useRoomPeerModels(true, members, []);
    return null;
  }

  try {
    await host.render(<Room members={["east"]} />);
    await host.render(<Room members={["west"]} />);
    await host.render(<Room members={["east", "west"]} />);
    expect(fetchModels.mock.calls.map(([id]) => id)).toEqual(["east", "west"]);

    now += 30_000;
    await host.render(<Room members={["east"]} />);
    now += 60_000;
    await host.render(<Room members={["east", "west"]} />);
    expect(fetchModels.mock.calls.map(([id]) => id)).toEqual(["east", "west", "east"]);
  } finally {
    clock.mockRestore();
  }
});
