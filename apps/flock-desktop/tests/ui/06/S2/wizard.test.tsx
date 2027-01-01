import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { PreferencesProvider } from "../../../../src/PreferencesContext";
import { SessionGraphRingParticles } from "../../../../src/components/SessionGraphRingParticles";
import { assertMessageParity } from "../../../../src/runtime/locale";
import type { SessionGraphProgressPayload } from "../../../../src/types";
import { selectProgress, SyncWizard } from "../../../../src/features/sessiongraph/sync/view";
import { selectProgress as fromModel } from "../../../../src/features/sessiongraph/sync/model";
import { ProgressPanel } from "../../../../src/features/sessiongraph/sync/view/ProgressPanel";
import { syncMessages } from "../../../../src/features/sessiongraph/sync/view/messages";
import { appendFeed } from "../../../../src/features/sessiongraph/sync/view/useFeed";
import { selectedSourcesFor } from "../../../../src/features/sessiongraph/sync/view/useSyncWizard";
import { active, foreground } from "./cases";

const progress: SessionGraphProgressPayload = {
  ...active.progress,
  recent_items: ["private sample"],
  per_source: [{ source: "example", processed: 2, discovered: 4, entries: 15, status: "parsing" }],
};

function panel(patch: Partial<SessionGraphProgressPayload>, reducedMotion = false) {
  const payload = { ...progress, ...patch };
  const status = selectProgress({ syncing: true, progress: payload }, { ...foreground, reducedMotion });
  return renderToStaticMarkup(
    <PreferencesProvider>
      <ProgressPanel wizard={{ progress: payload, status, messages: syncMessages.en }} />
    </PreferencesProvider>
  );
}

describe("SyncWizard", () => {
  it("exposes one shared selector and a bilingual view", () => {
    expect(SyncWizard).toBeTypeOf("function");
    expect(selectProgress).toBe(fromModel);
    assertMessageParity(syncMessages["zh-CN"], syncMessages.en);
  });

  it("shows the stage and measured progress before the optional orbit and log", () => {
    const html = panel({});
    expect(html).toContain('data-sync-phase="parsing"');
    expect(html).toContain('aria-valuenow="50"');
    expect(html).toContain("50%");
    expect(html.match(/aria-expanded="false"/g)).toHaveLength(2);
    expect(html).not.toMatch(/<canvas|animateMotion|private sample/);
  });

  it("does not announce a guessed percentage during discovery", () => {
    const html = panel({ phase: "discovering", total_sessions: 0, processed_sessions: 0 });
    expect(html).toContain('role="progressbar"');
    expect(html).not.toMatch(/aria-valuenow|\d+%/);
  });

  it("keeps the measured value and disables movement for reduced motion", () => {
    const html = panel({ phase: "writing", phase_progress: 50 }, true);
    expect(html).toContain('data-animate="false"');
    expect(html).toContain('aria-valuenow="96"');
  });

  it("puts a terminal error outside the disclosures even if syncing has not cleared", () => {
    const html = panel({ phase: "error", error: "test failure" });
    expect(html).toContain('data-animate="false"');
    expect(html).toContain('role="alert"');
    expect(html).toContain("test failure");
    expect(html).not.toContain('role="progressbar"');
  });

  it("renders completed totals and a partial failure without restarting the stream", () => {
    const html = panel({ phase: "done", report: {
      indexPath: "/fixture", sessions: 4, workspaces: 1, entries: 15, elapsedMs: 420,
      added: 3, updated: 0, removed: 0, skipped: 0, discovered: 4, bytes: 1234,
      failed: [{ path: "/unreadable", reason: "sample failure" }],
    } });
    expect(html).toContain('aria-valuenow="100"');
    expect(html).toContain('data-animate="false"');
    expect(html).toContain("sample failure");
  });

  it.each([
    { active: false, isDone: false, isError: false },
    { active: true, isDone: true, isError: false },
    { active: true, isDone: false, isError: true },
  ])("removes the particle canvas for inactive or terminal props %o", props => {
    expect(renderToStaticMarkup(<SessionGraphRingParticles {...props} pct={92} />)).toBe("");
  });

  it("excludes unavailable sources and preserves an explicitly empty selection", () => {
    const row = { source: "one", display_name: "One", root_path: "/demo", session_count: 2,
      total_bytes: 32, workspaces_sample: [], available: true };
    const rooms = { ...row, source: "flock_rooms", session_count: 0 };
    const codex = { ...row, source: "chatgpt", session_count: 0 };
    const rows = [row, rooms, codex, { ...row, source: "missing", available: false }];
    const setup = { initialized: true, syncing: false, updated_at: 0, enabled_sources: ["one", "missing"] };
    expect(selectedSourcesFor(rows, null, null)).toEqual([row, rooms, codex]);
    expect(selectedSourcesFor([{ ...codex, available: false }], null, null)).toEqual([]);
    expect(selectedSourcesFor(rows, setup, null)).toEqual([row]);
    expect(selectedSourcesFor(rows, setup, [])).toEqual([]);
    expect(selectedSourcesFor(rows, setup, ["flock_rooms", "missing"])).toEqual([rooms]);
  });

  it("merges overlapping telemetry without duplicates and bounds the scrollback", () => {
    const first = appendFeed([], ["one", "two", "three"]);
    expect(appendFeed(first, ["two", "three"])).toBe(first);
    const second = appendFeed(first, ["three", "four"]);
    expect(second.map(row => row.text)).toEqual(["one", "two", "three", "four"]);
    const latest = appendFeed(second, Array.from({ length: 70 }, (_, i) => String(i)));
    expect(latest).toHaveLength(60);
    expect(latest.at(-1)).toEqual({ seq: 74, text: "69" });
  });
});
