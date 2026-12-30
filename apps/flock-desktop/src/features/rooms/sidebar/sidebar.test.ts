import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type {
  ApprovalBlockedPayload,
  DeliveryRecord,
  PeerStatusSummary,
  Room,
  SessionRef,
} from "../../../types";
import { getSidebarMessages } from "./messages";
import {
  GENERAL_WORKSPACE_KEY,
  deriveRoomStatusIndex,
  extractWorkspaceLabel,
  formatCompactTime,
  getRoomAgentSummary,
  groupRoomsByWorkspace,
  normalizeWorkspacePath,
} from "./model";
import { RoomRow } from "./RoomRow";
import { RoomsSidebar } from "./RoomsSidebar";

function makeRoom(overrides: Partial<Room> & { id: string }): Room {
  return {
    title: overrides.id,
    created_at: 1_000,
    updated_at: 1_000,
    ...overrides,
  };
}

function makeDelivery(
  overrides: Partial<DeliveryRecord> & { room_id: string; status: DeliveryRecord["status"] },
): DeliveryRecord {
  return {
    id: `del-${Math.random().toString(36).slice(2, 8)}`,
    message_id: "msg-1",
    from_peer: "human",
    target_peer: "codex",
    session_strategy: { kind: "auto" },
    attempts: 1,
    created_at: 1_000,
    updated_at: 1_000,
    ...overrides,
  };
}

