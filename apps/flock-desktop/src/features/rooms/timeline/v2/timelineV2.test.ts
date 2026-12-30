import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { ChatMessage, PeerStatusSummary, Room } from "@/types";
import { createDeliveryLock } from "../model";
import { AttachmentsBar } from "./AttachmentsBar";
import { isImageAttachment, resolveAttachmentUrl } from "./attachmentUtils";
import { getTimelineV2Labels } from "./labels";
import { MarkdownContent } from "./MarkdownContent";
import { MessageV2 } from "./MessageV2";
import { SearchOverlay } from "./SearchOverlay";
import { resolveStrictSender } from "./sender";
import { TimelineV2 } from "./TimelineV2";
import {
  estimateMessageTokens,
  formatCompactTokens,
  formatUsageTooltip,
  type MessageTokenUsage,
  resolveMessageUsage,
} from "./tokenUsage";
import { WorkRecordPill } from "./WorkRecordPill";

const apiMock = vi.hoisted(() => ({
  attachmentUrl: vi.fn((id: string) => `http://127.0.0.1:4317/api/v1/attachments/${id}?token=test`),
  searchMessages: vi.fn(async () => []),
  listRoomMessages: vi.fn(async () => []),
}));

vi.mock("@/api", () => ({
  api: apiMock,
  formatTimestamp: () => "10:24",
  isTauriEnv: () => false,
}));

vi.mock("@/PreferencesContext", () => ({
  usePreferences: () => ({
    resolvedLocale: "en",
    t: {
      rooms: {
        humanSender: "You",
        streaming: "Streaming",
        hopBadge: "Hop {count}",
        todayLabel: "Today",
        yesterdayLabel: "Yesterday",
        deliveryStatus: {
          queued: "Queued",
          waiting_idle: "Waiting",
          debouncing: "Debouncing",
          dispatched: "Dispatched",
          remote_waiting: "Remote waiting",
          delivered: "Delivered",
          failed: "Failed",
          cancelled: "Cancelled",
        },
        deliveryTooltipError: "Error: {error}",
        deliveryTooltipWaitReason: "Waiting: {reason}",
        deliveryTooltipAttempts: "{attempts} attempts",
        cancelDeliveryTitle: "Cancel",
        retryDeliveryTitle: "Retry",
      },
      roster: { remoteBadge: "remote" },
      harnesses: { shortLabels: { chatgpt: "Codex", claude: "Claude" } },
    },
  }),
}));

vi.mock("@/i18n", () => ({
  fmt: (tpl: string, vars: Record<string, string | number>) =>
    Object.entries(vars).reduce(
      (acc, [k, v]) => acc.replaceAll(`{${k}}`, String(v)),
      tpl,
    ),
}));

vi.mock("@/harnesses", () => ({
  resolvePeerHarnessKind: (id: string) =>
    id === "chatgpt" ? "chatgpt" : id === "claude" ? "claude" : "remote",
  getHarnessShortLabel: (_t: unknown, kind: string) =>
    kind === "chatgpt" ? "Codex" : kind === "claude" ? "Claude" : kind,
  getHarnessMeta: () => ({ kind: "chatgpt", tone: "blue", defaultPeerId: "chatgpt" }),
}));

vi.mock("@/components/ui/PeerIdentity", () => ({
  PeerAvatar: ({ peerId }: { peerId: string }) =>
    createElement("span", { "data-avatar": peerId }),
}));

vi.mock("@/runtime", () => ({
  useDesktop: () => ({
    scopeId: "test-scope",
    online: true,
    sleeping: false,
    route: { tab: "rooms" },
    navigate: vi.fn(),
  }),
  useViewState: (_view: string, _key: unknown, initial: unknown) => [initial, vi.fn()],
  createResourceStore: () => ({
    subscribe: () => () => {},
    getSnapshot: () => ({ status: "idle", data: null, error: null, refreshing: false }),
    refresh: async () => {},
    dispose: () => {},
  }),
}));

vi.mock("../../stream/view", () => ({
  useRoomItems: (_store: unknown, _id: string, messages: ChatMessage[]) =>
    messages.map((message) => ({ kind: "message" as const, key: message.id, message })),
}));

const labels = getTimelineV2Labels("en");
const peers: PeerStatusSummary[] = [
  {
    id: "chatgpt",
    display_name: "Codex",
    endpoint: { kind: "local" },
    permissions: { dispatch_preference: "auto" },
  } as unknown as PeerStatusSummary,
  {
    id: "remote-node",
    display_name: "Remote",
    endpoint: { kind: "remote" },
    permissions: { dispatch_preference: "auto" },
  } as unknown as PeerStatusSummary,
];

