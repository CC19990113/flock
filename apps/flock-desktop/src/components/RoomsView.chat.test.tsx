import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../PreferencesContext";
import { UiTooltipProvider } from "./ui/Tooltip";
import {
  findReplyQuote,
  mapComposerSendPayload,
  mapCreateWorktreePayload,
  nextRoomMembers,
  RoomsView,
  type RoomsViewProps,
} from "./RoomsView";

const room = {
  id: "planning",
  title: "Planning",
  created_at: 1,
  updated_at: 2,
  archived: false,
  cloud_opt_in_peers: [],
  members: ["alice"],
  worktree_id: "worktree-1",
  default_cwd: "/workspace/plan",
};

function message(id: string, created_at: number, content: string, reply_to?: string) {
  return { id, room_id: room.id, from_peer: "human", hop_count: 0, attachments: [], created_at, content, reply_to };
}

function renderRooms(props: Partial<RoomsViewProps> = {}) {
  return renderToStaticMarkup(
    <PreferencesProvider>
      <UiTooltipProvider>
        <RoomsView
          rooms={[]}
          selectedRoomId=""
          onSelectRoom={vi.fn()}
          messages={[]}
          deliveries={[]}
          peers={[]}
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

describe("legacy room chat", () => {
  it("offers a new chat even in an empty sidebar only when creation is supported", () => {
    // The Chinese empty-state hint also mentions this action in plain text.
    const newChat = /<button[^>]*\brooms-new-btn\b[^>]*>.*?<span>(?:New Chat|新建聊天)<\/span><\/button>/;
    expect(renderRooms()).not.toMatch(newChat);
    expect(renderRooms({ onCreateRoom: async () => ({ id: room.id }) })).toMatch(newChat);
  });

  it("edits members without duplicating a peer or removing the final recipient", () => {
    const members = ["alice", "bob"];
    expect(nextRoomMembers([], "alice", "add")).toEqual(["alice"]);
    expect(nextRoomMembers(members, "carol", "add")).toEqual(["alice", "bob", "carol"]);
    expect(nextRoomMembers(members, "bob", "add")).toBeUndefined();
    expect(nextRoomMembers(members, "alice", "remove")).toEqual(["bob"]);
    expect(nextRoomMembers(["alice"], "alice", "remove")).toBeUndefined();
    expect(members).toEqual(["alice", "bob"]);
  });

  it("shows the workspace and protects the only member in the header", () => {
    const html = renderRooms({ rooms: [room], selectedRoomId: room.id });
    expect(html).toContain(room.default_cwd);
    expect(html).toContain(room.worktree_id);
    expect(html).toMatch(/<button[^>]+aria-label="(?:Remove|移除) alice"[^>]+disabled/);
  });

  it("quotes only earlier messages in this room, independent of input order", () => {
    const html = renderRooms({
      rooms: [room],
      selectedRoomId: room.id,
      messages: [
        message("response", 3, "Answer", "first"),
        message("forward", 2, "Forward", "response"),
        message("first", 1, "A   long\n\nquestion " + "a".repeat(200)),
        { ...message("elsewhere", 1, "Other room"), room_id: "other" },
        message("missing", 4, "Unresolved", "elsewhere"),
      ],
    });
    const quotes = html.match(/<blockquote.*?<\/blockquote>/gs) ?? [];
    expect(quotes).toHaveLength(1);
    expect(quotes[0]).toMatch(/A long question a+…/);
    expect(html.indexOf("<blockquote")).toBeLessThan(html.indexOf("Answer"));
    expect(html).not.toContain("<textarea");
  });

  it("shows the composer and Reply button only with a current room and send handler", () => {
    const props = { selectedRoomId: room.id, messages: [message("first", 1, "Question")] };
    const onSendRoomMessage: RoomsViewProps["onSendRoomMessage"] = async (_id, body) => body.targets;
    const replyButton = /<button[^>]*>(?:Reply|回复)<\/button>/;
    const html = renderRooms({ ...props, rooms: [room], onSendRoomMessage });
    expect(html).toContain("<textarea");
    expect(html).toMatch(replyButton);
    expect(renderRooms({ ...props, rooms: [room] })).not.toMatch(replyButton);
    const noRoom = renderRooms({ ...props, onSendRoomMessage });
    expect(noRoom).not.toMatch(replyButton);
    expect(noRoom).not.toContain("<textarea");
  });

  it("maps composer sends and worktree requests without dropping reply metadata", () => {
    const payload = mapComposerSendPayload("planning", {
      content: "Ship it",
      reply_to: "first",
      targets: [{ peer_id: "alice", session_strategy: { kind: "auto" } }],
    });
    expect(payload).toEqual({
      from_peer: "human",
      room_id: "planning",
      content: "Ship it",
      reply_to: "first",
      targets: [{ peer_id: "alice", session_strategy: { kind: "auto" } }],
    });

    expect(mapCreateWorktreePayload("planning", room.default_cwd, {
      name: "planning-alice",
      cwd: " /explicit/workspace ",
      branch: "feature/planning",
      room_id: "other",
      peer_id: "alice",
    })).toEqual({
      peer_id: "alice",
      repo_root: "/explicit/workspace",
      name: "planning-alice",
      branch: "feature/planning",
      room_id: "planning",
    });
    expect(() => mapCreateWorktreePayload("planning", undefined, { name: "planning" }))
      .toThrow("Specify a repository root or workspace path before creating a worktree.");
    expect(() => mapCreateWorktreePayload("planning", room.default_cwd, { name: "planning", cwd: " " }, "zh"))
      .toThrow("请先填写仓库根目录或工作区路径。");
  });

  it("quotes only earlier same-room cards, breaking timestamp ties by position", () => {
    const first = message("first", 2, "First\n message " + "a".repeat(200));
    const reply = message("second", 2, "Second", first.id);
    expect(findReplyQuote([first, reply], reply)?.snippet).toBe("First message " + "a".repeat(143) + "…");
    expect(findReplyQuote([reply, first], reply)).toBeUndefined();
    expect(findReplyQuote([{ ...first, created_at: 3 }, reply], reply)).toBeUndefined();
    expect(findReplyQuote([{ ...first, room_id: "other" }, reply], reply)).toBeUndefined();
    expect(findReplyQuote([reply], { ...reply, reply_to: reply.id })).toBeUndefined();
  });
});
