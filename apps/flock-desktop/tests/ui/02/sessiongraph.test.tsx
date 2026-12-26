import { afterEach, expect, it, vi } from "vitest";

afterEach(() => {
  vi.unstubAllEnvs();
  vi.resetModules();
});

it.each([
  { shell: undefined, sessiongraph: undefined, enabled: true },
  { shell: undefined, sessiongraph: "1", enabled: true },
  { shell: "1", sessiongraph: "1", enabled: true },
  { shell: undefined, sessiongraph: "0", enabled: false },
  { shell: undefined, sessiongraph: "invalid", enabled: false },
  { shell: "0", sessiongraph: "1", enabled: false },
  { shell: "invalid", sessiongraph: "1", enabled: false },
])("routes SessionGraphPage only for SHELL=$shell SESSIONGRAPH=$sessiongraph", async ({
  shell, sessiongraph, enabled,
}) => {
  vi.stubEnv("VITE_FLOCK_UI_SHELL", shell);
  vi.stubEnv("VITE_FLOCK_UI_SESSIONGRAPH", sessiongraph);
  const { features } = await import("../../../src/app/features");
  const { routes } = await import("../../../src/app/routes");

  expect(features.sessiongraph).toBe(sessiongraph === undefined || sessiongraph === "1");
  expect(routes.sessiongraph.Page.name).toBe(enabled ? "SessionGraph" : "LegacySessiongraph");
});
