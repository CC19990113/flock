import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../../src/PreferencesContext";
import { approval } from "../inboxFixtures";
import { TitleBar } from "../../../src/app/TitleBar";
import type { Controller } from "../../../src/app/controller";
import { UiTooltipProvider } from "../../../src/components/ui/Tooltip";
import type { SessionGraphProgressPayload } from "../../../src/types";

afterEach(() => vi.unstubAllGlobals());

const unknownProgress: SessionGraphProgressPayload = {
  run_id: "run-discovery",
  phase: "discovering",
  total_sessions: 0,
  processed_sessions: 0,
  elapsed_ms: 100,
  entries_indexed: 0,
  per_source: [],
  recent_items: [],
};

const knownProgress: SessionGraphProgressPayload = {
  ...unknownProgress,
  run_id: "run-parsing",
  phase: "parsing",
  total_sessions: 4,
  processed_sessions: 2,
};

function renderTitle(progress: SessionGraphProgressPayload, pendingDeliveriesCount = 0, approvals: Controller["approvals"] = []) {
  vi.stubGlobal("navigator", { language: "en-US" });
  const model = {
    desktop: { scopeId: 1 },
    health: null,
    online: true,
    paused: false,
    uptimeSecs: 0,
    peersOnlineCount: 0,
    visiblePeers: [],
    activeTab: "rooms",
    isMacTauri: false,
    tauriEnv: false,
    sgSyncing: true,
    sgProgress: progress,
    handleOpenWizard: vi.fn(),
    setOnboardingOpen: vi.fn(),
    handleTogglePause: vi.fn(async () => {}),
    togglingPause: false,
    pendingDeliveriesCount,
    approvals,
    approvalAlerts: [],
    goals: [],
    deliveries: [],
    sessions: [],
    refreshAll: vi.fn(async () => {}),
    queueAttentionDeliveries: [],
    deliveryLock: {
      subscribe: () => () => {},
      getSnapshot: () => new Set<string>(),
    },
    navigate: vi.fn(),
    handleCancelDelivery: vi.fn(async () => {}),
    handleRetryDelivery: vi.fn(async () => {}),
    sleeping: false,
  } as unknown as Controller;

  return renderToStaticMarkup(
    <UiTooltipProvider>
      <PreferencesProvider>
        <TitleBar model={model} workspace collapsed={false} toggle={vi.fn()} />
      </PreferencesProvider>
    </UiTooltipProvider>
  );
}

it("keeps the sync entry and prompt without inventing a percentage for an unknown total", () => {
  const html = renderTitle(unknownProgress);

  expect(html).toContain('class="sync-pill"');
  expect(html).toContain("SessionGraph sync in progress");
  expect(html).toContain("click to view live progress");
  expect(html).not.toMatch(/\d+\s*%/);
  expect(html).not.toContain('aria-label="Syncing 0%"');
});

it("keeps the measured percentage and accessible label when the total is known", () => {
  const html = renderTitle(knownProgress);

  expect(html).toContain("Syncing 50%");
  expect(html).toContain('aria-label="Syncing 50%"');
});

it("keeps the approval inbox trigger available without showing an empty delivery queue", () => {
  const idle = renderTitle(knownProgress, 0, [approval]);
  const queued = renderTitle(knownProgress, 1, [approval]);
  for (const html of [idle, queued]) {
    const trigger = html.match(/<button[^>]*aria-label="Inbox · 1"[^>]*>/)?.[0];
    expect(trigger).toContain('aria-haspopup="dialog"');
    expect(trigger).not.toContain("disabled");
  }
  const popovers = (html: string) => html.match(/<button[^>]*aria-haspopup="dialog"[^>]*>/g) ?? [];
  expect(popovers(queued)).toHaveLength(popovers(idle).length + 1);
});
