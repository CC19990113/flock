import { act, useState, type ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { api } from "@/api";
import type { Controller } from "@/app/controller";
import { ConnectedRoomsWorkspace } from "@/features/rooms/ConnectedRoomsWorkspace";
import type { RoomComposerV2Props } from "@/features/rooms/composer/v2/RoomComposerV2";
import { RoomsWorkspace, type RoomsWorkspaceProps } from "@/features/rooms/RoomsWorkspace";
import {
  MAIN_CHANNEL_ID, buildChannelTabs, canonicalChannelKey, channelMembers, selectedChannelKey, type ChannelMember,
} from "@/features/rooms/channels";
import { membersForKey } from "@/features/rooms/channels/model";
import { createRoomStore } from "@/features/rooms/stream/view";
import { decodeList, decodeWsEvent, rows as guards } from "@/runtime/decode";
import type { ChatMessage, PeerStatusSummary, Room, RoomChannel } from "@/types";
import { keyboardHost, type Host } from "../shared/keyboardHost";
import { roomTimelineHost } from "../shared/roomTimelineHost";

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
  ...await importOriginal<typeof import("@/features/rooms/sidebar")>(),
  RoomsSidebar: ({ onSelectRoom }: { onSelectRoom(id: string): void }) =>
    <button onClick={() => onSelectRoom(other.id)}>Other room</button>,
}));
vi.mock("@/app/SettingsCenter", () => ({ useSettingsCenter: () => ({}) }));
vi.mock("@/PreferencesContext", () => ({
  usePreferences: () => ({ resolvedLocale: "en", t: { rooms: { humanSender: "human" } } }),
}));
vi.mock("@/features/rooms/composer/v2", () => ({
  RoomComposerV2: ({ room, onSend, disabled, busy }: RoomComposerV2Props) => <>
    <output>{room.members?.join(",")}</output>
    <button disabled={disabled || busy} onClick={() => onSend({
      content: "Hello", targets: [{ peer_id: "alice", session_strategy: { kind: "auto" } }],
    })}>Send message</button>
  </>,
  NewRoomDialogV2: () => null, defaultUploadRoomAttachment: vi.fn(),
}));
vi.mock("@/features/rooms/timeline/v2/RoomFlowBoard", () => ({
  RoomFlowBoard: ({ viewSwitcher }: { viewSwitcher: ReactNode }) => viewSwitcher,
}));
vi.mock("@/components/ai-elements", () => {
  const pass = ({ children }: { children: ReactNode }) => children;
  return {
    Conversation: pass, ConversationContent: pass, ConversationScrollButton: () => null,
    useStickToBottomContext: () => ({
      scrollRef: { current: document.body }, contentRef: { current: document.body }, stopScroll: vi.fn(),
    }),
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
      { id: "remote:alice", remote_node_id: "node:1:2",
        endpoint: { kind: "remote", remote_hub_id: "hub-1", remote_peer_id: "alice" } } as PeerStatusSummary,
    ]);
    expect(members.map(member => member.id)).toEqual(["remote:alice", "bob"]);
    expect(selectedChannelKey(members, ["bob", "remote:alice"])).toBe('[["local","bob"],["node:1:2","alice"]]');
  });

  it("uses stable top-level node IDs in status, peer lists and WS roster updates, never the hub handle", async () => {
    const remote = { id: "routed", remote_node_id: "node-B",
      endpoint: { kind: "remote", remote_hub_id: "hub-7", remote_peer_id: "alice" } };
    const peers = [remote, { id: "cloud", endpoint: { kind: "cloud_pull", node_id: "node-C" } }];
    const status = { paused: false, uptime_secs: 10, local_node_id: "node-A", peers };
    vi.stubGlobal("fetch", vi.fn().mockResolvedValueOnce(Response.json(status))
      .mockResolvedValueOnce(Response.json(peers)).mockResolvedValueOnce(Response.json({ ...status, local_node_id: 3 })));
    const data = await api.status();
    expect(await api.listPeers()).toEqual(data.peers);
    await expect(api.status()).rejects.toThrow(/Invalid status/);
    const roster = { ...room, members: ["routed", "bob", "cloud"] };
    const members = channelMembers(roster, data.peers, data.local_node_id);
    const key = '[["node-A","bob"],["node-B","alice"],["node-C","cloud"]]';
    expect(selectedChannelKey(members, roster.members)).toBe(key);
    expect(membersForKey(members, key)).toEqual(roster.members);
    expect(channelMembers(roster, [{ ...data.peers[0], remote_node_id: undefined }, data.peers[1]], "node-A"))
      .not.toContainEqual(expect.objectContaining({ id: "routed" }));
    const snapshot = { type: "snapshot", payload: { peers, paused: false, sessions: [], rooms: [], deliveries: [] } };
    expect(decodeWsEvent(snapshot)).toEqual(snapshot);
    const update = { type: "peer_updated", payload: remote };
    expect(decodeWsEvent(update)).toEqual(update);
    expect(decodeWsEvent({ ...update, payload: { ...remote, remote_node_id: 42 } })).toBeNull();
  });

  it("rejects a subset key on the reserved main row at both decode and tab construction", () => {
    const malformed = { ...channel("main", 99, ab), last_at: 5 };
    const valid = { ...channel("main", 3, "[]"), last_at: 4 };
    expect(decodeList([valid], "channels", guards.roomChannel)).toEqual([valid]);
    expect.soft(() => decodeList([malformed], "channels", guards.roomChannel)).toThrow(/Invalid list/);
    const { active, tabs } = buildChannelTabs(room.id, [malformed], [message("local")], "main", []);
    expect(tabs).toEqual([active]);
    expect(active).toMatchObject({ id: "main", canonicalKey: "[]", count: 1 });
    expect(buildChannelTabs(room.id, [valid, malformed], [], "main", []).active)
      .toMatchObject({ canonicalKey: "[]", count: 3 });
  });

  it("rejects whitespace, control and invisible format characters in raw IDs and both participant fields", () => {
    const bob: ChannelMember = { id: "bob", participant: ["local", "bob"] };
    for (const invalid of ["\uFEFF", "a\uFEFFb", " \uFEFF ", "\uFEFFalice", "alice\uFEFF", "\u200B",
      "a\u200Fb", "\u202E", "a\u2060b", "\u2065", "\u206F", "a\u0000b", " alice", "alice "]) {
      const roster = channelMembers({ ...room, members: ["bob", invalid] }, []);
      expect(roster).toEqual([bob]);
      expect(selectedChannelKey(roster, ["bob", invalid])).toBeNull();
      const alias: ChannelMember = { id: invalid, participant: ["local", "alice"] };
      expect(selectedChannelKey([bob, alias], ["bob", invalid])).toBeNull();
      expect(membersForKey([bob, alias], ab)).toEqual([]);
      for (const [node, peer] of [[invalid, "alice"], ["local", invalid]]) {
        const remote: ChannelMember = { id: "routed", participant: [node, peer] };
        const pairs = [bob.participant, remote.participant];
        expect(canonicalChannelKey(pairs)).toBeNull();
        expect(channelMembers({ ...room, members: ["bob", remote.id] }, [
          { id: remote.id, remote_node_id: node,
            endpoint: { kind: "remote", remote_hub_id: "hub-1", remote_peer_id: peer } } as PeerStatusSummary,
        ])).toEqual([bob]);
        expect(selectedChannelKey([bob, remote], ["bob", remote.id])).toBeNull();
        expect(membersForKey([bob, remote], JSON.stringify(pairs))).toEqual([]);
      }
    }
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
    expect(decodeWsEvent({ ...event, payload: message("legacy") })?.payload).toMatchObject({ channel_id: "main" });
    for (const channel_id of [42, null, {}, [], "", "  "]) {
      expect(decodeWsEvent({ ...event, payload: { ...event.payload, channel_id } })).toBeNull();
    }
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

  it("resolves a draft opened before status against the loaded node and channel list", async () => {
    const ui = await keyboardHost();
    const props = { rooms: [{ ...room, members: ["alice", "bob"] }] };
    await ui.render(workspace(props));
    await ui.click("Open channel");
    for (const input of ui.nodes("input")) await ui.fire(input, "click");
    await ui.click("Open");
    expect(active(ui)).toBe(ab);
    await ui.render(workspace({ ...props, localNodeId: "node-A",
      listRoomChannels: async () => [channel("ch-ab", 1, '[["node-A","alice"],["node-A","bob"]]')],
    }));
    expect(active(ui)).toBe("ch-ab");
    expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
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

async function connected(
  messages: ChatMessage[], channels: number | RoomChannel[] | Promise<RoomChannel[]> = 4, overrides: Partial<Controller> = {},
) {
  const ui = await roomTimelineHost();
  const roomStore = createRoomStore();
  vi.spyOn(api, "listRoomChannels").mockImplementation(async () =>
    typeof channels === "number" ? [channel("ab", channels)] : channels);
  vi.spyOn(api, "getRoomUsage").mockRejectedValue(new Error("offline"));
  vi.spyOn(api, "getPeerModels").mockRejectedValue(new Error("offline"));
  const onJump = vi.fn((key: string) => ({ key, channel: active(ui) }));
  locate.mockImplementation(onJump);
  function App({ history, updates }: { history: ChatMessage[]; updates?: Partial<Controller> }) {
    const [route, navigate] = useState({ tab: "rooms", roomId: room.id });
    desktop.route = route;
    const model = { desktop, navigate, rooms: [room, other], selectedRoomId: route.roomId, messages: history,
      roomStore, online: true, peers: [], sessions: [], deliveries: [], approvals: [], roomRead: {},
      messageReads: { subscribe: () => () => {}, getSnapshot: () => undefined }, ...overrides, ...updates,
    } as unknown as Controller;
    return <ConnectedRoomsWorkspace model={model} />;
  }
  const render = (history: ChatMessage[], updates?: Partial<Controller>) => ui.render(<App history={history} updates={updates} />);
  await render(messages);
  const rows = () => ui.container.querySelectorAll("[data-message-id]").map(n => n.getAttribute("data-message-id"));
  return { ui, rows, onJump, roomStore, render };
}

describe("connected channel sends", () => {
  const key = '[["node-A","alice"],["node-A","bob"]]';
  const local = {
    rooms: [{ ...room, members: ["alice", "bob", "alice", "human"] }], localNodeId: "node-A",
    peers: ["alice", "bob"].map(id => ({ id, endpoint: { kind: "local" } } as PeerStatusSummary)),
  };
  async function pickBoth(ui: Awaited<ReturnType<typeof roomTimelineHost>>) {
    await ui.click("Open channel");
    expect(ui.nodes("label").map(node => node.textContent)).toEqual(["alice", "bob"]);
    for (const input of ui.nodes("input")) await ui.fire(input, "click");
    await ui.click("Open");
    expect(ui.nodes("output")[0].textContent).toBe("alice,bob");
    expect(ui.button("Send message").hasAttribute("disabled")).toBe(false);
  }

  it("posts the whole draft subset, adopts the returned ID before the echo, then sends by ID only", async () => {
    const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
    const result = { room_id: room.id, message_id: "first", deliveries: [], channel_id: "ch-ab" };
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json(result))
      .mockResolvedValueOnce(Response.json({ ...result, message_id: "second" }))
      .mockResolvedValueOnce(Response.json({ ...result, message_id: "third", channel_id: "main" }));
    vi.stubGlobal("fetch", fetcher);
    const { ui, render, rows } = await connected([], [], { ...local, handleSendRoomMessage: api.sendRoomMessage });
    await ui.click("Chat");
    await pickBoth(ui);
    expect(active(ui)).toBe(key);
    await ui.click("Send message");
    expect(fetcher.mock.calls[0][0]).toMatch(/\/rooms\/one\/messages$/);
    const base = { from_peer: "human", room_id: room.id, content: "Hello",
      targets: [{ peer_id: "alice", session_strategy: { kind: "auto" } }] };
    expect(JSON.parse(fetcher.mock.calls[0][1].body)).toEqual({ ...base, channel_peers: ["alice", "bob"] });
    expect(active(ui)).toBe("ch-ab");
    expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
    expect(ui.button("Send message").hasAttribute("disabled")).toBe(false);
    await ui.click("Send message");
    expect(JSON.parse(fetcher.mock.calls[1][1].body)).toEqual({ ...base, channel_id: "ch-ab" });
    await render([message("first", "ch-ab"), message("second", "ch-ab")]);
    expect(rows()).toEqual(["first", "second"]);
    await ui.fire(ui.role("tab")[0], "click");
    await ui.click("Send message");
    expect(JSON.parse(fetcher.mock.calls[2][1].body)).toEqual(base);
    expect(read).not.toHaveBeenCalled();
  });

  it.each(["ACK then status", "status then ACK", "ACK then peer_updated"])(
    "keeps an unlisted channel sendable without duplicating its draft: %s", async order => {
      const ack = Promise.withResolvers<Awaited<ReturnType<typeof api.sendRoomMessage>>>();
      const list = Promise.withResolvers<RoomChannel[]>();
      const send = vi.fn<typeof api.sendRoomMessage>().mockReturnValueOnce(ack.promise)
        .mockResolvedValue({ room_id: room.id, message_id: "second", deliveries: [], channel_id: "ch-ab" });
      const remote = order === "ACK then peer_updated";
      const updated = remote ? { peers: [local.peers[0], {
        id: "bob", remote_node_id: "node-B",
        endpoint: { kind: "remote", remote_hub_id: "hub-7", remote_peer_id: "robert" },
      } as PeerStatusSummary] } : { localNodeId: "node-A" };
      const listedKey = remote ? '[["node-A","alice"],["node-B","robert"]]' : key;
      const { ui, render } = await connected([], list.promise, {
        ...local, localNodeId: remote ? "node-A" : undefined, handleSendRoomMessage: send,
      });
      await pickBoth(ui);
      expect(active(ui)).toBe(remote ? key : ab);
      await ui.click("Send message");
      expect(send).toHaveBeenCalledWith(room.id, expect.objectContaining({ channel_peers: ["alice", "bob"] }));
      if (order === "status then ACK") {
        await render([], updated);
        expect(active(ui)).toBe(key);
        expect(ui.nodes("output")[0].textContent).toBe("alice,bob");
      }
      await act(async () => ack.resolve({ room_id: room.id, message_id: "first", deliveries: [], channel_id: "ch-ab" }));
      if (order !== "status then ACK") {
        expectConfirmed();
        await render([], updated);
      }

      function expectConfirmed() {
        expect(active(ui)).toBe("ch-ab");
        expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
        expect(ui.nodes("output")[0].textContent).toBe("alice,bob");
        expect(ui.button("Send message").hasAttribute("disabled")).toBe(false);
      }
      expectConfirmed();
      expect(ui.role("tab")[1].textContent).toBe("alice + bob0");
      await render([message("first", "ch-ab")], updated);
      expectConfirmed();
      expect(ui.role("tab")[1].textContent).toBe("alice + bob1");
      await pickBoth(ui);
      expectConfirmed();
      await ui.click("Send message");
      expect(send.mock.calls[1][1].channel_id).toBe("ch-ab");
      expect(send.mock.calls[1][1]).not.toHaveProperty("channel_peers");
      await act(async () => list.resolve([channel("ch-ab", 1, listedKey)]));
      expectConfirmed();
      expect(ui.role("tab")[1].textContent).toBe("Channel ch-ab1");
    },
  );

  it("does not steal focus when a draft acknowledgement follows an explicit tab change", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof api.sendRoomMessage>>>();
    const { ui, render } = await connected([], [], { ...local, handleSendRoomMessage: () => pending.promise });
    await pickBoth(ui);
    await ui.click("Send message");
    await ui.fire(ui.role("tab")[0], "click");
    await render([message("first", "ch-ab")]);
    await act(async () => pending.resolve({ room_id: room.id, message_id: "first", deliveries: [], channel_id: "ch-ab" }));
    expect(active(ui)).toBe("main");
    expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
  });

  it("reuses a node-A channel for both local members without a duplicate draft or disabled composer", async () => {
    const send = vi.fn().mockResolvedValue({ room_id: room.id, message_id: "next", deliveries: [], channel_id: "ch-ab" });
    const { ui } = await connected([message("first", "ch-ab")], [channel("ch-ab", 1, key)],
      { ...local, handleSendRoomMessage: send });
    await pickBoth(ui);
    expect(active(ui)).toBe("ch-ab");
    expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
    await ui.click("Send message");
    expect(send.mock.calls[0][1].channel_id).toBe("ch-ab");
    expect(send.mock.calls[0][1]).not.toHaveProperty("channel_peers");
    expect(send.mock.calls[0][1]).not.toHaveProperty("reply_to");
  });
});

describe("connected channel timeline", () => {
  const older = Array.from({ length: 4 }, (_, i) => message(`older-${i}`, "ab"));

  it("expands the initial 100 main messages once and never shows an empty channel while waiting", async () => {
    const recent = Array.from({ length: 100 }, (_, i) => ({ ...message(`recent-${i}`, "main"), created_at: i + 2 }));
    const expanded = Promise.withResolvers<ChatMessage[]>();
    const read = vi.spyOn(api, "listRoomMessages").mockResolvedValueOnce(recent).mockReturnValueOnce(expanded.promise);
    const { ui, rows } = await connected(await api.listRoomMessages(room.id, 100));
    await ui.click("Chat");
    expect(rows()).toHaveLength(100);
    expect(read).toHaveBeenCalledTimes(1);
    await ui.click("Channel ab4");
    expect(active(ui)).toBe("ab");
    expect(read).toHaveBeenLastCalledWith(room.id, 500, { signal: expect.any(AbortSignal) });
    expect(ui.container.textContent).toContain("Loading messages");
    expect(ui.container.textContent).not.toContain("No messages yet");
    await act(async () => expanded.resolve([...older, ...recent]));
    expect(rows()).toEqual(older.map(m => m.id));
    expect(ui.container.textContent).not.toContain("No messages yet");
    expect(ui.container.textContent).not.toContain("Loading messages");
    expect(read).toHaveBeenCalledTimes(2);
  });

  it("fills a partially loaded channel without counting duplicate rows", async () => {
    const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue(older);
    const { ui, rows } = await connected([older[0], older[1], older[2], older[2]]);
    await ui.click("Channel ab4");
    await ui.click("Chat");
    expect(read).toHaveBeenCalledTimes(1);
    expect(rows()).toEqual(older.map(m => m.id));
  });

  it("aborts on tab and room changes and ignores late results even after reopening the same tab", async () => {
    const first = Promise.withResolvers<ChatMessage[]>();
    const second = Promise.withResolvers<ChatMessage[]>();
    const read = vi.spyOn(api, "listRoomMessages").mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    const { ui, roomStore } = await connected([message("now")]);
    const reconcile = vi.spyOn(roomStore, "reconcile");
    await ui.click("Channel ab4");
    await ui.click("Main1");
    expect(read.mock.calls[0]?.[2]?.signal?.aborted).toBe(true);
    await ui.click("Channel ab4");
    await act(async () => first.resolve([message("late", "stale")]));
    expect(reconcile).not.toHaveBeenCalled();
    expect(ui.role("tab").map(tabId)).toEqual(["main", "ab"]);
    await ui.click("Other room");
    expect(read.mock.calls[1]?.[2]?.signal?.aborted).toBe(true);
    await act(async () => second.resolve(older));
    expect(reconcile).not.toHaveBeenCalled();
    expect(ui.role("tab").map(tabId)).toEqual(["main"]);
    expect(read).toHaveBeenCalledTimes(2);
  });

  it.each([0, 1, 500])("stops after a %i-row expansion without channel messages", async size => {
    const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue(Array.from({ length: size }, (_, i) => message(`m${i}`)));
    const { ui, rows } = await connected([message("m0")]);
    await ui.click("Channel ab4");
    await ui.click("Chat");
    expect(rows()).toEqual([]);
    expect(ui.container.textContent).toContain("loaded history");
    expect(ui.container.textContent).not.toContain("Loading messages");
    expect(ui.container.textContent).not.toContain("No messages yet");
    expect(read).toHaveBeenCalledTimes(1);
  });

  it("stops on failure and allows an explicit retry", async () => {
    const read = vi.spyOn(api, "listRoomMessages").mockRejectedValueOnce(new Error("history unavailable")).mockResolvedValue(older);
    const { ui, rows } = await connected([message("now")]);
    await ui.click("Channel ab4");
    await ui.click("Chat");
    expect(ui.container.textContent).toContain("history unavailable");
    expect(ui.container.textContent).not.toContain("No messages yet");
    expect(read).toHaveBeenCalledTimes(1);
    await ui.click("Retry");
    expect(read).toHaveBeenCalledTimes(2);
    expect(rows()).toEqual(older.map(m => m.id));
  });

  it("filters legacy, blank, explicit main and pending messages and reveals a source before locating it", async () => {
    const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
    const { ui, rows, onJump, roomStore } = await connected([
      { ...message("a"), source_message_id: "source" }, message("b", ""), message("c", "main"), message("source", "ab"),
    ], 2);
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
    expect(read).not.toHaveBeenCalled();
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
    const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue([message("also-main"), hit]);
    const { ui, rows, onJump } = await connected([message("now")]);
    await ui.fire(ui.nodes("button").find(n => n.getAttribute("aria-label") === "Search messages")!, "click");
    const input = ui.nodes("input")[0];
    input.value = "past";
    await ui.fire(input, "input");
    await ui.fire(ui.role("search")[0], "submit");
    await ui.fire(ui.nodes("button").find(n => n.textContent.includes("match"))!, "click");
    expect(active(ui)).toBe("ab");
    expect(rows()).toEqual(["past"]);
    expect(read).toHaveBeenCalledTimes(1);
    expect(onJump.mock.results.at(-1)?.value).toEqual({ key: expect.stringContaining("past"), channel: "ab" });
    expect(ui.container.querySelector("[data-highlighted]")?.getAttribute("data-message-id")).toBe("past");
  });
});
