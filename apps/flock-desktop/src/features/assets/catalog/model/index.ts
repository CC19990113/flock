import type {
  DiscoveredMcpGroup,
  DiscoveredSkillGroup,
  HarnessDetection,
  ManagedSkill,
  McpOverviewResponse,
  McpServerView,
  McpTransport,
  SkillsOverviewResponse,
} from "../../../../types";

export type AssetSnapshot =
  | { kind: "harness"; harnesses: readonly HarnessDetection[] }
  | {
      kind: "mcp";
      overview: McpOverviewResponse;
      harnesses?: readonly HarnessDetection[];
      /** Localized gateway labels and description supplied by the caller. */
      gatewayTerms?: readonly string[];
    }
  | { kind: "skill"; overview: SkillsOverviewResponse };

export interface AssetFilter {
  query?: string;
  status?: "all" | "installed" | "running" | "applied" | "managed" | "unmanaged" | "conflict";
  /** Harnesses only. Keep configured entries even if the install has disappeared. */
  detectedOnly?: boolean;
}

// Undefined flags are inapplicable. Only discovered assets are unmanaged.
export type AssetRow = {
  key: string;
  id: string;
  installed?: boolean;
  running?: boolean;
  applied?: boolean;
  managed?: boolean;
  conflict?: boolean;
} & (
  | { kind: "harness"; data: HarnessDetection; installed: boolean; running: boolean; applied: boolean }
  | { kind: "mcp"; data: McpServerView; managed: true; running: boolean }
  | { kind: "mcp"; data: DiscoveredMcpGroup; managed: false; conflict: boolean }
  | { kind: "gateway"; data: DiscoveredMcpGroup | null; managed: true; sources: readonly string[] }
  | { kind: "skill"; data: ManagedSkill; managed: true }
  | { kind: "skill"; data: DiscoveredSkillGroup; managed: false; conflict: boolean }
);

function transportText(transport: McpTransport): string {
  return transport.type === "stdio"
    ? [transport.command, ...transport.args].join(" ")
    : transport.url;
}

function discoveredMcpTerms(group: DiscoveredMcpGroup): string[] {
  return group.instances.flatMap(item => [
    item.harness, item.raw_summary, item.config_path, transportText(item.transport),
  ]);
}

function searchTerms(row: AssetRow): string[] {
  switch (row.kind) {
    case "harness":
      return [row.data.name, row.data.details];
    case "gateway":
      return [...row.sources, ...(row.data ? discoveredMcpTerms(row.data) : [])];
    case "mcp": {
      if (!row.managed) return discoveredMcpTerms(row.data);
      const { server, runtime_status } = row.data;
      return [
        server.description ?? "", transportText(server.transport), runtime_status,
        server.transport.type, ...server.enabled_peers, ...row.data.stashed_harnesses,
      ];
    }
    case "skill":
      if (!row.managed) {
        return row.data.instances.flatMap(item => [
          item.harness, item.description, item.path, item.symlink_target ?? "",
        ]);
      }
      return [
        row.data.name, row.data.description, row.data.source_origin ?? "",
        ...row.data.enabled_peers, ...row.data.stashed_harnesses,
      ];
  }
}

function matchesStatus(row: AssetRow, status: NonNullable<AssetFilter["status"]>): boolean {
  if (status === "all") return true;
  if (status === "unmanaged") return row.managed === false;
  return row[status] === true;
}

/** Keep snapshot order within each section and full DTOs, including read-only sources. */
export function selectAssetRows(
  snapshot: AssetSnapshot,
  { query = "", status = "all", detectedOnly = false }: AssetFilter = {},
): AssetRow[] {
  const needle = query.trim().toLowerCase();
  const rows: AssetRow[] = [];

  function add(row: AssetRow) {
    if (!matchesStatus(row, status)) return;
    if (needle) {
      const terms = searchTerms(row);
      if (row.kind === "gateway" && snapshot.kind === "mcp" && snapshot.gatewayTerms) {
        terms.push(...snapshot.gatewayTerms);
      }
      if (![row.id, ...terms].join(" ").toLowerCase().includes(needle)) return;
    }
    rows.push(row);
  }

  if (snapshot.kind === "harness") {
    for (const data of snapshot.harnesses) {
      const { id, installed, applied } = data;
      if (detectedOnly && !installed && !applied) continue;
      add({
        kind: "harness", key: `harness:${id}`, id, data, installed, applied,
        running: Boolean(data.running || data.running_gui || data.running_cli),
      });
    }
  } else if (snapshot.kind === "mcp") {
    const { managed, discovered } = snapshot.overview;
    // The locked Flock gateway is managed through Harnesses. Never canonicalize
    // source IDs here, e.g. external:cursor must remain distinct from a peer.
    const gateway = discovered.find(group => group.locked && group.id.toLowerCase() === "flock");
    const sources = new Set(snapshot.harnesses?.filter(h => h.applied).map(h => h.id));
    for (const instance of gateway?.instances ?? []) sources.add(instance.harness);
    if (gateway || sources.size) {
      add({
        kind: "gateway", key: "mcp:gateway:flock", id: gateway?.id ?? "flock",
        data: gateway ?? null, managed: true, sources: [...sources],
      });
    }
    for (const data of managed) {
      const { id } = data.server;
      const runtime = data.runtime_status.trim().toLowerCase();
      add({
        kind: "mcp", key: `mcp:managed:${id}`, id, data, managed: true,
        running: runtime === "running" || runtime === "connected",
      });
    }
    for (const data of discovered) {
      if (data === gateway) continue;
      add({
        kind: "mcp", key: `mcp:discovered:${data.id}`, id: data.id, data,
        managed: false, conflict: data.has_conflict,
      });
    }
  } else {
    for (const data of snapshot.overview.managed) {
      add({ kind: "skill", key: `skill:managed:${data.id}`, id: data.id, data, managed: true });
    }
    for (const data of snapshot.overview.discovered) {
      add({
        kind: "skill", key: `skill:discovered:${data.id}`, id: data.id, data,
        managed: false, conflict: data.has_conflict,
      });
    }
  }

  return rows;
}
