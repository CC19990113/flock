import type {
  AssetMutationResult, DiscoveredSkillGroup, ManagedSkill, SkillsOverviewResponse,
} from "../../../../src/types";

export const skill: ManagedSkill = {
  scope: "global", id: "alpha", name: "Atlas", description: "Map reader", enabled_peers: ["claude"],
  updated_at: 9, stashed_harnesses: ["grok"], file_count: 2, source_origin: "custom:library",
};

export const group: DiscoveredSkillGroup = {
  id: "beta", locked: false, has_conflict: true, diff_summary: ["Two distinct versions"],
  instances: [
    {
      harness: "claude", path: "/mock/claude/beta", description: "Blue", is_symlink: false,
      takeover_supported: true, content_hash: "aaaa", file_count: 3, locked: false,
    },
    {
      harness: "custom:Atlas", path: "/mock/atlas/beta", description: "地图", is_symlink: true,
      symlink_target: "/mock/remote", takeover_supported: false, content_hash: "bbbb", file_count: 1, locked: false,
    },
    {
      harness: "grok", path: "/mock/grok/beta", description: "Sky", is_symlink: false,
      takeover_supported: true, content_hash: "cccc", file_count: 1, locked: true,
    },
  ],
};

export const overview: SkillsOverviewResponse = { managed: [skill], discovered: [group] };

export function mutation({ dry_run }: { dry_run: boolean }): AssetMutationResult {
  return {
    dry_run, message: dry_run ? "Planned change" : "Skill updated",
    actions: [{ action: "restore", path: "/mock/change", harness: "claude", summary: "Replace link", diff_preview: "+fixture" }],
  };
}
