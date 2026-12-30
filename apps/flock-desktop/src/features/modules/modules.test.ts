import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { PreferencesProvider } from "../../PreferencesContext";
import type { ModuleStatusSnapshot } from "../../types";
import { ModulesPage } from "./ModulesPage";
import { isModuleAvailable } from "./store";

const SAMPLE_MODULES: ModuleStatusSnapshot[] = [
  {
    id: "worktree",
    descriptor: {
      id: "worktree",
      display_name: "Git Worktree",
      description: "Isolated Git worktree management with CoW artifacts.",
      npm_package: "@flock-hub/worktree",
      binary_name: "flock-worktree",
      cli_aliases: ["wt"],
      standalone_capable: true,
      dependencies: [],
      mcp_tools: ["flock_worktree"],
    },
    installed: true,
    enabled: true,
    running: true,
    install_source: "npm",
    binary_path: "/opt/bin/flock-worktree",
    version: "0.4.0-beta.7",
    latest_version: "0.4.0-beta.8",
    update_available: true,
    installing: false,
    install_progress: null,
    last_error: null,
    existing_data_detected: false,
    existing_data_count: null,
    port: 48123,
  },
  {
    id: "memory",
    descriptor: {
      id: "memory",
      display_name: "Memory v2",
      description: "Markdown Memory Vault and Auto-Dream consolidation.",
      npm_package: "@flock-hub/memory",
      binary_name: "flock-memory",
      cli_aliases: [],
      standalone_capable: true,
      dependencies: ["sessiongraph (optional: Vault works standalone)"],
      mcp_tools: ["flock_memory"],
    },
    installed: false,
    enabled: false,
    running: false,
    install_source: null,
    binary_path: null,
    version: null,
    latest_version: null,
    update_available: false,
    installing: false,
    install_progress: null,
    last_error: null,
    existing_data_detected: true,
    existing_data_count: 14,
    port: null,
  },
  {
    id: "iroh",
    descriptor: {
      id: "iroh",
      display_name: "Iroh P2P Gateway",
      description: "QUIC-based NAT traversal gateway for federation.",
      npm_package: "@flock-hub/iroh-gateway",
      binary_name: "flock-iroh-gateway",
      cli_aliases: [],
      standalone_capable: false,
      dependencies: ["federation"],
      mcp_tools: [],
    },
    installed: false,
    enabled: false,
    running: false,
    install_source: null,
    binary_path: null,
    version: null,
    latest_version: null,
    update_available: false,
    installing: true,
    install_progress: 62,
    last_error: "download interrupted",
    existing_data_detected: false,
    existing_data_count: null,
    port: null,
  },
];

describe("modules feature", () => {
  it("computes module availability with graceful fallback when unloaded", () => {
    expect(isModuleAvailable(null, "worktree")).toBe(true);
    expect(isModuleAvailable(undefined, "memory")).toBe(true);
    expect(isModuleAvailable(SAMPLE_MODULES, "worktree")).toBe(true);
    expect(isModuleAvailable(SAMPLE_MODULES, "memory")).toBe(false);
    expect(isModuleAvailable(SAMPLE_MODULES, "iroh")).toBe(false);
    expect(
      isModuleAvailable(
        [{ ...SAMPLE_MODULES[0], enabled: false }],
        "worktree"
      )
    ).toBe(false);
  });

  it("renders all three module cards with badges, existing-data banner, progress, and errors", () => {
    const html = renderToStaticMarkup(
      createElement(
        PreferencesProvider,
        null,
        createElement(ModulesPage, {
          online: true,
          modules: SAMPLE_MODULES,
          loading: false,
          error: null,
          busyById: {},
          onRefresh: vi.fn(),
          onInstall: vi.fn(),
          onUpdate: vi.fn(),
          onUninstall: vi.fn(),
          onToggleEnabled: vi.fn(),
        })
      )
    );

    expect(html).toContain("Git Worktree");
    expect(html).toContain("@flock-hub/worktree");
    expect(html).toContain("wt");
    expect(html).toContain("flock_worktree");
    expect(html).toContain("v0.4.0-beta.7");
    expect(html).toContain("48123");
    expect(html).toContain("Update 0.4.0-beta.8");

    expect(html).toContain("Memory v2");
    expect(html).toContain("@flock-hub/memory");
    expect(html).toContain("Existing data detected (14)");
    expect(html).toContain("flock_memory");

    expect(html).toContain("Iroh P2P Gateway");
    expect(html).toContain("federation");
    expect(html).toContain("Installing (62%)");
    expect(html).toContain("download interrupted");
  });
});
