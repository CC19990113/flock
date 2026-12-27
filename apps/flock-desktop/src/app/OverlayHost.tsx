import { Toaster } from "sonner";
import { OnboardingWizard } from "../components/OnboardingWizard";
import { SessionGraphWizard } from "../components/SessionGraphWizard";
import { Onboarding } from "../features/onboarding";
import { SyncWizard } from "../features/sessiongraph";
import { SyncAlerts } from "../features/sessiongraph/sync/view/SyncAlerts";
import { usePreferences } from "../PreferencesContext";
import { features, operationsEnabled } from "./features";
import type { ShellProps } from "./routes";

export function OverlayHost({ model }: ShellProps) {
  const { resolvedTheme } = usePreferences();
  const { onboardingOpen, wizardOpen, finishOnboarding } = model;
  const SessionGraphOverlay = features.shell && features.syncWizard ? SyncWizard : SessionGraphWizard;
  return (
    <>
      {operationsEnabled ? (
        <Onboarding
          open={onboardingOpen}
          onlinePeersCount={model.peersOnlineCount}
          totalPeersCount={model.visiblePeers.length}
          integratedHarnessesCount={model.harnesses.filter((h) => h.applied).length}
          resumeStep={model.onboardingStep}
          onDismiss={model.dismissOnboarding}
          onSkip={model.skipOnboarding}
          onComplete={model.completeOnboarding}
        />
      ) : (
        <OnboardingWizard
          open={onboardingOpen}
          onlinePeersCount={model.peersOnlineCount}
          totalPeersCount={model.visiblePeers.length}
          integratedHarnessesCount={model.harnesses.filter((h) => h.applied).length}
          onSkip={() => finishOnboarding()}
          onFinish={finishOnboarding}
        />
      )}
      {!onboardingOpen && !wizardOpen && model.sgRun.setupError !== null && (
        <div style={{ position: "fixed", insetInline: 16, bottom: 16, zIndex: 50 }}>
          <SyncAlerts online={model.online} setupError={model.sgRun.setupError} onRetrySetup={model.retrySetup} />
        </div>
      )}
      <SessionGraphOverlay
        isOpen={!onboardingOpen && wizardOpen}
        initialSetup={model.sgSetup}
        syncing={model.sgRun.active}
        progress={model.sgRun.progress}
        expectedRunId={model.sgRun.expectedRunId}
        setupError={model.sgRun.setupError}
        pollError={model.sgRun.pollError}
        onRetrySetup={model.retrySetup}
        onSyncPending={model.handleSyncPending}
        onClose={model.handleCloseWizard}
        onOpenSearch={model.handleOpenSearchFromWizard}
        onSyncStarted={model.handleSyncStarted}
      />
      <Toaster position="top-center" offset={56} theme={resolvedTheme}
        richColors closeButton visibleToasts={2} expand={false} duration={3500} />
    </>
  );
}
