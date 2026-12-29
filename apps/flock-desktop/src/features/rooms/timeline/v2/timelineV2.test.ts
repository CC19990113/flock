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

    expect(html).toContain("max-w-[800px]");
    expect(html).toContain("remote");
    expect(html).toContain("Hop 2");
    expect(html).toContain("Initial analysis");
    expect(html).toContain("[overflow-wrap:anywhere]");
    expect(html).toContain("data-room-approvals=");
    expect(html).toContain("Run tests");
  });
});
