import "../shared/reactInputHost";
import { act, type ComponentProps, type ReactNode } from "react";
import type { Root } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { api, ApiError } from "../../../src/api";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { getMessages } from "../../../src/i18n";
import { RoomsView } from "../../../src/components/RoomsView";
import { SendMemoryDialog } from "../../../src/components/memory/SendMemoryDialog";
import { WorkRecordPanel } from "../../../src/components/WorkRecordPanel";
import type { MessageSearchHit, SendMessageResponse } from "../../../src/types";
import { message, peer, room } from "../shared/data";

vi.mock("../../../src/components/ui/Dialog", () => ({
  ModalDialog: ({ children, footer }: { children: ReactNode; footer: ReactNode }) => <>{children}{footer}</>,
}));
vi.mock("../../../src/components/ui/Tooltip", () => ({
  UiTooltip: ({ children }: { children: ReactNode }) => children,
}));
vi.mock("../../../src/components/ui/AlertDialog", () => ({ ConfirmDialog: () => null }));
vi.mock("../../../src/components/ui/Switch", () => ({
  UiSwitch: ({ id, disabled, checked, onCheckedChange }: ComponentProps<typeof import("../../../src/components/ui/Switch").UiSwitch>) =>
    <button id={id} disabled={disabled} aria-checked={checked} onClick={() => onCheckedChange(!checked)} />,
}));
vi.mock("../../../src/components/PeerAvatar", () => ({ PeerAvatar: () => null }));
vi.mock("../../../src/components/Dropdown", () => ({
  SelectDropdown: ({ value, onChange, options }: {
    value: string; onChange: (id: string) => void; options: { value: string }[];
  }) => options.map(opt => <button key={opt.value} aria-pressed={opt.value === value}
    onClick={() => onChange(opt.value)}>{opt.value}</button>),
}));
vi.mock("../../../src/components/ui/Collapsible", () => ({
  Collapsible: {
    Root: ({ children, open, onOpenChange }: {
      children: ReactNode; open: boolean; onOpenChange: (next: boolean) => void;
    }) => <><button onClick={() => onOpenChange(!open)}>toggle</button>{children}</>,
    Trigger: () => null, Content: ({ children }: { children: ReactNode }) => children,
  },
}));

// Minimal DOM for React's delegated click, input and submit events.
class NodeStub extends EventTarget {
  readonly ownerDocument = document;
  readonly children: NodeStub[] = [];
  readonly attrs = new Map<string, string>();
  readonly style = { setProperty: vi.fn() };
  readonly nodeType: number;
  value = "";
  type = "text";
  nodeValue = "";
  constructor(readonly tagName: string) {
    super();
    this.nodeType = tagName === "#text" ? 3 : 1;
  }
  get nodeName() { return this.tagName; }
  get textContent(): string { return this.nodeValue + this.children.map(n => n.textContent).join(""); }
  set textContent(value: string) { this.nodeValue = value; this.children.length = 0; }
  set defaultValue(value: string) { if (this.tagName === "TEXTAREA") this.textContent = value; }
  get defaultValue() { return this.textContent; }
  setAttribute(name: string, value: string) { this.attrs.set(name, String(value)); }
  getAttribute(name: string) { return this.attrs.get(name); }
  removeAttribute(name: string) { this.attrs.delete(name); }
  appendChild(node: NodeStub) { this.insertBefore(node, null); }
  removeChild(node: NodeStub) { this.children.splice(this.children.indexOf(node), 1); }
  insertBefore(node: NodeStub, before: NodeStub | null) {
    if (this.children.includes(node)) this.removeChild(node);
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, node);
  }
  focus() { Object.assign(document, { activeElement: this }); }
  all(): NodeStub[] { return [this, ...this.children.flatMap(n => n.all())]; }
}

let root: Root | undefined;
afterEach(async () => {
  await act(() => root?.unmount());
  root = undefined;
  vi.useRealTimers();
});

