import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import {
  MEMORY_MESSAGE_MAX_BYTES,
  SendMemoryDialog,
  buildSessionStrategy,
  getTextMetrics,
} from "../../../../src/components/memory/SendMemoryDialog";
import type { PeerStatusSummary, Room } from "../../../../src/types";

vi.mock("../../../../src/components/ui/Dialog", async () => {
  const ReactModule = await import("react");
  return {
    ModalDialog: ({ children, footer, title }: { children: React.ReactNode; footer?: React.ReactNode; title?: React.ReactNode }) =>
      ReactModule.createElement("div", {}, title, children, footer),
  };
});

const room: Room = {
  id: "room-1",
  title: "A room",
  archived: false,
  created_at: 1,
  updated_at: 2,
};

function peer(id: string, online: boolean): PeerStatusSummary {
  return {
    id,
    display_name: id,
    harness_kind: "remote",
    capabilities: [],
    description: "",
    endpoint: { kind: "local" },
    permissions: {
      can_be_called: true,
      can_initiate: true,
      allow_new_session: true,
      allow_reuse_session: true,
      allowed_callers: null,
      max_autonomous_hops: 1,
      debounce_ms: 0,
    },
    online,
    active_sessions: 0,
    queued_deliveries: 0,
  };
}

const payload = {
  title: "Memory title",
  source: "codex",
  sessionId: "session-1",
  digestText: "A short digest",
  markdownText: "# Context",
  seqRange: "1-2",
};

describe("SendMemoryDialog helpers", () => {
  it("counts Unicode code points and UTF-8 bytes", () => {
    expect(getTextMetrics("中🙂")).toEqual({ chars: 2, bytes: 7 });
    expect(getTextMetrics("a".repeat(MEMORY_MESSAGE_MAX_BYTES)).bytes).toBe(MEMORY_MESSAGE_MAX_BYTES);
    expect(getTextMetrics("a".repeat(MEMORY_MESSAGE_MAX_BYTES + 1)).bytes).toBeGreaterThan(MEMORY_MESSAGE_MAX_BYTES);
  });

  it("constructs each explicit session strategy without empty optional fields", () => {
    expect(buildSessionStrategy("auto", "ignored", "ignored", "ignored")).toEqual({ kind: "auto" });
    expect(buildSessionStrategy("new", " /workspace ", " Follow up ", "ignored")).toEqual({
      kind: "new",
      cwd: "/workspace",
      title: "Follow up",
    });
    expect(buildSessionStrategy("new", "", "", "ignored")).toEqual({ kind: "new" });
    expect(buildSessionStrategy("existing", "", "", " session-42 ")).toEqual({
      kind: "existing",
      session_id: "session-42",
    });
  });

  it("renders bound labels, pressed toggles and the offline queue hint", () => {
    const html = renderToStaticMarkup(
      <PreferencesProvider>
        <SendMemoryDialog
          open
          payload={payload}
          rooms={[room]}
          peers={[peer("offline-peer", false)]}
          onClose={vi.fn()}
          onSent={vi.fn()}
        />
      </PreferencesProvider>
    );
    expect(html).toContain('aria-pressed="true"');
    expect(html).toContain("aria-pressed=\"false\"");
    const labels = [...html.matchAll(/<label[^>]+for="([^"]+)"/g)].map((match) => match[1]);
    expect(labels.length).toBeGreaterThan(0);
    for (const labelId of labels) expect(html).toContain(`id="${labelId}"`);
    expect(html).toContain("64 KiB");
  });
});
