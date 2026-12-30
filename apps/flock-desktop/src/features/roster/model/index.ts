import type {
  CodexPermissionMode,
  PeerEndpoint,
  PeerPermissions,
  PeerProfile,
} from "../../../types";

export type { PeerProfile } from "../../../types";

/** Permissions that the roster changes as soon as the switch is changed. */
export const IMMEDIATE_PERMISSION_KEYS = [
  "can_be_called",
  "can_initiate",
  "allow_new_session",
  "allow_reuse_session",
  "skip_permissions",
] as const;

export type ImmediatePermissionKey = (typeof IMMEDIATE_PERMISSION_KEYS)[number];
export type PeerDraftField =
  | "display_name"
  | "aliases"
  | "harness_kind"
  | "capabilities"
  | "description"
  | "endpoint"
  | "permissions";

export interface PeerDraftPatch {
  display_name?: string;
  aliases?: string[];
  harness_kind?: PeerProfile["harness_kind"];
  capabilities?: string[];
  description?: string;
  endpoint?: PeerEndpoint;
  permissions?: Partial<PeerPermissions>;
}

export interface PermissionWriteIntent {
  requestId: string;
  peerId: string;
  key: ImmediatePermissionKey;
  value: boolean;
}

export interface PermissionWriteRequest extends PermissionWriteIntent {
  /** Full DTO sent to the injected writer. It contains no local form edits. */
  profile: PeerProfile;
}

export interface PermissionSyncState {
  confirmed: PeerPermissions;
  inFlight: PermissionWriteRequest | null;
  queue: readonly PermissionWriteIntent[];
  error: string | null;
}

export interface PeerSaveRequest {
  requestId: string;
  peerId: string;
  profile: PeerProfile;
  fields: readonly PeerDraftField[];
}

export interface PeerDraftRecord {
  peerId: string;
  /** Last accepted server snapshot. */
  server: PeerProfile;
  /** Visible form state, including optimistic immediate permissions. */
  draft: PeerProfile;
  permission: PermissionSyncState;
  save: PeerSaveRequest | null;
  saveError: string | null;
}

export interface PeerDraftState {
  peers: Readonly<Record<string, PeerDraftRecord>>;
}

export type PeerDraftAction =
  | { type: "hydrate"; snapshot: PeerProfile }
  | { type: "refresh"; snapshot: PeerProfile }
  | { type: "edit"; peerId: string; patch: PeerDraftPatch }
  | { type: "discard"; peerId: string }
  | {
      type: "permissionChanged";
      peerId: string;
      key: ImmediatePermissionKey;
      value: boolean;
    }
  | {
      type: "permissionSucceeded";
      peerId: string;
      requestId: string;
      snapshot?: PeerProfile;
    }
  | {
      type: "permissionFailed";
      peerId: string;
      requestId: string;
      error: string;
    }
  | { type: "saveRequested"; peerId: string }
  | {
      type: "saveSucceeded";
      peerId: string;
      requestId: string;
      snapshot: PeerProfile;
    }
  | {
      type: "saveFailed";
      peerId: string;
      requestId: string;
      error: string;
    };

let requestSequence = 0;

function nextRequestId(peerId: string, kind: "permission" | "save"): string {
  requestSequence += 1;
  return `${kind}:${peerId}:${requestSequence}`;
}

export function effectiveCodexPermissionMode(permissions: PeerPermissions): CodexPermissionMode {
  return permissions.codex_permission_mode ?? (permissions.skip_permissions ? "dangerously_bypass" : "default");
}

// Only update owned copies. An explicit Codex mode owns the legacy flag, but
// reading or saving a legacy peer must not invent an explicit mode.
function syncCodexSkip(profile: PeerProfile): PeerProfile {
  if (profile.harness_kind === "chatgpt" && profile.permissions.codex_permission_mode != null) {
    profile.permissions.skip_permissions = profile.permissions.codex_permission_mode === "dangerously_bypass";
  }
  return profile;
}

