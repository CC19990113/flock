import { createElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ChatMessage, PeerStatusSummary } from "../../../../types";
import { getComposerMessages } from "../../composer";
import { createDeliveryLock } from "../model";
import { MessageItem, type MessageItemProps } from "./MessageItem";
import { RoomDetails } from "./RoomDetails";
import { RoomsPage, type RoomsPageProps } from "./RoomsPage";

vi.mock("../../../../PreferencesContext", () => ({
  usePreferences: () => ({
    resolvedLocale: "en",
    t: {
      rooms: {
        humanSender: "You", streaming: "Streaming", roomsHeading: "Rooms",
        showArchived: "Show archived", searchBtn: "Search", searchPlaceholder: "Search messages",
      },
      sessiongraph: {},
    },
  }),
}));
vi.mock("../../../../api", () => ({ formatTimestamp: () => "", isTauriEnv: () => false }));
vi.mock("../../../../i18n", () => ({ fmt: (text: string) => text }));
vi.mock("../../../../harnesses", () => ({
  resolvePeerHarnessKind: () => null,
  getHarnessMeta: () => ({ kind: "remote", tone: "neutral" }),
  getHarnessShortLabel: () => "",
}));
vi.mock("../../record/view", () => ({ WorkRecord: () => null }));
vi.mock("../../stream/view", () => ({
  useRoomItems: (_store: unknown, _id: string, messages: ChatMessage[]) =>
    messages.map(message => ({ kind: "message", key: message.id, message })),
}));
const desktop = vi.hoisted(() => ({ online: true, sleeping: false, route: { tab: "rooms" } }));
vi.mock("../../../../runtime", () => ({
  useDesktop: () => desktop,
  useViewState: (_view: string, _key: unknown, initial: unknown) => [initial, vi.fn()],
}));
// The drawer normally mounts its contents in a browser portal.
vi.mock("../../../../components/ui", async importOriginal => ({
  ...await importOriginal<typeof import("../../../../components/ui")>(),
  Drawer: ({ children }: { children: ReactNode }) => children,
}));

const message: ChatMessage = {
  id: "answer", room_id: "planning", from_peer: "human", content: "Sounds good",
  reply_to: "earlier-message-123", hop_count: 0, attachments: [], created_at: 2,
};
const original: ChatMessage = {
  ...message, id: message.reply_to!, reply_to: null, from_peer: "writer",
  content: "Draft\n  the plan", created_at: 1,
};
const room = {
  id: message.room_id, title: "Planning", created_at: 1, updated_at: 2,
  members: ["human", "writer"], default_cwd: "/work/planning", worktree_id: "plan-tree",
};
const peers = ["human", "writer", "editor"].map(id => ({
  id, display_name: id, endpoint: { kind: "local" },
} as PeerStatusSummary));
const itemProps: MessageItemProps = {
  peers: [], sessions: [], peerAvatars: {},
  actions: { lock: createDeliveryLock(), onCancelDelivery: vi.fn(), onRetryDelivery: vi.fn() },
  item: { kind: "message", key: message.id, message },
};

afterEach(() => {
  desktop.online = true;
  desktop.sleeping = false;
});

describe("MessageItem", () => {
  it("quotes the author and a single line of the original before the reply", () => {
    const html = renderToStaticMarkup(createElement(MessageItem, { ...itemProps, replyTarget: original }));
    expect(html).toMatch(/<blockquote[^>]*>.*@writer.*Draft the plan.*<\/blockquote>.*Sounds good/);
    expect(html).not.toContain(`>${getComposerMessages().reply}</button>`);
  });

  it("shows a short reference to unloaded history and offers Reply only on saved messages", () => {
    const props = { ...itemProps, onReply: vi.fn() };
    const html = renderToStaticMarkup(createElement(MessageItem, props));
    expect(html).toMatch(/<blockquote[^>]*>↩ earlier-mess…<\/blockquote>/);
    expect(html).toContain(`>${getComposerMessages().reply}</button>`);

    const stream = {
      key: "live", room_id: message.room_id, peer_id: "writer", session_id: "writing",
      text: "Drafting", steps: [], updated_at: 3,
    };
    const live = renderToStaticMarkup(createElement(MessageItem, {
      ...props, item: { kind: "stream", key: stream.key, stream, steps: [] },
    }));
    expect(live).toContain("Drafting");
    expect(live).not.toContain(`>${getComposerMessages().reply}</button>`);
  });
});

