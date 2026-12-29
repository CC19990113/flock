import type { AdoptMcpRequest, AdoptSkillRequest } from "../../../../src/types";

// Synthetic fixtures only. Order in the arrays is part of the expected wire request.
export const mcp: Omit<AdoptMcpRequest, "dry_run"> = {
  server_id: "sample-server",
  source_harness: "claude",
  enabled_peers: ["claude", "grok"],
  take_over_harnesses: ["claude"],
};

export const skill: Omit<AdoptSkillRequest, "dry_run"> = {
  skill_id: "sample-skill",
  source_harness: "grok",
  enabled_peers: ["grok"],
  take_over_harnesses: ["grok", "claude"],
};

export const changedMcp = [
  { field: "asset", patch: { server_id: "other" } },
  { field: "source", patch: { source_harness: "grok" } },
  { field: "peers", patch: { enabled_peers: ["grok"] } },
  { field: "peer order", patch: { enabled_peers: ["grok", "claude"] } },
  { field: "takeover", patch: { take_over_harnesses: [] } },
];

export const batch = {
  targets: ["claude", "grok", "kimi", "pi"],
  failure: "grok",
  diagnostic: "fixture: configuration unavailable",
  partial: ["succeeded", "failed", "succeeded", "succeeded"],
  unchanged: ["succeeded", "unchanged", "succeeded", "succeeded"],
} as const;

export const races = [
  { order: "old resolves first", events: ["old", "latest"], rejectOld: false },
  { order: "old resolves last", events: ["latest", "old"], rejectOld: false },
  { order: "old rejects last", events: ["latest", "old"], rejectOld: true },
] as const;

export const confirmations = [
  { operation: "enableSkipPermissions", target: "sample-peer", impact: "Skip CLI approvals" },
  { operation: "deleteSkill", target: "sample-skill", impact: "Delete one skill" },
  { operation: "resetPreferences", target: "appearance", impact: "Restore defaults" },
] as const;

export const interactions = [
  { name: "cancel", events: ["prepare", "cancel", "confirm"], writes: 0 },
  { name: "double click", events: ["prepare", "confirm", "confirm"], writes: 1 },
  { name: "changed back", events: ["prepare", "invalidate", "confirm"], writes: 0 },
] as const;
