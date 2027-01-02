import type { MemoryVaultNote } from "../../types";

export const noteId = (n: MemoryVaultNote) => n.id || n.key || n.slug || n.path;

// IDs are unique within a partition. A missing ID on older read-only rows can only identify a list position.
export function noteKey(note: MemoryVaultNote) {
  const id = noteId(note);
  return id ? JSON.stringify([note.scope, note.workspace ?? null, note.agent ?? null, id]) : undefined;
}