function clonePermissions(permissions: PeerPermissions): PeerPermissions {
  return {
    ...permissions,
    allowed_callers: permissions.allowed_callers
      ? [...permissions.allowed_callers]
      : null,
  };
}

function cloneProfile(profile: PeerProfile): PeerProfile {
  return {
    ...profile,
    aliases: profile.aliases ? [...profile.aliases] : undefined,
    capabilities: [...profile.capabilities],
    endpoint: { ...profile.endpoint },
    permissions: clonePermissions(profile.permissions),
  };
}

function cloneRecord(record: PeerDraftRecord): PeerDraftRecord {
  return {
    ...record,
    server: cloneProfile(record.server),
    draft: cloneProfile(record.draft),
    permission: {
      ...record.permission,
      confirmed: clonePermissions(record.permission.confirmed),
      inFlight: record.permission.inFlight
        ? {
            ...record.permission.inFlight,
            profile: cloneProfile(record.permission.inFlight.profile),
          }
        : null,
      queue: record.permission.queue.map((intent) => ({ ...intent })),
    },
    save: record.save
      ? { ...record.save, profile: cloneProfile(record.save.profile), fields: [...record.save.fields] }
      : null,
  };
}

function equalValue(left: unknown, right: unknown): boolean {
  return JSON.stringify(left) === JSON.stringify(right);
}

function isImmediatePermissionKey(key: string): key is ImmediatePermissionKey {
  return (IMMEDIATE_PERMISSION_KEYS as readonly string[]).includes(key);
}

function readImmediatePermission(permissions: PeerPermissions, key: ImmediatePermissionKey): boolean {
  return permissions[key] === true;
}

function writePermission(
  permissions: PeerPermissions,
  key: keyof PeerPermissions,
  value: unknown
): void {
  (permissions as unknown as Record<string, unknown>)[key] = value;
}

function hasPendingIntent(
  permission: PermissionSyncState,
  key: ImmediatePermissionKey
): boolean {
  return (
    permission.inFlight?.key === key ||
    permission.queue.some((intent) => intent.key === key)
  );
}

function lastPendingValue(
  permission: PermissionSyncState,
  key: ImmediatePermissionKey
): boolean | undefined {
  for (let index = permission.queue.length - 1; index >= 0; index -= 1) {
    const intent = permission.queue[index];
    if (intent.key === key) return intent.value;
  }
  if (permission.inFlight?.key === key) return permission.inFlight.value;
  return undefined;
}

function mergePermissionDraft(
  currentDraft: PeerPermissions,
  previousServer: PeerPermissions,
  remote: PeerPermissions,
  permission: PermissionSyncState
): PeerPermissions {
  const merged: PeerPermissions = clonePermissions(remote);

  for (const key of Object.keys(currentDraft) as Array<keyof PeerPermissions>) {
    if (isImmediatePermissionKey(key)) {
      const pending = lastPendingValue(permission, key);
      if (pending !== undefined) writePermission(merged, key, pending);
      continue;
    }
    if (!equalValue(currentDraft[key], previousServer[key])) {
      writePermission(merged, key, currentDraft[key]);
    }
  }

  return merged;
}