const room: Room = {
  id: "room-1",
  title: "Alpha",
  created_at: 1_700_000_000,
  updated_at: 1_700_000_010,
};

const actions = {
  lock: createDeliveryLock(),
  onCancelDelivery: vi.fn(),
  onRetryDelivery: vi.fn(),
};

describe("strict sender semantics", () => {
  it("never classifies empty, missing, unknown, or system senders as human", () => {
    const nonHumanValues = [
      "",
      "   ",
      null,
      undefined,
      "flock-goal",
      "goal-system",
      "system",
      "daemon",
      "hub",
      "scheduler",
      "unknown-agent",
    ];
    for (const raw of nonHumanValues) {
      const result = resolveStrictSender(raw, peers, labels, "You");
      expect(result.isHuman).toBe(false);
      expect(result.kind).not.toBe("human");
    }
  });

  it("renders system and unknown senders on the canvas, never as human bubbles", () => {
    for (const fromPeer of ["", "flock-goal", "goal-system", "system"]) {
      const msg: ChatMessage = {
        id: `m-${fromPeer || "empty"}`,
        room_id: room.id,
        from_peer: fromPeer,
        content: "Automated update",
        hop_count: 0,
        attachments: [],
        created_at: 1_700_000_000,
      };
      const html = renderToStaticMarkup(
        createElement(MessageV2, {
          item: { kind: "message", key: msg.id, message: msg },
          peers,
          sessions: [],
          actions,
        }),
      );
      expect(html).not.toContain('data-sender-kind="human"');
      expect(html).toContain("Automated update");
    }
  });

  it("renders human messages as right-aligned soft tinted bubbles", () => {
    const msg: ChatMessage = {
      id: "m-human",
      room_id: room.id,
      from_peer: "human",
      content: "Hello agents",
      hop_count: 0,
      attachments: [],
      created_at: 1_700_000_000,
    };
    const html = renderToStaticMarkup(
      createElement(MessageV2, {
        item: { kind: "message", key: msg.id, message: msg },
        peers,
        sessions: [],
        actions,
      }),
    );
    expect(html).toContain('data-sender-kind="human"');
    expect(html).toContain("items-end");
    expect(html).toContain("max-w-[82%]");
  });
});

describe("attachmentUtils and AttachmentsBar", () => {
  it("detects images and routes relative ids through api.attachmentUrl", () => {
    expect(isImageAttachment({ name: "shot.png", mime_type: "image/png" })).toBe(true);
    expect(isImageAttachment({ name: "notes.txt", mime_type: "text/plain" })).toBe(false);
    expect(resolveAttachmentUrl({ name: "shot.png", uri: "att-123" })).toBe(
      "http://127.0.0.1:4317/api/v1/attachments/att-123?token=test",
    );
    expect(apiMock.attachmentUrl).toHaveBeenCalledWith("att-123");
  });

  it("renders image thumbnail lightbox trigger and file attachment capsule", () => {
    const html = renderToStaticMarkup(
      createElement(AttachmentsBar, {
        labels,
        attachments: [
          { name: "preview.png", mime_type: "image/png", uri: "img-1" },
          { name: "report.md", mime_type: "text/markdown", uri: "file-1", text: "# Summary" },
        ],
      }),
    );
    expect(html).toContain("View full image: preview.png");
    expect(html).toContain("http://127.0.0.1:4317/api/v1/attachments/img-1?token=test");
    expect(html).toContain("report.md");
    expect(html).toContain("text/markdown");
  });
});

describe("MarkdownContent", () => {
  it("renders independent horizontal scroll code blocks with copy button and diff colors", () => {
    const html = renderToStaticMarkup(
      createElement(MarkdownContent, {
        text: "Check:\n```diff\n-old\n+new\n```\nSafe [link](https://example.com) and bad [xss](javascript:alert(1))",
      }),
    );
    expect(html).toContain("overflow-x-auto");
    expect(html).toContain("Copy");
    expect(html).toContain("bg-emerald-500/12");
    expect(html).toContain("bg-rose-500/12");
    expect(html).toContain('href="https://example.com"');
    expect(html).not.toContain('href="javascript:');
  });
});

