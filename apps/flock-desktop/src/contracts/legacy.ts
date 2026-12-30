import type { ComponentProps } from "react";
import type { RoomsView } from "../components/RoomsView";
import type { GoalsView } from "../components/GoalsView";
import type { SchedulesPage } from "../features/schedules";
import type { SessionGraphView } from "../components/SessionGraphView";
import type { RosterView } from "../components/RosterView";
import type { FederationView } from "../components/FederationView";
import type { HarnessesView } from "../components/HarnessesView";
import type { WebhooksView } from "../components/WebhooksView";
import type { McpHubView } from "../components/McpHubView";
import type { SkillsView } from "../components/SkillsView";
import type { LogsView } from "../components/LogsView";
import type { SettingsView } from "../components/SettingsView";
import type { OnboardingWizard } from "../components/OnboardingWizard";
import type { SessionGraphWizard } from "../components/SessionGraphWizard";
import type { NavTab } from "./desktop";

// Erased at build time. Keep legacy props in lockstep without importing a second page.
type LegacyViews = {
  rooms: typeof RoomsView;
  goals: typeof GoalsView;
  schedules: typeof SchedulesPage;
  sessiongraph: typeof SessionGraphView;
  roster: typeof RosterView;
  federation: typeof FederationView;
  harnesses: typeof HarnessesView;
  webhooks: typeof WebhooksView;
  mcp: typeof McpHubView;
  skills: typeof SkillsView;
  logs: typeof LogsView;
  settings: typeof SettingsView;
};

export type LegacyPageProps = { [K in NavTab]: ComponentProps<LegacyViews[K]> };
export type LegacyOverlayProps = {
  onboarding: ComponentProps<typeof OnboardingWizard>;
  sync: ComponentProps<typeof SessionGraphWizard>;
};
