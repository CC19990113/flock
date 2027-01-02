import type { ReactNode } from "react";
import { expect, it, vi } from "vitest";
import { RoomGoalDialog } from "@/features/rooms/overview/RoomGoalDialog";
import type { ChatMessage, Room } from "@/types";
import { keyboardHost } from "../shared/keyboardHost";

// The node host does not implement Radix's portal and focus trap.
vi.mock("@/components/ui/Dialog", () => {
  const pass = ({ children }: { children: ReactNode }) => children;
  return {
    DialogRoot: pass, DialogContent: pass, DialogHeader: pass, DialogTitle: pass,
    DialogDescription: pass, DialogFooter: pass,
  };
});
vi.mock("sonner", () => ({ toast: { success: vi.fn() } }));

it("T19 links only an explicitly selected live Human request and blocks a stale selection", async () => {
  const ui = await keyboardHost();
  const room: Room = {
    id: "R", title: "Project", created_at: 1, updated_at: 1,
    members: ["human", "claude"], default_cwd: "/project",
  };
  const request: ChatMessage = {
    room_id: "R", id: "first", request_id: "first", from_peer: "human", content: "Inspect",
    created_at: 1, attachments: [], hop_count: 0, channel_id: "review",
  };
  const create = vi.fn(async () => {});
  const render = (stopped = false) => ui.render(
    <RoomGoalDialog room={room} zh={false} disabled={false} onCreate={create} onClose={vi.fn()}
      messages={[
        { ...request, request_stopped: stopped },
        { ...request, id: "more" },
        { ...request, id: "old", request_id: undefined },
        { ...request, id: "foreign", request_id: "foreign", room_id: "S" },
        { ...request, id: "ai", request_id: "ai", from_peer: "claude" },
      ]} />,
  );
  await render();
  const picker = ui.nodes("select")[0];
  expect(picker.options.map(o => o.textContent)).toEqual([
    "Create a standalone goal", "review · Inspect · first",
  ]);
  picker.value = "first";
  await ui.fire(picker, "change");
  for (const input of [ui.nodes("input")[0], ui.nodes("textarea")[0]]) {
    input.value = "Inspect";
    await ui.fire(input, "input");
  }
  await render(true);
  expect(ui.button("Create Goal DAG").hasAttribute("disabled")).toBe(true);
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(create).not.toHaveBeenCalled();
  await render();
  await ui.fire(ui.nodes("form")[0], "submit");
  expect(create).toHaveBeenCalledWith("R", expect.objectContaining({
    request_id: "first", workspace_path: "/project",
    tasks: [expect.objectContaining({ assignee_peer: "claude", instruction: "Inspect" })],
  }));
});
