import { createRoot } from "react-dom/client";
import { Toaster } from "sonner";
import { api } from "../../src/api";
import { PreferencesProvider } from "../../src/PreferencesContext";
import { DesktopProvider } from "../../src/runtime";
import { SessionGraphView } from "../../src/components/SessionGraphView";
import { SessionGraphWizard } from "../../src/components/SessionGraphWizard";
import { SyncWizard } from "../../src/features/sessiongraph/sync/view";
import { GoalsView } from "../../src/components/GoalsView";
import { windowPage, session } from "../../tests/ui/06/S1/cases";
import { goalDetail, hub, path, peer, progress, sources, status, title, vault } from "../../tests/ui/08/localeFixtures";
import "../../src/styles.css";

const noop = () => {};
const row = { ...session, source: hub, title, workspace: path, nodeName: hub, nodeId: "hub-e" };
const shortRow = { ...session, sessionId: "sample-session", title: "sample-note" };
const responses = {
  workspaces: { operation: "workspaces", workspaces: [{ workspace: path, sessions: 1, lastAt: 1 }] },
  timeline: { operation: "timeline", sessions: [row, shortRow], truncated: false,
    remoteErrors: [{ hubId: hub, displayName: hub, error: "sample-error" }] },
  session: { ...windowPage, session: row, window: { ...windowPage.window, aroundSeq: null },
    entries: [{ ...windowPage.entries[0], text: "**" + title + "**\n\n" + path }] },
  touched: { operation: "touched", files: null },
  recall: { operation: "recall", cards: [], total: 0, truncated: false },
};
// Recovery tests exercise real HTTP error handling via Playwright's local routes.
const recovery = location.hash === "#recovery";
if (!recovery) Object.assign(api, {
  sessionGraphStatus: async () => ({
    ...status, sessions: 2,
    bySource: [...status.bySource!, { source: shortRow.source, sessions: 1, entries: 1, digests: 1 }],
  }),
  querySessionGraph: async ({ operation }: { operation: keyof typeof responses }) => responses[operation],
  vaultList: async () => vault,
  discoverSessionGraph: async () => [
    { ...sources[0], source: "codex", display_name: "Codex" }, ...sources.slice(1),
  ],
});

function Surface() {
  const surface = location.hash.slice(1);
  if (surface === "memory" || recovery) return <SessionGraphView online onOpenWizard={noop} peers={[peer]} />;
  if (surface === "goals" || surface === "approval" || surface === "paused") {
    const detail = surface === "approval" ? goalDetail("pending_approval", ["pending"])
      : surface === "paused" ? goalDetail("paused", ["pending"])
      : goalDetail("active", ["needs_input", "needs_review", "failed"]);
    return <>
      <GoalsView goals={[detail]} selectedGoalId={detail.goal.id} onSelectGoal={noop} peers={[]}
        onControlGoal={async (_, request) => {
          document.body.dataset.action = request.action;
          if (request.action === "pause") throw {};
        }} onDeleteGoal={async () => {}} onOpenRoom={noop} />
      <Toaster />
    </>;
  }
  const Wizard = surface.startsWith("classic") ? SessionGraphWizard : SyncWizard;
  const selecting = surface.endsWith("select");
  return <Wizard isOpen initialSetup={null} syncing={!selecting} progress={selecting ? null : progress}
    expectedRunId={progress.run_id} setupError={null} pollError={null} onRetrySetup={noop}
    onSyncPending={noop} onSyncStarted={noop} onClose={noop} onOpenSearch={noop} />;
}

createRoot(document.getElementById("root")!).render(
  <PreferencesProvider>
    <DesktopProvider value={{ scopeId: 1, online: true, paused: false, sleeping: false,
      route: { tab: "rooms" }, navigate: noop, subscribeWs: () => noop }}>
      <Surface />
    </DesktopProvider>
  </PreferencesProvider>
);
