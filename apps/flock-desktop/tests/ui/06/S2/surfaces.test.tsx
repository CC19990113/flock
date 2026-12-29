import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { SessionGraphWizard } from "../../../../src/components/SessionGraphWizard";
import { UNCONFIRMED_STOP } from "../../../../src/features/sessiongraph/sync/model";
import { SyncWizard } from "../../../../src/features/sessiongraph/sync/view";
import * as hooks from "../../../../src/features/sessiongraph/sync/view/useSyncWizard";
import { syncMessages } from "../../../../src/features/sessiongraph/sync/view/messages";
import { getMessages } from "../../../../src/i18n";
import { DesktopProvider, type LegacyOverlayProps } from "../../../../src/runtime";
import type { SessionGraphProgressPayload } from "../../../../src/types";
import { active } from "./cases";

vi.mock("../../../../src/PreferencesContext", async () => {
  const t = (await import("../../../../src/i18n")).getMessages("en");
  return { usePreferences: () => ({ t, resolvedLocale: "en", reducedMotion: false }) };
});
// Render the actual wizard contents in place instead of a browser dialog portal.
vi.mock("../../../../src/components/ui/Dialog", () => {
  const Content = ({ children, footer }: { children: ReactNode; footer: ReactNode }) => <>{children}{footer}</>;
  return { ModalDialog: Content, Dialog: Content, Drawer: Content };
});

const source = { source: "demo", status: "parsing", processed: 1, discovered: 4, entries: 3 };
const report = {
  indexPath: "/demo", added: 6, updated: 5, removed: 4, skipped: 3, discovered: 16, sessions: 14,
  entries: 42, workspaces: 2, elapsedMs: 1500, bytes: 150,
  failed: [{ path: "/one", reason: "unavailable" }, { path: "/two", reason: "read failed" }],
};
const t = getMessages("en").wizard;
const m = syncMessages.en;

