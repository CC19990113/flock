import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { UiTooltipProvider } from "../../../src/components/ui/Tooltip";
import { getMessages } from "../../../src/i18n";
import {
  mapComposerSendPayload,
  resolveSenderDisplay,
  RoomsView,
  type RoomsViewProps,
} from "../../../src/components/RoomsView";
import {
  filterAndSortRooms,
  formatDateDivider,
  getRoomUnreadCount,
  shouldFoldMessage,
  truncateFoldedContent,
} from "../../../src/components/rooms/utils";
import { buildTargetRoutes } from "../../../src/features/rooms/composer/model";
import type { ChatMessage, PeerStatusSummary, Room } from "../../../src/types";

const t = getMessages("en");

const peerAlice: PeerStatusSummary = {
  id: "alice",
  display_name: "Alice",
  harness_kind: "chatgpt",
  endpoint: { kind: "local" },
  permissions: { dispatch_preference: "cli_only" },
  online: true,
  active_sessions: 1,
  queued_deliveries: 0,
};

const roomA: Room = {
  id: "room-alpha",
  title: "Alpha",
  created_at: 1000,
  updated_at: 3000,
  archived: false,
  members: ["alice", "bob"],
  default_cwd: "/workspace/alpha",
};

const roomB: Room = {
  id: "room-beta",
  title: "Beta Archive",
  created_at: 1000,
  updated_at: 5000,
  archived: true,
  members: ["alice"],
};

function renderView(props: Partial<RoomsViewProps> = {}) {
  return renderToStaticMarkup(
    <PreferencesProvider>
      <UiTooltipProvider>
        <RoomsView
          rooms={[roomA, roomB]}
          selectedRoomId={roomA.id}
          onSelectRoom={vi.fn()}
          messages={[]}
          deliveries={[]}
          peers={[peerAlice]}
          sessions={[]}
          liveStreams={{}}
          recentWorkRecords={{}}
          approvalAlerts={[]}
          paused={false}
          onUpdateRoom={vi.fn()}
          onDeleteRoom={vi.fn()}
          {...props}
        />
      </UiTooltipProvider>
    </PreferencesProvider>,
  );
}

