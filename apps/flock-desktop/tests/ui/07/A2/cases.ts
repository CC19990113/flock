import type {
  HarnessDetection,
  McpOverviewResponse,
  McpServerView,
  SkillsOverviewResponse,
} from "../../../../src/types";

export const harnesses: HarnessDetection[] = [
  { id: "plain", name: "Local", installed: true, running: false, applied: false, details: "/local/bin", phase2: false },
  { id: "cli", name: "Runner CLI", installed: true, running: false, running_cli: true, applied: false, details: "", phase2: false },
  { id: "gui", name: "Runner GUI", installed: true, running: false, running_gui: true, applied: true, details: "", phase2: false },
  { id: "legacy", name: "Legacy", installed: false, running: true, applied: false, details: "", phase2: false },
  { id: "configured", name: "Configured", installed: false, running: false, applied: true, details: "", phase2: false },
  { id: "missing", name: "Missing", installed: false, running: false, applied: false, details: "", phase2: true },
];

const server: McpServerView = {
  server: {
    id: "atlas", scope: "global", description: "地图服务",
    transport: { type: "stdio", command: "node", args: ["tool.js"], env: { LANG: "hidden-value" } },
    enabled_peers: ["cli"], keep_alive: true, idle_timeout_secs: 60, call_timeout_secs: 10,
    created_at: 1, updated_at: 2,
  },
  runtime_status: "cached", tool_count: 7, stashed_harnesses: ["custom:backup"],
};

export const mcp: McpOverviewResponse = {
  managed: [
    server,
    { ...server, server: { ...server.server, id: "online", description: null }, runtime_status: " Connected " },
    { ...server, server: { ...server.server, id: "live", description: null }, runtime_status: "running" },
  ],
  discovered: [
    {
      id: "atlas", locked: false, has_conflict: true, diff_summary: ["two endpoints"],
      instances: [
        {
          harness: "external:claude-desktop", config_path: "/desktop/config.json",
          transport: { type: "http", url: "https://one.test", headers: {} },
          locked: false, takeover_supported: false, raw_summary: "read only",
        },
        {
          harness: "custom:地图源", config_path: "/project/config.json",
          transport: { type: "sse", url: "https://two.test", headers: {} },
          locked: false, takeover_supported: true, raw_summary: "remote feed",
        },
      ],
    },
    {
      id: "flock", locked: true, has_conflict: false, diff_summary: [],
      instances: [{
        harness: "external:cursor", config_path: "/cursor/config.json",
        transport: { type: "http", url: "https://gateway.test/mcp", headers: {} },
        locked: true, takeover_supported: false, raw_summary: "gateway",
      }],
    },
    { id: ".locked", locked: true, has_conflict: false, diff_summary: ["note"], instances: [] },
  ],
};

export const skills: SkillsOverviewResponse = {
  managed: [{
    id: "atlas", name: "Map Guide", description: "地图使用说明", source_origin: "custom:Library",
    scope: "global", enabled_peers: ["gui"], file_count: 2, stashed_harnesses: [], updated_at: 3,
  }],
  discovered: [
    {
      id: "atlas", locked: false, has_conflict: true, diff_summary: ["two versions"],
      instances: [
        {
          harness: "external:linked-lib", path: "/shared/map", is_symlink: false,
          takeover_supported: true, description: "linked copy", file_count: 2, content_hash: "a", locked: false,
        },
        {
          harness: "custom:团队", path: "/work/map", is_symlink: true, symlink_target: "/archive/map",
          takeover_supported: false, description: "地图索引", file_count: 1, content_hash: "b", locked: false,
        },
      ],
    },
    { id: "notes", locked: false, has_conflict: false, diff_summary: [], instances: [] },
  ],
};

export const harnessCases = [
  [{}, ["plain", "cli", "gui", "legacy", "configured", "missing"]],
  [{ status: "installed" }, ["plain", "cli", "gui"]],
  [{ status: "running" }, ["cli", "gui", "legacy"]],
  [{ status: "applied" }, ["gui", "configured"]],
  [{ detectedOnly: true }, ["plain", "cli", "gui", "configured"]],
  [{ query: "  RuNNeR ", status: "applied" }, ["gui"]],
  [{ query: "/LOCAL/", status: "running" }, []],
  [{ query: "/LOCAL/" }, ["plain"]],
  [{ status: "managed" }, []],
  [{ status: "unmanaged" }, []],
] as const;

export const mcpCases = [
  [{ status: "managed" }, ["flock", "atlas", "online", "live"]],
  [{ status: "unmanaged" }, ["atlas", ".locked"]],
  [{ status: "conflict" }, ["atlas"]],
  [{ status: "running" }, ["online", "live"]],
  [{ status: "applied" }, []],
  [{ query: "  AtLaS  " }, ["atlas", "atlas"]],
  [{ query: "node tool.js", status: "managed" }, ["atlas", "online", "live"]],
  [{ query: "cached", status: "running" }, []],
  [{ query: "CUSTOM:backup", status: "managed" }, ["atlas", "online", "live"]],
  [{ query: "地图", status: "managed" }, ["atlas"]],
  [{ query: "external:CLAUDE", status: "conflict" }, ["atlas"]],
  [{ query: "custom:地图源", status: "managed" }, []],
  [{ query: "REMOTE FEED", status: "unmanaged" }, ["atlas"]],
  [{ query: "project/config" }, ["atlas"]],
  [{ query: "hidden-value" }, []],
] as const;

export const skillCases = [
  [{ query: " ", status: "all" }, ["atlas", "atlas", "notes"]],
  [{ query: " MAP GUIDE ", status: "managed" }, ["atlas"]],
  [{ query: "地图使用", status: "unmanaged" }, []],
  [{ query: "custom:library" }, ["atlas"]],
  [{ query: "地图", status: "conflict" }, ["atlas"]],
  [{ query: "EXTERNAL:linked-lib", status: "unmanaged" }, ["atlas"]],
  [{ query: "shared/map", status: "managed" }, []],
  [{ query: "/archive/map" }, ["atlas"]],
  [{ status: "unmanaged" }, ["atlas", "notes"]],
  [{ status: "running" }, []],
  [{ status: "installed" }, []],
] as const;