function mergeRefreshedRecord(record: PeerDraftRecord, remote: PeerProfile): PeerDraftRecord {
  const previousServer = record.server;
  const nextServer = syncCodexSkip(cloneProfile(remote));
  const nextDraft = cloneProfile(record.draft);

  if (equalValue(record.draft.display_name, previousServer.display_name)) {
    nextDraft.display_name = remote.display_name;
  }
  if (equalValue(record.draft.aliases, previousServer.aliases)) {
    nextDraft.aliases = remote.aliases ? [...remote.aliases] : undefined;
  }
  if (equalValue(record.draft.harness_kind, previousServer.harness_kind)) {
    nextDraft.harness_kind = remote.harness_kind;
  }
  if (equalValue(record.draft.capabilities, previousServer.capabilities)) {
    nextDraft.capabilities = [...remote.capabilities];
  }
  if (equalValue(record.draft.description, previousServer.description)) {
    nextDraft.description = remote.description;
  }
  if (equalValue(record.draft.endpoint, previousServer.endpoint)) {
    nextDraft.endpoint = { ...remote.endpoint };
  }

  const confirmed = nextServer.permissions;
  for (const key of IMMEDIATE_PERMISSION_KEYS) {
    if (hasPendingIntent(record.permission, key)) {
      writePermission(confirmed, key, readImmediatePermission(record.permission.confirmed, key));
    }
  }

  const nextPermission: PermissionSyncState = {
    ...record.permission,
    confirmed,
  };
  nextDraft.permissions = mergePermissionDraft(
    record.draft.permissions,
    previousServer.permissions,
    remote.permissions,
    nextPermission
  );

  return {
    ...record,
    server: nextServer,
    draft: syncCodexSkip(nextDraft),
    permission: nextPermission,
  };
}

export function applyPatch(profile: PeerProfile, patch: PeerDraftPatch): PeerProfile {
  return syncCodexSkip({
    ...cloneProfile(profile),
    ...(patch.display_name === undefined ? {} : { display_name: patch.display_name }),
    ...(patch.aliases === undefined ? {} : { aliases: [...patch.aliases] }),
    ...(patch.harness_kind === undefined ? {} : { harness_kind: patch.harness_kind }),
    ...(patch.capabilities === undefined ? {} : { capabilities: [...patch.capabilities] }),
    ...(patch.description === undefined ? {} : { description: patch.description }),
    ...(patch.endpoint === undefined ? {} : { endpoint: { ...patch.endpoint } }),
    permissions:
      patch.permissions === undefined
        ? clonePermissions(profile.permissions)
        : { ...clonePermissions(profile.permissions), ...patch.permissions },
  });
}

export function explicitDirtyFields(record: PeerDraftRecord): PeerDraftField[] {
  const fields: PeerDraftField[] = [];
  if (!equalValue(record.draft.display_name, record.server.display_name)) fields.push("display_name");
  if (!equalValue(record.draft.aliases, record.server.aliases)) fields.push("aliases");
  if (!equalValue(record.draft.harness_kind, record.server.harness_kind)) fields.push("harness_kind");
  if (!equalValue(record.draft.capabilities, record.server.capabilities)) fields.push("capabilities");
  if (!equalValue(record.draft.description, record.server.description)) fields.push("description");
  if (!equalValue(record.draft.endpoint, record.server.endpoint)) fields.push("endpoint");

  const draftPermissions = record.draft.permissions;
  const serverPermissions = record.server.permissions;
  const hasExplicitPermissionEdit = (Object.keys(draftPermissions) as Array<keyof PeerPermissions>).some(
    (key) => !isImmediatePermissionKey(key) && !equalValue(draftPermissions[key], serverPermissions[key])
  );
  if (hasExplicitPermissionEdit) fields.push("permissions");
  return fields;
}

function restoreImmediatePermissions(profile: PeerProfile, permission: PermissionSyncState): PeerProfile {
  for (const key of IMMEDIATE_PERMISSION_KEYS) {
    writePermission(
      profile.permissions,
      key,
      lastPendingValue(permission, key) ?? readImmediatePermission(permission.confirmed, key)
    );
  }
  // Unlike the switches, a Codex mode is staged until the whole form is saved.
  return syncCodexSkip(profile);
}

function startNextPermission(record: PeerDraftRecord): PeerDraftRecord {
  if (record.permission.inFlight || record.permission.queue.length === 0) return record;
  const [intent, ...rest] = record.permission.queue;
  const profile = cloneProfile(record.server);
  writePermission(profile.permissions, intent.key, intent.value);
  const request: PermissionWriteRequest = { ...intent, profile };
  return {
    ...record,
    permission: {
      ...record.permission,
      queue: rest,
      inFlight: request,
    },
  };
}

