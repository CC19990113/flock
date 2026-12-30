import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/Tooltip";
import {
  RoomOverviewCard,
  formatCompactTokenCount,
  normalizeParticipantSave,
  resolvePeerModelSelectState,
  type OverviewRoom,
  type OverviewRoomUsage,
} from "@/features/rooms/overview";
import { RoomsWorkspace } from "@/features/rooms/RoomsWorkspace";
import type { PeerModelsResponse, PeerStatusSummary } from "@/types";

const peerAlice: PeerStatusSummary = {
  id: "alice",
  display_name: "Alice",
  harness_kind: "claude",
  endpoint: { kind: "local" },
  permissions: { dispatch_preference: "cli_only" },
  online: true,
  active_sessions: 1,
  queued_deliveries: 0,
};

const peerBob: PeerStatusSummary = {
  id: "bob",
  display_name: "Bob",
  harness_kind: "dsh_desktop",
  endpoint: { kind: "local" },
  permissions: { dispatch_preference: "cli_only" },
  online: true,
  active_sessions: 0,
  queued_deliveries: 0,
};

const peerCloud: PeerStatusSummary = {
  id: "cloud-bot",
  display_name: "Cloud Bot",
  harness_kind: "cloud",
  endpoint: { kind: "cloud_pull" },
  permissions: { dispatch_preference: "cli_only" },
  online: true,
  active_sessions: 0,
  queued_deliveries: 0,
};

const baseRoom: OverviewRoom = {
  id: "room-overview-1",
  title: "Overview Room",
  created_at: 1000,
  updated_at: 2000,
  members: ["alice", "bob"],
  default_cwd: "/workspace/demo",
  cloud_opt_in_peers: ["cloud-bot", "orphan-cloud"],
  peer_models: {
    alice: "sonnet[1m]",
  },
};

const sampleUsage: OverviewRoomUsage = {
  total_tokens: 12_450,
  input_tokens: 8_200,
  output_tokens: 2_150,
  cache_read_tokens: 1_800,
  cache_write_tokens: 300,
  message_count: 6,
  estimated_count: 1,
};

const sampleModels: Record<string, PeerModelsResponse | undefined> = {
  alice: {
    peer_id: "alice",
    harness_kind: "claude",
    supports_model_override: true,
    models: [
      { id: "sonnet[1m]", label: "Sonnet 1M" },
      { id: "opus", label: "Opus" },
    ],
  },
  bob: {
    peer_id: "bob",
    harness_kind: "dsh_desktop",
    supports_model_override: false,
    models: [],
  },
};

function renderCard(
  props: Partial<React.ComponentProps<typeof RoomOverviewCard>> = {},
) {
  return renderToStaticMarkup(
    <TooltipProvider>
      <RoomOverviewCard
        room={baseRoom}
        peers={[peerAlice, peerBob, peerCloud]}
        peerModelsById={sampleModels}
        locale="zh-CN"
        onUpdateRoom={vi.fn(async () => {})}
        onDeleteRoom={vi.fn(async () => {})}
        onClose={vi.fn()}
        {...props}
      />
    </TooltipProvider>,
  );
}

describe("RoomOverview helpers", () => {
  it("formats compact token counts cleanly", () => {
    expect(formatCompactTokenCount(0)).toBe("0");
    expect(formatCompactTokenCount(-5)).toBe("0");
    expect(formatCompactTokenCount(Number.NaN)).toBe("0");
    expect(formatCompactTokenCount(842)).toBe("842");
    expect(formatCompactTokenCount(1_000)).toBe("1.0K");
    expect(formatCompactTokenCount(12_450)).toBe("12.4K");
    expect(formatCompactTokenCount(12_460)).toBe("12.5K");
    expect(formatCompactTokenCount(1_250_000)).toBe("1.3M");
  });

  it("resolves peer model selector state strictly from real discovered models", () => {
    expect(resolvePeerModelSelectState(sampleModels.alice, false)).toEqual({
      status: "ready",
      models: sampleModels.alice!.models,
      disabled: false,
    });
    expect(resolvePeerModelSelectState(sampleModels.bob, false)).toEqual({
      status: "unsupported",
      models: [],
      disabled: true,
    });
    expect(resolvePeerModelSelectState(undefined, true)).toEqual({
      status: "loading",
      models: [],
      disabled: true,
    });
    expect(resolvePeerModelSelectState(undefined, false)).toEqual({
      status: "none",
      models: [],
      disabled: true,
    });
    expect(
      resolvePeerModelSelectState(
        {
          peer_id: "alice",
          harness_kind: "claude",
          supports_model_override: true,
          models: [{ id: "   " }],
        },
        false,
      ),
    ).toEqual({
      status: "none",
      models: [],
      disabled: true,
    });
  });

  it("normalizes participant save payload keeping only selected non-empty model overrides", () => {
    const result = normalizeParticipantSave(
      [" alice ", "alice", "human", "bob", ""],
      {
        alice: " sonnet[1m] ",
        bob: "   ",
        charlie: "opus",
      },
    );
    expect(result).toEqual({
      nextMembers: ["alice", "bob"],
      nextPeerModels: { alice: "sonnet[1m]" },
    });
  });
});

