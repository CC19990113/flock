import { act, useState, type ReactNode } from "react";
import { describe, expect, it, vi } from "vitest";
import { api } from "@/api";
import * as backend from "@/api";
import type { Controller } from "@/app/controller";
import { ConnectedRoomsWorkspace } from "@/features/rooms/ConnectedRoomsWorkspace";
import { createRoomStore } from "@/features/rooms/stream/view";
import { getRoomSummaryMessages } from "@/features/rooms/summary";
import { decodeWsEvent } from "@/runtime/decode";
import type { ChatMessage, Room, RoomSummary } from "@/types";
import { roomTimelineHost } from "../shared/roomTimelineHost";

// Keep the workspace, tabs, summary, store, TimelineV2, reading bridge and MessageV2 real.
// The Node host has no portals, layout engine or native scroll container.
vi.mock("@/components/ui/Tooltip", () => {
  const pass = ({ children }: { children: ReactNode }) => children;
  return { Tooltip: pass, TooltipTrigger: pass, TooltipProvider: pass, TooltipContent: () => null };
});
vi.mock("@/components/ui/popover", () => ({ Popover: () => null, PopoverTrigger: () => null, PopoverContent: () => null }));
vi.mock("@/components/ui/Dialog", () => ({ DialogRoot: () => null, DialogContent: () => null,
  DialogHeader: () => null, DialogTitle: () => null, DialogFooter: () => null }));
vi.mock("@/app/SettingsCenter", () => ({ useSettingsCenter: () => ({}) }));
vi.mock("@/PreferencesContext", () => ({
  usePreferences: () => ({ resolvedLocale: "en", t: { rooms: { humanSender: "human", hopBadge: "Hop {count}" } } }),
}));
vi.mock("@/features/rooms/sidebar", async importOriginal => ({
  ...await importOriginal<typeof import("@/features/rooms/sidebar")>(),
  RoomsSidebar: ({ onSelectRoom, selectedRoomId }: { onSelectRoom(id: string): void; selectedRoomId: string }) =>
    <button onClick={() => onSelectRoom(selectedRoomId === room.id ? other.id : room.id)}>Switch rooms</button>,
}));
vi.mock("@/features/rooms/composer/v2", () => ({
  RoomComposerV2: () => null, NewRoomDialogV2: () => null, defaultUploadRoomAttachment: vi.fn(),
}));
vi.mock("@/features/rooms/timeline/v2/RoomFlowBoard", () => ({
  RoomFlowBoard: ({ viewSwitcher }: { viewSwitcher: ReactNode }) => <div data-board="">{viewSwitcher}</div>,
}));
vi.mock("@/components/ai-elements", () => {
  const pass = ({ children }: { children: ReactNode }) => children;
  return {
    Conversation: pass, ConversationContent: pass, ConversationScrollButton: () => null,
    useStickToBottomContext: () => ({
      scrollRef: { current: document.body }, contentRef: { current: document.body }, stopScroll: vi.fn(),
    }),
    Message: ({ isStreaming: _streaming, ...props }: React.HTMLAttributes<HTMLDivElement> & { isStreaming?: boolean }) =>
      <div {...props} />,
    MessageHeader: pass, MessageResponse: pass, MessageContent: pass, MessageFooter: pass,
  };
});
vi.mock("@heroui/react", async importOriginal => ({
  ...await importOriginal<typeof import("@heroui/react")>(),
  Button: ({ children, onPress }: { children: ReactNode; onPress(): void }) => <button onClick={onPress}>{children}</button>,
}));
type Route = { tab: "rooms"; roomId: string; messageId?: string };
let route: Route;
const saveView = vi.fn();
vi.mock("@/runtime", () => ({
  useDesktop: () => ({ online: true, sleeping: false, route }), useViewState: () => [null, saveView],
}));

const labels = getRoomSummaryMessages("en");
const summary: RoomSummary = {
  content: "Release decision", completed: [], next_steps: [], open_issues: [],
  updated_at: 5, updated_by: "alice", rev: 6, source_message_id: "source",
};
const room: Room = { id: "one", title: "Planning", members: ["alice", "bob"], created_at: 1, updated_at: 5,
  summary, summary_rev: summary.rev, authority_epoch: 1, authority_hub_id: "hub" };
const other = { ...room, id: "two", title: "Other", summary: null, summary_rev: 0 };
function message(id: string, channel_id?: string): ChatMessage {
  return { id, room_id: room.id, channel_id, from_peer: "human", content: `Body: ${id}`,
    created_at: 2, attachments: [], hop_count: 0 };
}