describe("sidebar/model", () => {
  it("normalizes workspace paths and extracts last directory name", () => {
    expect(normalizeWorkspacePath(undefined)).toBe(GENERAL_WORKSPACE_KEY);
    expect(normalizeWorkspacePath("   ")).toBe(GENERAL_WORKSPACE_KEY);
    expect(normalizeWorkspacePath("/Users/dev/flock/")).toBe("/Users/dev/flock");
    expect(normalizeWorkspacePath("C:\\repos\\flock\\\\")).toBe("C:\\repos\\flock");
    expect(normalizeWorkspacePath("/")).toBe("/");

    expect(extractWorkspaceLabel("", "General")).toBe("General");
    expect(extractWorkspaceLabel("/Users/dev/flock", "General")).toBe("flock");
    expect(extractWorkspaceLabel("C:\\repos\\desktop-ui", "General")).toBe("desktop-ui");
    expect(extractWorkspaceLabel("/", "General")).toBe("/");
  });

  it("derives 4-color room status with strict priority: approval > error > running > idle", () => {
    const rooms = [
      makeRoom({ id: "r-approval" }),
      makeRoom({ id: "r-alert" }),
      makeRoom({ id: "r-session-approval", peer_sessions: { codex: "s-wait" } }),
      makeRoom({ id: "r-error" }),
      makeRoom({ id: "r-running-stream" }),
      makeRoom({ id: "r-running-delivery" }),
      makeRoom({ id: "r-running-session", peer_sessions: { pi: "s-busy" } }),
      makeRoom({ id: "r-idle" }),
    ];

    const index = deriveRoomStatusIndex({
      rooms,
      pendingApprovals: [
        { id: "ap-1", room_id: "r-approval", status: "pending" },
        { id: "ap-2", room_id: "r-idle", status: "approved" },
      ],
      approvalAlerts: [
        {
          peer_id: "codex",
          session_id: "s-1",
          room_id: "r-alert",
          reason: "exec approval",
        } as ApprovalBlockedPayload,
      ],
      deliveries: [
        // Approval must win over failed & running
        makeDelivery({ room_id: "r-approval", status: "failed" }),
        makeDelivery({ room_id: "r-approval", status: "dispatched" }),
        // Error must win over running
        makeDelivery({ room_id: "r-error", status: "failed" }),
        makeDelivery({ room_id: "r-error", status: "queued" }),
        // Active delivery triggers running
        makeDelivery({ room_id: "r-running-delivery", status: "waiting_idle" }),
        // Completed delivery stays idle
        makeDelivery({ room_id: "r-idle", status: "delivered" }),
      ],
      sessions: [
        { peer_id: "codex", session_id: "s-wait", run_state: "waiting_approval", updated_at: 1 } as SessionRef,
        { peer_id: "pi", session_id: "s-busy", run_state: "busy", updated_at: 1 } as SessionRef,
      ],
      activeStreamRoomIds: new Set(["r-running-stream"]),
    });

    expect(index.get("r-approval")?.tone).toBe("approval");
    expect(index.get("r-alert")?.tone).toBe("approval");
    expect(index.get("r-session-approval")?.tone).toBe("approval");
    expect(index.get("r-error")?.tone).toBe("error");
    expect(index.get("r-running-stream")?.tone).toBe("running");
    expect(index.get("r-running-delivery")?.tone).toBe("running");
    expect(index.get("r-running-session")?.tone).toBe("running");
    expect(index.get("r-idle")?.tone).toBe("idle");
  });

  it("summarizes room agents with max 3 visible avatars and +N overflow", () => {
    const peerLookup = new Map<string, PeerStatusSummary>([
      ["codex", { id: "codex", display_name: "Codex" } as PeerStatusSummary],
      ["claude", { id: "claude", display_name: "Claude" } as PeerStatusSummary],
    ]);

    const summary = getRoomAgentSummary(
      makeRoom({
        id: "r1",
        members: ["human", "codex", "claude", "pi", "dsh", "codex", "flock-goal"],
      }),
      peerLookup,
      3,
    );
    expect(summary.allIds).toEqual(["codex", "claude", "pi", "dsh"]);
    expect(summary.visibleIds).toEqual(["codex", "claude", "pi"]);
    expect(summary.overflowCount).toBe(1);
    expect(summary.shortLabel).toBe("Codex, Claude +2");

    const fallback = getRoomAgentSummary(
      makeRoom({
        id: "r2",
        peer_sessions: { dsh: "s1", system: "sys", kimi: "s2" },
      }),
      peerLookup,
      3,
    );
    expect(fallback.allIds).toEqual(["dsh", "kimi"]);
    expect(fallback.overflowCount).toBe(0);
  });

  it("groups active rooms by workspace, isolates pinned & archived, and filters cleanly", () => {
    const rooms = [
      makeRoom({ id: "r-gen", title: "Quick note", updated_at: 5_000 }),
      makeRoom({ id: "r-a1", title: "Fix auth", default_cwd: "/work/alpha/", updated_at: 2_000 }),
      makeRoom({ id: "r-a2", title: "Ship UI", default_cwd: "/work/alpha", updated_at: 4_000 }),
      makeRoom({ id: "r-b1", title: "Refactor", default_cwd: "/work/beta", updated_at: 3_000, members: ["pi"] }),
      makeRoom({ id: "r-pin", title: "Pinned chat", default_cwd: "/work/beta", updated_at: 1_000 }),
      makeRoom({ id: "r-arch", title: "Old chat", default_cwd: "/work/alpha", updated_at: 9_000, archived: true }),
    ];

    const grouped = groupRoomsByWorkspace({
      rooms,
      pinnedRoomIds: new Set(["r-pin"]),
      query: "",
      generalLabel: "General",
    });

    expect(grouped.pinnedRooms.map((r) => r.id)).toEqual(["r-pin"]);
    expect(grouped.archivedRooms.map((r) => r.id)).toEqual(["r-arch"]);
    // Bound workspaces sorted by latestUpdatedAt desc, General placed last.
    expect(grouped.workspaceGroups.map((g) => g.label)).toEqual(["alpha", "beta", "General"]);
    expect(grouped.workspaceGroups[0].rooms.map((r) => r.id)).toEqual(["r-a2", "r-a1"]);

    const filtered = groupRoomsByWorkspace({
      rooms,
      pinnedRoomIds: new Set(["r-pin"]),
      query: "beta",
      generalLabel: "General",
    });
    expect(filtered.pinnedRooms.map((r) => r.id)).toEqual(["r-pin"]);
    expect(filtered.workspaceGroups.map((g) => g.label)).toEqual(["beta"]);
    expect(filtered.totalMatchedCount).toBe(2);
  });

  it("handles 250 rooms smoothly without losing entries", () => {
    const rooms: Room[] = Array.from({ length: 250 }, (_, i) =>
      makeRoom({
        id: `room-${i}`,
        title: `Conversation #${i}`,
        default_cwd: i % 10 === 0 ? undefined : `/repos/project-${i % 8}`,
        updated_at: 1_000_000 + i,
        archived: i % 25 === 0,
      }),
    );
    const grouped = groupRoomsByWorkspace({
      rooms,
      pinnedRoomIds: new Set(["room-1", "room-2"]),
      query: "",
      generalLabel: "General",
    });
    expect(grouped.totalMatchedCount).toBe(250);
    expect(grouped.pinnedRooms).toHaveLength(2);
    expect(grouped.archivedRooms).toHaveLength(10);
  });

  it("merges Windows workspace paths differing only by slash style or drive letter casing", () => {
    const rooms: Room[] = [
      makeRoom({ id: "r-win-1", default_cwd: "C:\\Users\\cc\\Desktop\\flock", updated_at: 2_000 }),
      makeRoom({ id: "r-win-2", default_cwd: "C:/Users/cc/Desktop/flock/", updated_at: 3_000 }),
      makeRoom({ id: "r-win-3", default_cwd: "c:\\users\\cc\\desktop\\flock", updated_at: 1_000 }),
      makeRoom({ id: "r-win-root-1", default_cwd: "C:\\", updated_at: 500 }),
      makeRoom({ id: "r-win-root-2", default_cwd: "c:/", updated_at: 600 }),
    ];
    const grouped = groupRoomsByWorkspace({
      rooms,
      pinnedRoomIds: new Set(),
      query: "",
      generalLabel: "General",
    });
    expect(grouped.workspaceGroups).toHaveLength(2);
    const flockGroup = grouped.workspaceGroups.find((g) => g.label === "flock");
    expect(flockGroup?.rooms.map((r) => r.id)).toEqual(["r-win-2", "r-win-1", "r-win-3"]);
    expect(flockGroup?.cwd).toBe("C:\\Users\\cc\\Desktop\\flock");
    const rootGroup = grouped.workspaceGroups.find((g) => g.key === "c:/");
    expect(rootGroup?.rooms.map((r) => r.id)).toEqual(["r-win-root-2", "r-win-root-1"]);
  });

  it("formats concrete HH:MM clock times for recent rooms and dates for older ones", () => {
    const now = new Date(2026, 11, 30, 9, 49).getTime();
    const sameDay = new Date(2026, 11, 30, 9, 5).getTime();
    const yesterdayWithin24h = new Date(2026, 11, 29, 16, 54).getTime();
    const olderSameYear = new Date(2026, 11, 27, 14, 20).getTime();
    const previousYear = new Date(2025, 10, 5, 8, 10).getTime();

    expect(formatCompactTime(sameDay, "zh-CN", now)).toBe("09:05");
    expect(formatCompactTime(yesterdayWithin24h, "zh-CN", now)).toBe("16:54");
    expect(formatCompactTime(yesterdayWithin24h, "en", now)).toBe("16:54");
    expect(formatCompactTime(olderSameYear, "zh-CN", now)).toBe("12/27");
    expect(formatCompactTime(previousYear, "zh-CN", now)).toBe("25/11/05");
  });
});