function applyConfirmedPermission(
  record: PeerDraftRecord,
  request: PermissionWriteRequest,
  snapshot: PeerProfile | undefined
): PeerDraftRecord {
  const confirmedValue = snapshot?.permissions[request.key] ?? request.value;
  const nextServer = cloneProfile(record.server);
  writePermission(nextServer.permissions, request.key, confirmedValue);
  const nextConfirmed = clonePermissions(record.permission.confirmed);
  writePermission(nextConfirmed, request.key, confirmedValue);
  const nextPermission: PermissionSyncState = {
    ...record.permission,
    confirmed: nextConfirmed,
    inFlight: null,
  };
  const nextDraft = cloneProfile(record.draft);
  const pending = lastPendingValue(nextPermission, request.key);
  writePermission(nextDraft.permissions, request.key, pending ?? confirmedValue);
  return {
    ...record,
    server: nextServer,
    draft: nextDraft,
    permission: nextPermission,
  };
}

function rollbackPermission(record: PeerDraftRecord, request: PermissionWriteRequest, error: string): PeerDraftRecord {
  const nextPermission: PermissionSyncState = {
    ...record.permission,
    inFlight: null,
    error,
  };
  const nextDraft = cloneProfile(record.draft);
  const pending = lastPendingValue(nextPermission, request.key);
  writePermission(
    nextDraft.permissions,
    request.key,
    pending ?? readImmediatePermission(record.permission.confirmed, request.key)
  );
  return { ...record, draft: nextDraft, permission: nextPermission };
}

function mergeSavedSnapshot(
  record: PeerDraftRecord,
  request: PeerSaveRequest,
  response: PeerProfile
): PeerDraftRecord {
  const nextServer = cloneProfile(record.server);
  for (const field of request.fields) {
    if (field === "permissions") {
      for (const key of Object.keys(response.permissions) as Array<keyof PeerPermissions>) {
        if (!isImmediatePermissionKey(key)) {
          writePermission(nextServer.permissions, key, response.permissions[key]);
        }
      }
      continue;
    }
    (nextServer as unknown as Record<string, unknown>)[field] = cloneProfile(response)[field];
  }
  restoreImmediatePermissions(nextServer, record.permission);

  const nextDraft = cloneProfile(record.draft);
  for (const field of request.fields) {
    if (field === "permissions") {
      for (const key of Object.keys(response.permissions) as Array<keyof PeerPermissions>) {
        if (
          !isImmediatePermissionKey(key) &&
          equalValue(record.draft.permissions[key], request.profile.permissions[key])
        ) {
          writePermission(nextDraft.permissions, key, response.permissions[key]);
        }
      }
      continue;
    }
    if (equalValue(record.draft[field], request.profile[field])) {
      (nextDraft as unknown as Record<string, unknown>)[field] = cloneProfile(response)[field];
    }
  }
  restoreImmediatePermissions(nextDraft, record.permission);

  return {
    ...record,
    server: nextServer,
    draft: nextDraft,
    permission: { ...record.permission, confirmed: clonePermissions(nextServer.permissions) },
    save: null,
    saveError: null,
  };
}

function createRecord(snapshot: PeerProfile): PeerDraftRecord {
  const server = syncCodexSkip(cloneProfile(snapshot));
  return {
    peerId: snapshot.id,
    server,
    draft: cloneProfile(server),
    permission: {
      confirmed: clonePermissions(server.permissions),
      inFlight: null,
      queue: [],
      error: null,
    },
    save: null,
    saveError: null,
  };
}

export function createPeerDraftState(snapshots: readonly PeerProfile[] = []): PeerDraftState {
  const peers: Record<string, PeerDraftRecord> = {};
  for (const snapshot of snapshots) peers[snapshot.id] = createRecord(snapshot);
  return { peers };
}