async function mount(messages: ChatMessage[], count = 0) {
  vi.spyOn(backend, "hasAdminToken").mockReturnValue(true);
  const ui = await roomTimelineHost();
  const roomStore = createRoomStore();
  const save = vi.fn(async () => {});
  const read = vi.spyOn(api, "listRoomMessages").mockResolvedValue([]);
  vi.spyOn(api, "listRoomChannels").mockImplementation(async id => id !== room.id || !count ? [] : [{
    room_id: id, channel_id: "review", canonical_key_json: '[["local","alice"],["local","bob"]]',
    display_label: "Review", created_by: "alice", created_at: 1, message_count: count,
  }]);
  vi.spyOn(api, "getRoomUsage").mockRejectedValue(new Error("offline"));
  vi.spyOn(api, "getPeerModels").mockRejectedValue(new Error("offline"));
  const tab = (id: string) => ui.role("tab").find(n => n.getAttribute("data-channel-id") === id)!;
  const active = () => ui.role("tab").find(n => n.getAttribute("aria-selected") === "true")?.getAttribute("data-channel-id");
  const highlighted = () => ui.container.querySelector("[data-highlighted]");
  const navigated = vi.fn();
  const scrolled = vi.fn();
  ui.scrollTo.mockImplementation(({ top }) => {
    if (top === 200) scrolled(active(), highlighted()?.getAttribute("data-message-id"));
  });
  function App({ current }: { current: Room }) {
    const [location, setLocation] = useState<Route>({ tab: "rooms", roomId: room.id });
    route = location;
    const navigate = (next: Route) => {
      navigated(next.messageId, active());
      setLocation(next);
    };
    const model = { desktop: { route }, navigate, rooms: [current, other], selectedRoomId: route.roomId,
      messages, roomStore, online: true, peers: [], sessions: [], deliveries: [], approvals: [], roomRead: {},
      messageReads: { subscribe: () => () => {}, getSnapshot: () => undefined }, handlePutRoomSummary: save,
    } as unknown as Controller;
    return <ConnectedRoomsWorkspace model={model} />;
  }
  const render = (current = room) => ui.render(<App current={current} />);
  await render();
  const clickIcon = (name: string) => ui.fire(ui.nodes("button").find(n => n.getAttribute("aria-label") === name)!, "click");
  const select = (id: string) => ui.fire(tab(id), "click");
  const jump = () => ui.click(labels.jumpToSource);
  function expectLocated(id: string) {
    expect(active()).toBe(id);
    expect(scrolled.mock.calls[0]).toEqual([id, "source"]);
    expect(highlighted()?.getAttribute("data-message-id")).toBe("source");
    expect(document.activeElement === (highlighted() as unknown as Element)).toBe(true);
  }
  return { ...ui, render, roomStore, read, save, active, tab, select, clickIcon, jump, highlighted, navigated, scrolled, expectLocated };
}