describe("WorkRecordPill", () => {
  it("renders slim 32px collapsed capsule and hides while streaming with no steps", () => {
    const emptyLive = renderToStaticMarkup(
      createElement(WorkRecordPill, {
        roomId: room.id,
        recordKey: "live-empty",
        streaming: true,
        steps: [],
      }),
    );
    expect(emptyLive).toBe("");

    const collapsed = renderToStaticMarkup(
      createElement(WorkRecordPill, {
        roomId: room.id,
        recordKey: "rec-1",
        messageId: "m-1",
        streaming: false,
        steps: [
          { seq: 1, time: 1, kind: "thinking", text: "Planning" },
          { seq: 2, time: 2, kind: "tool_call", tool_name: "read_file", call_id: "c1" },
        ],
      }),
    );
    expect(collapsed).toContain("h-8");
    expect(collapsed).toContain("rounded-full");
    expect(collapsed).toContain('aria-expanded="false"');
    expect(collapsed).toContain("Work record");
    expect(collapsed).toContain("2 steps");

    const liveExpanded = renderToStaticMarkup(
      createElement(WorkRecordPill, {
        roomId: room.id,
        recordKey: "live-1",
        streaming: true,
        steps: [
          { seq: 1, time: 1, kind: "thinking", text: "Planning patch" },
          {
            seq: 2,
            time: 2,
            kind: "tool_call",
            tool_name: "edit_file",
            tool_input: '{"path":"a.ts"}',
            call_id: "c1",
          },
          {
            seq: 3,
            time: 3,
            kind: "tool_result",
            tool_name: "edit_file",
            tool_output: "ok",
            call_id: "c1",
          },
        ],
      }),
    );
    expect(liveExpanded).toContain('data-slot="ai-reasoning"');
    expect(liveExpanded).toContain('data-slot="ai-tool"');
    expect(liveExpanded).toContain("Planning patch");
    expect(liveExpanded).toContain("edit_file");
    expect(liveExpanded).not.toContain("backdrop-blur");
  });
});

describe("SearchOverlay", () => {
  it("defaults to collapsed trigger button", () => {
    const html = renderToStaticMarkup(
      createElement(SearchOverlay, {
        rooms: [room],
        roomId: room.id,
        peers,
        onHit: vi.fn(),
      }),
    );
    expect(html).toContain('aria-expanded="false"');
    expect(html).not.toContain("data-search-overlay=");
  });
});

describe("TimelineV2", () => {
  it("centers content at max-w-[800px], shows peer badges, reply quote, and inline approvals", () => {
    const messages: ChatMessage[] = [
      {
        id: "m1",
        room_id: room.id,
        from_peer: "remote-node",
        content: "Initial analysis",
        hop_count: 2,
        attachments: [],
        created_at: 1_700_000_000,
      },
      {
        id: "m2",
        room_id: room.id,
        from_peer: "chatgpt",
        content: "Very long hash: abcdef0123456789abcdef0123456789abcdef0123456789",
        reply_to: "m1",
        hop_count: 0,
        attachments: [],
        created_at: 1_700_000_010,
      },
    ];
    const html = renderToStaticMarkup(
      createElement(TimelineV2, {
        store: {} as never,
        room,
        messages,
        deliveries: [],
        peers,
        sessions: [],
        actions,
        approvals: [
          {
            id: "apr-1",
            room_id: room.id,
            peer_id: "chatgpt",
            source: "codex_rpc",
            kind: "command",
            title: "Run tests",
            detail: "pnpm test",
            status: "pending",
            created_at: 1_700_000_020,
          },
        ],
        onResolveApproval: vi.fn(),
      }),
    );

    expect(html).toContain('data-slot="ai-conversation"');
    expect(html).toContain('data-slot="ai-conversation-content"');
    expect(html).toContain("max-w-[800px]");
    expect(html).toContain("remote");
    expect(html).toContain("Hop 2");
    expect(html).toContain("Initial analysis");
    expect(html).toContain("[overflow-wrap:anywhere]");
    expect(html).toContain('data-slot="ai-message"');
    expect(html).toContain('data-slot="ai-message-response"');
    expect(html).toContain('data-slot="ai-confirmation"');
    expect(html).toContain("data-room-approvals=");
    expect(html).toContain("Run tests");
    const scrollContentStart = html.indexOf('data-slot="ai-conversation-content"');
    expect(scrollContentStart).toBeGreaterThan(-1);
    expect(html.slice(scrollContentStart)).not.toContain("backdrop-blur");
  });

  it("does not flash the overlay notice strip during silent background refresh", () => {
    const messages: ChatMessage[] = [
      {
        id: "m1",
        room_id: room.id,
        from_peer: "chatgpt",
        content: "Existing message",
        hop_count: 0,
        attachments: [],
        created_at: 1_700_000_000,
      },
    ];
    const html = renderToStaticMarkup(
      createElement(TimelineV2, {
        store: {} as never,
        room,
        messages,
        messageRead: {
          status: "ready",
          refreshing: true,
          error: null,
          retry: vi.fn(),
        },
        deliveries: [],
        peers,
        sessions: [],
        actions,
      }),
    );
    expect(html).toContain("Existing message");
    expect(html).not.toContain("Refreshing…");
  });
});

