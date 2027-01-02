import "../../shared/reactInputHost";
import { type ReactNode } from "react";
import { expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { api } from "../../../../src/api";
import { SessionGraphView } from "../../../../src/components/SessionGraphView";
import { SendMemoryDialog, MEMORY_MESSAGE_MAX_BYTES } from "../../../../src/components/memory/SendMemoryDialog";
import { useDialogFocus } from "../../../../src/components/ui/focus";
import { peer, room } from "../../shared/data";
import { keyboardHost } from "../../shared/keyboardHost";
import { recall, timeline, windowPage } from "./cases";

// The settings shell imports react-dom/client via MigrationSection. Let
// keyboardHost install its document before React detects input support.
vi.mock("../../../../src/app/SettingsCenter", () => ({
  useSettingsCenter: () => ({ openSettings: vi.fn() }),
}));
vi.mock("../../../../src/components/ui/Tooltip", () => ({
  UiTooltip: ({ children }: { children: ReactNode }) => children,
  UiTooltipProvider: ({ children }: { children: ReactNode }) => children,
}));
vi.mock("../../../../src/components/Dropdown", () => ({
  SelectDropdown: ({ ariaLabel, id }: { ariaLabel: string; id: string }) =>
    <button role="combobox" id={id} aria-label={ariaLabel} />,
}));
// Keep the actual workbench, form, and callbacks mounted without a Radix portal in Node.
vi.mock("../../../../src/components/ui/Dialog", () => ({
  ModalDialog: ({ open, children, title, footer }: {
    open: boolean; children: ReactNode; title: ReactNode; footer: ReactNode;
  }) => open ? <div role="dialog" aria-modal="true">{title}{children}{footer}</div> : null,
}));

async function workbench() {
  const ui = await keyboardHost();
  const sessions = vi.fn();
  vi.spyOn(api, "sessionGraphStatus").mockResolvedValue({
    operation: "status", indexPath: "/demo", liveSessions: 1, indexed: true, sessions: 2, entries: 6, workspaces: 1, bytes: 120, bySource: [],
  });
  vi.spyOn(api, "querySessionGraph").mockImplementation(async request => {
    if (request.operation === "workspaces") return { workspaces: [] };
    if (request.operation === "timeline") return timeline;
    if (request.operation === "recall") return {
      ...recall, cards: [{ ...recall.cards[0], files: ["/demo/main.ts"] }],
    };
    if (request.operation === "session") {
      sessions(request.node);
      return { ...windowPage, nodeId: request.node, peerPrefix: undefined };
    }
    throw new Error("Unavailable");
  });
  await ui.render(<PreferencesProvider><SessionGraphView online rooms={[room]} peers={[peer]} /></PreferencesProvider>);
  const rows = ui.container.querySelectorAll("[data-memory-row]");
  expect(rows).toHaveLength(2);
  return { ...ui, rows, sessions };
}

it("separates native card actions and returns to the exact result when the inspector closes", async () => {
  const ui = await workbench();
  const card = ui.rows[1].closest(".gm-recent-card")!;
  expect(ui.rows[1].tagName).toBe("BUTTON");
  expect(card.attrs.get("role")).not.toBe("button");
  expect(card.querySelectorAll("button").every(button => !button.querySelector("button"))).toBe(true);
  const share = card.querySelector(".gm-card-share-btn")!;
  for (const key of ["Enter", " "]) expect((await ui.press(share, key)).defaultPrevented).toBe(false);
  await ui.fire(share, "click");
  expect(ui.sessions).not.toHaveBeenCalled();
  expect(ui.role("dialog")).toHaveLength(1);
  await ui.fire(ui.role("dialog")[0].querySelectorAll("button").at(-2)!, "click");
  await ui.fire(ui.rows[1], "click");
  expect(ui.sessions).toHaveBeenCalledExactlyOnceWith("hub-w");
  const close = ui.container.querySelector(".gm-icon-close")!;
  expect(document.activeElement === close).toBe(true);
  for (const flags of [{ defaultPrevented: true }, { keyCode: 229 }, { isComposing: true }, { repeat: true }]) {
    await ui.press(close, "Escape", flags);
    expect(close.isConnected).toBe(true);
  }
  await ui.press(close, "Escape");
  expect(document.activeElement === ui.rows[1]).toBe(true);
  expect(close.isConnected).toBe(false);
});

it("keeps Ctrl and Cmd shortcuts away from editors, listboxes and modal descendants", async () => {
  const ui = await workbench();
  const search = ui.container.querySelector(".gm-search-input")!;
  for (const modifier of [{ ctrlKey: true }, { metaKey: true }]) {
    for (const tag of ["input", "textarea", "select", "contenteditable", "combobox", "listbox", "dialog"]) {
      const wrapper = ui.doc.createElement("div");
      const control = ui.doc.createElement(["input", "textarea", "select"].includes(tag) ? tag : "span");
      if (tag === "contenteditable") wrapper.setAttribute("contenteditable", "true");
      else if (control.tagName === "SPAN") wrapper.setAttribute("role", tag);
      wrapper.appendChild(control);
      ui.container.appendChild(wrapper);
      control.focus();
      expect((await ui.press(control, "k", modifier)).defaultPrevented).toBe(false);
      expect(document.activeElement === control).toBe(true);
      ui.container.removeChild(wrapper);
    }
    await ui.press(ui.container, "k", modifier);
    expect(document.activeElement === search).toBe(true);
  }
});

it("keeps copy, share and file activation separate from opening the recall result", async () => {
  const ui = await workbench();
  const search = ui.container.querySelector(".gm-search-input")!;
  search.value = "build";
  await ui.fire(search, "input");
  await ui.fire(ui.nodes("form")[0], "submit");
  const card = ui.container.querySelector(".gm-recall-card")!;
  const copy = vi.fn(async () => {});
  vi.stubGlobal("navigator", { language: "en-US", clipboard: { writeText: copy } });
  for (const selector of [".gm-id-btn", ".gm-card-share-btn", ".gm-file-chip"]) {
    const button = card.querySelector(selector)!;
    for (const key of ["Enter", " "]) {
      expect((await ui.press(button, key)).defaultPrevented).toBe(false);
      expect((await ui.press(button, key, { keyCode: 229 })).defaultPrevented).toBe(true);
    }
    await ui.fire(button, "click");
    expect(ui.sessions).not.toHaveBeenCalled();
    if (selector === ".gm-card-share-btn") {
      await ui.fire(ui.role("dialog")[0].querySelectorAll("button").at(-2)!, "click");
    }
  }
  expect(copy).toHaveBeenCalledExactlyOnceWith(recall.cards[0].sessionId);
  expect(search.value).toBe("main.ts");
});

it("keeps cancel focused and aborts an in-flight retry after a send failure", async () => {
  const ui = await keyboardHost();
  const sent = vi.fn();
  const close = vi.fn();
  const post = vi.spyOn(api, "sendRoomMessage").mockRejectedValueOnce(new Error("Delivery failed"))
    .mockImplementationOnce((_room, _body, options) => new Promise((_, reject) => {
      options?.signal?.addEventListener("abort", () => reject(new Error("Cancelled")), { once: true });
    }));
  await ui.render(<PreferencesProvider>
    <SendMemoryDialog open rooms={[room]} peers={[peer]} onSent={sent} onClose={close}
      payload={{ source: "codex", title: "Memo", sessionId: "sample", digestText: "Summary" }} />
  </PreferencesProvider>);
  const send = ui.nodes("button").at(-1)!;
  const cancel = ui.nodes("button").at(-2)!;
  send.focus();
  await ui.fire(send, "click");
  expect(ui.role("alert")[0].textContent).toContain("Delivery failed");
  expect(document.activeElement === cancel).toBe(true);
  send.focus();
  await ui.fire(send, "click");
  expect(send.attrs.get("aria-busy")).toBe("true");
  expect(document.activeElement === cancel).toBe(true);
  await ui.fire(cancel, "click");
  expect(post.mock.calls[1][2]?.signal?.aborted).toBe(true);
  expect(close).toHaveBeenCalledOnce();
  expect(sent).not.toHaveBeenCalled();
});

it("protects editing, respects modal boundaries, and keeps the inspector tabs mounted after a failed request", async () => {
  const ui = await workbench();
  const search = ui.container.querySelector(".gm-search-input")!;
  expect(search.attrs.get("aria-label")).toBeTruthy();
  for (const flags of [{ keyCode: 229 }, { isComposing: true }, { repeat: true }]) {
    expect((await ui.press(search, "Enter", flags)).defaultPrevented).toBe(true);
  }
  for (const target of [search, ui.role("combobox")[0]]) {
    expect((await ui.press(target, "k", { ctrlKey: true })).defaultPrevented).toBe(false);
    expect((await ui.press(target, "ArrowDown")).defaultPrevented).toBe(false);
  }
  expect(ui.sessions).not.toHaveBeenCalled();
  await ui.press(ui.rows[0], "k", { metaKey: true });
  expect(document.activeElement === search).toBe(true);
  expect(search.select).toHaveBeenCalledOnce();
  await ui.press(ui.rows[0], "End");
  expect(ui.sessions).toHaveBeenCalledExactlyOnceWith("hub-w");
  const tabs = ui.role("tab");
  await ui.press(tabs[0], "ArrowRight", { keyCode: 229 });
  expect(tabs[0].attrs.get("aria-selected")).toBe("true");
  await ui.press(tabs[0], "ArrowRight");
  expect(document.activeElement === tabs[1]).toBe(true);
  const panel = ui.doc.getElementById(tabs[1].attrs.get("aria-controls")!)!;
  expect(panel.querySelector("[role=alert]")?.textContent).toContain("Unavailable");
  await ui.fire(ui.rows[0].closest(".gm-recent-card")!.querySelector(".gm-card-share-btn")!, "click");
  const note = ui.nodes("textarea")[0];
  await ui.press(note, "Escape");
  expect(tabs[1].isConnected).toBe(true);
  expect(ui.role("dialog")).toHaveLength(1);
});

it("names send groups and links byte-limit and missing-session errors to their fields", async () => {
  const ui = await keyboardHost();
  await ui.render(<PreferencesProvider>
    <SendMemoryDialog open rooms={[room]} peers={[peer]} onSent={vi.fn()} onClose={vi.fn()}
      existingSessions={[{ peer_id: peer.id, session_id: "sample", run_state: "idle", updated_at: 1 }]}
      payload={{ source: "codex", title: "Memo", sessionId: "sample", digestText: "Summary", markdownText: "Details" }} />
  </PreferencesProvider>);
  const groups = ui.role("group");
  expect(groups).toHaveLength(4);
  for (const group of groups) {
    expect(group.attrs.get("aria-label") || ui.doc.getElementById(group.attrs.get("aria-labelledby")!)?.textContent).toBeTruthy();
  }
  const note = ui.nodes("textarea")[0];
  note.value = "x".repeat(MEMORY_MESSAGE_MAX_BYTES);
  await ui.fire(note, "input");
  expect(note.attrs.get("aria-invalid")).toBe("true");
  expect(ui.doc.getElementById(note.attrs.get("aria-describedby")!)?.attrs.get("role")).toBe("alert");
  note.value = "";
  await ui.fire(note, "input");
  expect(note.attrs.has("aria-describedby")).toBe(false);
  await ui.fire(groups[2].querySelectorAll("button")[2], "click");
  await ui.fire(ui.nodes("button").at(-1)!, "click");
  const input = ui.nodes("input")[0];
  expect(document.activeElement === input).toBe(true);
  expect(input.attrs.get("aria-invalid")).toBe("true");
  expect(ui.doc.getElementById(input.attrs.get("aria-describedby")!)?.attrs.get("role")).toBe("alert");
  input.value = "sample";
  await ui.fire(input, "input");
  expect(input.attrs.get("aria-invalid")).toBe("false");
  expect(input.attrs.has("aria-describedby")).toBe(false);
});

it("guards the shared Radix Escape hook and restores focus after an opener unmounts", async () => {
  const ui = await keyboardHost();
  let focus!: ReturnType<typeof useDialogFocus>;
  function Probe({ removed }: { removed: boolean }) {
    focus = useDialogFocus(false);
    return <><input data-dialog-fallback="" />{!removed && <button>Open</button>}</>;
  }
  await ui.render(<Probe removed={false} />);
  const opener = ui.button("Open");
  opener.focus();
  focus.onOpenAutoFocus();
  for (const flags of [{ keyCode: 229 }, { isComposing: true }, { repeat: true }, {}]) {
    const event = Object.assign(new Event("keydown", { cancelable: true }), flags);
    focus.onEscapeKeyDown(event as KeyboardEvent);
    expect(event.defaultPrevented).toBe(!!Object.keys(flags).length);
    expect(event.cancelBubble).toBe(true);
  }
  ui.nodes("input")[0].focus();
  focus.onCloseAutoFocus(new Event("close"));
  expect(document.activeElement === opener).toBe(true);
  await ui.render(<Probe removed />);
  focus.onCloseAutoFocus(new Event("close"));
  expect(document.activeElement === ui.nodes("input")[0]).toBe(true);
});