describe("summary sources in the connected channel workspace", () => {
  it("keeps the summary above the tabs and its draft revision across tab and room data updates", async () => {
    const ui = await mount([message("now"), message("source", "review")]);
    const elements = ui.container.all();
    const card = ui.container.querySelector("[data-room-summary]")!;
    expect(card.textContent).toContain(summary.content);
    expect(elements.indexOf(card)).toBeLessThan(elements.indexOf(ui.role("tablist")[0]));
    expect(elements.indexOf(ui.role("tablist")[0])).toBeLessThan(elements.indexOf(ui.role("tabpanel")[0]));
    await ui.clickIcon(labels.edit);
    await ui.select("review");
    await ui.render({ ...room, summary_rev: 7, summary: { ...summary, rev: 7, content: "Updated elsewhere" } });
    expect(ui.field(labels.content).value).toBe(summary.content);
    await ui.fire(ui.nodes("form")[0], "submit");
    expect(ui.save).toHaveBeenCalledExactlyOnceWith(room.id, expect.objectContaining({ base_rev: 6 }));
    expect(card.textContent).toContain("Updated elsewhere");
    expect(ui.active()).toBe("review");
    expect(ui.navigated).not.toHaveBeenCalled();
  });

  it("commits the loaded source tab before navigation, then leaves the board and scrolls the actual row", async () => {
    const ui = await mount([message("now"), message("source", "review")]);
    expect(ui.container.querySelector("[data-board]")).not.toBeNull();
    await ui.jump();
    expect(ui.navigated).toHaveBeenCalledExactlyOnceWith("source", "review");
    ui.expectLocated("review");
    expect(ui.read).not.toHaveBeenCalled();
    await ui.select("main");
    await ui.select("review");
    expect(ui.highlighted()).toBeNull();
    expect(route.messageId).toBeUndefined();
  });

  it("locates a live reply by its flat WS channel_id before any history refresh", async () => {
    const ui = await mount([message("now"), message("request", "review")]);
    await ui.click("Chat");
    const reply = decodeWsEvent({ type: "message_created", payload: {
      id: "source", room_id: room.id, from_peer: "alice", from_session: "s", content: "Live reply",
      reply_to: "request", hop_count: 1, attachments: [], created_at: 3, channel_id: "review",
    } });
    expect(reply?.type).toBe("message_created");
    await act(async () => {
      ui.roomStore.dispatch({ type: "stream_delta", payload: {
        room_id: room.id, message_id: "request", peer_id: "alice", session_id: "s", delta: "Live",
      } });
      ui.roomStore.dispatch(reply!);
    });
    expect(ui.active()).toBe("main");
    expect(ui.container.querySelector('[data-message-id="source"]')).toBeNull();
    expect(ui.tab("review").textContent).toBe("review2");
    await ui.jump();
    expect(ui.navigated).toHaveBeenCalledExactlyOnceWith("source", "review");
    ui.expectLocated("review");
    expect(ui.roomStore.getSnapshot(room.id).pendingMessages).toContainEqual(reply!.payload);
    expect(ui.read).not.toHaveBeenCalled();
  });

  it("locates within the current chat without switching tabs or reading more messages", async () => {
    const ui = await mount([message("now"), message("source", "review")]);
    await ui.select("review");
    await ui.click("Chat");
    for (const tab of ui.role("tab")) tab.scrollIntoView.mockClear();
    await ui.jump();
    ui.expectLocated("review");
    for (const tab of ui.role("tab")) expect(tab.scrollIntoView).not.toHaveBeenCalled();
    expect(ui.read).not.toHaveBeenCalled();
  });

  it("backfills once from an empty window, reveals an unlisted channel and reuses the expanded history", async () => {
    const ui = await mount([]);
    const pending = Promise.withResolvers<ChatMessage[]>();
    ui.read.mockReturnValueOnce(pending.promise);
    await ui.jump();
    expect(ui.read).toHaveBeenCalledExactlyOnceWith(room.id, 500, { signal: expect.any(AbortSignal) });
    expect(ui.container.textContent).toContain("Loading messages");
    expect(ui.container.textContent).not.toContain("No messages yet");
    expect(ui.scrolled).not.toHaveBeenCalled();
    await act(async () => pending.resolve([message("source", "archive")]));
    ui.expectLocated("archive");
    await ui.select("main");
    await ui.jump();
    expect(ui.active()).toBe("archive");
    expect(ui.read).toHaveBeenCalledTimes(1);
  });

  it("shares the channel read when incoming messages complete the tab but not the requested source", async () => {
    const ui = await mount([message("recent", "review")], 2);
    const pending = Promise.withResolvers<ChatMessage[]>();
    ui.read.mockReturnValueOnce(pending.promise);
    await ui.select("review");
    await ui.jump();
    await act(async () => {
      ui.roomStore.dispatch({ type: "stream_delta", payload: {
        room_id: room.id, message_id: "recent", peer_id: "human", session_id: "s", delta: "live",
      } });
      ui.roomStore.dispatch({ type: "message_created", payload: {
        ...message("new", "review"), reply_to: "recent", from_session: "s",
      } });
    });
    expect(ui.container.querySelector('[data-message-id="new"]')).not.toBeNull();
    expect(ui.read).toHaveBeenCalledTimes(1);
    expect(ui.read.mock.calls[0][2]?.signal?.aborted).toBe(false);
    await act(async () => pending.resolve([message("source")]));
    ui.expectLocated("main");
  });

  it("shows a missing-source status, not an empty chat, without automatically retrying", async () => {
    const ui = await mount([]);
    await ui.jump();
    await ui.render();
    expect(ui.container.textContent).toContain("outside the latest 500 messages");
    expect(ui.container.textContent).not.toContain("No messages yet");
    expect(ui.container.textContent).not.toContain("Loading messages");
    expect(ui.highlighted()).toBeNull();
    expect(ui.read).toHaveBeenCalledTimes(1);
  });

  it("stops at an error until a manual retry and then locates the source", async () => {
    const ui = await mount([]);
    ui.read.mockRejectedValueOnce(new Error("history unavailable")).mockResolvedValueOnce([message("source", "review")]);
    await ui.jump();
    expect(ui.container.textContent).toContain("history unavailable");
    expect(ui.container.textContent).not.toContain("No messages yet");
    expect(ui.read).toHaveBeenCalledTimes(1);
    await ui.click("Retry");
    expect(ui.read).toHaveBeenCalledTimes(2);
    ui.expectLocated("review");
  });

  it.each(["room", "channel"])("aborts on %s change and ignores a late result after switching back", async kind => {
    const ui = await mount([message("now"), message("other", "review")]);
    const pending = Promise.withResolvers<ChatMessage[]>();
    const reconcile = vi.spyOn(ui.roomStore, "reconcile");
    ui.read.mockReturnValueOnce(pending.promise);
    await ui.jump();
    if (kind === "room") {
      await ui.click("Switch rooms");
      await ui.click("Switch rooms");
    } else {
      await ui.select("review");
      await ui.select("main");
    }
    expect(ui.read.mock.calls[0][2]?.signal?.aborted).toBe(true);
    await act(async () => pending.resolve([message("source", "archive")]));
    expect(ui.active()).toBe("main");
    expect(ui.tab("archive")).toBeUndefined();
    expect(route.messageId).toBeUndefined();
    expect(ui.highlighted()).toBeNull();
    expect(ui.scrolled).not.toHaveBeenCalled();
    expect(reconcile).not.toHaveBeenCalled();
    expect(ui.read).toHaveBeenCalledTimes(1);
  });
});
