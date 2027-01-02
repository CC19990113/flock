import { useCallback, useEffect, useState } from "react";
import type { Navigate, RouteTarget } from "../../contracts/desktop";

interface RoomDraft {
  workspace: string;
  worktreeId?: string;
}

// Both room layouts consume the same one-shot navigation. Never replace a draft
// if the user opened settings over an existing dialog.
export function useRoomDraft(route: RouteTarget | undefined, navigate: Navigate) {
  const [draft, setDraft] = useState<RoomDraft | null>(null);
  const open = useCallback((workspace: string) => setDraft({ workspace }), []);
  const close = useCallback(() => setDraft(null), []);
  useEffect(() => {
    const request = route?.tab === "rooms" && route.newRoom;
    if (!request) return;
    setDraft(current => current ?? request);
    navigate({ tab: "rooms" });
  }, [route, navigate]);
  return { draft, open, close };
}

// An edited path or a request for a new tree cancels the original binding.
export function roomBinding(draft: RoomDraft | null, payload: { cwd?: string; worktree?: unknown }) {
  return draft?.worktreeId && !payload.worktree && payload.cwd?.trim() === draft.workspace
    ? { worktree_id: draft.worktreeId } : {};
}
