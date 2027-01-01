import { act, useState, type ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { api } from "@/api";
import type { Controller } from "@/app/controller";
import { ConnectedRoomsWorkspace } from "@/features/rooms/ConnectedRoomsWorkspace";
import { RoomsWorkspace, type RoomsWorkspaceProps } from "@/features/rooms/RoomsWorkspace";
import {
  MAIN_CHANNEL_ID, buildChannelTabs, canonicalChannelKey, channelMembers, selectedChannelKey,
} from "@/features/rooms/channels";
import { createRoomStore } from "@/features/rooms/stream/view";
import { decodeWsEvent } from "@/runtime/decode";
import type { ChatMessage, PeerStatusSummary, Room, RoomChannel } from "@/types";
import { keyboardHost, type Host } from "../shared/keyboardHost";

// The Node suite has a delegated-event DOM but no portal positioning or layout engine.
vi.mock("@/components/ui/popover", async () => {
  const { createContext, useContext, cloneElement } = await import("react");
  const Context = createContext({ open: false, onOpenChange: (_open: boolean) => {} });
  return {
    Popover: (props: React.ContextType<typeof Context> & { children: ReactNode }) =>
      <Context.Provider value={props}>{props.children}</Context.Provider>,
    PopoverTrigger: ({ children }: { children: React.ReactElement<{ onClick(): void }> }) => {
      const { open, onOpenChange } = useContext(Context);
      return cloneElement(children, { onClick: () => onOpenChange(!open) });
    },
    PopoverContent: ({ children }: { children: ReactNode }) => useContext(Context).open ? children : null,
  };
});
vi.mock("@/components/ui/Tooltip", () => {
  const pass = ({ children }: { children: ReactNode }) => children;
  return { Tooltip: pass, TooltipTrigger: pass, TooltipProvider: pass, TooltipContent: () => null };
});
vi.mock("@/features/rooms/sidebar", async importOriginal => ({
  ...await importOriginal<typeof import("@/features/rooms/sidebar")>(), RoomsSidebar: () => null,
}));
vi.mock("@/app/SettingsCenter", () => ({ useSettingsCenter: () => ({}) }));
vi.mock("@/PreferencesContext", () => ({
  usePreferences: () => ({ resolvedLocale: "en", t: { rooms: { humanSender: "human" } } }),
}));
vi.mock("@/features/rooms/composer/v2", () => ({
  RoomComposerV2: ({ room }: { room: Room }) => <output>{room.members?.join(",")}</output>,
  NewRoomDialogV2: () => null, defaultUploadRoomAttachment: vi.fn(),
}));
vi.mock("@/features/rooms/timeline/v2/RoomFlowBoard", () => ({
  RoomFlowBoard: ({ viewSwitcher }: { viewSwitcher: ReactNode }) => viewSwitcher,
}));
vi.mock("@/components/ai-elements", () => {
  const pass = ({ children }: { children: ReactNode }) => children;
  return {
    Conversation: pass, ConversationContent: pass, ConversationScrollButton: () => null,
    useStickToBottomContext: () => ({ scrollRef: {}, contentRef: {}, stopScroll: vi.fn() }),
    Message: (props: React.HTMLAttributes<HTMLDivElement>) => <div {...props} />,
    MessageResponse: pass, MessageContent: pass,
  };
});
vi.mock("@heroui/react", async importOriginal => ({
  ...await importOriginal<typeof import("@heroui/react")>(),
  Button: ({ children, onPress }: { children: ReactNode; onPress(): void }) => <button onClick={onPress}>{children}</button>,
}));
vi.mock("@/components/ui/Dialog", () => ({ DialogRoot: () => null, DialogContent: () => null,
  DialogHeader: () => null, DialogTitle: () => null, DialogFooter: () => null }));
const desktop = { online: true, sleeping: false, route: { tab: "rooms", roomId: "one" } };
vi.mock("@/runtime", () => ({ useDesktop: () => desktop }));
const locate = vi.fn();
vi.mock("@/features/rooms/timeline/view/reading", () => ({
  useReadingPosition: () => ({ panel: {}, list: {}, jump: locate, restore: vi.fn() }),
}));

const room: Room = { id: "one", title: "Room", members: ["alice", "bob", "cy"], created_at: 1, updated_at: 2 };
const other = { ...room, id: "two" };
const ab = '[["local","alice"],["local","bob"]]';
function channel(id: string, count: number, key = ab): RoomChannel {
  return { room_id: room.id, channel_id: id, canonical_key_json: key, display_label: `Channel ${id}`,
    created_by: "alice", created_at: 1, message_count: count };
}
function message(id: string, channel_id?: string): ChatMessage {
  return { id, room_id: room.id, from_peer: "human", content: `body ${id}`, hop_count: 0,
    created_at: 1, attachments: [], ...(channel_id === undefined ? {} : { channel_id }) };
}
function workspace(props: Partial<RoomsWorkspaceProps> = {}) {
  return <RoomsWorkspace rooms={[room, other]} selectedRoomId={room.id} peers={[]} locale="en"
    sidebarCollapsed onSelectRoom={vi.fn()} onUpdateRoom={vi.fn()} onDeleteRoom={vi.fn()} {...props} />;
}
const tabId = (node: Host) => node.getAttribute("data-channel-id");
const active = (ui: Awaited<ReturnType<typeof keyboardHost>>) => tabId(ui.role("tab").find(n => n.getAttribute("aria-selected") === "true")!);

describe("room channel contract", () => {
  it("sorts UTF-8 tuples (not UTF-16), deduplicates, and never folds all members into main", () => {
    expect(canonicalChannelKey([["local", "bob"], ["local", "alice"], ["local", "bob"], ["local", "human"]])).toBe(ab);
    expect(canonicalChannelKey([["local", "alice"], ["local", "bob"]])).toBe(ab);
    expect(canonicalChannelKey([["z", "a"], ["a", "𐀀"], ["a", "\ue000"], ["a", "a"]]))
      .toBe('[["a","a"],["a","\ue000"],["a","𐀀"],["z","a"]]');
    const members = channelMembers({ ...room, members: [" alice ", "bob", "alice", "", "HUMAN", "main"] }, []);
    expect(selectedChannelKey(members, ["bob", "alice"])).toBe(ab);
    expect(selectedChannelKey(members, ["alice", "alice"])).toBeNull();
    expect(selectedChannelKey(members, ["alice", "bob", "intruder"])).toBeNull();
  });

  it("keeps main virtual, preserves remote node IDs and rejects malformed subsets wholesale", () => {
    expect(buildChannelTabs(room.id, [], [], MAIN_CHANNEL_ID, []).active.canonicalKey).toBe("[]");
    expect(canonicalChannelKey([["local", "HUMAN"]])).toBeNull();
    for (const invalid of ["", " alice", "a b", "a\u0000", "@alice", "hub:alice", "ALL"]) {
      expect(canonicalChannelKey([["local", "bob"], ["node:1", invalid]])).toBeNull();
    }
    expect(canonicalChannelKey([["node:1 ", "alice"]])).toBeNull();
    const members = channelMembers({ ...room, members: ["remote:alice", "bob", "unknown:cy", " @d"] }, [
      { id: "remote:alice", endpoint: { kind: "remote", remote_hub_id: "node:1:2", remote_peer_id: "alice" } } as PeerStatusSummary,
    ]);
    expect(members.map(member => member.id)).toEqual(["remote:alice", "bob"]);
    expect(selectedChannelKey(members, ["bob", "remote:alice"])).toBe('[["local","bob"],["node:1:2","alice"]]');
  });

  it("accepts raw and enveloped channel lists, rejects foreign totals, and keeps channel_id on WS messages", async () => {
    const row = { ...channel("ab", 5), room_id: "one/two" };
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json({ channels: [row] }))
      .mockResolvedValueOnce(Response.json([row])).mockResolvedValueOnce(Response.json([row]))
      .mockResolvedValueOnce(Response.json([{ ...row, message_count: -1 }]));
    vi.stubGlobal("fetch", fetcher);
    expect(await api.listRoomChannels("one/two")).toEqual([row]);
    expect(fetcher.mock.calls[0][0]).toMatch(/\/rooms\/one%2Ftwo\/channels$/);
    expect(await api.listRoomChannels("one/two")).toEqual([row]);
    await expect(api.listRoomChannels("one")).rejects.toThrow(/different room/);
    await expect(api.listRoomChannels("one/two")).rejects.toThrow(/Invalid list/);
    const event = { type: "message_created", payload: message("m", "ab") };
    expect(decodeWsEvent(event)).toEqual(event);
    expect(decodeWsEvent({ ...event, payload: { ...event.payload, channel_id: 42 } })).toBeNull();
  });
});

