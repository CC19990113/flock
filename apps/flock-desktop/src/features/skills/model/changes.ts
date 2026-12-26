import type { api } from "../../../api";
import { fmt, type Messages } from "../../../i18n";
import {
  ASSET_PEERS, type DiscoveredSkillGroup, type ManagedSkill, type ImportSkillRequest, type UpsertSkillRequest,
} from "../../../types";
import { inferPeersFromHarnesses, togglePeerInList } from "../../assets/catalog/view";
import { createMutationGuard, type MutationRequest } from "../../assets/mutation/view";
import type { SkillLabels } from "../messages";
import { checkSaved } from "./data";

export type FormDraft =
  | { kind: "edit"; id: string; content: string | null; peers: string[]; original?: ManagedSkill }
  | { kind: "import"; id: string; path: string; peers: string[] }
  | { kind: "adopt"; group: DiscoveredSkillGroup; source: string; peers: string[]; targets: string[] };

export type SkillDraft = FormDraft
  | { kind: "peers"; id: string; peers: string[] }
  | { kind: "delete"; id: string }
  | { kind: "rollback"; id: string | null };

type SkillWrite =
  | { kind: "save"; body: UpsertSkillRequest }
  | { kind: "import"; body: ImportSkillRequest }
  | { kind: "peers"; id: string; peers: string[] }
  | { kind: "delete"; id: string };

type SkillApi = Pick<typeof api, "adoptSkill" | "rollbackSkill" | "upsertSkill" | "importSkill"
  | "setSkillPeers" | "deleteSkill">;

export function createSkillGuard(
  client: SkillApi, isCurrent: () => boolean, invalid: () => string, onImported?: (id: string) => void,
) {
  return createMutationGuard<SkillWrite>({
    isCurrent,
    adoptSkill: body => client.adoptSkill(body),
    rollbackSkill: body => client.rollbackSkill(body),
    async confirm({ params }) {
      switch (params.kind) {
        case "save":
          checkSaved(await client.upsertSkill(params.body), params.body.id, invalid());
          break;
        case "import": {
          const saved = await client.importSkill(params.body);
          checkSaved(saved, params.body.id, invalid());
          if (isCurrent()) onImported?.(saved.id);
          break;
        }
        case "peers":
          checkSaved(await client.setSkillPeers(params.id, params.peers), params.id, invalid());
          break;
        case "delete": {
          const result = await client.deleteSkill(params.id);
          if (result?.deleted !== true || result.id !== params.id) throw new Error(invalid());
          break;
        }
      }
    },
  });
}

export function editSkill(skill?: ManagedSkill): FormDraft {
  return {
    kind: "edit", original: skill, id: skill?.id ?? "",
    content: skill ? null : "---\nname: my-skill\ndescription: Describe when agents should apply this skill\n---\n\n# Instructions\n\n- Step 1: ...\n",
    peers: skill ? [...skill.enabled_peers] : [...ASSET_PEERS],
  };
}

export function switchPeer(skill: ManagedSkill, peer: string): SkillDraft {
  return { kind: "peers", id: skill.id, peers: togglePeerInList(skill.enabled_peers, peer) };
}

// The desktop DTO can identify a source by harness only, not by its path.
export function uniqueSource(group: DiscoveredSkillGroup, harness: string) {
  return group.instances.filter(item => item.harness === harness).length === 1;
}

export function adoptSkill(group: DiscoveredSkillGroup): FormDraft {
  const sources = group.instances.filter(item => !item.locked && uniqueSource(group, item.harness));
  const targets = sources.filter(item => item.takeover_supported).map(item => item.harness);
  const inferred = inferPeersFromHarnesses(sources.map(item => item.harness));
  return {
    kind: "adopt", group, source: targets[0] ?? sources[0]?.harness ?? "",
    peers: inferred.length ? inferred : [...ASSET_PEERS], targets,
  };
}

export function draftError(draft: FormDraft, t: Messages["skills"], m: SkillLabels) {
  switch (draft.kind) {
    case "edit":
      if (!draft.id.trim()) return t.validationIdRequired;
      if (!draft.content?.trim()) return t.validationContentRequired;
      break;
    case "import":
      if (!draft.path.trim()) return t.validationPathRequired;
      break;
    case "adopt": {
      const { group, source, targets } = draft;
      const usable = group.instances.filter(item => !item.locked && uniqueSource(group, item.harness));
      if (group.locked || !usable.some(item => item.harness === source)) return m.chooseSource;
      if (targets.some(id => !usable.some(item => item.harness === id && item.takeover_supported))) {
        return m.chooseTargets;
      }
      // Empty arrays in adopt_skill enable implicit Hub defaults, including
      // taking over every supported directory. Never expand a user's selection.
      if (!targets.length && group.instances.some(item => item.takeover_supported)) return m.chooseTargets;
      if (!draft.peers.length) return m.choosePeers;
      break;
    }
  }
  return null;
}

export function skillRequests(
  draft: SkillDraft | null, t: Messages["skills"], m: SkillLabels,
): MutationRequest<SkillWrite>[] {
  if (!draft) return [];
  const peers = "peers" in draft ? draft.peers.join(", ") || m.none : "";
  switch (draft.kind) {
    case "rollback":
      return [{ action: "rollbackSkill", params: { skill_id: draft.id } }];
    case "delete":
      return [{
        action: "confirm", operation: "deleteSkill", target: draft.id,
        impact: fmt(t.deleteConfirm, { id: draft.id }), params: draft,
      }];
    case "peers":
      return [{
        action: "confirm", operation: m.distribution, target: draft.id,
        impact: fmt(m.peersImpact, { peers }), params: draft,
      }];
    case "edit": {
      if (draftError(draft, t, m) || draft.content === null) return [];
      const id = draft.id.trim();
      return [{
        action: "confirm", operation: m.save, target: id, impact: fmt(m.saveImpact, { peers }),
        params: { kind: "save", body: { id, content: draft.content, enabled_peers: draft.peers } },
      }];
    }
    case "import": {
      if (draftError(draft, t, m)) return [];
      const id = draft.id.trim() || null;
      const path = draft.path.trim();
      return [{
        action: "confirm", operation: t.importConfirmBtn, target: id ?? m.inferredId,
        impact: fmt(m.importImpact, { path, peers }),
        params: { kind: "import", body: { id, source_path: path, enabled_peers: draft.peers } },
      }];
    }
    case "adopt":
      if (draftError(draft, t, m)) return [];
      return [{
        action: "adoptSkill",
        params: {
          skill_id: draft.group.id, source_harness: draft.source,
          enabled_peers: draft.peers, take_over_harnesses: draft.targets,
        },
      }];
  }
}
