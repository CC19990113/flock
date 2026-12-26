import { describe, expect, it } from "vitest";
import {
  createPeerDraftState,
  getPeerDraft,
  reducePeerDraft,
  resetPeerDraftRequestIds,
} from "../../../../src/features/roster/model";
import type { PeerProfile } from "../../../../src/types";
import { peer } from "../../shared/data";

function profile(id: string, displayName = id): PeerProfile {
  return {
    ...peer,
    id,
    display_name: displayName,
    aliases: [`${id}-alias`],
    capabilities: ["chat"],
    permissions: { ...peer.permissions, allowed_callers: null },
  };
}

function draft(state: ReturnType<typeof createPeerDraftState>, id: string) {
  const value = getPeerDraft(state, id);
  if (!value) throw new Error(`missing peer ${id}`);
  return value;
}

describe("reducePeerDraft", () => {
  it("blocks full-profile saves against immediate writes in both directions", () => {
    const edited = reducePeerDraft(createPeerDraftState([profile("a")]), {
      type: "edit", peerId: "a", patch: { description: "Pending" },
    });
    const toggle = { type: "permissionChanged", peerId: "a", key: "can_initiate", value: false } as const;
    const save = { type: "saveRequested", peerId: "a" } as const;
    const saving = reducePeerDraft(edited, save);
    expect(reducePeerDraft(saving, toggle)).toBe(saving);
    const changing = reducePeerDraft(edited, toggle);
    expect(reducePeerDraft(changing, save)).toBe(changing);
    expect(reducePeerDraft(changing, toggle)).toBe(changing);
  });

  it("serializes immediate permission writes per peer while allowing different peers to proceed", () => {
    resetPeerDraftRequestIds();
    let state = createPeerDraftState([profile("a"), profile("b")]);

    state = reducePeerDraft(state, {
      type: "permissionChanged", peerId: "a", key: "can_be_called", value: false,
    });
    const aFirst = draft(state, "a").permission.inFlight;
    expect(aFirst).toMatchObject({ peerId: "a", key: "can_be_called", value: false });

    state = reducePeerDraft(state, {
      type: "permissionChanged", peerId: "a", key: "can_initiate", value: false,
    });
    state = reducePeerDraft(state, {
      type: "permissionChanged", peerId: "b", key: "can_be_called", value: false,
    });
    expect(draft(state, "a").permission.queue).toHaveLength(1);
    expect(draft(state, "a").permission.inFlight?.key).toBe("can_be_called");
    expect(draft(state, "b").permission.inFlight?.key).toBe("can_be_called");

    state = reducePeerDraft(state, {
      type: "permissionSucceeded", peerId: "a", requestId: aFirst!.requestId,
      snapshot: { ...profile("a"), permissions: { ...profile("a").permissions, can_be_called: false } },
    });
    expect(draft(state, "a").server.permissions.can_be_called).toBe(false);
    expect(draft(state, "a").permission.inFlight?.key).toBe("can_initiate");
    expect(draft(state, "b").permission.inFlight?.value).toBe(false);
  });

  it("rolls a failed immediate permission back to the last confirmed value", () => {
    resetPeerDraftRequestIds();
    let state = createPeerDraftState([profile("a")]);
    state = reducePeerDraft(state, {
      type: "permissionChanged", peerId: "a", key: "can_be_called", value: false,
    });
    const requestId = draft(state, "a").permission.inFlight!.requestId;

    state = reducePeerDraft(state, {
      type: "permissionFailed", peerId: "a", requestId, error: "permission denied",
    });
    expect(draft(state, "a").draft.permissions.can_be_called).toBe(true);
    expect(draft(state, "a").server.permissions.can_be_called).toBe(true);
    expect(draft(state, "a").permission.inFlight).toBeNull();
    expect(draft(state, "a").permission.error).toBe("permission denied");
  });

  it("ignores stale permission and save responses", () => {
    resetPeerDraftRequestIds();
    let state = createPeerDraftState([profile("a")]);
    state = reducePeerDraft(state, {
      type: "permissionChanged", peerId: "a", key: "can_be_called", value: false,
    });
    const permissionRequestId = draft(state, "a").permission.inFlight!.requestId;
    const beforeStalePermission = state;
    state = reducePeerDraft(state, {
      type: "permissionSucceeded", peerId: "a", requestId: "permission:old",
    });
    expect(state).toBe(beforeStalePermission);

    state = reducePeerDraft(state, {
      type: "permissionSucceeded", peerId: "a", requestId: permissionRequestId,
    });
    state = reducePeerDraft(state, {
      type: "edit", peerId: "a", patch: { display_name: "first" },
    });
    state = reducePeerDraft(state, { type: "saveRequested", peerId: "a" });
    const firstSave = draft(state, "a").save!;
    state = reducePeerDraft(state, {
      type: "edit", peerId: "a", patch: { display_name: "second" },
    });
    state = reducePeerDraft(state, { type: "saveRequested", peerId: "a" });
    const secondSave = draft(state, "a").save!;
    expect(secondSave.requestId).not.toBe(firstSave.requestId);

    const beforeStaleSave = state;
    state = reducePeerDraft(state, {
      type: "saveSucceeded", peerId: "a", requestId: firstSave.requestId,
      snapshot: { ...profile("a"), display_name: "first" },
    });
    expect(state).toBe(beforeStaleSave);
    expect(draft(state, "a").draft.display_name).toBe("second");
  });

  it("keeps local form edits during refresh, merges untouched fields, and saves only explicitly", () => {
    resetPeerDraftRequestIds();
    const initial = profile("a", "Original");
    let state = createPeerDraftState([initial]);
    state = reducePeerDraft(state, {
      type: "edit", peerId: "a", patch: { display_name: "Local draft" },
    });
    const refreshed = {
      ...profile("a", "Remote name"),
      description: "Remote description",
    };
    state = reducePeerDraft(state, { type: "refresh", snapshot: refreshed });
    expect(draft(state, "a").draft.display_name).toBe("Local draft");
    expect(draft(state, "a").draft.description).toBe("Remote description");
    expect(draft(state, "a").server.display_name).toBe("Remote name");

    state = reducePeerDraft(state, { type: "saveRequested", peerId: "a" });
    const request = draft(state, "a").save;
    expect(request?.profile.display_name).toBe("Local draft");
    expect(draft(state, "a").server.display_name).toBe("Remote name");

    state = reducePeerDraft(state, {
      type: "saveSucceeded", peerId: "a", requestId: request!.requestId,
      snapshot: { ...refreshed, display_name: "Local draft" },
    });
    expect(draft(state, "a").save).toBeNull();
    expect(draft(state, "a").server.display_name).toBe("Local draft");
    expect(draft(state, "a").draft.display_name).toBe("Local draft");
  });

  it("does not discard a draft when an explicit save fails", () => {
    resetPeerDraftRequestIds();
    let state = createPeerDraftState([profile("a", "Original")]);
    state = reducePeerDraft(state, {
      type: "edit", peerId: "a", patch: { display_name: "Keep me" },
    });
    state = reducePeerDraft(state, { type: "saveRequested", peerId: "a" });
    const requestId = draft(state, "a").save!.requestId;
    state = reducePeerDraft(state, {
      type: "saveFailed", peerId: "a", requestId, error: "offline",
    });
    expect(draft(state, "a").draft.display_name).toBe("Keep me");
    expect(draft(state, "a").server.display_name).toBe("Original");
    expect(draft(state, "a").save).toBeNull();
    expect(draft(state, "a").saveError).toBe("offline");
  });

  it("discards explicit edits while retaining an already queued immediate permission", () => {
    resetPeerDraftRequestIds();
    let state = createPeerDraftState([profile("a", "Original")]);
    state = reducePeerDraft(state, {
      type: "edit", peerId: "a", patch: { display_name: "Local draft" },
    });
    state = reducePeerDraft(state, {
      type: "permissionChanged", peerId: "a", key: "can_be_called", value: false,
    });
    state = reducePeerDraft(state, { type: "discard", peerId: "a" });
    expect(draft(state, "a").draft.display_name).toBe("Original");
    expect(draft(state, "a").draft.permissions.can_be_called).toBe(false);
    expect(draft(state, "a").permission.inFlight?.value).toBe(false);
  });
});