describe("RoomOverviewCard", () => {
  it("renders token usage card with breakdown when total_tokens > 0", () => {
    const html = renderCard({ roomUsage: sampleUsage });
    expect(html).toContain("data-room-usage-card");
    expect(html).toContain("Token 统计");
    expect(html).toContain("总用量");
    expect(html).toContain("12.4K");
    expect(html).toContain("8.2K");
    expect(html).toContain("2.1K");
    expect(html).toContain("1.8K");
    expect(html).toContain("300");
    expect(html).toContain("含 1 条估算");
  });

  it("renders empty token usage state when roomUsage is missing or zero", () => {
    const missingHtml = renderCard({ roomUsage: null });
    expect(missingHtml).toContain("暂无用量");

    const zeroHtml = renderCard({
      roomUsage: {
        total_tokens: 0,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
      },
    });
    expect(zeroHtml).toContain("暂无用量");

    const enHtml = renderCard({ locale: "en", roomUsage: null });
    expect(enHtml).toContain("No usage yet");
  });

  it("removes inline Select dropdown, keeps single Add button, and shows participant model badges", () => {
    const html = renderCard();
    expect(html).toContain("data-participants-add-btn");
    expect(html).toContain("添加");
    expect(html).not.toContain('data-slot="select-trigger"');
    expect(html).not.toContain("选择 Agent…");

    expect(html).toContain('data-member-model-badge="alice"');
    expect(html).toContain("sonnet[1m]");
    expect(html).toContain('data-member-model-badge="bob"');
    expect(html).toContain("默认模型");
  });

  it("preserves exact cloud opt-in DOM IDs (including orphan peers) and keeps workspace strictly read-only", () => {
    const html = renderCard();
    expect(html).toContain('id="room-cloud-optin-room-overview-1-cloud-bot"');
    expect(html).toContain('id="room-cloud-optin-room-overview-1-orphan-cloud"');

    const workspaceMatch = html.match(
      /<section[^>]*aria-label="工作区（只读）"[\s\S]*?<\/section>/,
    );
    expect(workspaceMatch).not.toBeNull();
    expect(workspaceMatch![0]).toContain("/workspace/demo");
    expect(workspaceMatch![0]).not.toMatch(/<(input|select|textarea)\b/i);
  });

  it("accepts optional usage and model props on RoomsWorkspace cleanly", () => {
    const html = renderToStaticMarkup(
      <RoomsWorkspace
        rooms={[baseRoom]}
        selectedRoomId={baseRoom.id}
        peers={[peerAlice, peerBob]}
        peerModelsById={sampleModels}
        modelsLoading={false}
        roomUsage={sampleUsage}
        onSelectRoom={vi.fn()}
        onUpdateRoom={vi.fn(async () => {})}
        onDeleteRoom={vi.fn(async () => {})}
      />,
    );
    expect(html).toContain("data-rooms-workspace");
  });

  it("removes archive and delete buttons from the overview card footer while keeping schedule action", () => {
    const withScheduleHtml = renderCard({ onScheduleFromRoom: vi.fn() });
    expect(withScheduleHtml).toContain("创建定时任务");
    expect(withScheduleHtml).not.toContain("归档");
    expect(withScheduleHtml).not.toContain(">删除<");
    expect(withScheduleHtml).not.toContain('aria-label="删除"');

    const withoutScheduleHtml = renderCard({ onScheduleFromRoom: undefined });
    expect(withoutScheduleHtml).not.toContain("<footer");
  });

  it("drops heavy backdrop-blur utilities in favor of solid elevated HeroUI surfaces", () => {
    const cardHtml = renderCard();
    expect(cardHtml).not.toContain("backdrop-blur");
    expect(cardHtml).toContain("bg-popover");

    const workspaceHtml = renderToStaticMarkup(
      <RoomsWorkspace
        rooms={[baseRoom]}
        selectedRoomId={baseRoom.id}
        peers={[peerAlice, peerBob]}
        onSelectRoom={vi.fn()}
        onUpdateRoom={vi.fn(async () => {})}
        onDeleteRoom={vi.fn(async () => {})}
      />,
    );
    expect(workspaceHtml).not.toContain("backdrop-blur");
  });
});