describe("RoomsView Bento & sender safety", () => {
  it("never fabricates empty, whitespace, system, or unknown senders as human", () => {
    expect(resolveSenderDisplay("", [peerAlice], t)).toMatchObject({
      kind: "unknown",
      isHuman: false,
      isUnknown: true,
      label: t.rooms.unknownSender,
    });
    expect(resolveSenderDisplay("   ", [peerAlice], t)).toMatchObject({
      kind: "unknown",
      isHuman: false,
      isUnknown: true,
    });
    expect(resolveSenderDisplay(null, [peerAlice], t)).toMatchObject({
      kind: "unknown",
      isHuman: false,
      isUnknown: true,
    });
    expect(resolveSenderDisplay("system", [peerAlice], t)).toMatchObject({
      kind: "system",
      isHuman: false,
      isSystem: true,
    });
    expect(resolveSenderDisplay("flock-goal", [peerAlice], t)).toMatchObject({
      kind: "system",
      isHuman: false,
      isSystem: true,
      label: "flock-goal",
    });
    expect(resolveSenderDisplay("goal-system", [peerAlice], t)).toMatchObject({
      kind: "system",
      isHuman: false,
      isSystem: true,
      label: "goal-system",
    });
    expect(resolveSenderDisplay("alice", [peerAlice], t)).toMatchObject({
      kind: "peer",
      isHuman: false,
      label: "@alice",
    });
    expect(resolveSenderDisplay("human", [peerAlice], t)).toMatchObject({
      kind: "human",
      isHuman: true,
      label: t.rooms.humanSender,
    });
  });

  it("renders unknown sender distinctly in timeline without forging Human", () => {
    const unknownMsg: ChatMessage = {
      id: "m-unknown",
      room_id: roomA.id,
      from_peer: "",
      content: "Orphan event from hook",
      hop_count: 0,
      attachments: [],
      created_at: 2000,
    };
    const html = renderView({ messages: [unknownMsg] });
    expect(html).toContain('data-sender-kind="unknown"');
    expect(html).toContain("Unknown sender");
    expect(html).not.toContain('data-sender-kind="human"');
  });

  it("filters and sorts rooms by mode, query, title, and member count", () => {
    expect(filterAndSortRooms([roomA, roomB], "active", "recent", "").map((r) => r.id)).toEqual(["room-alpha"]);
    expect(filterAndSortRooms([roomA, roomB], "archived", "recent", "").map((r) => r.id)).toEqual(["room-beta"]);
    expect(filterAndSortRooms([roomA, roomB], "all", "recent", "").map((r) => r.id)).toEqual(["room-beta", "room-alpha"]);
    expect(filterAndSortRooms([roomA, roomB], "all", "title", "").map((r) => r.id)).toEqual(["room-alpha", "room-beta"]);
    expect(filterAndSortRooms([roomA, roomB], "all", "members", "").map((r) => r.id)).toEqual(["room-alpha", "room-beta"]);
    expect(filterAndSortRooms([roomA, roomB], "all", "recent", "bob").map((r) => r.id)).toEqual(["room-alpha"]);
    expect(filterAndSortRooms([roomA, roomB], "all", "recent", "/workspace/alpha").map((r) => r.id)).toEqual(["room-alpha"]);
  });

  it("folds long messages and supports MarkdownLite code blocks with copy button", () => {
    const longText = Array.from({ length: 40 }, (_, i) => `line ${i + 1}`).join("\n");
    expect(shouldFoldMessage("short").foldable).toBe(false);
    expect(shouldFoldMessage(longText)).toEqual({ foldable: true, lineCount: 40 });
    expect(truncateFoldedContent(longText).endsWith("…")).toBe(true);

    const mdMsg: ChatMessage = {
      id: "m-md",
      room_id: roomA.id,
      from_peer: "alice",
      content: "Result:\n```ts\nexport const ok = true;\n```",
      hop_count: 0,
      attachments: [],
      created_at: 2000,
    };
    const html = renderView({ messages: [mdMsg] });
    expect(html).toContain("gm-md-codeblock");
    expect(html).toContain("export const ok = true;");
    expect(html).toContain("gm-md-code-copy");
  });

  it("computes unread counts and date dividers accurately across seconds and ms epochs", () => {
    const msgs: ChatMessage[] = [
      { id: "1", room_id: "room-alpha", from_peer: "alice", content: "old", hop_count: 0, attachments: [], created_at: 1_700_000_100 },
      { id: "2", room_id: "room-alpha", from_peer: "alice", content: "new1", hop_count: 0, attachments: [], created_at: 1_700_000_200_000 },
      { id: "3", room_id: "room-alpha", from_peer: "alice", content: "new2", hop_count: 0, attachments: [], created_at: 1_700_000_300 },
    ];
    expect(getRoomUnreadCount("room-alpha", msgs, new Map())).toBe(0);
    expect(getRoomUnreadCount("room-alpha", msgs, new Map([["room-alpha", 1_700_000_150]]))).toBe(2);
    expect(formatDateDivider(Date.now(), "en", t)).toBe(t.rooms.todayLabel);
    expect(formatDateDivider(Date.now() - 86_400_000, "en", t)).toBe(t.rooms.yesterdayLabel);
  });

  it("does not group same-sender messages more than 180s apart when timestamps are in Unix seconds", () => {
    const baseSec = Math.floor(Date.now() / 1000) - 3600;
    const msgs: ChatMessage[] = [
      { id: "s1", room_id: roomA.id, from_peer: "alice", content: "First turn", hop_count: 0, attachments: [], created_at: baseSec },
      { id: "s2", room_id: roomA.id, from_peer: "alice", content: "Ten minutes later", hop_count: 0, attachments: [], created_at: baseSec + 600 },
      { id: "s3", room_id: roomA.id, from_peer: "alice", content: "Thirty seconds later", hop_count: 0, attachments: [], created_at: baseSec + 630 },
    ];
    const html = renderView({ messages: msgs });
    const groupedMatches = html.match(/rooms-msg-card[^"]*is-grouped/g) ?? [];
    expect(groupedMatches).toHaveLength(1);
    expect(html).toMatch(/data-message-id="s3"[^>]*class="[^"]*is-grouped/);
  });

  it("passes per-target model override cleanly and omits blank values", () => {
    const targets = buildTargetRoutes(["alice", "bob"], roomA, {}, { alice: " gpt-6.3-astra ", bob: "   " });
    expect(targets).toEqual([
      { peer_id: "alice", session_strategy: { kind: "new", cwd: "/workspace/alpha" }, model: "gpt-6.3-astra" },
      { peer_id: "bob", session_strategy: { kind: "new", cwd: "/workspace/alpha" } },
    ]);
    const mapped = mapComposerSendPayload(roomA.id, { content: "hi", targets });
    expect(mapped.targets).toEqual(targets);
  });
});
