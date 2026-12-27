import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, expect, it, vi } from "vitest";

afterEach(() => {
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
  vi.resetModules();
});

it.each([
  { shell: undefined, sessiongraph: undefined, memory: true },
  { shell: undefined, sessiongraph: "1", memory: true },
  { shell: "1", sessiongraph: "1", memory: true },
  { shell: undefined, sessiongraph: "0", memory: false },
  { shell: undefined, sessiongraph: "invalid", memory: false },
  { shell: "0", sessiongraph: "1", memory: true },
  { shell: "invalid", sessiongraph: "1", memory: true },
])("selects the memory workbench for SHELL=$shell SESSIONGRAPH=$sessiongraph", { timeout: 30000 }, async ({
  shell, sessiongraph, memory,
}) => {
  vi.stubEnv("VITE_FLOCK_UI_SHELL", shell);
  vi.stubEnv("VITE_FLOCK_UI_SESSIONGRAPH", sessiongraph);
  const { features } = await import("../../../src/app/features");
  const { routes } = await import("../../../src/app/routes");

  expect(features.sessiongraph).toBe(sessiongraph === undefined || sessiongraph === "1");
  const { Brain } = await import("lucide-react");
  expect(routes.sessiongraph.icon).toBe(Brain);
  expect(routes.sessiongraph.Page.name).toBe(memory ? "SessionGraph" : "SessionGraphQuery");
  if (shell === undefined && sessiongraph === undefined) {
    vi.stubGlobal("navigator", { language: "en-US" });
    const { PreferencesProvider } = await import("../../../src/PreferencesContext");
    const { useDesktopController } = await import("../../../src/app/controller");
    const { getScopeId } = await import("../../../src/runtime/scope");
    const { UiTooltipProvider } = await import("../../../src/components/ui/Tooltip");
    const Page = routes.sessiongraph.Page;
    function Screen() {
      return <Page model={useDesktopController(getScopeId())} />;
    }
    const html = renderToStaticMarkup(<PreferencesProvider>
      <UiTooltipProvider><Screen /></UiTooltipProvider>
    </PreferencesProvider>);
    expect(html).toContain("gm-workbench");
    expect(html).not.toContain("data-query-layout");
  }
});
