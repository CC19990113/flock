import type { AdoptMcpRequest, AssetMutationResult, DiscoveredMcpGroup, McpServerView } from "../../../../src/types";

export const server: McpServerView = {
  server: {
    id: "scope-test", scope: "global", description: "Fixture",
    transport: { type: "stdio", command: "node", args: ["demo.js"], env: { MODE: "demo" }, cwd: null },
    keep_alive: false, enabled_peers: ["claude"], idle_timeout_secs: 600, call_timeout_secs: 60,
    created_at: 1, updated_at: 2,
  },
  tool_count: 2, stashed_harnesses: ["claude"], runtime_status: "cached",
};

export const group: DiscoveredMcpGroup = {
  id: "atlas", has_conflict: true, locked: false, diff_summary: ["different transports"],
  instances: [
    { harness: "claude", config_path: "/mock/one", transport: server.server.transport,
      raw_summary: "local", locked: false, takeover_supported: true },
    { harness: "antigravity", config_path: "/mock/two", transport: { type: "http", url: "https://two.test", headers: {} },
      raw_summary: "web", locked: false, takeover_supported: true },
    { harness: "custom:remote", config_path: "/mock/three", transport: { type: "sse", url: "https://three.test", headers: {} },
      raw_summary: "remote", locked: false, takeover_supported: false },
  ],
};

export const overview = { managed: [server], discovered: [group] };
export const initial = {
  server_id: "atlas", source_harness: "claude", enabled_peers: ["antigravity", "claude"],
  take_over_harnesses: ["claude", "antigravity"],
} satisfies Omit<AdoptMcpRequest, "dry_run">;

export function result(dry_run: boolean, label = "review"): AssetMutationResult {
  return {
    message: dry_run ? label : "updated", dry_run,
    actions: [{ action: "import_mcp", path: "/mock/library", harness: "claude", summary: label, diff_preview: "+ demo" }],
  };
}
