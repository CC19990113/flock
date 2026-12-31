import { DEFAULT_PREFERENCES, PREFERENCES_STORAGE_KEY as prefsKey } from "../../preferences";
import { ARCHIVED_GROUP_KEY, COLLAPSED_GROUPS_STORAGE_KEY as groupsKey } from "../rooms/sidebar/model";
import { destinationKey } from "./paths";
import { fields, validate, validateLocal, type Field, type Migration } from "./portable";

type LocalStore = Pick<Storage, "getItem" | "setItem" | "removeItem">;

export function readLocal(storage: LocalStore) {
  try {
    const prefsBefore = storage.getItem(prefsKey);
    const groupsBefore = storage.getItem(groupsKey);
    const saved = prefsBefore === null ? {} : JSON.parse(prefsBefore);
    const collapsed: unknown = groupsBefore === null ? [ARCHIVED_GROUP_KEY] : JSON.parse(groupsBefore);
    if (!saved || typeof saved !== "object" || Array.isArray(saved)
      || !Array.isArray(collapsed) || !collapsed.every(value => typeof value === "string")) {
      throw new Error();
    }
    const preferences = validateLocal({ ...DEFAULT_PREFERENCES, ...saved });
    const workspaces = [...new Set(collapsed.map(destinationKey).filter(path => path !== null))];
    return { preferences, collapsed, workspaces, prefsBefore, groupsBefore };
  } catch {
    throw new Error("storage");
  }
}

export type Local = ReturnType<typeof readLocal>;

export interface Choices {
  replace: readonly Field[];
  paths: readonly (string | null)[];
}

export function preview(local: Local, incoming: Migration, choices: Choices) {
  if (choices.paths.length !== incoming.collapsedWorkspaces) throw new Error("invalid");
  const conflicts = fields.filter(key => incoming.preferences[key] !== local.preferences[key]);
  const patch = Object.fromEntries(conflicts
    .filter(key => choices.replace.includes(key))
    .map(key => [key, incoming.preferences[key]]));
  const targets = choices.paths.map(path => path === null ? null : destinationKey(path));
  const additions: string[] = [];
  const mappings = targets.map((key, index) => {
    if (choices.paths[index] === null) return "skip";
    if (!key) return "invalid";
    if (targets.indexOf(key) !== targets.lastIndexOf(key)) return "duplicate";
    if (local.workspaces.includes(key)) return "existing";
    additions.push(key);
    return "add";
  });
  const blocked = mappings.some(state => state === "invalid" || state === "duplicate");
  return { conflicts, patch, additions, mappings, blocked };
}

export function applyMigration(storage: LocalStore, snapshot: Local, incoming: Migration, choices: Choices) {
  const local = readLocal(storage);
  if (snapshot.prefsBefore !== local.prefsBefore || snapshot.groupsBefore !== local.groupsBefore) {
    throw new Error("stale");
  }
  const { patch, additions, blocked } = preview(local, validate(incoming), choices);
  if (blocked) throw new Error("invalid");
  const attempted: { key: string; before: string | null; after: string }[] = [];
  function write(key: string, before: string | null, after: string) {
    if (storage.getItem(key) !== before) throw new Error();
    attempted.push({ key, before, after });
    storage.setItem(key, after);
    if (storage.getItem(key) !== after) throw new Error();
  }

  try {
    if (Object.keys(patch).length) {
      write(prefsKey, local.prefsBefore, JSON.stringify({ ...local.preferences, ...patch }));
    }
    if (additions.length) {
      write(groupsKey, local.groupsBefore, JSON.stringify([...local.collapsed, ...additions]));
    }
    // An earlier entry may have changed while the second write was in progress.
    if (attempted.some(({ key, after }) => storage.getItem(key) !== after)) throw new Error();
  } catch {
    let restored = true;
    for (const { key, before, after } of attempted.reverse()) {
      try {
        const current = storage.getItem(key);
        if (current === before) continue;
        // Never undo another window's intervening edit.
        if (current !== after) {
          restored = false;
          continue;
        }
        if (before === null) storage.removeItem(key);
        else storage.setItem(key, before);
        if (storage.getItem(key) !== before) restored = false;
      } catch {
        restored = false;
      }
    }
    throw new Error(restored ? "restored" : "incomplete");
  }
}
