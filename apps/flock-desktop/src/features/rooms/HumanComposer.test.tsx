import { act } from "react";
import { expect, it, vi } from "vitest";
import { api } from "@/api";
import { keyboardHost } from "../../../tests/ui/shared/keyboardHost";
import type { HumanMessageRequest, Room } from "@/types";
import { HumanComposer } from "./HumanComposer";
import { createRoomInteraction } from "./timeline/v2/roomCoord";

const room: Room = { id: "r", title: "Review", members: ["a", "b"], created_at: 1, updated_at: 1 };

async function mount() {
  const ui = await keyboardHost();
  const state = createRoomInteraction();
  const preview = vi.fn(async (id: string, body: HumanMessageRequest) => ({
    room_id: id, op_id: body.op_id, reply_strategy: body.reply_strategy ?? "single",
    targets: (body.targets ?? ["a"]).map(peer_id => ({ peer_id, session_strategy: { kind: "auto" as const } })),
    fingerprint: "approved", mentioned_peers: [], quoted_peer: null,
  }));
  const send = vi.fn(async () => {});
  const render = (current = room, active = state, allowed = true) => ui.render(
    <HumanComposer key={current.id} room={current} interaction={active} allowed={allowed}
      locale="en" onPreview={preview} onSend={send} />,
  );
  await render();
  async function type(text: string) {
    const input = ui.nodes("textarea")[0];
    input.value = text;
    await ui.fire(input, "input");
  }
  return { ui, render, state, preview, send, type };
}

it("S01 keeps old rooms read-only until explicitly enabled and never sends from Enter", async () => {
  const { ui, render, state, preview, send, type } = await mount();
  expect(ui.nodes("textarea")).toHaveLength(0);
  await render(room, state, false);
  expect(ui.button("Enable interaction").hasAttribute("disabled")).toBe(true);
  await render();
  await ui.click("Enable interaction");
  await type("Review");
  await ui.press(ui.nodes("textarea")[0], "Enter");
  await ui.click("Read only");
  expect(ui.nodes("textarea")).toHaveLength(0);
  expect(preview).not.toHaveBeenCalled();
  expect(send).not.toHaveBeenCalled();
});

it("S02 shows the Hub's target list and requires a new preview after a membership change", async () => {
  const { ui, render, preview, send, type } = await mount();
  await ui.click("Enable interaction");
  await type("@a Review");
  await ui.click("Preview");
  expect(preview.mock.calls[0][1]).toMatchObject({ content: "@a Review", reply_strategy: "single" });
  expect(ui.container.textContent).toContain("Recipients");
  expect(send).not.toHaveBeenCalled();
  await render({ ...room, members: ["a", "c"] });
  expect(ui.button("Confirm send")).toBeUndefined();
  expect(ui.container.textContent).toContain("changed");
  await ui.click("Preview");
  await ui.click("Confirm send");
  expect(preview).toHaveBeenCalledTimes(3);
  expect(send).toHaveBeenCalledWith("r", { ...preview.mock.calls[1][1], preview_fingerprint: "approved" }, '["a","c"]', expect.any(AbortSignal));
  expect(ui.nodes("textarea")[0].value).toBe("");
});

it("S07 isolates room and scope drafts, keeps the exact operation on failure, and rotates it on edit", async () => {
  const { ui, render, state, send, type } = await mount();
  await ui.click("Enable interaction");
  await type("First");
  await ui.click("Preview");
  send.mockRejectedValueOnce(new Error("Unconfirmed"));
  await ui.click("Confirm send");
  expect(ui.container.textContent).toContain("Unconfirmed");
  const op = state.getSnapshot().draft.op_id;
  await render({ ...room, id: "b" }, createRoomInteraction());
  expect(ui.nodes("textarea")).toHaveLength(0);
  await render(room, createRoomInteraction());
  expect(ui.nodes("textarea")).toHaveLength(0);
  await render();
  expect(ui.nodes("textarea")[0].value).toBe("First");
  await ui.click("Preview");
  send.mockRejectedValueOnce(new Error("Unconfirmed"));
  await ui.click("Confirm send");
  expect(send.mock.calls[1].slice(0, 3)).toEqual(send.mock.calls[0].slice(0, 3));
  await type("Edited");
  expect(state.getSnapshot().draft.op_id).not.toBe(op);
});

it.each(["all", "mention_only"])("S02 rechecks %s and blocks changes even without a room event", async strategy => {
  const { ui, type, preview, send } = await mount();
  await ui.click("Enable interaction");
  await type("@a");
  const select = ui.nodes("select")[0];
  select.value = strategy;
  await ui.fire(select, "change");
  await ui.click("Preview");
  expect(preview.mock.calls[0][1].reply_strategy).toBe(strategy);
  const original = await preview.mock.results[0].value;
  preview.mockResolvedValueOnce({ ...original, fingerprint: "different" });
  await ui.click("Confirm send");
  expect(ui.button("Confirm send")).toBeUndefined();
  expect(send).not.toHaveBeenCalled();
});

it("S02 does not offer to confirm an empty list", async () => {
  const { ui, type, preview } = await mount();
  await ui.click("Enable interaction");
  await type("Review");
  preview.mockResolvedValueOnce({ room_id: "r", op_id: "op", reply_strategy: "single", targets: [],
    fingerprint: "empty", mentioned_peers: [], quoted_peer: null });
  await ui.click("Preview");
  expect(ui.button("Confirm send")).toBeUndefined();
});

it("S07 drops an obsolete preview when returning to the room", async () => {
  const { ui, render, preview, type } = await mount();
  await ui.click("Enable interaction");
  await type("Test");
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const original = preview.getMockImplementation()!;
  preview.mockImplementationOnce(async (...args) => {
    await pending;
    return original(...args);
  });
  await ui.click("Preview");
  await render({ ...room, id: "b" }, createRoomInteraction());
  await render();
  await act(async () => finish());
  expect(ui.button("Confirm send")).toBeUndefined();
  expect(ui.nodes("textarea")[0].value).toBe("Test");
});

it("keeps attachments and the reply on the same preview and confirmed operation", async () => {
  const { ui, state, preview, send } = await mount();
  const attachment = { name: "note.txt", mime_type: "text/plain", uri: "room-note" };
  vi.spyOn(api, "uploadRoomAttachment").mockResolvedValue({ ...attachment, size_bytes: 1, preview_url: "" });
  await ui.click("Enable interaction");
  await act(async () => state.edit({ reply_to: "source" }));
  const input = ui.nodes("input").find(node => node.type === "file" || node.getAttribute("type") === "file")!;
  Object.assign(input, { files: [new File(["a"], "note.txt")] });
  await ui.fire(input, "change");
  await ui.click("Preview");
  expect(preview.mock.calls[0][1]).toMatchObject({ attachments: [attachment], reply_to: "source" });
  await ui.click("Confirm send");
  expect(send).toHaveBeenCalledWith("r", expect.objectContaining({
    ...preview.mock.calls[0][1], preview_fingerprint: "approved",
  }), expect.any(String), expect.any(AbortSignal));
});

it("S07 locks two same-tick confirms to one submission", async () => {
  const { ui, type, send } = await mount();
  await ui.click("Enable interaction");
  await type("Review");
  await ui.click("Preview");
  const confirm = ui.button("Confirm send");
  await act(async () => { confirm.click(); confirm.click(); });
  expect(send).toHaveBeenCalledOnce();
});
