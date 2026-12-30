import { createElement, type ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { api } from "../../../../api";
import type { DeliveryRecord } from "../../../../types";
import { AttachmentTray } from "./AttachmentTray";
import { DeliveryStrip } from "./DeliveryStrip";
import { MentionPopover } from "./MentionPopover";
import { NewRoomDialogV2, type NewRoomDialogV2Props } from "./NewRoomDialogV2";
import { RoomComposerV2 } from "./RoomComposerV2";
import { getComposerV2Messages } from "./messages";
import {
  arrayBufferToBase64,
  buildTargetRoutes,
  clearAtMentions,
  collectWorkspaceCandidates,
  defaultReuseWorktreeArtifacts,
  defaultUploadRoomAttachment,
  extractClipboardFiles,
  formatFileSize,
  getAtAutocompleteTokenAtCursor,
  groupMentionSuggestions,
  groupModelCatalogForPeers,
  isImageMimeOrName,
  MAX_ATTACHMENT_BYTES,
  parseAtMentions,
  rankMentionSuggestions,
  resolveAllowedModelsForPeers,
  resolveAutocompleteKeyAction,
  resolveTargets,
  shouldSendOnKeyDown,
  summarizeDeliveries,
  toOutgoingAttachments,
  validateModelId,
  workspaceDisplayName,
  DEFAULT_MODEL_CATALOG,
  type ComposerAttachmentItem,
  type ComposerV2Peer,
  type ComposerV2Room,
  type ComposerV2Session,
} from "./model";

const peers: ComposerV2Peer[] = [
  { id: "codex", display_name: "Codex", aliases: ["code"], online: true, harness_kind: "chatgpt" },
  { id: "claude", display_name: "Claude", online: false, harness_kind: "claude" },
  { id: "gemini", display_name: "Gemini", online: true, harness_kind: "antigravity" },
  { id: "grok", display_name: "Grok", online: false, harness_kind: "grok" },
  { id: "human", display_name: "Human", online: true },
];

const room: ComposerV2Room = {
  id: "room-v2",
  title: "Architecture",
  members: ["codex", "claude", "human"],
  default_cwd: "/workspace/flock",
  peer_sessions: { codex: "sess-codex-1" },
};

const sampleDeliveries: DeliveryRecord[] = [
  {
    id: "del-1",
    message_id: "msg-1",
    room_id: "room-v2",
    from_peer: "human",
    target_peer: "codex",
    session_strategy: { kind: "auto" },
    status: "queued",
    attempts: 0,
    created_at: 100,
    updated_at: 100,
    model: "gpt-5.4",
  },
  {
    id: "del-2",
    message_id: "msg-1",
    room_id: "room-v2",
    from_peer: "human",
    target_peer: "claude",
    session_strategy: { kind: "auto" },
    status: "waiting_idle",
    attempts: 1,
    wait_reason: "session busy",
    created_at: 100,
    updated_at: 105,
  },
  {
    id: "del-3",
    message_id: "msg-0",
    room_id: "room-v2",
    from_peer: "human",
    target_peer: "codex",
    session_strategy: { kind: "auto" },
    status: "delivered",
    attempts: 1,
    created_at: 90,
    updated_at: 95,
  },
];

describe("composer v2 model", () => {
  it("parses mentions safely with boundaries, aliases, CJK, and email exclusion", () => {
    expect(parseAtMentions("请 @code, @claude 你好@codex世界 foo@codex.com @codexfoo", peers))
      .toEqual(["codex", "claude"]);
    expect(parseAtMentions("a@b.com foo.@codex foo-@codex foo+@codex", peers)).toEqual([]);
    expect(clearAtMentions("hi @codex world", peers)).toBe("hi world");
  });

  it("prioritizes room members first, then other online peers, then offline peers", () => {
    const groups = groupMentionSuggestions(peers, room.members, "");
    expect(groups.map((g) => g.group)).toEqual(["room", "online", "other"]);
    expect(groups[0].peers.map((p) => p.id)).toEqual(["codex", "claude"]);
    expect(groups[1].peers.map((p) => p.id)).toEqual(["gemini"]);
    expect(groups[2].peers.map((p) => p.id)).toEqual(["grok"]);
    expect(rankMentionSuggestions(peers, room.members, "").map((p) => p.id))
      .toEqual(["codex", "claude", "gemini", "grok"]);
  });

  it("filters mention suggestions by id, display_name, or alias and hides human", () => {
    expect(rankMentionSuggestions(peers, room.members, "code").map((p) => p.id)).toEqual(["codex"]);
    expect(rankMentionSuggestions(peers, room.members, "human")).toEqual([]);
  });

  it("resolves targets combining explicit mentions and pinned targets", () => {
    expect(resolveTargets("hello", room.members, peers)).toEqual(["codex", "claude"]);
    expect(resolveTargets("hello @gemini", room.members, peers)).toEqual(["gemini"]);
    expect(resolveTargets("hello", room.members, peers, ["gemini"])).toEqual(["gemini"]);
    expect(resolveTargets("hello @codex", room.members, peers, ["gemini"])).toEqual(["codex", "gemini"]);
    expect(resolveTargets("hello @human", room.members, peers)).toEqual([]);
  });

  it("validates custom model IDs and attaches shared or per-peer models to TargetRoute", () => {
    expect(validateModelId("")).toBeNull();
    expect(validateModelId("gpt-5.4")).toBeNull();
    expect(validateModelId("-bad")).toBe("leading-dash");
    expect(validateModelId("bad\nmodel")).toBe("control-char");

    expect(buildTargetRoutes(["codex", "claude"], room, {}, {}, "gpt-5.4")).toEqual([
      { peer_id: "codex", session_strategy: { kind: "existing", session_id: "sess-codex-1" }, model: "gpt-5.4" },
      { peer_id: "claude", session_strategy: { kind: "new", cwd: "/workspace/flock" }, model: "gpt-5.4" },
    ]);
    expect(buildTargetRoutes(["codex"], room, { codex: { kind: "auto" } }, { codex: "o3" }, "gpt-5.4")).toEqual([
      { peer_id: "codex", session_strategy: { kind: "auto" }, model: "o3" },
    ]);

    const roomWithModels: ComposerV2Room = {
      ...room,
      peer_models: {
        codex: "gpt-5.3-codex",
        claude: "   ",
        gemini: null,
      },
    };
    expect(buildTargetRoutes(["codex", "claude", "gemini"], roomWithModels)).toEqual([
      { peer_id: "codex", session_strategy: { kind: "existing", session_id: "sess-codex-1" }, model: "gpt-5.3-codex" },
      { peer_id: "claude", session_strategy: { kind: "new", cwd: "/workspace/flock" } },
      { peer_id: "gemini", session_strategy: { kind: "new", cwd: "/workspace/flock" } },
    ]);
    expect(buildTargetRoutes(["codex", "claude"], roomWithModels, {}, { codex: "o4-mini" }, "fallback-m")).toEqual([
      { peer_id: "codex", session_strategy: { kind: "existing", session_id: "sess-codex-1" }, model: "o4-mini" },
      { peer_id: "claude", session_strategy: { kind: "new", cwd: "/workspace/flock" }, model: "fallback-m" },
    ]);
  });

  it("guards Enter sends during IME composition and prioritizes autocomplete navigation", () => {
    expect(shouldSendOnKeyDown({ key: "Enter" })).toBe(true);
    expect(shouldSendOnKeyDown({ key: "Enter", shiftKey: true })).toBe(false);
    expect(shouldSendOnKeyDown({ key: "Enter", isComposing: true })).toBe(false);
    expect(shouldSendOnKeyDown({ key: "Enter", keyCode: 229 })).toBe(false);

    expect(resolveAutocompleteKeyAction({ key: "Enter", isComposing: true }, true, true)).toBe("ignore-composition");
    expect(resolveAutocompleteKeyAction({ key: "ArrowDown" }, true, true)).toBe("move-next");
    expect(resolveAutocompleteKeyAction({ key: "ArrowUp" }, true, true)).toBe("move-previous");
    expect(resolveAutocompleteKeyAction({ key: "Enter" }, true, true)).toBe("select");
    expect(resolveAutocompleteKeyAction({ key: "Escape" }, true, false)).toBe("close");
    expect(getAtAutocompleteTokenAtCursor("hi @co", 6)).toEqual({ query: "co", start: 3, end: 6 });
  });

  it("handles attachment detection, sizes, clipboard extraction, and outgoing payload conversion", () => {
    expect(isImageMimeOrName("image/png", "shot.bin")).toBe(true);
    expect(isImageMimeOrName("application/octet-stream", "photo.WEBP")).toBe(true);
    expect(isImageMimeOrName("text/plain", "notes.md")).toBe(false);
    expect(formatFileSize(0)).toBe("0 B");
    expect(formatFileSize(1536)).toBe("1.5 KB");
    expect(formatFileSize(2 * 1024 * 1024)).toBe("2 MB");

    const fakeImg = { name: "paste.png", type: "image/png" } as File;
    const extracted = extractClipboardFiles({
      items: [{ kind: "file", type: "image/png", getAsFile: () => fakeImg }],
    });
    expect(extracted).toEqual([fakeImg]);

    const items: ComposerAttachmentItem[] = [
      {
        localId: "1",
        name: "a.png",
        mimeType: "image/png",
        sizeBytes: 120,
        isImage: true,
        progress: 100,
        status: "ready",
        uploaded: { name: "a.png", mime_type: "image/png", uri: "/api/rooms/r/attachments/1", preview_url: "/p/1" },
      },
      {
        localId: "2",
        name: "b.txt",
        mimeType: "text/plain",
        sizeBytes: 50,
        isImage: false,
        progress: 40,
        status: "uploading",
      },
    ];
    expect(toOutgoingAttachments(items)).toEqual([
      { name: "a.png", mime_type: "image/png", uri: "/api/rooms/r/attachments/1", text: undefined },
    ]);
  });

  it("summarizes active deliveries, prioritizes matching harness model groups, and gathers workspaces", () => {
    const summary = summarizeDeliveries(sampleDeliveries);
    expect(summary.active).toBe(2);
    expect(summary.queued).toBe(1);
    expect(summary.waiting).toBe(1);
    expect(summary.failed).toBe(0);
    expect(summary.items.map((d) => d.id)).toEqual(["del-1", "del-2"]);

    const ordered = groupModelCatalogForPeers(DEFAULT_MODEL_CATALOG, [peers[2]]);
    expect(ordered[0].harness).toBe("antigravity");

    const sessions: ComposerV2Session[] = [
      { peer_id: "codex", session_id: "s1", workspace_path: "/old", updated_at: 10 },
      { peer_id: "claude", session_id: "s2", workspace_path: "/new", updated_at: 20 },
    ];
    expect(collectWorkspaceCandidates(sessions, ["/prefill"])).toEqual(["/prefill", "/new", "/old"]);
    expect(workspaceDisplayName("/Users/dev/flock/")).toBe("flock");
  });

  it("encodes files and calls api.uploadRoomAttachment with 20 MiB guard and preview_url mapping", async () => {
    const raw = new TextEncoder().encode("hello flock");
    expect(arrayBufferToBase64(raw.buffer)).toBe("aGVsbG8gZmxvY2s=");

    const uploadSpy = vi.spyOn(api, "uploadRoomAttachment").mockResolvedValue({
      name: "note.png",
      mime_type: "image/png",
      uri: "/api/v1/attachments/room-v2/note.png",
      preview_url: "/api/v1/attachments/room-v2/note.png",
      size_bytes: raw.byteLength,
    });
    const urlSpy = vi.spyOn(api, "attachmentUrl").mockImplementation((p) => `http://127.0.0.1:4100${p}`);
    const progress: number[] = [];

    const fakeFile = new File([raw], "note.png", { type: "image/png" });
    const uploaded = await defaultUploadRoomAttachment("room-v2", fakeFile, {
      onProgress: (pct) => progress.push(pct),
    });

    expect(uploadSpy).toHaveBeenCalledWith("room-v2", {
      name: "note.png",
      mime_type: "image/png",
      data_base64: "aGVsbG8gZmxvY2s=",
    });
    expect(urlSpy).toHaveBeenCalledWith("/api/v1/attachments/room-v2/note.png");
    expect(uploaded.preview_url).toBe("http://127.0.0.1:4100/api/v1/attachments/room-v2/note.png");
    expect(uploaded.is_image).toBe(true);
    expect(progress).toEqual([20, 65, 100]);

    const oversized = { name: "huge.bin", type: "application/octet-stream", size: MAX_ATTACHMENT_BYTES + 1 } as File;
    await expect(defaultUploadRoomAttachment("room-v2", oversized)).rejects.toThrow("20 MB");
  });
});

describe("composer v2 components (SSR)", () => {
  it("renders clean floating island composer with max-w-[800px], no gradient border, no delivery strip, embedded send button, no model selector, and zero cwd controls", () => {
    const html = renderToStaticMarkup(createElement(RoomComposerV2, {
      peers,
      room,
      deliveries: sampleDeliveries,
      onSend: () => undefined,
      locale: "zh",
    }));
    expect(html).toContain("max-w-[800px]");
    expect(html).not.toContain("flock-composer-u-border");
    expect(html).toContain("shadow-[var(--surface-shadow)]");
    expect(html).not.toContain("inset-x-4 bottom-0");
    expect(html).not.toContain('aria-label="模型"');
    expect(html).toContain("bg-card");
    expect(html).toContain('aria-label="发送"');
    expect(html).not.toContain("投递中");
    // Must NOT include workspace mutation or worktree controls inside existing room composer
    expect(html).not.toContain("工作区路径");
    expect(html).not.toContain("Create lightweight Worktree");
    // Must NOT repeat the room title in a heavy footer bar
    expect(html).not.toContain(`>${room.title}<`);
    // Outer section must NOT duplicate TimelineV2 dock horizontal/bottom padding
    expect(html).not.toContain('max-w-[800px] px-4 pb-4');
  });

  it("filters out deliveries from other rooms and shows dismissible failed-only state without '投递中'", () => {
    const otherRoomDelivery: DeliveryRecord = {
      id: "del-other",
      message_id: "msg-other",
      room_id: "room-other",
      from_peer: "human",
      target_peer: "codex",
      session_strategy: { kind: "auto" },
      status: "queued",
      attempts: 0,
      created_at: 110,
      updated_at: 110,
    };
    const filteredHtml = renderToStaticMarkup(createElement(RoomComposerV2, {
      peers,
      room,
      deliveries: [otherRoomDelivery],
      onSend: () => undefined,
      locale: "zh",
    }));
    expect(filteredHtml).not.toContain("投递中");
    expect(filteredHtml).not.toContain("投递失败");

    const failedOnly: DeliveryRecord = {
      id: "del-fail",
      message_id: "msg-fail",
      room_id: "room-v2",
      from_peer: "human",
      target_peer: "codex",
      session_strategy: { kind: "auto" },
      status: "failed",
      attempts: 1,
      last_error: "codex exited non-zero",
      created_at: 120,
      updated_at: 121,
    };
    const failedHtml = renderToStaticMarkup(createElement(DeliveryStrip, {
      roomId: room.id,
      deliveries: [failedOnly],
      peers,
      sending: false,
      messages: getComposerV2Messages("zh"),
    }));
    expect(failedHtml).toContain("rounded-t-2xl");
    expect(failedHtml).toContain("overflow-hidden");
    expect(failedHtml).toContain("投递失败");
    expect(failedHtml).not.toContain("投递中");
    expect(failedHtml).toContain('aria-label="关闭提示"');
  });

  it("renders mention popover grouped with room members before online peers", () => {
    const html = renderToStaticMarkup(createElement(MentionPopover, {
      id: "m-list",
      peers,
      roomMembers: room.members,
      query: "",
      highlightedIndex: 0,
      messages: getComposerV2Messages("zh"),
      onHighlight: () => undefined,
      onSelect: () => undefined,
      safeIdPart: (v) => v,
    }));
    const roomIdx = html.indexOf("当前房间成员");
    const onlineIdx = html.indexOf("其他在线 Agent");
    expect(roomIdx).toBeGreaterThan(-1);
    expect(onlineIdx).toBeGreaterThan(roomIdx);
    expect(html).toContain("@codex");
    expect(html).toContain("Codex");
  });

  it("renders attachment thumbnails and file pills with progress/error states", () => {
    const html = renderToStaticMarkup(createElement(AttachmentTray, {
      items: [
        {
          localId: "img-1",
          name: "screen.png",
          mimeType: "image/png",
          sizeBytes: 2048,
          isImage: true,
          previewUrl: "https://example.local/screen.png",
          progress: 100,
          status: "ready",
        },
        {
          localId: "file-1",
          name: "report.pdf",
          mimeType: "application/pdf",
          sizeBytes: 4096,
          isImage: false,
          progress: 55,
          status: "uploading",
        },
      ],
      messages: getComposerV2Messages("en"),
      onRemove: () => undefined,
    }));
    expect(html).toContain("screen.png");
    expect(html).toContain("report.pdf");
    expect(html).toContain("55%");
    expect(html).toContain("Remove attachment");
  });

  it("renders hairline delivery strip only when active or failed", () => {
    const empty = renderToStaticMarkup(createElement(DeliveryStrip, {
      deliveries: [sampleDeliveries[2]],
      peers,
      sending: false,
      messages: getComposerV2Messages("en"),
    }));
    expect(empty).toBe("");

    const active = renderToStaticMarkup(createElement(DeliveryStrip, {
      deliveries: sampleDeliveries,
      peers,
      sending: true,
      messages: getComposerV2Messages("en"),
    }));
    expect(active).toContain("1 queued");
    expect(active).toContain("1 waiting");
  });

  it("deduplicates Windows workspace candidates across slash styles and drive casing", () => {
    const candidates = collectWorkspaceCandidates(
      [
        { peer_id: "claude", session_id: "s1", workspace_path: "C:/Users/cc/Desktop/flock", updated_at: 200 },
        { peer_id: "chatgpt", session_id: "s2", workspace_path: "c:\\users\\cc\\desktop\\flock\\", updated_at: 100 },
        { peer_id: "claude", session_id: "s3", workspace_path: "C:\\Users\\cc\\Desktop\\demo-app", updated_at: 50 },
      ],
      ["C:\\Users\\cc\\Desktop\\flock"],
    );
    expect(candidates).toEqual([
      "C:\\Users\\cc\\Desktop\\flock",
      "C:\\Users\\cc\\Desktop\\demo-app",
    ]);
  });

  it("keeps NewRoomDialogV2 props clean including defaultCwd prefill", () => {
    const el = createElement(NewRoomDialogV2, {
      open: true,
      onOpenChange: () => undefined,
      peers,
      defaultCwd: "/workspace/flock",
      workspaces: ["/workspace/flock", "/workspace/other"],
      onCreateRoom: () => undefined,
      locale: "zh",
    }) as ReactElement<NewRoomDialogV2Props>;
    expect(el.props.defaultCwd).toBe("/workspace/flock");
    expect(el.props.workspaces).toEqual(["/workspace/flock", "/workspace/other"]);
    expect(getComposerV2Messages("zh").newRoom).toBe("新建房间");
  });

  it("strictly resolves models from real discovered harness responses only", () => {
    // Without discovered peer responses or explicit fallback catalog, returns no models
    const empty = resolveAllowedModelsForPeers([peers[0]]);
    expect(empty.groups).toEqual([]);
    expect(empty.allowedIds.size).toBe(0);
    expect(empty.reason).toBe("none-detected");

    // Unsupported harness disables model switching
    const unsupported = resolveAllowedModelsForPeers([peers[0]], {
      codex: {
        peer_id: "codex",
        harness_kind: "dsh_desktop",
        supports_model_override: false,
        models: [],
      },
    });
    expect(unsupported.reason).toBe("unsupported");
    expect(unsupported.allowedIds.size).toBe(0);

    // Single harness returns only its real discovered models
    const single = resolveAllowedModelsForPeers([peers[0]], {
      codex: {
        peer_id: "codex",
        harness_kind: "chatgpt",
        supports_model_override: true,
        models: [{ id: "gpt-6.3-astra", label: "gpt-6.3-astra" }],
      },
    });
    expect(single.reason).toBe("ok");
    expect([...single.allowedIds]).toEqual(["gpt-6.3-astra"]);

    // Multi-harness disjoint returns empty intersection with hint
    const disjoint = resolveAllowedModelsForPeers([peers[0], peers[1]], {
      codex: {
        peer_id: "codex",
        harness_kind: "chatgpt",
        supports_model_override: true,
        models: [{ id: "gpt-6.3-astra", label: "gpt-6.3-astra" }],
      },
      claude: {
        peer_id: "claude",
        harness_kind: "claude",
        supports_model_override: true,
        models: [{ id: "claude-sonnet-4-6", label: "claude-sonnet-4-6" }],
      },
    });
    expect(disjoint.reason).toBe("multi-harness-disjoint");
    expect(disjoint.allowedIds.size).toBe(0);

    // Multi-harness overlap returns only shared models
    const shared = resolveAllowedModelsForPeers([peers[0], peers[1]], {
      codex: {
        peer_id: "codex",
        harness_kind: "chatgpt",
        supports_model_override: true,
        models: [
          { id: "shared-model", label: "Shared" },
          { id: "codex-only", label: "Codex Only" },
        ],
      },
      claude: {
        peer_id: "claude",
        harness_kind: "claude",
        supports_model_override: true,
        models: [
          { id: "shared-model", label: "Shared" },
          { id: "claude-only", label: "Claude Only" },
        ],
      },
    });
    expect(shared.reason).toBe("ok");
    expect([...shared.allowedIds]).toEqual(["shared-model"]);
  });

  it("renders recipient popover trigger cleanly without injecting raw @ into textarea", () => {
    const html = renderToStaticMarkup(createElement(RoomComposerV2, {
      peers,
      room,
      onSend: () => undefined,
      locale: "zh",
    }));
    expect(html).toContain('aria-label="选择 Agent 提及"');
    expect(html).toContain("全员");
    expect(html).not.toContain('aria-label="模型"');
    expect(html).not.toContain("使用自定义模型");
  });

  it("defaults worktree artifact reuse off on Windows and on for macOS/Linux", () => {
    expect(defaultReuseWorktreeArtifacts("Win32")).toBe(false);
    expect(defaultReuseWorktreeArtifacts("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")).toBe(false);
    expect(defaultReuseWorktreeArtifacts("MacIntel")).toBe(true);
    expect(defaultReuseWorktreeArtifacts("Linux x86_64")).toBe(true);
  });
});