describe("RoomDetails", () => {
  const props = {
    room, peers, onUpdateRoom: vi.fn(), onDeleteRoom: vi.fn(), close: vi.fn(), onArchived: vi.fn(),
  };

  it("protects the last non-human member, lists only eligible additions and shows workspace details", () => {
    const html = renderToStaticMarkup(createElement(RoomDetails, props));
    expect(html).toContain("@writer");
    expect(html).toMatch(/<button[^>]*disabled[^>]*>Remove<\/button>/);
    expect(html).toContain("Cannot remove the last member");
    expect(html).toContain('<option value="editor"');
    expect(html).not.toContain('<option value="writer"');
    expect(html).not.toContain("human");
    expect(html).toContain(room.default_cwd);
    expect(html).toContain(room.worktree_id);
  });

  it("handles unrestricted rooms without workspace fields", () => {
    const html = renderToStaticMarkup(createElement(RoomDetails, {
      ...props, room: { id: "empty", title: "Empty", created_at: 1, updated_at: 1 },
    }));
    expect(html).toContain("No member restrictions");
    expect(html).toContain("No workspace or worktree set");
    expect(html).not.toContain(">Remove</button>");
  });

  it("omits whitespace-only workspace fields", () => {
    const html = renderToStaticMarkup(createElement(RoomDetails, {
      ...props, room: { ...room, default_cwd: " \t", worktree_id: "\n " },
    }));
    expect(html).toContain("No workspace or worktree set");
    expect(html).not.toMatch(/<code>\s*<\/code>/);
  });

  it("allows removal with two members but locks changes while asleep", () => {
    const multi = { ...props, room: { ...room, members: ["writer", "editor"] } };
    const render = () => renderToStaticMarkup(createElement(RoomDetails, multi));
    expect(render()).toMatch(/<button(?![^>]*disabled)[^>]*>Remove<\/button>/);
    desktop.sleeping = true;
    expect(render().match(/<button[^>]*disabled[^>]*>Remove<\/button>/g)).toHaveLength(2);
  });
});

describe("RoomsPage", () => {
  const legacy: RoomsPageProps = {
    rooms: [room], selectedRoomId: room.id, messages: [original, message], deliveries: [],
    peers, peerAvatars: {}, sessions: [], approvalAlerts: [], paused: false, goalDetail: null,
    store: {} as RoomsPageProps["store"], onSelectRoom: vi.fn(), onDeleteRoom: vi.fn(),
    onUpdateRoom: vi.fn(), onCancelDelivery: vi.fn(), onRetryDelivery: vi.fn(),
  };
  const render = (props: Partial<RoomsPageProps> = {}) =>
    renderToStaticMarkup(createElement(RoomsPage, { ...legacy, ...props }));
  const labels = getComposerMessages();

  it("shows the directory action only with a create handler and disables it offline", () => {
    const directory = { selectedRoomId: "" };
    expect(render(directory)).not.toContain(labels.newRoom);
    const enabled = { ...directory, onCreateRoom: vi.fn() };
    expect(render(enabled)).toContain(labels.newRoom);
    desktop.online = false;
    expect(render(enabled)).toMatch(/<button[^>]*disabled[^>]*>(?:(?!<\/button>).)*New room<\/button>/);
  });

  it("supports legacy props, labels both workspace badges and resolves quotes from history", () => {
    const html = render();
    expect(html).toContain(`title="${room.default_cwd}"`);
    expect(html).toContain(`title="${room.worktree_id}"`);
    expect(html).toMatch(/<blockquote[^>]*>.*@writer.*Draft the plan.*<\/blockquote>/);
    expect(html).not.toContain("<textarea");
    expect(html).not.toContain(`>${labels.reply}</button>`);
  });

  it("docks a room-aware composer outside the reading region and disables it while asleep", () => {
    const callbacks = { onSendRoomMessage: vi.fn(), onCreateWorktree: vi.fn() };
    const html = render(callbacks);
    expect(html).toContain(`>${labels.reply}</button>`);
    expect(html).toContain(labels.createWorktree);
    expect(html).toMatch(/data-room-timeline=.*<\/article><\/div><\/div><\/div>.*<textarea/s);
    desktop.sleeping = true;
    expect(render(callbacks)).toMatch(/<textarea[^>]*disabled/);
  });
});