describe.each([
  ["classic", SessionGraphWizard],
  ["modern", SyncWizard],
] as const)("%s sync surface", (name, Surface) => {
  function show(patch: Partial<SessionGraphProgressPayload>, online = true, overrides: Partial<LegacyOverlayProps["sync"]> = {}) {
    const progress = { ...active.progress, per_source: [source], ...patch };
    return renderToStaticMarkup(
      <DesktopProvider value={{ scopeId: 1, online, paused: false, sleeping: false,
        route: { tab: "rooms" }, navigate: vi.fn(), subscribeWs: vi.fn() }}>
        <Surface isOpen initialSetup={null} syncing progress={progress} expectedRunId={progress.run_id}
          setupError={null} pollError={null} onRetrySetup={vi.fn()} onSyncPending={vi.fn()}
          onSyncStarted={vi.fn()} onClose={vi.fn()} onOpenSearch={vi.fn()} {...overrides} />
      </DesktopProvider>
    );
  }

  it("keeps a completed partial run amber with accurate counts and collapsed failures", () => {
    const html = show({ phase: "done", report });
    expect(html).toContain('role="status" aria-live="polite"');
    expect(html).toContain("Sync completed with failures (2)");
    expect(html).not.toContain(t.doneTitle);
    expect(html).toContain("var(--amber)");
    expect(html).toContain("Added 6 · Updated 5 · Removed 4 · Skipped 3");
    expect(html).toContain("14 sessions · 42 entries · 2 workspaces · 1.5s");
    expect(html).toMatch(/<details[^>]*><summary>2 sessions could not be indexed<\/summary>/);
    expect(html).not.toMatch(/<details[^>]*\bopen\b|animateMotion|<canvas|pill green/);
    expect(html).toContain("<li>/one · unavailable</li><li>/two · read failed</li>");
    expect(html).toContain('aria-valuenow="100"');
    if (name === "classic") {
      expect(html).toContain("amber");
      expect(html).toContain('stroke="var(--warning)"');
    }
  });

  it("never exposes an invalid source percentage and makes the classic log keyboard scrollable", () => {
    const html = show({ total_sessions: 0, per_source: [{ ...source, processed: NaN }] });
    expect(html).not.toContain("aria-valuenow");
    if (name === "classic") {
      expect(html).toMatch(/role="region" aria-label="[^"]+" tabindex="0"/);
    }
  });

  it.each([0, -1, NaN])("leaves parsing progress indeterminate with total %s", total => {
    const html = show({ total_sessions: total, per_source: [{ ...source, discovered: total }] });
    expect(html).toContain('role="progressbar"');
    expect(html).not.toContain("aria-valuenow");
  });

  it("flags a report without the required failure list", () => {
    const html = show({ phase: "done", report: { ...report, failed: undefined } as unknown as typeof report });
    expect(html).toContain('role="alert"');
    expect(html).toContain(m.invalidReport);
    expect(html).not.toContain(t.doneTitle);
    expect(html).not.toContain("<details");
  });

  it("tolerates older reports without a removed count", () => {
    const html = show({ phase: "done", report: { ...report, failed: [], removed: undefined } as unknown as typeof report });
    expect(html).toContain(t.doneTitle);
    expect(html).toContain("Removed —");
    expect(html).not.toContain("<details");
  });

  it("announces measurable progress and omits the value when the total is unknown", () => {
    const measured = show({});
    expect(measured).toContain('role="progressbar"');
    expect(measured).toContain('aria-valuemin="0"');
    expect(measured).toContain('aria-valuemax="100"');
    expect(measured).toContain('aria-valuenow="50"');
    const waiting = show({ total_sessions: 0, per_source: [{ ...source, discovered: 0 }] });
    expect(waiting).toContain('role="progressbar"');
    expect(waiting).not.toContain("aria-valuenow");
    const stale = show({ phase: "done", report }, true, { expectedRunId: "next" });
    expect(stale).not.toContain("aria-valuenow");
    expect(stale).not.toContain("/one");
  });

  it("exposes setup, polling, offline and terminal failure alerts", () => {
    const html = show({}, false, { setupError: "setup unavailable", pollError: "read unavailable" });
    expect(html.match(/role="alert"/g)).toHaveLength(3);
    for (const label of [m.offline, m.setupFailed, m.retrySetup, m.pollFailed]) expect(html).toContain(label);
    const failed = show({ phase: "error", error: "write unavailable" });
    expect(failed).toContain('role="alert"');
    expect(failed).toContain("write unavailable");
  });

  it("offers manual recovery while an unidentified stop is being rechecked", () => {
    const html = show({}, true, { pollError: UNCONFIRMED_STOP });
    expect(html).toContain('role="alert"');
    expect(html).toContain(m.unconfirmedStop);
    expect(html).toContain(t.retrySyncBtn);
    expect(html).toContain('aria-valuenow="50"');
  });

  it.each(["discoverError", "startError"])("announces %s on the selection step", key => {
    const useRealWizard = hooks.useSyncWizard;
    vi.spyOn(hooks, "useSyncWizard").mockImplementation(props => ({
      ...useRealWizard(props), stage: "select", [key]: "cannot continue",
    }));
    const html = show({}, true, { syncing: false, progress: null });
    expect(html).toMatch(/role="alert"[^>]*>[\s\S]*cannot continue/);
  });

  it.each(["cancelled", "idle"])("distinguishes %s from failure and other stops", phase => {
    const html = show({ phase, error: "cancelled by user" });
    expect(html).toContain(phase === "cancelled" ? m.cancelled : m.stopped);
    expect(html).not.toContain(phase === "cancelled" ? m.stopped : m.cancelled);
    expect(html).not.toContain(m.failed);
    expect(html).not.toMatch(/role="alert"|animateMotion|<canvas/);
  });

  if (name === "classic") {
    it("preserves the classic graph and log and completes every stale source label and bar", () => {
      const per_source = Array.from({ length: 12 }, (_, i) => ({
        ...source, source: "星轨".repeat(40) + i, status: i % 2 ? "parsing" : "scanning",
      }));
      const html = show({ phase: "done", per_source });
      expect(html).toContain('role="img"');
      expect(html).toContain('role="region"');
      expect(html.match(/<ellipse /g)).toHaveLength(2);
      expect(html).toContain("<title>" + per_source[0].source + " · 1/4</title>");
      expect(html.match(/aria-valuenow="100"/g)).toHaveLength(13);
      expect(html.split(t.sourceStatus.done + " · 100%")).toHaveLength(13);
      expect(html.match(/width:100%;transition:none/g)).toHaveLength(12);
      expect(html).not.toMatch(/Parsing|Scanning/);
    });

    it("keeps orbit conduit lines clearly visible for degraded and pending sources", () => {
      const per_source = [
        { source: "antigravity", status: "degraded(Partial): incomplete scan", processed: 85, discovered: 85, entries: 22303 },
        { source: "claude", status: "pending", processed: 0, discovered: 0, entries: 0 },
      ];
      const html = show({ phase: "parsing", per_source });
      expect(html).toMatch(/id="sg-conduit-antigravity"[^>]*stroke="var\(--warning\)"[^>]*stroke-width="2\.2"[^>]*stroke-opacity="0\.85"/);
      expect(html).toMatch(/id="sg-conduit-claude"[^>]*stroke="var\(--muted-foreground\)"[^>]*stroke-width="1\.5"[^>]*stroke-opacity="0\.45"/);
    });
  }
});