describe("channel tabs", () => {
  it("renders only main and nonempty channels, merges partial history without double-counting, and localizes", async () => {
    const ui = await keyboardHost();
    const props = {
      rooms: [{ ...room, members: Array.from({ length: 40 }, (_, i) => `peer-${i}`) }],
      messages: [message("old"), message("blank", "  "), message("m", "ab"), message("m", "ab"),
        message("recent", "live"), { ...message("foreign", "outside"), room_id: other.id }],
      listRoomChannels: vi.fn(async () => [channel("ab", 9), channel("empty", 0, "[]")]),
    };
    await ui.render(workspace(props));
    expect(ui.role("tablist")).toHaveLength(1);
    expect(ui.role("tab").map(tabId)).toEqual([MAIN_CHANNEL_ID, "ab", "live"]);
    expect(ui.role("tab").map(node => node.textContent)).toEqual(["Main2", "Channel ab9", "live1"]);
    expect(active(ui)).toBe("main");
    await ui.press(ui.role("tab")[0], "ArrowRight");
    expect(active(ui)).toBe("ab");
    expect(ui.doc.activeElement).toBe(ui.role("tab")[1]);
    await ui.render(workspace({ ...props, locale: "zh-CN" }));
    expect(ui.role("tab")[0].textContent).toBe("主频道2");
    expect(ui.button("打开频道")).toBeDefined();
    await ui.press(ui.role("tab")[1], "Home");
    expect(active(ui)).toBe("main");
  });

  it("opens only a validated subset; an empty draft disappears on leaving and reuses a persisted ID", async () => {
    const ui = await keyboardHost();
    const props = { rooms: [{ ...room, members: ["alice", "bob", "alice", "human", "", "main"] }],
      peers: [{ id: "intruder", endpoint: { kind: "local" } } as PeerStatusSummary] };
    await ui.render(workspace(props));
    expect(ui.role("tab").map(tabId)).toEqual(["main"]);
    await ui.click("Open channel");
    expect(ui.nodes("label").map(n => n.textContent)).toEqual(["alice", "bob"]);
    const [alice, bob] = ui.nodes("input");
    await ui.fire(bob, "click");
    expect(ui.button("Open").hasAttribute("disabled")).toBe(true);
    await ui.fire(alice, "click");
    await ui.click("Open");
    expect(active(ui)).toBe(ab);
    expect(ui.role("tab")).toHaveLength(2);
    await ui.fire(ui.role("tab")[0], "click");
    expect(ui.role("tab").map(tabId)).toEqual(["main"]);
    await ui.render(workspace({ ...props, listRoomChannels: async () => [channel("stored", 3)] }));
    await ui.click("Open channel");
    for (const input of ui.nodes("input")) await ui.fire(input, "click");
    await ui.click("Open");
    expect(active(ui)).toBe("stored");
    expect(ui.role("tab")).toHaveLength(2);
  });

  it("resets selection, cancels the previous read and ignores a late response even after returning to that room", async () => {
    const ui = await keyboardHost();
    let finish!: (channels: RoomChannel[]) => void;
    const late = new Promise<RoomChannel[]>(resolve => { finish = resolve; });
    const listRoomChannels = vi.fn().mockReturnValueOnce(late).mockResolvedValue([]);
    const first = { listRoomChannels, messages: [message("m", "old")] };
    await ui.render(workspace(first));
    await ui.fire(ui.role("tab")[1], "click");
    expect(active(ui)).toBe("old");
    await ui.render(workspace({ ...first, selectedRoomId: other.id }));
    expect(listRoomChannels.mock.calls[0][1].signal.aborted).toBe(true);
    expect(ui.role("tab").map(tabId)).toEqual(["main"]);
    await ui.render(workspace(first));
    await act(async () => finish([channel("stale", 7)]));
    expect(active(ui)).toBe("main");
    expect(ui.role("tab").map(tabId)).toEqual(["main", "old"]);
  });
});