export function getPeerDraft(state: PeerDraftState, peerId: string): PeerDraftRecord | undefined {
  return state.peers[peerId];
}

/**
 * Pure roster draft reducer. Network and persistence stay outside this model.
 * Consumers inject writers using `permission.inFlight` and `save`, then dispatch
 * the matching success or failure event when the writer completes.
 */
export function reducePeerDraft(state: PeerDraftState, action: PeerDraftAction): PeerDraftState {
  const existing = state.peers[action.type === "hydrate" || action.type === "refresh" ? action.snapshot.id : action.peerId];

  if (action.type === "hydrate") {
    if (!existing) {
      return { peers: { ...state.peers, [action.snapshot.id]: createRecord(action.snapshot) } };
    }
    return { peers: { ...state.peers, [action.snapshot.id]: mergeRefreshedRecord(existing, action.snapshot) } };
  }

  if (action.type === "refresh") {
    if (!existing) {
      return { peers: { ...state.peers, [action.snapshot.id]: createRecord(action.snapshot) } };
    }
    return { peers: { ...state.peers, [action.snapshot.id]: mergeRefreshedRecord(existing, action.snapshot) } };
  }

  if (!existing) return state;
  const record = cloneRecord(existing);

  switch (action.type) {
    case "edit": {
      record.draft = applyPatch(record.draft, action.patch);
      return { peers: { ...state.peers, [record.peerId]: record } };
    }

    case "discard": {
      record.draft = restoreImmediatePermissions(cloneProfile(record.server), record.permission);
      record.save = null;
      record.saveError = null;
      return { peers: { ...state.peers, [record.peerId]: record } };
    }

    case "permissionChanged": {
      if (record.save || record.draft.permissions[action.key] === action.value) {
        return state;
      }
      const intent: PermissionWriteIntent = {
        requestId: nextRequestId(record.peerId, "permission"),
        peerId: record.peerId,
        key: action.key,
        value: action.value,
      };
      record.draft.permissions[action.key] = action.value;
      record.permission = {
        ...record.permission,
        error: null,
        queue: [...record.permission.queue, intent],
      };
      const next = startNextPermission(record);
      return { peers: { ...state.peers, [record.peerId]: next } };
    }

    case "permissionSucceeded": {
      const request = record.permission.inFlight;
      if (!request || request.requestId !== action.requestId) return state;
      const next = startNextPermission(applyConfirmedPermission(record, request, action.snapshot));
      return { peers: { ...state.peers, [record.peerId]: next } };
    }

    case "permissionFailed": {
      const request = record.permission.inFlight;
      if (!request || request.requestId !== action.requestId) return state;
      const next = startNextPermission(rollbackPermission(record, request, action.error));
      return { peers: { ...state.peers, [record.peerId]: next } };
    }

    case "saveRequested": {
      // A full profile captured before the queue drains would undo its writes.
      if (record.permission.inFlight) return state;
      const fields = explicitDirtyFields(record);
      if (fields.length === 0) return state;
      record.save = {
        requestId: nextRequestId(record.peerId, "save"),
        peerId: record.peerId,
        profile: restoreImmediatePermissions(cloneProfile(record.draft), record.permission),
        fields,
      };
      record.saveError = null;
      return { peers: { ...state.peers, [record.peerId]: record } };
    }

    case "saveSucceeded": {
      if (!record.save || record.save.requestId !== action.requestId) return state;
      const next = mergeSavedSnapshot(record, record.save, action.snapshot);
      return { peers: { ...state.peers, [record.peerId]: next } };
    }

    case "saveFailed": {
      if (!record.save || record.save.requestId !== action.requestId) return state;
      record.save = null;
      record.saveError = action.error;
      return { peers: { ...state.peers, [record.peerId]: record } };
    }
  }
}

export function resetPeerDraftRequestIds(): void {
  requestSequence = 0;
}
