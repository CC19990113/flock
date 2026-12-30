import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { PeerStatusSummary } from "@/types";
import { RoomApprovalCard } from "./RoomApprovalCard";
import { RoomApprovalList } from "./RoomApprovalList";
import type { RoomApproval } from "./types";

vi.mock("@/PreferencesContext", () => ({
  usePreferences: () => ({
    resolvedLocale: "zh-CN",
    t: {
      harnesses: {
        shortLabels: { chatgpt: "Codex", claude: "Claude", pi: "Pi" },
      },
    },
  }),
}));

vi.mock("@/api", () => ({
  formatTimestamp: () => "12:00",
}));

vi.mock("@/harnesses", () => ({
  resolvePeerHarnessKind: (id: string) => (id === "chatgpt" ? "chatgpt" : "remote"),
  getHarnessShortLabel: (_t: unknown, kind: string) =>
    kind === "chatgpt" ? "Codex" : kind,
  getHarnessMeta: () => ({ kind: "chatgpt", tone: "blue", defaultPeerId: "chatgpt" }),
}));

vi.mock("@/components/ui/PeerIdentity", () => ({
  PeerAvatar: ({ peerId }: { peerId: string }) =>
    createElement("span", { "data-avatar": peerId }),
}));

const peers: PeerStatusSummary[] = [
  {
    id: "chatgpt",
    display_name: "ChatGPT / Codex",
    endpoint: { kind: "local" },
  } as PeerStatusSummary,
];

const baseApproval: RoomApproval = {
  id: "apr-1",
  room_id: "room-a",
  peer_id: "chatgpt",
  session_id: "sess-abc123",
  source: "codex_rpc",
  kind: "command",
  title: "Run database migration",
  detail: "pnpm drizzle-kit migrate",
  payload_json: JSON.stringify({ cmd: "pnpm drizzle-kit migrate" }),
  status: "pending",
  created_at: 1_700_000_000,
};

describe("RoomApprovalCard", () => {
  it("renders pending approval with blue dot, badges, detail preview, and all 3 actions", () => {
    const html = renderToStaticMarkup(
      createElement(RoomApprovalCard, {
        approval: baseApproval,
        peers,
        onResolveApproval: vi.fn(),
        onOpenInApp: vi.fn(),
      }),
    );

    expect(html).toContain('data-approval-status="pending"');
    expect(html).toContain('data-approval-source="codex_rpc"');
    expect(html).toContain('data-slot="ai-confirmation"');
    expect(html).toContain("bg-blue-500");
    expect(html).toContain("@chatgpt");
    expect(html).toContain("Codex 实时审批");
    expect(html).toContain("命令");
    expect(html).toContain("Run database migration");
    expect(html).toContain("pnpm drizzle-kit migrate");
    expect(html).toContain("批准本次");
    expect(html).toContain("本会话放行");
    expect(html).toContain("拒绝");
    expect(html).toContain("打开原端");
  });

  it("supports mcp, goal, and adapter_blocked sources with file_change/permissions/elicitation/custom kinds", () => {
    const variants: Array<Pick<RoomApproval, "source" | "kind" | "title">> = [
      { source: "mcp", kind: "file_change", title: "Edit routes.rs" },
      { source: "goal", kind: "permissions", title: "Allow network access" },
      { source: "adapter_blocked", kind: "elicitation", title: "Confirm API endpoint" },
      { source: "mcp", kind: "custom", title: "Custom action" },
    ];
    for (const variant of variants) {
      const html = renderToStaticMarkup(
        createElement(RoomApprovalCard, {
          approval: { ...baseApproval, ...variant },
          peers,
          onResolveApproval: vi.fn(),
        }),
      );
      expect(html).toContain(variant.title);
      expect(html).toContain(`data-approval-source="${variant.source}"`);
    }
  });

  it("disables action buttons when offline/disabled", () => {
    const html = renderToStaticMarkup(
      createElement(RoomApprovalCard, {
        approval: baseApproval,
        peers,
        disabled: true,
        onResolveApproval: vi.fn(),
      }),
    );
    expect(html).toContain("离线或休眠时无法处理审批");
    expect(html).toMatch(/<button[^>]*disabled[^>]*>.*批准本次<\/button>/);
  });

  it("renders resolved approved/denied/expired cards without pending action buttons", () => {
    const approvedHtml = renderToStaticMarkup(
      createElement(RoomApprovalCard, {
        approval: {
          ...baseApproval,
          status: "approved",
          scope: "session",
          decision_note: "Looks safe for dev DB",
          resolved_at: 1_700_000_010,
        },
        peers,
        onResolveApproval: vi.fn(),
      }),
    );
    expect(approvedHtml).toContain("已批准");
    expect(approvedHtml).toContain("本会话放行");
    expect(approvedHtml).toContain("Looks safe for dev DB");
    expect(approvedHtml).not.toContain("批准本次");

    const deniedHtml = renderToStaticMarkup(
      createElement(RoomApprovalCard, {
        approval: { ...baseApproval, status: "denied", scope: "once" },
        peers,
      }),
    );
    expect(deniedHtml).toContain("已拒绝");

    const expiredHtml = renderToStaticMarkup(
      createElement(RoomApprovalCard, {
        approval: { ...baseApproval, status: "expired" },
        peers,
      }),
    );
    expect(expiredHtml).toContain("已过期");
  });
});

describe("RoomApprovalList", () => {
  it("filters approvals by room_id and sorts pending items first", () => {
    const approvals: RoomApproval[] = [
      { ...baseApproval, id: "other-room", room_id: "room-b", title: "Other room task" },
      { ...baseApproval, id: "resolved-1", status: "approved", title: "Already approved", created_at: 1 },
      { ...baseApproval, id: "pending-1", status: "pending", title: "Needs click", created_at: 2 },
    ];
    const html = renderToStaticMarkup(
      createElement(RoomApprovalList, {
        roomId: "room-a",
        approvals,
        peers,
        onResolveApproval: vi.fn(),
      }),
    );

    expect(html).not.toContain("Other room task");
    expect(html).toContain("1 项待批准");
    expect(html.indexOf("Needs click")).toBeLessThan(html.indexOf("Already approved"));
  });

  it("returns empty markup when the room has no approvals", () => {
    const html = renderToStaticMarkup(
      createElement(RoomApprovalList, {
        roomId: "room-empty",
        approvals: [baseApproval],
        peers,
      }),
    );
    expect(html).toBe("");
  });
});
