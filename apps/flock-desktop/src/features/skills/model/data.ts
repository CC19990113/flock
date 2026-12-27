import type {
  DiscoveredSkillGroup, DiscoveredSkillInstance, ManagedSkill, SkillContentResponse, SkillsOverviewResponse,
} from "../../../types";

const text = (value: unknown): value is string => typeof value === "string";
const optional = (value: unknown) => value == null || text(value);
const id = (value: unknown) => text(value) && !!value.trim();
const strings = (value: unknown) => Array.isArray(value) && value.every(text);
const count = (value: number) => Number.isSafeInteger(value) && value >= 0;

function validManaged(item: ManagedSkill) {
  return item && id(item.id) && item.scope === "global" && text(item.name) && text(item.description)
    && strings(item.enabled_peers) && strings(item.stashed_harnesses) && count(item.file_count)
    && optional(item.source_origin) && Number.isFinite(item.updated_at);
}

function validInstance(item: DiscoveredSkillInstance) {
  return item && id(item.harness) && id(item.path) && text(item.description) && count(item.file_count)
    && text(item.content_hash) && typeof item.is_symlink === "boolean" && optional(item.symlink_target)
    && typeof item.takeover_supported === "boolean" && typeof item.locked === "boolean" && optional(item.lock_reason);
}

function validGroup(group: DiscoveredSkillGroup) {
  return group && id(group.id) && Array.isArray(group.instances) && group.instances.every(validInstance)
    && typeof group.has_conflict === "boolean" && strings(group.diff_summary)
    && typeof group.locked === "boolean" && optional(group.lock_reason);
}

function distinct<T extends { id: string }>(items: T[], valid: (item: T) => boolean) {
  return Array.isArray(items) && items.every(valid) && new Set(items.map(item => item.id)).size === items.length;
}

// A managed skill and an unmanaged group may legitimately have the same ID.
export function checkOverview(data: SkillsOverviewResponse, error: string) {
  if (!data || !distinct(data.managed, validManaged) || !distinct(data.discovered, validGroup)) {
    throw new Error(error);
  }
  return data;
}

export function checkContent(data: SkillContentResponse, expectedId: string, error: string) {
  if (data?.id !== expectedId || !text(data.content)) throw new Error(error);
  return data.content;
}

export function checkSaved(saved: ManagedSkill, expectedId: string | null | undefined, error: string) {
  if (!validManaged(saved) || (expectedId != null && saved.id !== expectedId)) throw new Error(error);
}