async function connected(messages: ChatMessage[]) {
  const ui = await keyboardHost();
  const roomStore = createRoomStore();
  vi.spyOn(api, "listRoomChannels").mockResolvedValue([channel("ab", 4)]);
  vi.spyOn(api, "getRoomUsage").mockRejectedValue(new Error("offline"));
  vi.spyOn(api, "getPeerModels").mockRejectedValue(new Error("offline"));
  const onJump = vi.fn((key: string) => ({ key, channel: active(ui) }));
  locate.mockImplementation(onJump);
  function App() {
    const [route, navigate] = useState({ tab: "rooms", roomId: room.id });
    desktop.route = route;
    const model = { desktop, navigate, rooms: [room, other], selectedRoomId: route.roomId, messages,
      roomStore, online: true, peers: [], sessions: [], deliveries: [], approvals: [], roomRead: {},
      messageReads: { subscribe: () => () => {}, getSnapshot: () => undefined },
    } as unknown as Controller;
    return <ConnectedRoomsWorkspace model={model} />;
  }
  await ui.render(<App />);
  const rows = () => ui.container.querySelectorAll("[data-message-id]").map(n => n.getAttribute("data-message-id"));
  return { ui, rows, onJump, roomStore };
}

describe("connected channel timeline", () => {
  it("filters legacy, blank, explicit main and pending messages and reveals a source before locating it", async () => {
    const { ui, rows, onJump, roomStore } = await connected([
      { ...message("a"), source_message_id: "source" }, message("b", ""), message("c", "main"), message("source", "ab"),
    ]);
    await ui.fire(ui.container.querySelector('[data-view-mode="chat"]')!, "click");
    await act(async () => {
      roomStore.dispatch({ type: "stream_delta", payload: {
        room_id: room.id, message_id: "source", peer_id: "human", session_id: "s", delta: "live",
      } });
      roomStore.dispatch({ type: "message_created", payload: {
        ...message("pending", "ab"), reply_to: "source", from_session: "s",
      } });
    });
    expect(roomStore.getSnapshot(room.id).pendingMessages.map(m => m.id)).toEqual(["pending"]);
    expect(rows()).toEqual(["a", "b", "c"]);
    await ui.click("source");
    expect(onJump.mock.results.at(-1)?.value).toEqual({ key: expect.stringContaining("source"), channel: "ab" });
    expect(rows()).toEqual(["pending", "source"]);
    expect(ui.container.querySelector("[data-highlighted]")?.getAttribute("data-message-id")).toBe("source");
    expect(ui.nodes("output")[0].textContent).toBe("alice,bob");
    await ui.fire(ui.role("tab")[0], "click");
    expect(rows()).toEqual(["a", "b", "c"]);
    expect(ui.container.querySelector("[data-highlighted]")).toBeNull();
  });

  it("resolves an older source outside the initial window before highlighting, even without channel metadata", async () => {
    const source = message("distant", "older");
    vi.spyOn(api, "listRoomMessages").mockResolvedValue([source]);
    const { ui, rows, onJump } = await connected([{ ...message("recent"), reply_to: source.id }]);
    await ui.fire(ui.container.querySelector('[data-view-mode="chat"]')!, "click");
    await ui.click("distant");
    expect(active(ui)).toBe("older");
    expect(ui.role("tab").find(tab => tabId(tab) === "older")?.textContent).toBe("older1");
    expect(rows()).toEqual(["distant"]);
    expect(onJump.mock.results.at(-1)?.value).toEqual({ key: expect.stringContaining("distant"), channel: "older" });
  });

  it("opens a search hit from board mode, including history fetched after the tab changed", async () => {
    const hit = message("past", "ab");
    vi.spyOn(api, "searchMessages").mockResolvedValue([{ message: hit, snippet: "match" }]);
    vi.spyOn(api, "listRoomMessages").mockResolvedValue([message("also-main"), hit]);
    const { ui, rows, onJump } = await connected([message("now")]);
    await ui.fire(ui.nodes("button").find(n => n.getAttribute("aria-label") === "Search messages")!, "click");
    const input = ui.nodes("input")[0];
    input.value = "past";
    await ui.fire(input, "input");
    await ui.fire(ui.role("search")[0], "submit");
    await ui.fire(ui.nodes("button").find(n => n.textContent.includes("match"))!, "click");
    expect(active(ui)).toBe("ab");
    expect(rows()).toEqual(["past"]);
    expect(onJump.mock.results.at(-1)?.value).toEqual({ key: expect.stringContaining("past"), channel: "ab" });
    expect(ui.container.querySelector("[data-highlighted]")?.getAttribute("data-message-id")).toBe("past");
  });
});