describe("tokenUsage helpers", () => {
  it("formats compact token counts across ranges", () => {
    expect(formatCompactTokens(0)).toBe("0");
    expect(formatCompactTokens(-5)).toBe("0");
    expect(formatCompactTokens(Number.NaN)).toBe("0");
    expect(formatCompactTokens(42)).toBe("42");
    expect(formatCompactTokens(999)).toBe("999");
    expect(formatCompactTokens(1000)).toBe("1.0K");
    expect(formatCompactTokens(1200)).toBe("1.2K");
    expect(formatCompactTokens(12_540)).toBe("12.5K");
    expect(formatCompactTokens(999_999)).toBe("1.0M");
    expect(formatCompactTokens(1_000_000)).toBe("1.0M");
    expect(formatCompactTokens(9_900_000)).toBe("9.9M");
  });

  it("estimates tokens at ceil(length / 4) and prioritizes real token_usage", () => {
    expect(estimateMessageTokens("abcd")).toEqual({
      output_tokens: 1,
      total_tokens: 1,
      estimated: true,
    });
    expect(estimateMessageTokens("abcde").total_tokens).toBe(2);

    const real = resolveMessageUsage({
      content: "short",
      token_usage: {
        input_tokens: 1000,
        output_tokens: 250,
        cache_read_tokens: 500,
        total_tokens: 1750,
      },
    });
    expect(real).toEqual({
      input_tokens: 1000,
      output_tokens: 250,
      cache_read_tokens: 500,
      total_tokens: 1750,
      estimated: false,
    });

    const realWithoutTotal = resolveMessageUsage({
      content: "short",
      token_usage: {
        input_tokens: 400,
        output_tokens: 100,
      },
    });
    expect(realWithoutTotal?.total_tokens).toBe(500);
    expect(realWithoutTotal?.estimated).toBe(false);

    const estimated = resolveMessageUsage({
      content: "Hello world from assistant",
      token_usage: { total_tokens: 0, input_tokens: 0, output_tokens: 0 },
    });
    expect(estimated?.estimated).toBe(true);
    expect(estimated?.total_tokens).toBe(
      Math.ceil("Hello world from assistant".length / 4),
    );

    expect(resolveMessageUsage({ content: "   " })).toBeNull();
    expect(resolveMessageUsage(undefined, "stream text")?.estimated).toBe(true);
  });

  it("formats bilingual usage tooltips with breakdown and estimated hint", () => {
    const realZh = formatUsageTooltip(
      {
        input_tokens: 1200,
        output_tokens: 300,
        cache_read_tokens: 800,
        cache_write_tokens: 100,
        total_tokens: 2400,
      },
      true,
    );
    expect(realZh).toContain("输入：1,200 tok");
    expect(realZh).toContain("输出：300 tok");
    expect(realZh).toContain("缓存读取：800 tok");
    expect(realZh).toContain("缓存写入：100 tok");
    expect(realZh).toContain("总计：2,400 tok");

    const estZh = formatUsageTooltip({ output_tokens: 40, total_tokens: 40, estimated: true }, true);
    expect(estZh).toContain("估算值");
    expect(estZh).toContain("~40 tok");

    const estEn = formatUsageTooltip({ output_tokens: 40, total_tokens: 40, estimated: true }, false);
    expect(estEn).toContain("Estimated");
    expect(estEn).toContain("~40 tok");
  });
});

