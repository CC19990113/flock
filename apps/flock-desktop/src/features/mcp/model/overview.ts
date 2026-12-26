import type { McpOverviewResponse, McpTransport } from "../../../types";

function strings(items: unknown): items is string[] {
  return Array.isArray(items) && items.every(item => typeof item === "string");
}

function stringMap(map: unknown) {
  return map && typeof map === "object" && !Array.isArray(map) && strings(Object.values(map));
}

function transportOk(transport: McpTransport) {
  if (transport?.type === "stdio") {
    return typeof transport.command === "string" && strings(transport.args) && stringMap(transport.env) &&
      (transport.cwd == null || typeof transport.cwd === "string");
  }
  return (transport?.type === "http" || transport?.type === "sse") &&
    typeof transport.url === "string" && stringMap(transport.headers);
}

export function validateOverview(data: McpOverviewResponse, error: string) {
  const managed = data?.managed;
  const discovered = data?.discovered;
  if (!Array.isArray(managed) || !Array.isArray(discovered) ||
    !managed.every(item => {
      const server = item?.server;
      return typeof server?.id === "string" && server.id.trim() &&
        (server.description == null || typeof server.description === "string") &&
        transportOk(server.transport) && strings(server.enabled_peers) &&
        typeof server.keep_alive === "boolean" && Number.isFinite(server.idle_timeout_secs) &&
        Number.isFinite(server.call_timeout_secs) && typeof item.runtime_status === "string" &&
        strings(item.stashed_harnesses) && Number.isFinite(item.tool_count) &&
        (item.last_error == null || typeof item.last_error === "string");
    }) ||
    !discovered.every(group => typeof group?.id === "string" && group.id.trim() &&
      typeof group.locked === "boolean" && (group.lock_reason == null || typeof group.lock_reason === "string") &&
      typeof group.has_conflict === "boolean" && strings(group.diff_summary) &&
      Array.isArray(group.instances) && group.instances.every(item =>
        typeof item?.harness === "string" && typeof item.config_path === "string" &&
        typeof item.raw_summary === "string" && transportOk(item.transport) &&
        typeof item.takeover_supported === "boolean" && typeof item.locked === "boolean" &&
        (item.lock_reason == null || typeof item.lock_reason === "string"))) ||
    new Set(managed.map(item => item.server.id)).size !== managed.length ||
    new Set(discovered.map(group => group.id)).size !== discovered.length) {
    throw new Error(error);
  }
  return data;
}

export function summarizeTransport(transport: McpTransport): string {
  return transport.type === "stdio"
    ? [transport.command, ...transport.args].join(" ") : transport.url.split(/[?#]/)[0];
}
