import { act, useState, type ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { api } from "@/api";
import type { Controller } from "@/app/controller";
import { ConnectedRoomsWorkspace } from "@/features/rooms/ConnectedRoomsWorkspace";
import { createRoomInteraction } from "@/features/rooms/timeline/v2/roomCoord";
import * as backend from "@/api";
import { RoomsWorkspace, type RoomsWorkspaceProps } from "@/features/rooms/RoomsWorkspace";
import {
  MAIN_CHANNEL_ID, buildChannelTabs, canonicalChannelKey, channelMembers, selectedChannelKey, type ChannelMember,
} from "@/features/rooms/channels";
import { membersForKey } from "@/features/rooms/channels/model";
import { createRoomStore } from "@/features/rooms/stream/view";
import { decodeList, decodeWsEvent, rows as guards } from "@/runtime/decode";
import type { ChatMessage, HumanMessageRequest, PeerStatusSummary, Room, RoomChannel, SendMessageResponse } from "@/types";
import { keyboardHost, type Host } from "../shared/keyboardHost";
import { jointDemoTransport } from "../shared/isolate";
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
vi.mock("@/PreferencesContext", async () => {
  const { getMessages } = await import("@/i18n");
  return { usePreferences: () => ({ resolvedLocale: "en", t: getMessages("en") }) };
});
vi.mock("@/features/rooms/composer/v2", () => ({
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
    Message: ({ isStreaming, ...props }: React.HTMLAttributes<HTMLDivElement> & { isStreaming?: boolean }) =>
      <div {...props} data-streaming={isStreaming || undefined} />,
    MessageResponse: pass, MessageContent: pass, MessageHeader: pass, MessageFooter: pass,
    Confirmation: ({ details }: { details: ReactNode }) => details,
  };
});
vi.mock("@heroui/react", async importOriginal => ({
  ...await importOriginal<typeof import("@heroui/react")>(),
  Input: () => null,
  Button: ({ children, onPress, isDisabled }: { children: ReactNode; onPress(): void; isDisabled?: boolean }) =>
    <button disabled={isDisabled} onClick={onPress}>{children}</button>,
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
function acknowledged(message_id: string, channel_id = "ch-ab", target_peer = "alice"): SendMessageResponse {
  return { room_id: room.id, message_id, channel_id, deliveries: [{
    id: "delivery-" + message_id, room_id: room.id, message_id, from_peer: "human", target_peer,
    session_strategy: { kind: "auto" }, status: "queued", attempts: 0, created_at: 1, updated_at: 1,
  }] };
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
    for (const input of ui.nodes("input").filter(node => node.getAttribute("type") !== "file")) await ui.fire(input, "click");
    await ui.click("Open");
    expect(active(ui)).toBe("stored");
    expect(ui.role("tab")).toHaveLength(2);
  });

  it("resolves a draft opened before status against the loaded node and channel list", async () => {
    const ui = await keyboardHost();
    const props = { rooms: [{ ...room, members: ["alice", "bob"] }] };
    await ui.render(workspace(props));
    await ui.click("Open channel");
    for (const input of ui.nodes("input").filter(node => node.getAttribute("type") !== "file")) await ui.fire(input, "click");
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
  const state = createRoomInteraction();
  vi.spyOn(backend, "hasAdminToken").mockReturnValue(true);
  const preview: Controller["handlePreviewHumanMessage"] = async (id, body) => ({
    room_id: id, op_id: body.op_id, reply_strategy: body.reply_strategy ?? "single",
    targets: [{ peer_id: "alice", session_strategy: { kind: "auto" } }],
    channel_id: body.channel_id, channel_peers: body.channel_peers,
    fingerprint: "reviewed", mentioned_peers: [], quoted_peer: null,
  });
  vi.spyOn(api, "listRoomChannels").mockImplementation(async () =>
    typeof channels === "number" ? [channel("ab", channels)] : channels);
  vi.spyOn(api, "getRoomUsage").mockRejectedValue(new Error("offline"));
  if (!vi.isMockFunction(api.getPeerModels)) vi.spyOn(api, "getPeerModels").mockRejectedValue(new Error("offline"));
  const onJump = vi.fn((key: string) => ({ key, channel: active(ui) }));
  locate.mockImplementation(onJump);
  function App({ history, updates }: { history: ChatMessage[]; updates?: Partial<Controller> }) {
    const [route, navigate] = useState({ tab: "rooms", roomId: overrides.rooms?.[0]?.id ?? room.id });
    desktop.route = route;
    const model = { desktop, navigate, rooms: [room, other], selectedRoomId: route.roomId, messages: history,
      interactionFor: () => state, handlePreviewHumanMessage: preview,
      roomStore, online: true, peers: [], sessions: [], deliveries: [], approvals: [], roomRead: {},
      messageReads: { subscribe: () => () => {}, getSnapshot: () => undefined }, ...overrides, ...updates,
    } as unknown as Controller;
    return <ConnectedRoomsWorkspace model={model} />;
  }
  const render = (history: ChatMessage[], updates?: Partial<Controller>) => ui.render(<App history={history} updates={updates} />);
  await render(messages);
  const rows = () => ui.container.querySelectorAll("[data-message-id]").map(n => n.getAttribute("data-message-id"));
  return { ui, rows, onJump, roomStore, render, state };
}

type TimelineUI = Awaited<ReturnType<typeof roomTimelineHost>>;
async function enable(ui: TimelineUI) {
  if (ui.button("Enable interaction")) await ui.click("Enable interaction");
}
function expectParticipants(ui: TimelineUI) {
  const select = ui.nodes("select").find(node => node.getAttribute("aria-label") === "Recipients");
  expect(select?.querySelectorAll("option").slice(1).map(option => option.textContent)).toEqual(["alice", "bob"]);
}
async function sendMessage(ui: TimelineUI) {
  const editor = ui.nodes("textarea")[0];
  editor.value = "Hello";
  await ui.fire(editor, "input");
  const select = ui.nodes("select").find(node => node.getAttribute("aria-label") === "Recipients")!;
  select.value = "alice";
  await ui.fire(select, "change");
  await ui.click("Preview");
  await ui.click("Confirm send");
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
    for (const input of ui.nodes("input").filter(node => node.getAttribute("type") !== "file")) await ui.fire(input, "click");
    await ui.click("Open");
    await enable(ui);
    expectParticipants(ui);
    expect(ui.nodes("textarea")[0].hasAttribute("readonly")).toBe(false);
  }

  it("posts the whole draft subset, adopts the returned ID before the echo, then sends by ID only", async () => {
    const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
    const result = acknowledged("first");
    const fetcher = vi.fn().mockResolvedValueOnce(Response.json(result))
      .mockResolvedValueOnce(Response.json({ ...result, message_id: "second" }))
      .mockResolvedValueOnce(Response.json({ ...result, message_id: "third", channel_id: "main" }));
    vi.stubGlobal("fetch", fetcher);
    const { ui, render, rows } = await connected([], [], { ...local, handleSendHumanMessage: api.sendHumanMessage });
    await ui.click("Chat");
    await pickBoth(ui);
    expect(active(ui)).toBe(key);
    await sendMessage(ui);
    expect(fetcher.mock.calls[0][0]).toMatch(/\/rooms\/one\/human-message$/);
    const base = { content: "Hello", targets: ["alice"], reply_strategy: "single",
      op_id: expect.any(String), preview_fingerprint: "reviewed" };
    expect(JSON.parse(fetcher.mock.calls[0][1].body)).toEqual({ ...base, channel_peers: ["alice", "bob"] });
    expect(active(ui)).toBe("ch-ab");
    expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
    expect(ui.nodes("textarea")[0].hasAttribute("readonly")).toBe(false);
    await sendMessage(ui);
    expect(JSON.parse(fetcher.mock.calls[1][1].body)).toEqual({ ...base, channel_id: "ch-ab" });
    await render([message("first", "ch-ab"), message("second", "ch-ab")]);
    expect(rows()).toEqual(["first", "second"]);
    await ui.fire(ui.role("tab")[0], "click");
    await sendMessage(ui);
    expect(JSON.parse(fetcher.mock.calls[2][1].body)).toEqual(base);
    expect(read).not.toHaveBeenCalled();
  });

  it.each(["ACK then status", "status then ACK", "ACK then peer_updated"])(
    "keeps an unlisted channel sendable without duplicating its draft: %s", async order => {
      const ack = Promise.withResolvers<Awaited<ReturnType<typeof api.sendHumanMessage>>>();
      const list = Promise.withResolvers<RoomChannel[]>();
      const send = vi.fn<typeof api.sendHumanMessage>().mockReturnValueOnce(ack.promise)
        .mockResolvedValue(acknowledged("second"));
      const remote = order === "ACK then peer_updated";
      const updated = remote ? { peers: [local.peers[0], {
        id: "bob", remote_node_id: "node-B",
        endpoint: { kind: "remote", remote_hub_id: "hub-7", remote_peer_id: "robert" },
      } as PeerStatusSummary] } : { localNodeId: "node-A" };
      const listedKey = remote ? '[["node-A","alice"],["node-B","robert"]]' : key;
      const { ui, render } = await connected([], list.promise, {
        ...local, localNodeId: remote ? "node-A" : undefined, handleSendHumanMessage: send,
      });
      await pickBoth(ui);
      expect(active(ui)).toBe(remote ? key : ab);
      await sendMessage(ui);
      expect(send.mock.calls[0]?.slice(0, 2)).toEqual([room.id, expect.objectContaining({ channel_peers: ["alice", "bob"] })]);
      if (order === "status then ACK") {
        await render([], updated);
        expect(active(ui)).toBe(key);
        expectParticipants(ui);
      }
      await act(async () => ack.resolve(acknowledged("first")));
      if (order !== "status then ACK") {
        expectConfirmed();
        await render([], updated);
      }

      function expectConfirmed() {
        expect(active(ui)).toBe("ch-ab");
        expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
        expectParticipants(ui);
        expect(ui.nodes("textarea")[0].hasAttribute("readonly")).toBe(false);
      }
      expectConfirmed();
      expect(ui.role("tab")[1].textContent).toBe("alice + bob0");
      await render([message("first", "ch-ab")], updated);
      expectConfirmed();
      expect(ui.role("tab")[1].textContent).toBe("alice + bob1");
      await pickBoth(ui);
      expectConfirmed();
      await sendMessage(ui);
      expect(send.mock.calls[1][1].channel_id).toBe("ch-ab");
      expect(send.mock.calls[1][1]).not.toHaveProperty("channel_peers");
      await act(async () => list.resolve([channel("ch-ab", 1, listedKey)]));
      expectConfirmed();
      expect(ui.role("tab")[1].textContent).toBe("Channel ch-ab1");
    },
  );

  it("does not steal focus when a draft acknowledgement follows an explicit tab change", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof api.sendHumanMessage>>>();
    const { ui, render } = await connected([], [], { ...local, handleSendHumanMessage: () => pending.promise });
    await pickBoth(ui);
    await sendMessage(ui);
    await ui.fire(ui.role("tab")[0], "click");
    await render([message("first", "ch-ab")]);
    await act(async () => pending.resolve(acknowledged("first")));
    expect(active(ui)).toBe("main");
    expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
  });

  it("reuses a node-A channel for both local members without a duplicate draft or disabled composer", async () => {
    const send = vi.fn().mockResolvedValue(acknowledged("next"));
    const { ui } = await connected([message("first", "ch-ab")], [channel("ch-ab", 1, key)],
      { ...local, handleSendHumanMessage: send });
    await pickBoth(ui);
    expect(active(ui)).toBe("ch-ab");
    expect(ui.role("tab").map(tabId)).toEqual(["main", "ch-ab"]);
    await sendMessage(ui);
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

  it("T15 shows attributed streams before their request page and hides unknown or conflicting frames", async () => {
    const { ui, roomStore } = await connected([message("main"), message("one", "ab")], 1);
    await ui.click("Chat");
    const delta = { room_id: room.id, peer_id: "alice", session_id: "s", message_id: "not-loaded" };
    await act(async () => {
      roomStore.dispatch({ type: "stream_delta", payload: { ...delta, channel_id: "ab", delta: "review" } });
      roomStore.dispatch({ type: "stream_delta", payload: { ...delta, delta: " second" } });
      roomStore.dispatch({ type: "stream_delta", payload: { ...delta, channel_id: "main", delta: "bad-frame" } });
      roomStore.dispatch({ type: "stream_delta", payload: { ...delta, message_id: "another", delta: "unknown-frame" } });
    });
    const streamRows = () => ui.container.querySelectorAll("[data-row-key]").filter(row =>
      row.getAttribute("data-row-key")?.startsWith("stream:"));
    expect(streamRows()).toHaveLength(0);
    await ui.fire(ui.role("tab").find(tab => tabId(tab) === "ab")!, "click");
    expect(streamRows()).toHaveLength(1);
    const toggle = streamRows()[0].querySelector("[data-ai-card-toggle]");
    if (toggle?.getAttribute("aria-expanded") === "false") await ui.fire(toggle, "click");
    expect(ui.container.textContent).toContain("review second");
    expect(ui.container.textContent).not.toMatch(/bad-frame|unknown-frame/);
    await ui.fire(ui.role("tab")[0], "click");
    expect(streamRows()).toHaveLength(0);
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
    await enable(ui);
    expectParticipants(ui);
    await ui.fire(ui.role("tab")[0], "click");
    expect(rows()).toEqual(["a", "b", "c"]);
    expect(ui.container.querySelector("[data-highlighted]")).toBeNull();
  });

  it("locates a direct quote and a separate handoff source independently without previewing another channel", async () => {
    const { ui, onJump } = await connected([
      message("quoted"), message("origin", "ab"),
      { ...message("result"), reply_to: "quoted", source_message_id: "origin" },
    ]);
    await ui.click("Chat");
    const result = () => ui.container.querySelector('[data-message-id="result"]')!;
    expect(result().textContent).not.toContain("body origin");
    expect(result().querySelector('[data-reference="reply"]')?.textContent).toContain("body quoted");
    await ui.fire(result().querySelector('[data-reference="reply"]')!, "click");
    expect(onJump.mock.results.at(-1)?.value).toEqual({ key: expect.stringContaining("quoted"), channel: "main" });
    await ui.fire(result().querySelector('[data-reference="source"]')!, "click");
    expect(onJump.mock.results.at(-1)?.value).toEqual({ key: expect.stringContaining("origin"), channel: "ab" });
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
    await ui.click("All rooms");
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

async function setSelection(ui: TimelineUI, label: string, value: string) {
  const field = ui.nodes("select").find(node => node.getAttribute("aria-label") === label)!;
  expect(field.querySelectorAll("option").some(option => option.getAttribute("value") === value)).toBe(true);
  field.value = value;
  await ui.fire(field, "change");
}

async function enterText(ui: TimelineUI, text: string) {
  const field = ui.nodes("textarea")[0];
  field.value = text;
  await ui.fire(field, "input");
}

function messageAction(ui: TimelineUI, id: string, label: string) {
  const row = ui.container.querySelector(`[data-message-id="${id}"]`);
  return row?.querySelectorAll("button").find(button => button.textContent === label);
}

it("T02 hides placeholder sessions and keeps the draft if a receipt differs from the preview", async () => {
  const send = vi.fn().mockResolvedValueOnce(acknowledged("first", "main", "bob"))
    .mockResolvedValueOnce(acknowledged("first", "main"));
  const { ui, state } = await connected([message("start")], [], {
    rooms: [{ ...room, peer_sessions: { alice: "__new__", bob: "__new__:old" } }],
    sessions: ["__new__", " __new__:pending ", "existing"].map(session_id =>
      ({ session_id, peer_id: "alice", run_state: "idle", updated_at: 1 })),
    handleSendHumanMessage: send,
  });
  await ui.click("Chat");
  await enable(ui);
  const choices = ui.nodes("select").find(node => node.getAttribute("aria-label") === "Session alice")!;
  expect(choices.querySelectorAll("option").map(node => node.getAttribute("value")))
    .toEqual(["auto", "new", "id:existing"]);
  expect(ui.container.textContent).not.toContain("__new__");
  await enterText(ui, "@alice review");
  const draft = state.getSnapshot().draft;
  await ui.click("Preview");
  await ui.click("Confirm send");
  expect(ui.role("alert")).toHaveLength(1);
  expect(state.getSnapshot().draft).toBe(draft);
  await ui.click("Preview");
  await ui.click("Confirm send");
  expect(send.mock.calls.map(([, body]) => body.op_id)).toEqual([draft.op_id, draft.op_id]);
  expect(state.getSnapshot().draft.content).toBe("");
});

it("T14 preserves per-channel reply, session, model, attachment and newer input through a late ACK", async () => {
  const deferred = Promise.withResolvers<SendMessageResponse>();
  const send = vi.fn<Controller["handleSendHumanMessage"]>().mockReturnValueOnce(deferred.promise);
  vi.spyOn(api, "uploadRoomAttachment").mockResolvedValue({
    name: "review.txt", mime_type: "text/plain", size_bytes: 1, uri: "r:review", preview_url: "",
  });
  vi.spyOn(api, "getPeerModels").mockResolvedValue({
    peer_id: "alice", harness_kind: "codex", supports_model_override: true, models: [{ id: "alpha" }, { id: "beta" }],
  });
  const { ui, state } = await connected([message("main-1"), message("ab-1", "ab")], 1, {
    handleSendHumanMessage: send,
    sessions: ["C1", "C2"].map(session_id => ({ session_id, peer_id: "alice", run_state: "idle", updated_at: 1 })),
    peers: [{ id: "alice", harness_kind: "codex", endpoint: { kind: "local" } } as PeerStatusSummary],
  });
  await ui.click("Chat");
  await enable(ui);
  await ui.fire(messageAction(ui, "main-1", "Reply")!, "click");
  await enterText(ui, "Main draft");
  await setSelection(ui, "Session alice", "id:C1");
  await setSelection(ui, "Model alice", "alpha");
  await ui.click("Channel ab1");
  await ui.fire(messageAction(ui, "ab-1", "Reply")!, "click");
  await enterText(ui, "Review");
  await setSelection(ui, "Session alice", "id:C2");
  await setSelection(ui, "Model alice", "beta");
  const input = ui.nodes("input").find(node => node.type === "file" || node.getAttribute("type") === "file")!;
  Object.assign(input, { files: [new File(["a"], "review.txt")] });
  await ui.fire(input, "change");
  await ui.click("Main1");
  expect(ui.nodes("textarea")[0].value).toBe("Main draft");
  expect(state.getSnapshot().draft).toMatchObject({
    reply_to: "main-1", routes: [{ peer_id: "alice", session_strategy: { session_id: "C1" }, model: "alpha" }],
  });
  expect(state.getSnapshot().draft.attachments).toBeUndefined();
  await ui.click("Channel ab1");
  await ui.click("Preview");
  await ui.click("Confirm send");
  expect(send.mock.calls[0][1]).toMatchObject({
    content: "Review", reply_to: "ab-1", attachments: [{ uri: "r:review" }], channel_id: "ab",
    routes: [{ peer_id: "alice", session_strategy: { kind: "existing", session_id: "C2", fallback_to_new: false }, model: "beta" }],
  });
  await ui.click("Main1");
  await enterText(ui, "Main edited");
  await act(async () => deferred.resolve(acknowledged("ack", "ab")));
  expect(active(ui)).toBe("main");
  expect(ui.nodes("textarea")[0].value).toBe("Main edited");
  expect(state.forChannel("ab").getSnapshot().draft.content).toBe("");
});

it("T15 locates an old source by ID beyond 501 unrelated main messages and scopes the search to its channel", async () => {
  const source = message("old", "ab");
  const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue([source]);
  const search = vi.spyOn(api, "searchMessages").mockResolvedValue([{ message: source, snippet: "match" }]);
  const main = Array.from({ length: 501 }, (_, i) => ({ ...message("main-" + i), created_at: i + 2 }));
  const { ui, rows, onJump } = await connected(main, 1, {
    rooms: [{ ...room, summary: {
      content: "Summary", completed: [], open_issues: [], next_steps: [], source_message_id: source.id,
      rev: 1, updated_at: 7, updated_by: "alice",
    } }],
    selectRoomChannel: vi.fn(),
  });
  const { getRoomSummaryMessages } = await import("@/features/rooms/summary");
  await ui.click(getRoomSummaryMessages("en").jumpToSource);
  expect(read).toHaveBeenCalledExactlyOnceWith(room.id, 1, { message_id: "old", signal: expect.any(AbortSignal) });
  expect(active(ui)).toBe("ab");
  expect(rows()).toEqual(["old"]);
  expect(onJump.mock.results.at(-1)?.value).toEqual({ key: expect.stringContaining("old"), channel: "ab" });
  await ui.fire(ui.nodes("button").find(n => n.getAttribute("aria-label") === "Search messages")!, "click");
  const input = ui.nodes("input")[0];
  input.value = "match";
  await ui.fire(input, "input");
  await ui.fire(ui.role("search")[0], "submit");
  expect(search).toHaveBeenCalledExactlyOnceWith("match", room.id, 50, { channel_id: "ab" });
  expect(ui.nodes("button").some(node => node.textContent.includes("match"))).toBe(true);
});

it("T13 distinguishes an attributed supplement from a new quote and reports each stop result", async () => {
  const original = { ...message("msg"), request_id: "request", targets: ["alice"], turn_id: "turn",
    pending_for: ["alice"], claimed_now: false, action_required: false };
  const stop = vi.fn<Controller["handleStopRequest"]>().mockResolvedValue({
    request_id: "request", stopped: true,
    deliveries: [{
      id: "delivery", room_id: room.id, message_id: original.id, from_peer: "human", target_peer: "alice",
      attempts: 1, created_at: 1, updated_at: 2, session_strategy: { kind: "auto" }, status: "dispatched",
    }],
    targets: [{ delivery_id: "delivery", target_peer: "alice", status: "dispatched", stop_status: "unconfirmed" }],
  });
  const send = vi.fn<Controller["handleSendHumanMessage"]>().mockResolvedValue({
    ...acknowledged("supplement", "main"), execution_started: false,
  });
  const { ui, state } = await connected([original], [], { handleStopRequest: stop, handleSendHumanMessage: send });
  await ui.click("Chat");
  const direction = ui.container.querySelector("[data-room-direction]")!;
  expect(direction.getAttribute("data-action-required")).toBe("false");
  expect(direction.textContent).toContain("Pending delivery to alice");
  expect(direction.textContent).toContain("Claimed now No");
  await enable(ui);
  await ui.click("Supplement request");
  await enterText(ui, "Additional evidence");
  await ui.click("Preview");
  await ui.click("Confirm send");
  expect(send.mock.calls[0][1]).toMatchObject({ reply_to: "msg", supplement_request_id: "request" });
  expect(ui.container.textContent).toContain("Supplement saved, execution has not started");
  await ui.click("Reply");
  expect(state.getSnapshot().draft.reply_to).toBe("msg");
  expect(state.getSnapshot().draft.supplement_request_id).toBeUndefined();
  await ui.click("Stop request");
  await ui.click("Confirm stop");
  expect(stop).toHaveBeenCalledExactlyOnceWith(room.id, "request");
  expect(ui.container.textContent).toContain("Stop unconfirmed");
});

it("keeps history and channel reads available without administrator write actions", async () => {
  const history = [message("visible"), message("review", "ab")];
  const { ui, render } = await connected(history);
  expect(ui.button("Add summary")).toBeDefined();
  await enable(ui);
  vi.mocked(backend.hasAdminToken).mockReturnValue(false);
  await render(history);
  expect(ui.button("Add summary")).toBeUndefined();
  expect(ui.container.querySelector("[data-room-title-trigger]")?.hasAttribute("disabled")).toBe(true);
  await ui.click("Chat");
  await ui.fire(ui.role("tab")[1], "click");
  expect(active(ui)).toBe("ab");
  expect(ui.container.textContent).toContain("body review");
  expect(messageAction(ui, "review", "Reply")).toBeUndefined();
});

it("only resolves a room approval when interaction is enabled by an administrator", async () => {
  const resolve = vi.fn();
  const { ui, render } = await connected([message("visible")], [], {
    approvals: [{ id: "approval", room_id: room.id, peer_id: "alice", title: "Review", detail: "",
      source: "goal", kind: "custom", status: "pending", created_at: 1 }],
    handleResolveApproval: resolve,
  });
  await ui.click("Chat");
  const decisions = () => ui.container.querySelector('[data-approval-id="approval"]')!
    .querySelectorAll("button").filter(button => /approve|deny/i.test(button.textContent));
  expect(decisions().length).toBeGreaterThan(0);
  expect(decisions().every(button => button.hasAttribute("disabled"))).toBe(true);
  await enable(ui);
  expect(decisions().some(button => !button.hasAttribute("disabled"))).toBe(true);
  vi.mocked(backend.hasAdminToken).mockReturnValue(false);
  await render([message("visible")]);
  expect(decisions().every(button => button.hasAttribute("disabled"))).toBe(true);
  expect(resolve).not.toHaveBeenCalled();
});

it("reopens a stopped request with durable target outcomes and only permits a fresh reply", async () => {
  const deliveries = (["cancelled", "dispatched", "delivered", "failed"] as const).map(status => ({
    ...acknowledged("stopped").deliveries[0], id: status, target_session: status, status,
  }));
  const original: ChatMessage = {
    ...message("stopped"), request_id: "previous", turn_id: "turn", request_stopped: true,
    request_status: "pending_answer", targets: ["alice", "bob"], deliveries,
  };
  const { ui, state } = await connected([original], [], {
    deliveries, handleRetryDelivery: vi.fn(), handleCancelDelivery: vi.fn(), handleStopRequest: vi.fn(),
  });
  await ui.click("Chat");
  await enable(ui);
  const row = ui.container.querySelector('[data-message-id="stopped"]')!;
  expect(row.querySelector("[data-room-direction]")?.getAttribute("data-request-stage")).toBe("stopped");
  expect(row.querySelectorAll("[data-stop-status]").map(n => n.getAttribute("data-stop-status")))
    .toEqual(["stopped", "unconfirmed", "already_received", "already_failed", "unconfirmed"]);
  for (const label of ["Stop unconfirmed", "Already received", "Already failed"]) expect(row.textContent).toContain(label);
  expect(row.querySelectorAll("[data-delivery-id]").flatMap(n => n.querySelectorAll("button"))).toEqual([]);
  expect(messageAction(ui, original.id, "Stop request")).toBeUndefined();
  expect(messageAction(ui, original.id, "Supplement request")).toBeUndefined();
  await ui.fire(messageAction(ui, original.id, "Reply")!, "click");
  expect(state.getSnapshot().draft.reply_to).toBe(original.id);
  expect(state.getSnapshot().draft.supplement_request_id).toBeUndefined();
});

// room_joint_demo creates an isolated, temporary Hub and invokes one phase
// at a time. These cases never run against the user's configured Desktop.
if (process.env.FLOCK_TEST_HUB_URL) {
  it.each(["T22A", "T22B", "T22C"])("%s real Desktop room controls with HTTP and WS", async phase => {
    const env = process.env;
    const base = new URL(env.FLOCK_TEST_HUB_URL!);
    if (base.protocol !== "http:" || base.hostname !== "127.0.0.1" || !base.port ||
        !env.FLOCK_TEST_HUB_TOKEN || !env.FLOCK_TEST_ROOM_ID || !env.FLOCK_TEST_SESSION ||
        !env.FLOCK_TEST_CWD || !env.FLOCK_TEST_PEER) throw new Error("Expected the isolated room_joint_demo fixture");
    const roomId = env.FLOCK_TEST_ROOM_ID;
    const peer = env.FLOCK_TEST_PEER;
    const sessionId = env.FLOCK_TEST_SESSION;
    const { http, connect } = jointDemoTransport();
    // Route the real API client to the Rust fixture's ephemeral loopback port.
    vi.stubGlobal("fetch", (input: string, init: RequestInit) => {
      const url = new URL(input);
      if (url.origin !== backend.getHttpUrl()) throw new Error("Unexpected API origin");
      return http(new URL(url.pathname + url.search, base), init);
    });
    backend.setWebSessionToken(env.FLOCK_TEST_HUB_TOKEN);
    const socketUrl = new URL(backend.getWsUrl());
    socketUrl.host = base.host;
    const socket = connect(socketUrl);
    const inbox = new Map<string, ChatMessage>();
    const ready = Promise.withResolvers<void>();
    socket.onmessage = ({ data }) => {
      const event = decodeWsEvent(JSON.parse(String(data)));
      if (event?.type === "snapshot") ready.resolve();
      if ((event?.type === "message_created" || event?.type === "message_updated") && event.payload.room_id === roomId) {
        inbox.set(event.payload.id, event.payload);
      }
    };
    socket.onerror = () => ready.reject(new Error("Room demo WS connection failed"));
    try {
      await ready.promise;
      const current = (await api.listRooms()).find(item => item.id === roomId)!;
      expect(current.members).toContain(peer);
      const status = await api.status({ passive: true });
      const history = await api.listRoomMessages(roomId, 100, { channel_id: "main" });
      const channels = await api.listRoomChannels(roomId);
      const sent: { body: HumanMessageRequest; result: SendMessageResponse }[] = [];
      const { ui, render, rows, state } = await connected(history, channels, {
        rooms: [current], selectRoomChannel: vi.fn(), localNodeId: status.local_node_id, peers: status.peers,
        sessions: [{ session_id: sessionId, peer_id: peer, workspace_path: env.FLOCK_TEST_CWD, run_state: "idle", updated_at: 1 }],
        handlePreviewHumanMessage: api.previewHumanMessage,
        handleSendHumanMessage: async (id, body) => {
          const result = await api.sendHumanMessage(id, body);
          sent.push({ body, result });
          return result;
        },
        handleStopRequest: (_id, requestId) => api.stopRequest(requestId),
        handleRoomPause: async (id, pause) => {
          const result = await (pause ? api.pauseRoom(id) : api.resumeRoom(id));
          state.setPaused(result.paused);
        },
      });
      await ui.click("Chat");
      await enable(ui);

      async function untilVisible(label: string) {
        await vi.waitFor(async () => {
          await act(async () => {});
          const problem = ui.role("alert")[0];
          if (problem) throw new Error(problem.textContent);
          expect(ui.button(label)).toBeDefined();
        }, { timeout: 8000 });
      }
      async function runAction(label: string, confirm: string, done: string) {
        await ui.click(label);
        await ui.click(confirm);
        await untilVisible("Close");
        expect(ui.container.textContent).toContain(done);
        await ui.click("Close");
      }
      async function submit(text: string, supplement = false) {
        await enterText(ui, text);
        if (!supplement) {
          await setSelection(ui, "Recipients", peer);
          await setSelection(ui, "Session " + peer, "id:" + sessionId);
        }
        await ui.click("Preview");
        await untilVisible("Confirm send");
        const targets = ui.container.querySelectorAll("[data-preview-target]");
        expect(targets.map(target => target.getAttribute("data-preview-target"))).toEqual([peer]);
        expect(targets[0].textContent).toContain(sessionId);
        expect(targets[0].textContent).toContain(env.FLOCK_TEST_CWD);
        const before = sent.length;
        await ui.click("Confirm send");
        await untilVisible("Preview");
        expect(sent).toHaveLength(before + 1);
        return sent[before];
      }
      if (phase === "T22C") {
        const id = env.FLOCK_TEST_REQUEST_ID!;
        const original = history.find(item => item.id === id)!;
        expect(original.request_id).toBeTruthy();
        await runAction("Resume room", "Confirm resume", "Room resumed");
        await vi.waitFor(async () => {
          const [row] = await api.listRoomMessages(roomId, 1, { message_id: id });
          const delivery = row.deliveries?.[0];
          expect(delivery?.status).toEqual("dispatched");
          expect(delivery?.wait_reason).not.toBe("awaiting_dispatch_start");
        }, { timeout: 15000 });
        await ui.fire(messageAction(ui, id, "Stop request")!, "click");
        await ui.click("Confirm stop");
        await untilVisible("Close");
        const statuses = ui.container.querySelector("dialog")!.querySelectorAll("[data-stop-status]").map(item => item.getAttribute("data-stop-status"));
        expect(statuses).toEqual(expect.arrayContaining(["stopped", "unconfirmed"]));
        await ui.click("Close");
        const reopened = await api.listRoomMessages(roomId, 100, { channel_id: "main" });
        await render(reopened);
        const requestRows = reopened.filter(row => row.request_id === original.request_id);
        expect(requestRows.length).toBeGreaterThan(0);
        const outcomes = requestRows.flatMap(row => {
          expect(row.request_stopped).toBe(true);
          expect(messageAction(ui, row.id, "Stop request")).toBeUndefined();
          expect(messageAction(ui, row.id, "Supplement request")).toBeUndefined();
          return ui.container.querySelector(`[data-message-id="${row.id}"]`)!
            .querySelectorAll("[data-stop-status]").map(item => item.getAttribute("data-stop-status"));
        });
        expect(outcomes).toEqual(expect.arrayContaining(["stopped", "unconfirmed"]));
        return;
      }
      if (phase === "T22B" && env.FLOCK_TEST_RESULT_ID && env.FLOCK_TEST_REVIEW_ID) {
        const first = history.find(row => row.from_peer === "human" && row.request_id === row.id &&
          row.content === "检查项目并给出最终结论");
        expect(first?.request_status).toBe("delivered");
        expect(first?.request_status_rev).toBeGreaterThanOrEqual(0);
        const panel = ui.container.querySelector(`[data-message-id="${first!.id}"]`)!.querySelector("[data-room-direction]")!;
        expect(panel.getAttribute("data-request-stage")).toBe("delivered");
        expect(panel.textContent).toContain("Request delivered");
        expect(rows()).toContain(env.FLOCK_TEST_RESULT_ID);
        expect(current.summary?.source_message_id).toBe(env.FLOCK_TEST_REVIEW_ID);
        async function quote(id: string) {
          const row = ui.container.querySelector(`[data-message-id="${id}"]`)!;
          const toggle = row.querySelector("[data-ai-card-toggle]");
          if (toggle?.getAttribute("aria-expanded") === "false") await ui.fire(toggle, "click");
          const reply = messageAction(ui, id, "Reply");
          expect(reply, `Expected Reply on ${id}`).toBeDefined();
          await ui.fire(reply!, "click");
        }
        await quote(env.FLOCK_TEST_RESULT_ID);
        await enterText(ui, "Main draft");
        const { getRoomSummaryMessages } = await import("@/features/rooms/summary");
        await ui.click(getRoomSummaryMessages("en").jumpToSource);
        await vi.waitFor(() => expect(rows()).toContain(env.FLOCK_TEST_REVIEW_ID), { timeout: 8000 });
        const reviewChannel = active(ui)!;
        expect(reviewChannel).not.toBe("main");
        expect(ui.role("alert").map(node => node.textContent)).toEqual([]);
        expect(ui.nodes("textarea")[0].value).toBe("");
        expect(state.forChannel(reviewChannel).getSnapshot().draft.reply_to).toBeUndefined();
        await quote(env.FLOCK_TEST_REVIEW_ID);
        await enterText(ui, "Review draft");
        const file = ui.nodes("input").find(node => node.getAttribute("type") === "file" || node.type === "file")!;
        Object.assign(file, { files: [new File(["review"], "review.txt", { type: "text/plain" })] });
        await ui.fire(file, "change");
        const attachment = () => ui.container.querySelector('[aria-label="Remove review.txt"]');
        await vi.waitFor(() => expect(attachment()).not.toBeNull(), { timeout: 8000 });
        const upload = state.forChannel(reviewChannel).getSnapshot().draft.attachments?.[0];
        expect(upload?.uri).toBeTruthy();
        await ui.fire(ui.role("tab")[0], "click");
        expect(ui.nodes("textarea")[0].value).toBe("Main draft");
        expect(state.getSnapshot().draft.reply_to).toBe(env.FLOCK_TEST_RESULT_ID);
        expect(state.getSnapshot().draft.attachments).toBeUndefined();
        expect(attachment()).toBeNull();
        await ui.fire(ui.role("tab").find(tab => tabId(tab) === reviewChannel)!, "click");
        expect(ui.nodes("textarea")[0].value).toBe("Review draft");
        expect(state.forChannel(reviewChannel).getSnapshot().draft).toMatchObject({
          reply_to: env.FLOCK_TEST_REVIEW_ID, attachments: [upload],
        });
        await ui.fire(attachment()!, "click");
        await ui.click("Remove");
        await enterText(ui, "");
        await ui.fire(ui.role("tab")[0], "click");
        await ui.click("Remove");
        expect(state.getSnapshot().draft.reply_to).toBeUndefined();
        expect(sent).toHaveLength(0);
      }
      const text = phase === "T22A" ? "检查项目并给出最终结论" : "再次检查项目并给出最终结论";
      const { body, result } = await submit(text);
      expect(result.deliveries.map(delivery => delivery.target_peer)).toEqual([peer]);
      const repeated = await api.sendHumanMessage(roomId, body);
      expect(repeated.message_id).toBe(result.message_id);
      expect(repeated.deliveries.map(d => d.id)).toEqual(result.deliveries.map(d => d.id));
      const [ws, stored] = await vi.waitFor(async () => {
        const live = inbox.get(result.message_id);
        expect(live).toBeDefined();
        const [saved] = await api.listRoomMessages(roomId, 1, { message_id: result.message_id });
        if (phase === "T22A") {
          for (const row of [live!, saved]) {
            expect(row.request_status).toBe("pending_answer");
            expect(row.request_status_rev).toBeGreaterThanOrEqual(0);
          }
        }
        return [live!, saved];
      }, { timeout: 8000 });
      expect(ws.request_id).toBeTruthy();
      expect(stored.request_id).toEqual(ws.request_id);
      for (const row of [ws, stored]) {
        expect(row.channel_id).toBe("main");
        expect(row.content).toBe(text);
        await render([row], { deliveries: row.deliveries ?? [] });
        if (phase === "T22A") {
          const panel = ui.container.querySelector(`[data-message-id="${row.id}"]`)!.querySelector("[data-room-direction]")!;
          expect(panel.getAttribute("data-request-stage")).toBe("pending_answer");
          expect(panel.textContent).toContain("Awaiting answer");
        }
        expect(messageAction(ui, row.id, "Stop request")).toBeDefined();
        expect(messageAction(ui, row.id, "Supplement request")).toBeDefined();
        await ui.fire(messageAction(ui, row.id, "Stop request")!, "click");
        expect(ui.nodes("dialog")[0].textContent).toContain(row.request_id);
        await ui.click("Cancel");
      }
      if (phase === "T22B") {
        await ui.fire(messageAction(ui, stored.id, "Supplement request")!, "click");
        const addition = await submit("补充本请求，请同时检查测试覆盖", true);
        expect(addition.body.supplement_request_id).toEqual(stored.request_id);
        expect(addition.result.supplement_request_id).toEqual(stored.request_id);
        await runAction("Pause room", "Confirm pause", "Room paused");
      }
    } finally {
      socket.close();
      backend.clearWebSessionToken();
    }
  }, 45000);
}