describe("MessageV2 bottom footer and token usage", () => {
  it("places AI actions, real token usage badge, and timestamp in a persistent bottom footer", () => {
    const msg = {
      id: "m-ai-real",
      room_id: room.id,
      from_peer: "chatgpt",
      from_session: "sess-1234567890",
      content: "Completed analysis of the module.",
      hop_count: 0,
      attachments: [],
      created_at: 1_700_000_000,
      token_usage: {
        input_tokens: 1000,
        output_tokens: 300,
        cache_read_tokens: 200,
        cache_write_tokens: 0,
        total_tokens: 1500,
      } satisfies MessageTokenUsage,
    } as ChatMessage;

    const html = renderToStaticMarkup(
      createElement(MessageV2, {
        item: { kind: "message", key: msg.id, message: msg },
        peers,
        sessions: [],
        actions,
        onReply: vi.fn(),
      }),
    );

    const headerEnd = html.indexOf("</header>");
    const bodyIndex = html.indexOf("Completed analysis of the module.");
    const footerIndex = html.indexOf("<footer");
    const copyIndex = html.indexOf('aria-label="Copy"');
    const openIndex = html.indexOf('aria-label="Open in app"');
    const replyIndex = html.indexOf('aria-label="Reply @chatgpt"');
    const usageIndex = html.indexOf("data-token-usage");
    const timeIndex = html.indexOf("10:24", footerIndex);

    expect(headerEnd).toBeGreaterThan(-1);
    expect(bodyIndex).toBeGreaterThan(headerEnd);
    expect(footerIndex).toBeGreaterThan(bodyIndex);
    expect(copyIndex).toBeGreaterThan(footerIndex);
    expect(openIndex).toBeGreaterThan(footerIndex);
    expect(replyIndex).toBeGreaterThan(footerIndex);
    expect(usageIndex).toBeGreaterThan(footerIndex);
    expect(timeIndex).toBeGreaterThan(footerIndex);
    expect(html.slice(0, headerEnd)).not.toContain('aria-label="Copy"');
    expect(html.slice(0, headerEnd)).not.toContain('aria-label="Open in app"');
    expect(html.slice(0, headerEnd)).not.toContain('aria-label="Reply @chatgpt"');
    expect(html.slice(footerIndex)).not.toContain("opacity-0");
    expect(html).toContain('data-ai-card="true"');
    expect(html).toContain("bg-card/95");
    expect(html).toContain("border-border/70");
    expect(html).toContain("px-4");
    expect(html).not.toContain("pl-8");
    expect(html).not.toContain("backdrop-blur");
    expect(html).toContain('data-estimated="false"');
    expect(html).toContain("Usage 1.5K tok");
    expect(html).toContain("Input: 1,000 tok");
    expect(html).toContain("Cache read: 200 tok");
    expect(html).toContain("Total: 1,500 tok");
  });

  it("shows estimated token usage fallback for AI replies without reported usage", () => {
    const content = "a".repeat(80);
    const msg: ChatMessage = {
      id: "m-ai-est",
      room_id: room.id,
      from_peer: "chatgpt",
      content,
      hop_count: 0,
      attachments: [],
      created_at: 1_700_000_000,
    };

    const html = renderToStaticMarkup(
      createElement(MessageV2, {
        item: { kind: "message", key: msg.id, message: msg },
        peers,
        sessions: [],
        actions,
      }),
    );

    expect(html).toContain('data-estimated="true"');
    expect(html).toContain("~20 tok");
    expect(html).toContain("Estimated");
  });

  it("applies streaming glow border and sanitizes unsafe links via Streamdown", () => {
    const html = renderToStaticMarkup(
      createElement(MessageV2, {
        item: {
          kind: "stream",
          key: "stream-1",
          stream: {
            key: "stream-1",
            room_id: room.id,
            peer_id: "chatgpt",
            session_id: "sess-live",
            text: "See [safe](https://example.com) and [bad](javascript:alert(1))",
            updated_at: 1_700_000_005,
            steps: [],
          },
          steps: [],
        },
        peers,
        sessions: [],
        actions,
      }),
    );

    expect(html).toContain('data-streaming="true"');
    expect(html).toContain("border-primary/35");
    expect(html).toMatch(/href="https:\/\/example\.com\/?"/);
    expect(html).not.toContain('href="javascript:');
  });

  it("keeps human actions in a subtle row below the bubble without a token usage badge", () => {
    const msg: ChatMessage = {
      id: "m-human-footer",
      room_id: room.id,
      from_peer: "human",
      content: "Check this diff please",
      hop_count: 0,
      attachments: [],
      created_at: 1_700_000_000,
    };

    const html = renderToStaticMarkup(
      createElement(MessageV2, {
        item: { kind: "message", key: msg.id, message: msg },
        peers,
        sessions: [],
        actions,
        onReply: vi.fn(),
      }),
    );

    expect(html).toContain('data-message-actions="human"');
    expect(html).not.toContain("data-ai-card");
    expect(html).not.toContain("data-message-footer");
    expect(html).not.toContain("data-token-usage");
    expect(html.indexOf('data-message-actions="human"')).toBeGreaterThan(
      html.indexOf("Check this diff please"),
    );
  });
});
