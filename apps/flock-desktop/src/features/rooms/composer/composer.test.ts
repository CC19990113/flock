import { createElement, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { setModulesSnapshot } from "../../modules/store";
import { NewRoomDialog, type NewRoomDialogProps } from "./NewRoomDialog";
import { RoomComposer } from "./RoomComposer";
import { getComposerMessages } from "./messages";
import {
  buildTargetRoutes,
  suggestedWorktreeName,
  clearAtMentions,
  collectWorkspaceCandidates,
  getAtAutocompleteTokenAtCursor,
  parseAtMentions,
  resolveAutocompleteKeyAction,
  resolveTargets,
  shouldSendOnKeyDown,
  type ChatMessage,
  type ComposerPeer,
  type ComposerRoom,
  type ComposerSession,
} from "./model";

const peers: ComposerPeer[] = [
  { id: "chatgpt", display_name: "ChatGPT", aliases: ["gpt"] },
  { id: "codex", display_name: "Codex", aliases: ["code"] },
  { id: "human", display_name: "Human" },
];

const room: ComposerRoom = {
  id: "room-1",
  title: "Planning",
  members: ["chatgpt", "codex", "human", "chatgpt", ""],
  default_cwd: " /workspace/flock ",
  peer_sessions: { chatgpt: "session-chatgpt", codex: "  " },
};

describe("room composer model", () => {
  afterEach(() => setModulesSnapshot(null));

  it("suggests Git-compatible names even for Chinese or default room titles", () => {
    for (const title of ["排查构建失败", "Room room-12", "a...b.lock", ".hidden", "x".repeat(400)]) {
      const name = suggestedWorktreeName(title, "peer/one", "room-1234");
      expect(name).toMatch(/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,79}$/);
      expect(name).toContain("peer-one");
    }
    expect(suggestedWorktreeName("计划", "p", "room-1")).not.toBe(suggestedWorktreeName("计划", "p", "room-2"));
  });

  it("parses canonical mentions with punctuation, CJK, deduplication, and email boundaries", () => {
    expect(parseAtMentions(
      "请 @gpt, @codex: @chatgpt) @codex 你好@codex世界 a@b.com foo@chatgpt.com @chatgptfoo",
      peers,
    )).toEqual(["chatgpt", "codex"]);
    expect(parseAtMentions("@human @missing", peers)).toEqual(["human"]);
    expect(parseAtMentions("Ask @chatgpt. 请找@codex.", peers)).toEqual(["chatgpt", "codex"]);
    expect(parseAtMentions(
      "@chatgpt.com foo.@codex foo-@codex foo+@codex a@b.com @chatgptfoo",
      peers,
    )).toEqual([]);
  });

  it("uses explicit mentions only, otherwise returns normalized room members without human", () => {
    expect(resolveTargets("hello @gpt", room.members, peers)).toEqual(["chatgpt"]);
    expect(resolveTargets("hello", room.members, peers)).toEqual(["chatgpt", "codex"]);
    expect(resolveTargets("hello @missing", room.members, peers)).toEqual(["chatgpt", "codex"]);
    expect(resolveTargets("hello @human", room.members, peers)).toEqual([]);
    expect(clearAtMentions("hello @chatgpt world", peers)).toBe("hello world");
    expect(clearAtMentions("hello @chatgpt\nworld", peers)).toBe("hello\nworld");
    expect(clearAtMentions("hello @chatgpt  ", peers)).toBe("hello");
  });

  it("builds target routes from overrides, remembered sessions, default cwd, then auto", () => {
    expect(buildTargetRoutes(["chatgpt", "codex", "new"], room, {
      codex: { kind: "new", cwd: " /tmp/work ", title: " Follow up " },
    })).toEqual([
      { peer_id: "chatgpt", session_strategy: { kind: "existing", session_id: "session-chatgpt" } },
      { peer_id: "codex", session_strategy: { kind: "new", cwd: "/tmp/work", title: "Follow up" } },
      { peer_id: "new", session_strategy: { kind: "new", cwd: "/workspace/flock" } },
    ]);
    expect(buildTargetRoutes(["new"], room, { new: { kind: "auto" } })).toEqual([
      { peer_id: "new", session_strategy: { kind: "auto" } },
    ]);
  });

  it("collects unique workspace candidates with the newest session first", () => {
    const sessions: ComposerSession[] = [
      { peer_id: "codex", session_id: "1", workspace_path: " /older ", updated_at: 10 },
      { peer_id: "chatgpt", session_id: "2", workspace_path: "/newer", updated_at: 30 },
      { peer_id: "codex", session_id: "3", workspace_path: "/older", updated_at: 20 },
      { peer_id: "chatgpt", session_id: "4", workspace_path: " ", updated_at: 40 },
    ];
    expect(collectWorkspaceCandidates(sessions)).toEqual(["/newer", "/older"]);
  });

  it("detects an autocomplete token at the cursor without treating an email as a mention", () => {
    expect(getAtAutocompleteTokenAtCursor("@", 1)).toEqual({ query: "", start: 0, end: 1 });
    expect(getAtAutocompleteTokenAtCursor("你好@co", 5)).toEqual({ query: "co", start: 2, end: 5 });
    expect(getAtAutocompleteTokenAtCursor("send foo@co", 11)).toBeNull();
    expect(getAtAutocompleteTokenAtCursor("@codex, next", 6)).toEqual({ query: "codex", start: 0, end: 6 });
    expect(getAtAutocompleteTokenAtCursor("@codex, next", 7)).toBeNull();
  });

  it("guards Enter sends during IME composition and allows Shift+Enter newline", () => {
    expect(shouldSendOnKeyDown({ key: "Enter" })).toBe(true);
    expect(shouldSendOnKeyDown({ key: "Enter", shiftKey: true })).toBe(false);
    expect(shouldSendOnKeyDown({ key: "Enter", isComposing: true })).toBe(false);
    expect(shouldSendOnKeyDown({ key: "Enter", keyCode: 229 })).toBe(false);
    expect(shouldSendOnKeyDown({ key: "a" })).toBe(false);
  });

  it("keeps IME composition ahead of autocomplete actions", () => {
    for (const key of ["Enter", "Tab", "ArrowDown", "ArrowUp"]) {
      expect(resolveAutocompleteKeyAction({ key, isComposing: true }, true, true)).toBe("ignore-composition");
      expect(resolveAutocompleteKeyAction({ key, keyCode: 229 }, true, true)).toBe("ignore-composition");
    }
    expect(resolveAutocompleteKeyAction({ key: "Enter" }, true, true)).toBe("select");
    expect(resolveAutocompleteKeyAction({ key: "Tab" }, true, true)).toBe("select");
    expect(resolveAutocompleteKeyAction({ key: "ArrowDown" }, true, true)).toBe("move-next");
    expect(resolveAutocompleteKeyAction({ key: "ArrowUp" }, true, true)).toBe("move-previous");
    expect(resolveAutocompleteKeyAction({ key: "Escape" }, true, false)).toBe("close");
  });

  it("renders broadcast, mention narrowing, reply, error, busy, and worktree states", () => {
    const html = renderToStaticMarkup(createElement(RoomComposer, {
      peers,
      room,
      onSend: () => undefined,
    }));
    expect(html).toContain("All room members");
    expect(html).toContain("Send");
    expect(html).toContain("textarea");

    const twoComposers = renderToStaticMarkup(createElement(
      "div",
      null,
      createElement(RoomComposer, { peers, room, onSend: () => undefined }),
      createElement(RoomComposer, { peers, room, onSend: () => undefined }),
    ));
    const datalistIds = [...twoComposers.matchAll(/<datalist id="([^"]+)"/g)].map(match => match[1]);
    expect(new Set(datalistIds).size).toBe(2);

    setModulesSnapshot(null, "legacy");
    const mentioned = renderToStaticMarkup(createElement(RoomComposer, {
      peers,
      room,
      defaultValue: "hello @codex",
      onSend: () => undefined,
      replyTo: { id: "message-1", from_peer: "chatgpt", content: "quoted text" } satisfies ChatMessage,
      onCancelReply: () => undefined,
      error: "send failed",
      onCreateWorktree: () => undefined,
    }));
    expect(mentioned).toContain("Codex");
    expect(mentioned).toContain("A mention narrows delivery");
    expect(mentioned).toContain("Use all members");
    expect(mentioned).toContain("quoted text");
    expect(mentioned).toContain('aria-label="Cancel reply"');
    expect(mentioned).toContain('role="alert"');
    expect(mentioned).toContain("send failed");
    expect(mentioned).toContain("Create lightweight Worktree");

    const withoutWorktree = renderToStaticMarkup(createElement(RoomComposer, {
      peers,
      room,
      onSend: () => undefined,
    }));
    expect(withoutWorktree).not.toContain("Create lightweight Worktree");

    const busy = renderToStaticMarkup(createElement(RoomComposer, {
      peers,
      room,
      onSend: () => undefined,
      busy: true,
    }));
    expect(busy).toContain("Sending…");
    expect(busy).toMatch(/<button[^>]*disabled[^>]*>Sending…<\/button>/);
  });

  it("keeps new-room dialog props clean and keeps locale strings local", () => {
    const dialog = createElement(NewRoomDialog, {
      open: true,
      onOpenChange: () => undefined,
      peers,
      onCreateRoom: () => undefined,
      locale: "zh",
    }) as ReactElement<NewRoomDialogProps>;
    expect(dialog.props.open).toBe(true);
    expect(dialog.props.locale).toBe("zh");
    expect(typeof dialog.props.onCreateRoom).toBe("function");
    expect(getComposerMessages("en").send).toBe("Send");
    expect(getComposerMessages("zh").send).toBe("发送");
  });
});