async function host() {
  const createElement = (tag: string) => new NodeStub(tag.toUpperCase());
  const doc = Object.assign(new EventTarget(), {
    nodeType: 9, createElement, oninput: null, documentElement: { dataset: {}, style: { setProperty: vi.fn() } },
    createElementNS: (_ns: string, tag: string) => createElement(tag),
    createTextNode: (text: string) => Object.assign(new NodeStub("#text"), { nodeValue: text }),
  });
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", Object.assign(new EventTarget(), {
    document: doc, HTMLIFrameElement: class {}, location: { protocol: "http:" }, setTimeout, clearTimeout,
    matchMedia: () => Object.assign(new EventTarget(), { matches: false }),
  }));
  vi.stubGlobal("navigator", { language: "en-US", userAgent: "vitest" });
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const container = createElement("div");
  const { createRoot } = await import("react-dom/client");
  root = createRoot(container as unknown as HTMLElement);
  const render = (children: ReactNode) => act(async () => root!.render(<PreferencesProvider>{children}</PreferencesProvider>));
  const nodes = (tag: string) => container.all().filter(n => n.tagName === tag.toUpperCase());
  const fire = (target: NodeStub, name = "click") => act(async () => {
    expect(target.attrs.has("disabled")).toBe(false);
    const event = new Event(name, { bubbles: true, cancelable: true });
    Object.defineProperty(event, "target", { value: target });
    container.dispatchEvent(event);
  });
  const change = (input: NodeStub, value: string) => {
    input.value = value;
    return fire(input, "input");
  };
  const button = (name: string) => nodes("button").find(node => node.textContent === name)!;
  return { render, nodes, fire, change, button, text: () => container.textContent };
}

const other = { ...room, id: "room-b", title: "B" };
const partner = { ...peer, id: "second", display_name: "Partner" };
const payload = { source: "codex", sessionId: "first", title: "Summary", digestText: "For review" };
const sent = { room_id: other.id, message_id: "m", deliveries: [] } as SendMessageResponse;

async function dialog() {
  const ui = await host();
  const onSent = vi.fn();
  const onClose = vi.fn();
  const render = (props: Partial<ComponentProps<typeof SendMemoryDialog>> = {}) =>
    ui.render(<SendMemoryDialog open online rooms={[room, other]} peers={[peer, partner]}
      payload={{ ...payload }} onSent={onSent} onClose={onClose} {...props} />);
  await render();
  const submit = () => ui.nodes("button").find(n =>
    n.textContent.includes(getMessages("en").sessiongraph.sendSubmitBtn) ||
    n.textContent.includes(getMessages("en").sessiongraph.sendingBtn)
  )!;
  const note = () => ui.nodes("textarea")[0];
  await ui.fire(ui.button(other.id));
  await ui.fire(ui.nodes("button").find(n => n.textContent.includes(partner.display_name))!);
  await ui.change(note(), "Do not lose this draft");
  return { ...ui, render, submit, note, onSent, onClose };
}

it("keeps draft, room and complete recipient set through disconnect, incomplete roster and HTTP failure", async () => {
  const old = Promise.withResolvers<SendMessageResponse>();
  const send = vi.spyOn(api, "sendRoomMessage").mockReturnValueOnce(old.promise)
    .mockRejectedValueOnce(new ApiError(503, "try later", "")).mockResolvedValueOnce(sent);
  const ui = await dialog();
  await ui.fire(ui.submit());
  expect(ui.submit().attrs.has("disabled")).toBe(true);
  await ui.render({ online: false, rooms: [], peers: [] });
  expect(send.mock.calls[0][2]?.signal?.aborted).toBe(true);
  await ui.render({ peers: [peer] });
  expect(ui.submit().attrs.has("disabled")).toBe(true);
  expect(ui.text()).toContain(partner.id);
  await ui.render({ peers: [partner, peer], rooms: [other, room] });
  await ui.fire(ui.submit());
  await act(async () => old.resolve(sent));
  expect(ui.text()).toContain("try later");
  expect(ui.onClose).not.toHaveBeenCalled();
  expect(ui.note().value).toBe("Do not lose this draft");
  await ui.fire(ui.submit());
  expect(send).toHaveBeenCalledTimes(3);
  for (const [id, body] of send.mock.calls) {
    expect(id).toBe(other.id);
    expect(body.content).toContain("Do not lose this draft");
    expect(body.targets.map(target => target.peer_id)).toEqual([peer.id, partner.id]);
  }
  expect(ui.onSent).toHaveBeenCalledExactlyOnceWith(other.id, other.title);
  expect(ui.onClose).toHaveBeenCalledOnce();
});

