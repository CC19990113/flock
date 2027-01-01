import { act } from "react";
import { describe, expect, it, vi } from "vitest";
import { RoomSummaryPanel, type RoomSummaryPanelProps } from "../../../src/features/rooms/RoomSummaryPanel";
import { api } from "../../../src/api";
import { room, message } from "../shared/data";
import { keyboardHost } from "../shared/keyboardHost";

vi.mock("../../../src/api", () => ({ api: { getRoomMessage: vi.fn() } }));
const summary = { content: "Conclusion: fixed membership. Unresolved: remote sync.", revision: "v1", updated_by: "chatgpt", updated_at: 1000, source_message_id: "evidence" };
const fixture = { ...room, summary };
async function setup(patch: Partial<RoomSummaryPanelProps> = {}) {
  const ui = await keyboardHost();
  const props: RoomSummaryPanelProps = { room: fixture, locale: "en", messages: [], onPublish: vi.fn().mockResolvedValue(undefined), onSource: vi.fn(), ...patch };
  const render = (next: Partial<RoomSummaryPanelProps> = {}) => { Object.assign(props, next); return ui.render(<RoomSummaryPanel key={props.room.id} {...props} />); };
  await render();
  return { ...ui, props, render, text: () => ui.container.textContent };
}
describe("room result panel", () => {
  it("shows an explicit empty state, author, new-discussion notice and collapses", async () => {
    const ui = await setup({ room, locale: "zh-CN" });
    expect(ui.text()).toContain("尚无汇总");
    await ui.render({ room: fixture, messages: [{ ...message, created_at: 1001 }] });
    expect(ui.text()).toContain("chatgpt");
    expect(ui.text()).toContain("汇总后有新讨论");
    await ui.fire(ui.nodes("button").find(n => n.attrs.has("aria-expanded"))!, "click");
    expect(ui.text()).not.toContain(summary.content);
  });
  it("publishes explicitly with the previous revision and clears with concurrency protection", async () => {
    const ui = await setup();
    await ui.click("Edit");
    await ui.click("Save");
    expect(ui.props.onPublish).toHaveBeenCalledWith(room.id, { content: summary.content, expected_revision: "v1", source_message_id: "evidence" });
    await ui.click("Edit");
    await ui.click("Clear");
    expect(ui.props.onPublish).toHaveBeenLastCalledWith(room.id, { content: "", expected_revision: "v1", source_message_id: null });
  });
  it("preserves an edit and blocks overwriting a result changed by another member", async () => {
    const ui = await setup();
    await ui.click("Edit");
    await ui.render({ room: { ...fixture, summary: { ...summary, revision: "v2", content: "Other member's result" } } });
    expect(ui.text()).toContain("The result has changed");
    expect(ui.button("Save").attrs.has("disabled")).toBe(true);
    expect(ui.props.onPublish).not.toHaveBeenCalled();
    await ui.click("Reload");
    await ui.click("Save");
    expect(ui.props.onPublish).toHaveBeenCalledWith(room.id, expect.objectContaining({ content: "Other member's result", expected_revision: "v2" }));
  });
  it("does not jump back to an old room when a source request finishes late", async () => {
    let finish!: (value: typeof message) => void;
    vi.mocked(api.getRoomMessage).mockReturnValue(new Promise(resolve => { finish = resolve; }));
    const ui = await setup();
    await ui.click("View source");
    expect(api.getRoomMessage).toHaveBeenCalledWith(room.id, "evidence");
    await ui.render({ room: { ...room, id: "other-room" } });
    await act(async () => { finish({ ...message, id: "evidence", room_id: room.id }); });
    expect(ui.props.onSource).not.toHaveBeenCalled();
    expect(ui.text()).toContain("No result yet");
  });
  it("reports failed saves and leaves the draft open for retry", async () => {
    const ui = await setup({ onPublish: vi.fn().mockRejectedValue(new Error("revision conflict")) });
    await ui.click("Edit"); await ui.click("Save");
    expect(ui.role("alert")[0].textContent).toBe("revision conflict");
    expect(ui.nodes("textarea")).toHaveLength(1);
  });
  it("does not close the new room's editor when an old save finishes", async () => {
    const pending = Promise.withResolvers<void>();
    const ui = await setup({ onPublish: vi.fn().mockReturnValue(pending.promise) });
    await ui.click("Edit");
    await ui.click("Save");
    await ui.render({ room: { ...room, id: "other-room" } });
    await ui.click("Add result");
    await act(async () => pending.resolve());
    expect(ui.nodes("textarea")).toHaveLength(1);
    expect(ui.props.onPublish).toHaveBeenCalledTimes(1);
    expect(ui.props.onPublish).toHaveBeenCalledWith(room.id, expect.anything());
  });
});