describe("sidebar components (SSR)", () => {
  it("centers the top New Conversation button icon and label in RoomsSidebar without TooltipProvider", () => {
    const html = renderToStaticMarkup(
      createElement(RoomsSidebar, {
        rooms: [],
        selectedRoomId: "",
        peers: [],
        locale: "zh-CN",
        onSelectRoom: () => undefined,
        onCreateRoom: () => undefined,
        onOpenSettings: () => undefined,
      }),
    );
    const newRoomBtnMatch = html.match(/<button[^>]*>[\s\S]*?新建对话[\s\S]*?<\/button>/);
    expect(newRoomBtnMatch).not.toBeNull();
    expect(newRoomBtnMatch![0]).toContain("justify-center");
    expect(newRoomBtnMatch![0]).not.toContain("justify-start");
    expect(html).toContain('data-slot="search-field"');
    expect(html).toContain('data-open-settings=""');
    expect(html).toContain('data-sidebar-scroll=""');
  });

  it("virtualizes 250 rooms to a bounded window with HeroUI chips and zero tooltips or content-visibility", () => {
    const rooms: Room[] = Array.from({ length: 250 }, (_, i) =>
      makeRoom({
        id: `room-${i}`,
        title: `Conversation #${i}`,
        default_cwd: i % 10 === 0 ? undefined : `/repos/project-${i % 8}`,
        updated_at: 1_000_000 + i,
        archived: i % 25 === 0,
      }),
    );
    const html = renderToStaticMarkup(
      createElement(RoomsSidebar, {
        rooms,
        selectedRoomId: "room-1",
        peers: [],
        locale: "zh-CN",
        onSelectRoom: () => undefined,
        onCreateRoom: () => undefined,
        onCreateRoomInWorkspace: () => undefined,
        onArchiveRoom: () => undefined,
        onDeleteRoom: () => undefined,
        onOpenSettings: () => undefined,
      }),
    );
    const mountedRows = (html.match(/data-room-row=""/g) ?? []).length;
    expect(mountedRows).toBeGreaterThan(0);
    expect(mountedRows).toBeLessThanOrEqual(30);
    expect(html).toContain("data-workspace-group=");
    expect(html).toContain('data-slot="chip"');
    expect(html).not.toContain("content-visibility");
    expect(html).not.toContain("backdrop-blur");
    expect(html).not.toContain("data-radix-popper");
    expect(html).not.toContain('data-slot="tooltip');
  });

  it("renders only stacked agent avatars (max 5 + +N) in RoomRow row 2 with accessible full list", () => {
    const peers: PeerStatusSummary[] = [
      { id: "chatgpt", display_name: "ChatGPT" } as PeerStatusSummary,
      { id: "claude", display_name: "Claude" } as PeerStatusSummary,
      { id: "gemini", display_name: "Gemini" } as PeerStatusSummary,
      { id: "kimi", display_name: "Kimi" } as PeerStatusSummary,
      { id: "grok", display_name: "Grok" } as PeerStatusSummary,
      { id: "qoder", display_name: "Qoder" } as PeerStatusSummary,
    ];
    const peerLookup = new Map(peers.map((p) => [p.id, p]));
    const labels = getSidebarMessages("zh-CN");

    const sixAgentRoom = makeRoom({
      id: "r-6",
      title: "Architecture",
      members: ["human", "chatgpt", "claude", "gemini", "kimi", "grok", "qoder"],
    });
    const html6 = renderToStaticMarkup(
      createElement(RoomRow, {
        room: sixAgentRoom,
        active: false,
        pinned: false,
        statusTone: "idle",
        locale: "zh-CN",
        labels,
        peerLookup,
        onSelect: () => undefined,
        onTogglePin: () => undefined,
      }),
    );

    const expectedFull = "ChatGPT, Claude, Gemini, Kimi, Grok, Qoder";
    expect(html6).toContain("data-avatar-stack=\"\"");
    expect(html6).toContain(`title="${expectedFull}"`);
    expect(html6).toContain(`aria-label="${expectedFull}"`);
    expect(html6).toContain("+1");
    expect(html6).not.toContain("ChatGPT, Claude +4");
    expect(html6).not.toContain("ChatGPT, Claude +3");
    // Ensure no shortLabel text node appears outside attributes
    const stackEnd = html6.indexOf("+1</span></span>");
    expect(stackEnd).toBeGreaterThan(-1);
    const afterStack = html6.slice(stackEnd, html6.indexOf("</button>", stackEnd));
    expect(afterStack).not.toContain("ChatGPT");
    expect(afterStack).not.toContain("Claude");

    const fiveAgentRoom = makeRoom({
      id: "r-5",
      title: "Sprint",
      members: ["chatgpt", "claude", "gemini", "kimi", "grok"],
    });
    const html5 = renderToStaticMarkup(
      createElement(RoomRow, {
        room: fiveAgentRoom,
        active: false,
        pinned: false,
        statusTone: "idle",
        locale: "zh-CN",
        labels,
        peerLookup,
        onSelect: () => undefined,
        onTogglePin: () => undefined,
      }),
    );
    expect(html5).toContain('aria-label="ChatGPT, Claude, Gemini, Kimi, Grok"');
    expect(html5).not.toContain("+1");
    expect(html5).not.toContain("ChatGPT, Claude +3");
  });

  it("renders hover pin, archive, and delete actions with native titles while truncating long room titles", () => {
    const labels = getSidebarMessages("zh-CN");
    const longRoom = makeRoom({
      id: "r-long",
      title: "Fix Rooms UI drawer overlap and overflow across desktop viewports",
      members: ["chatgpt"],
    });
    const html = renderToStaticMarkup(
      createElement(RoomRow, {
        room: longRoom,
        active: false,
        pinned: false,
        statusTone: "idle",
        locale: "zh-CN",
        labels,
        peerLookup: new Map(),
        onSelect: () => undefined,
        onTogglePin: () => undefined,
        onToggleArchive: () => undefined,
        onRequestDelete: () => undefined,
      }),
    );
    expect(html).toContain("truncate");
    expect(html).toContain('data-room-action="pin"');
    expect(html).toContain('data-room-action="archive"');
    expect(html).toContain('data-room-action="delete"');
    expect(html).toContain(`title="${labels.pinRoom}"`);
    expect(html).toContain(`title="${labels.archiveRoom}"`);
    expect(html).toContain(`title="${labels.deleteRoom}"`);
    expect(html).toContain("group-hover:opacity-100");
    expect(html).not.toContain("content-visibility");
    expect(html).not.toContain("backdrop-blur");
    expect(html).not.toContain("group-hover:pr-[74px]");
  });
});