it.each([room.id, "", "   "])("blocks a missing room and keeps the draft on an invalid acknowledgement %#", async id => {
  vi.spyOn(api, "sendRoomMessage").mockResolvedValueOnce({ ...sent, room_id: id });
  const ui = await dialog();
  await ui.render({ rooms: [room] });
  expect(ui.submit().attrs.has("disabled")).toBe(true);
  await ui.render();
  await ui.fire(ui.submit());
  expect(ui.onSent).not.toHaveBeenCalled();
  expect(ui.onClose).not.toHaveBeenCalled();
  expect(ui.note().value).toBe("Do not lose this draft");
});

it("cannot route a draft through the previous peer's late existing-session lookup", async () => {
  const first = Promise.withResolvers<Awaited<ReturnType<typeof api.listPeerSessions>>>();
  const session = { peer_id: partner.id, session_id: "chosen", run_state: "idle", updated_at: 12 } as const;
  const read = vi.spyOn(api, "listPeerSessions").mockReturnValueOnce(first.promise).mockResolvedValueOnce([session]);
  const send = vi.spyOn(api, "sendRoomMessage").mockResolvedValueOnce(sent);
  const ui = await dialog();
  const toggle = (name: string) => ui.fire(ui.nodes("button").find(n => n.textContent.includes(name))!);
  await toggle(partner.display_name);
  const strategies = ui.nodes("button").filter(n =>
    ["Auto", "New session", "Existing session"].includes(n.textContent.trim())
  );
  await ui.fire(strategies[2]);
  await toggle(partner.display_name);
  await toggle(peer.display_name);
  expect(read.mock.calls.map(([id]) => id)).toEqual([peer.id, partner.id]);
  expect(read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  await act(async () => first.resolve([{ ...session, peer_id: peer.id, session_id: "old" }]));
  await ui.fire(ui.submit());
  expect(send.mock.calls[0][1].targets).toEqual([{
    peer_id: partner.id, session_strategy: { kind: "existing", session_id: "chosen" },
  }]);
});

it("releases a timed-out submission immediately and ignores it during retry and after replacing a draft", async () => {
  vi.useFakeTimers();
  const old = Promise.withResolvers<SendMessageResponse>();
  const retry = Promise.withResolvers<SendMessageResponse>();
  const send = vi.spyOn(api, "sendRoomMessage").mockReturnValueOnce(old.promise).mockReturnValueOnce(retry.promise);
  const ui = await dialog();
  await ui.fire(ui.submit());
  await act(async () => vi.advanceTimersByTimeAsync(30000));
  expect(send.mock.calls[0][2]?.signal?.aborted).toBe(true);
  expect(ui.note().value).toBe("Do not lose this draft");
  await ui.fire(ui.submit());
  await act(async () => old.resolve(sent));
  expect(ui.submit().attrs.has("disabled")).toBe(true);
  await ui.render({ payload: { ...payload, sessionId: "another" } });
  expect(send.mock.calls[1][2]?.signal?.aborted).toBe(true);
  await act(async () => retry.reject(new Error("old failure")));
  expect(ui.text()).not.toContain("old failure");
  expect(ui.onSent).not.toHaveBeenCalled();
  expect(ui.onClose).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
});

async function rooms() {
  const ui = await host();
  const onUpdateRoom = vi.fn(async (_id: string, _body: unknown) => {});
  const onSelectRoom = vi.fn();
  const render = (selected = room.id, list = [room, other]) => ui.render(
    <RoomsView selectedRoomId={selected} rooms={list} messages={[]} deliveries={[]} liveStreams={{}}
      recentWorkRecords={{}} peers={[{ ...peer, harness_kind: "cloud" }]} sessions={[]} approvalAlerts={[]}
      paused={false} onUpdateRoom={onUpdateRoom} onDeleteRoom={vi.fn()} onSelectRoom={onSelectRoom} />);
  await render();
  const clickHeader = (label: string) =>
    ui.fire(ui.nodes("header")[0].all().find(n => n.attrs.get("aria-label") === label)!);
  return { ...ui, render, onUpdateRoom, onSelectRoom, clickHeader };
}

it("removes only the pending cloud override on failure, revealing a concurrent server edit", async () => {
  const ui = await rooms();
  const update = Promise.withResolvers<void>();
  ui.onUpdateRoom.mockReturnValueOnce(update.promise);
  await ui.clickHeader(getMessages("en").rooms.toggleInspector);
  const toggle = (id: string) => ui.nodes("button").find(n => n.attrs.get("id") === "room-cloud-optin-" + id + "-" + peer.id)!;
  await ui.fire(toggle(room.id));
  expect(toggle(room.id).attrs.get("aria-checked")).toBe("true");
  await ui.render(other.id);
  expect(toggle(other.id).attrs.has("disabled")).toBe(false);
  await ui.render(room.id, [{ ...room, cloud_opt_in_peers: [peer.id] }, other]);
  await act(async () => update.reject(new Error("denied")));
  expect(toggle(room.id).attrs.get("aria-checked")).toBe("true");
  expect(ui.text()).not.toContain("denied");
  await ui.render();
  expect(toggle(room.id).attrs.get("aria-checked")).toBe("false");
});

it("does not navigate on late archive success after a round trip", async () => {
  const ui = await rooms();
  const update = Promise.withResolvers<void>();
  ui.onUpdateRoom.mockReturnValueOnce(update.promise);
  await ui.fire(ui.nodes("button").find(n => n.attrs.get("class") === "room-row-action-btn")!);
  expect(ui.onUpdateRoom).toHaveBeenCalledExactlyOnceWith(room.id, { archived: true });
  await ui.render(other.id);
  await ui.render();
  await act(async () => update.resolve());
  expect(ui.onSelectRoom).not.toHaveBeenCalled();
});

it("aborts obsolete searches on filter and room change without clearing the current error", async () => {
  const ui = await rooms();
  await ui.clickHeader(getMessages("en").rooms.toggleMessageSearch);
  const old = Promise.withResolvers<MessageSearchHit[]>();
  const scoped = Promise.withResolvers<MessageSearchHit[]>();
  const search = vi.spyOn(api, "searchMessages").mockReturnValueOnce(old.promise)
    .mockReturnValueOnce(scoped.promise).mockRejectedValueOnce(new Error("current failure"));
  const submit = () => ui.fire(ui.nodes("form")[0], "submit");
  const searchInput = () => ui.nodes("form")[0].all().find(n => n.tagName === "INPUT")!;
  await ui.change(searchInput(), "review");
  await submit();
  await ui.fire(ui.button("current"));
  expect(search.mock.calls[0][3]?.signal?.aborted).toBe(true);
  await submit();
  expect(search.mock.calls[1][1]).toBe(room.id);
  await ui.render(other.id);
  expect(search.mock.calls[1][3]?.signal?.aborted).toBe(true);
  await submit();
  await act(async () => {
    old.resolve([{ message, snippet: "stale hit" }]);
    scoped.reject(new Error("stale error"));
  });
  expect(ui.text()).toContain("current failure");
  expect(ui.text()).not.toContain("stale hit");
  expect(ui.text()).not.toContain("stale error");
});

it("cancels collapsed work records and isolates identical message IDs across rooms", async () => {
  const ui = await host();
  const old = Promise.withResolvers<Awaited<ReturnType<typeof api.getMessageWorkRecord>>>();
  const read = vi.spyOn(api, "getMessageWorkRecord").mockReturnValueOnce(old.promise)
    .mockResolvedValueOnce({ available: false, steps: [], note: "current work" });
  const render = (id: string) => ui.render(<WorkRecordPanel roomId={id} messageId={message.id} streaming={false} />);
  await render(room.id);
  await ui.fire(ui.button("toggle"));
  await ui.fire(ui.button("toggle"));
  expect(read.mock.calls[0][2]?.signal?.aborted).toBe(true);
  await render(other.id);
  await ui.fire(ui.button("toggle"));
  await act(async () => old.reject(new Error("old work")));
  expect(ui.text()).toContain("current work");
  expect(ui.text()).not.toContain("old work");
});

it("shows work text and closes the default-open live tail on the first click", async () => {
  const ui = await host();
  await ui.render(<WorkRecordPanel roomId={room.id} streaming steps={[
    { kind: "text", text: "visible work", seq: 1, time: 1 },
    { kind: "tool_call", call_id: "a", tool_name: "read", tool_input: "sample.txt", seq: 2, time: 2 },
  ]} />);
  expect(ui.text()).toContain("visible work");
  expect(ui.text()).toContain("sample.txt");
  await ui.fire(ui.button("read"));
  expect(ui.text()).not.toContain("sample.txt");
});
