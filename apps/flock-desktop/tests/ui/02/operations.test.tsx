import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, expect, it, vi } from "vitest";

vi.mock("../../../src/features/onboarding", () => ({
  Onboarding: () => <span data-onboarding="operations" />,
}));
vi.mock("../../../src/components/OnboardingWizard", () => ({
  OnboardingWizard: () => <span data-onboarding="legacy" />,
}));

afterEach(() => {
  vi.unstubAllEnvs();
  vi.resetModules();
});

const operationsPages = [
  ["harnesses", "OperationsHarnesses", "LegacyHarnesses"],
  ["mcp", "OperationsMcp", "LegacyMcp"],
  ["skills", "OperationsSkills", "LegacySkills"],
  ["logs", "OperationsLogs", "LegacyLogs"],
  ["settings", "OperationsSettings", "LegacySettings"],
] as const;

it.each([
  { shell: undefined, operations: undefined, enabled: true },
  { shell: undefined, operations: "1", enabled: true },
  { shell: "1", operations: undefined, enabled: true },
  { shell: "1", operations: "1", enabled: true },
  { shell: undefined, operations: "0", enabled: false },
  { shell: undefined, operations: "invalid", enabled: false },
  { shell: undefined, operations: "", enabled: false },
  { shell: "0", operations: undefined, enabled: false },
  { shell: "invalid", operations: undefined, enabled: false },
  { shell: "0", operations: "1", enabled: false },
  { shell: "invalid", operations: "1", enabled: false },
])("uses one operations gate for the five pages and onboarding with SHELL=$shell OPERATIONS=$operations", async ({
  shell, operations, enabled,
}) => {
  vi.stubEnv("VITE_FLOCK_UI_SHELL", shell);
  vi.stubEnv("VITE_FLOCK_UI_OPERATIONS", operations);
  for (const domain of ["ROOMS", "GOALS", "CONNECTIONS", "SESSIONGRAPH"]) {
    vi.stubEnv(`VITE_FLOCK_UI_${domain}`, undefined);
  }
  vi.stubGlobal("navigator", { language: "en-US" });
  const { features, operationsEnabled } = await import("../../../src/app/features");
  const { routes } = await import("../../../src/app/routes");
  const { AppShell } = await import("../../../src/app/AppShell");
  const { useDesktopController } = await import("../../../src/app/controller");
  const { getScopeId } = await import("../../../src/runtime/scope");
  const { PreferencesProvider } = await import("../../../src/PreferencesContext");

  const workspace = shell === undefined || shell === "1";
  expect(features.operations).toBe(operations === undefined || operations === "1");
  expect(operationsEnabled).toBe(enabled);
  expect(features.goals).toBe(false);
  expect(routes.goals.Page.name).toBe("LegacyGoals");
  expect(routes.rooms.Page.name).toBe(workspace ? "WorkspaceRooms" : "LegacyRooms");
  expect(routes.roster.Page.name).toBe(workspace ? "ConnectionsRoster" : "LegacyRoster");
  expect(routes.federation.Page.name).toBe(workspace ? "ConnectionsFederation" : "LegacyFederation");
  expect(routes.sessiongraph.Page.name).toBe(workspace ? "SessionGraph" : "LegacySessiongraph");
  for (const [tab, operationPage, legacyPage] of operationsPages) {
    expect(routes[tab].Page.name).toBe(enabled ? operationPage : legacyPage);
  }

  function Screen() {
    const model = useDesktopController(getScopeId());
    return <AppShell model={model} workspace={features.shell} />;
  }
  const markup = renderToStaticMarkup(<PreferencesProvider><Screen /></PreferencesProvider>);
  expect(/<aside\b[^>]*\bdata-rail=/.test(markup)).toBe(workspace);
  expect(markup.includes("data-rooms-page")).toBe(workspace);
  expect(markup.match(/data-onboarding="[^"]+"/g)).toEqual([
    enabled ? 'data-onboarding="operations"' : 'data-onboarding="legacy"',
  ]);
}, 15_000);

it("keeps goals outside the operations bundle", async () => {
  vi.stubEnv("VITE_FLOCK_UI_OPERATIONS", "1");
  const { routes } = await import("../../../src/app/routes");
  expect(routes.goals.Page.name).toBe("LegacyGoals");
});
