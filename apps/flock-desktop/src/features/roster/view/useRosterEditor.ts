import { useLayoutEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { toast } from "sonner";
import { usePreferences } from "../../../PreferencesContext";
import { fmt, type Messages } from "../../../i18n";
import type { CodexPermissionMode, HarnessKind, PeerEndpoint, PeerProfile, PeerStatusSummary } from "../../../types";
import {
  applyPatch,
  createPeerDraftState,
  effectiveCodexPermissionMode,
  explicitDirtyFields,
  getPeerDraft,
  reducePeerDraft,
  type ImmediatePermissionKey,
  type PeerDraftAction,
  type PeerDraftPatch,
} from "../model";
import type { RosterPageProps } from "./RosterPage";

type RosterTab = "local" | "remote" | "cloud";
type LeaveTarget =
  | { type: "tab"; tab: RosterTab }
  | { type: "peer"; id: string }
  | { type: "hub"; hubId: string }
  | { type: "new" };

const DEFAULT_NEW_PEER: PeerProfile = {
  id: "",
  display_name: "",
  aliases: [],
  harness_kind: "remote",
  capabilities: ["chat"],
  description: "",
  endpoint: { kind: "remote", url: "" },
  permissions: {
    can_be_called: true,
    can_initiate: true,
    allow_new_session: true,
    allow_reuse_session: true,
    allowed_callers: null,
    max_autonomous_hops: 8,
    debounce_ms: 2000,
    dispatch_preference: "app_first",
    elicitation_policy: "approve_computer_use",
    skip_permissions: false,
  },
};

function cloneProfile(profile: PeerProfile): PeerProfile {
  return {
    ...profile,
    aliases: profile.aliases ? [...profile.aliases] : [],
    capabilities: [...profile.capabilities],
    endpoint: { ...profile.endpoint },
    permissions: {
      ...profile.permissions,
      allowed_callers: profile.permissions.allowed_callers
        ? [...profile.permissions.allowed_callers]
        : null,
    },
  };
}

function toProfile(peer: PeerStatusSummary): PeerProfile {
  return {
    id: peer.id,
    display_name: peer.display_name,
    aliases: peer.aliases ? [...peer.aliases] : [],
    harness_kind: peer.harness_kind,
    capabilities: [...peer.capabilities],
    description: peer.description,
    endpoint: { ...peer.endpoint },
    permissions: {
      ...peer.permissions,
      allowed_callers: peer.permissions.allowed_callers
        ? [...peer.permissions.allowed_callers]
        : null,
    },
  };
}

function isCloud(peer: { harness_kind: HarnessKind; endpoint: PeerEndpoint }): boolean {
  return peer.endpoint.kind === "cloud_pull" || peer.harness_kind === "cloud";
}

function classifyPeer(peer: { harness_kind: HarnessKind; endpoint: PeerEndpoint }): RosterTab {
  if (isCloud(peer)) return "cloud";
  if (peer.endpoint.kind === "remote" || peer.harness_kind === "remote") return "remote";
  return "local";
}

function normalizeEndpoint(endpoint: PeerEndpoint): PeerEndpoint {
  if (endpoint.kind === "remote") {
    return {
      ...endpoint,
      url: endpoint.url.trim(),
      remote_peer_id: endpoint.remote_peer_id?.trim() || undefined,
      auth_ref: endpoint.auth_ref?.trim() || undefined,
    };
  }
  if (endpoint.kind === "cloud_pull") {
    return {
      ...endpoint,
      node_id: endpoint.node_id?.trim() || undefined,
      token_id: endpoint.token_id?.trim() || undefined,
    };
  }
  return endpoint;
}

export function normalizeProfile(
  profile: PeerProfile,
  peers: PeerStatusSummary[],
  messages: Messages["roster"]
): PeerProfile {
  const aliases = Array.from(new Set((profile.aliases ?? []).map(value => value.trim().replace(/^@+/, "").toLowerCase()).filter(Boolean)));
  const capabilities = Array.from(new Set(profile.capabilities.map(value => value.trim()).filter(Boolean)));
  const callers = Array.from(new Set((profile.permissions.allowed_callers ?? []).map(value => value.trim()).filter(Boolean)));
  const id = profile.id.trim();
  for (const alias of aliases) {
    if (alias === "human" || alias === "all") {
      throw new Error(fmt(messages.aliasReservedError, { alias }));
    }
    if (/\s/.test(alias)) throw new Error(fmt(messages.aliasInvalidError, { alias }));
    if (alias === id.toLowerCase()) throw new Error(messages.aliasSelfError);
    const conflict = peers.find(peer => peer.id !== id && peer.id.toLowerCase() === alias);
    if (conflict) throw new Error(fmt(messages.aliasConflictIdError, { alias, peer: conflict.id }));
    const aliasConflict = peers.find(peer => peer.id !== id && (peer.aliases ?? []).some(item => item.toLowerCase() === alias));
    if (aliasConflict) throw new Error(fmt(messages.aliasConflictPeerError, { alias, peer: aliasConflict.id }));
  }
  if (!id) throw new Error(messages.peerIdPlaceholder);
  if (profile.endpoint.kind === "remote" && !profile.endpoint.url.trim()) {
    throw new Error(messages.remoteUrlRequired);
  }
  return {
    ...cloneProfile(profile),
    id,
    display_name: profile.display_name.trim() || id,
    aliases,
    capabilities,
    description: profile.description.trim(),
    endpoint: normalizeEndpoint(profile.endpoint),
    permissions: {
      ...profile.permissions,
      allowed_callers: callers.length ? callers : null,
      max_autonomous_hops: Math.max(1, Number(profile.permissions.max_autonomous_hops) || 8),
      debounce_ms: Math.max(0, Number(profile.permissions.debounce_ms) || 0),
    },
  };
}

function newPeer(tab: RosterTab) {
  const profile = cloneProfile(DEFAULT_NEW_PEER);
  if (tab === "cloud") {
    profile.harness_kind = "cloud";
    profile.endpoint = { kind: "cloud_pull" };
    profile.permissions.can_be_called = false;
  }
  return profile;
}

function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

function codexPermissionField(
  mode: CodexPermissionMode,
  roster: Messages["roster"] & {
    codexPermissionModeLabel?: string;
    codexPermissionModes?: Partial<Record<CodexPermissionMode, { label: string; desc: string }>>;
  },
  zh: boolean,
  select: (mode: CodexPermissionMode) => void
) {
  const fallback = {
    default: {
      label: zh ? "跟随 Codex 配置" : "Use Codex settings",
      desc: zh ? "沿用 ~/.codex/config.toml，不覆盖任何设置。" : "Use ~/.codex/config.toml without overrides.",
    },
    never: {
      label: zh ? "不询问审批" : "Never ask for approval",
      desc: zh ? "不弹出审批提示，保留原生沙箱。" : "Skip approval prompts but keep the native sandbox.",
    },
    approve_for_me: {
      label: zh ? "自动审查" : "Automatic review",
      desc: zh ? "使用 on-request + auto_review + workspace-write。" : "Use on-request + auto_review + workspace-write.",
    },
    dangerously_bypass: {
      label: zh ? "危险：跳过审批与沙箱" : "Danger: bypass approvals and sandbox",
      desc: zh ? "Codex 可直接执行命令，无需审批且不受沙箱限制。" : "Codex can run commands without approval or sandbox restrictions.",
    },
  } satisfies Record<CodexPermissionMode, { label: string; desc: string }>;
  const options = (Object.keys(fallback) as CodexPermissionMode[]).map(value => {
    const copy = roster.codexPermissionModes?.[value] ?? fallback[value];
    return { value, label: copy.label, description: copy.desc };
  });
  return {
    label: roster.codexPermissionModeLabel ?? (zh ? "Codex 权限模式" : "Codex permission mode"),
    options,
    selected: options.find(option => option.value === mode) ?? options[0],
    onChange(value: string) {
      const option = options.find(item => item.value === value);
      if (option) select(option.value);
    },
  };
}

/** Both entries must use the same writer and the same unsaved-changes guard. */
export function useRosterEditor({
  peers, peerId, onSavePeer, onDeletePeer, onOpenHub,
}: RosterPageProps) {
  const { t, resolvedLocale } = usePreferences();
  const routedPeer = peerId ? peers.find(peer => peer.id === peerId) : undefined;
  const [activeTab, setActiveTab] = useState<RosterTab>(() => routedPeer ? classifyPeer(routedPeer) : "local");
  const [selectedId, setSelectedId] = useState(() =>
    routedPeer?.id ?? peers.find(peer => classifyPeer(peer) === "local")?.id ?? ""
  );
  const [showDetail, setShowDetail] = useState(Boolean(routedPeer));
  const handledPeerId = useRef(routedPeer?.id);
  const [newDraft, setNewDraft] = useState<PeerProfile | null>(null);
  const [newAlias, setNewAlias] = useState("");
  const [newCapability, setNewCapability] = useState("");
  const [pendingLeave, setPendingLeave] = useState<LeaveTarget | null>(null);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [writing, setWriting] = useState(false);
  const writeLock = useRef(false);
  const mounted = useRef(false);
  const [state, setState] = useState(() => createPeerDraftState(peers.map(toProfile)));
  const latest = useRef(state);
  const previousPeers = useRef(peers);

  // Event handlers and promise continuations may run in the same React batch.
  // Read the next intent synchronously, without starting writes in a render/effect.
  function dispatch(action: PeerDraftAction) {
    latest.current = reducePeerDraft(latest.current, action);
    setState(latest.current);
  }

  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  useLayoutEffect(() => {
    if (previousPeers.current === peers) return;
    previousPeers.current = peers;
    latest.current = peers.reduce(
      (previous, peer) => reducePeerDraft(previous, { type: "refresh", snapshot: toProfile(peer) }),
      latest.current
    );
    setState(latest.current);
  }, [peers]);

  const tabCounts = useMemo(() => {
    const counts = { local: 0, remote: 0, cloud: 0 };
    for (const peer of peers) counts[classifyPeer(peer)] += 1;
    return counts;
  }, [peers]);
  const filteredPeers = useMemo(
    () => peers.filter(peer => classifyPeer(peer) === activeTab), [activeTab, peers]
  );
  const selectedPeer = filteredPeers.find(peer => peer.id === selectedId);
  const selectedRecord = selectedId ? getPeerDraft(state, selectedId) : undefined;
  const current = newDraft ?? selectedRecord?.draft ?? (selectedPeer ? toProfile(selectedPeer) : null);
  const isNew = newDraft !== null;
  const immediateBusy = Boolean(selectedRecord?.permission.inFlight);
  const busy = writing || immediateBusy;
  const dirty = Boolean(newAlias.trim() || newCapability.trim()) || (newDraft
    ? JSON.stringify(newDraft) !== JSON.stringify(newPeer(activeTab))
    : Boolean(selectedRecord && explicitDirtyFields(selectedRecord).length));

  function locked() {
    return writeLock.current || Boolean(getPeerDraft(latest.current, selectedId)?.permission.inFlight);
  }

  function updateCurrent(patch: PeerDraftPatch & { id?: string }) {
    if (isNew) {
      setNewDraft(previous => previous && {
        ...applyPatch(previous, patch), id: patch.id ?? previous.id,
      });
    } else if (selectedId) {
      dispatch({ type: "edit", peerId: selectedId, patch });
    }
  }

  const codexPermission = current?.harness_kind === "chatgpt"
    ? codexPermissionField(
        effectiveCodexPermissionMode(current.permissions),
        t.roster,
        resolvedLocale.toLowerCase().startsWith("zh"),
        mode => updateCurrent({ permissions: { codex_permission_mode: mode } })
      )
    : null;

  async function updatePermission(key: ImmediatePermissionKey, value: boolean) {
    if (writeLock.current || pendingLeave || deleteOpen) return;
    if (isNew) {
      updateCurrent({ permissions: { [key]: value } });
      return;
    }
    const id = selectedId;
    const record = getPeerDraft(latest.current, id);
    if (!record || record.save) return;
    dispatch({ type: "permissionChanged", peerId: id, key, value });
    if (record.permission.inFlight) return; // The existing writer drains this intent.
    while (mounted.current) {
      const request = getPeerDraft(latest.current, id)?.permission.inFlight;
      if (!request) return;
      const { requestId, profile } = request;
      try {
        await onSavePeer(profile);
      } catch (error) {
        if (!mounted.current) return;
        const message = errorMessage(error);
        dispatch({ type: "permissionFailed", peerId: id, requestId, error: message });
        toast.error(message);
        continue;
      }
      if (!mounted.current) return;
      dispatch({ type: "permissionSucceeded", peerId: id, requestId, snapshot: profile });
      toast.success(request.key === "skip_permissions"
        ? fmt(request.value ? t.harnesses.skipPermissionsSavedOn : t.harnesses.skipPermissionsSavedOff,
          { name: profile.display_name || id })
        : fmt(t.roster.savedFeedback, { id }));
    }
  }

  function selectPeer(peer: PeerProfile) {
    setActiveTab(classifyPeer(peer));
    setSelectedId(peer.id);
    setShowDetail(true);
  }

  function applyLeaveTarget(target: LeaveTarget) {
    setNewAlias("");
    setNewCapability("");
    if (target.type === "hub") {
      onOpenHub?.(target.hubId);
      return;
    }
    setNewDraft(null);
    if (target.type === "new") {
      setSelectedId("");
      setNewDraft(newPeer(activeTab));
      setShowDetail(true);
    } else if (target.type === "tab") {
      setActiveTab(target.tab);
      setSelectedId(peers.find(peer => classifyPeer(peer) === target.tab)?.id ?? "");
      setShowDetail(false);
    } else {
      const peer = peers.find(item => item.id === target.id);
      if (peer) selectPeer(peer);
    }
  }

  function requestLeave(target: LeaveTarget) {
    if (locked() || pendingLeave || deleteOpen) return;
    handledPeerId.current = peerId;
    if (target.type === "tab" && !isNew && target.tab === activeTab) return;
    if (target.type === "peer" && !isNew && target.id === selectedId) {
      setShowDetail(true);
      return;
    }
    if (dirty) setPendingLeave(target);
    else applyLeaveTarget(target);
  }

  useLayoutEffect(() => {
    if (!peerId) handledPeerId.current = undefined;
    if (busy || pendingLeave || deleteOpen) return;
    // A deep link may arrive before its snapshot. Consume it only once so a
    // later poll cannot undo a manual selection or a "Stay here" decision.
    if (routedPeer && handledPeerId.current !== routedPeer.id) {
      requestLeave({ type: "peer", id: routedPeer.id });
      return;
    }
    if (!isNew && !selectedPeer && !dirty) {
      setSelectedId(filteredPeers[0]?.id ?? "");
    }
  }, [peerId, routedPeer, busy, pendingLeave, deleteOpen, isNew, selectedPeer, dirty, filteredPeers]);

  async function save(target?: LeaveTarget) {
    if (!current || locked() || deleteOpen || (!target && pendingLeave)) return;
    writeLock.current = true;
    setWriting(true);
    try {
      const profile = normalizeProfile({
        ...current,
        aliases: [...(current.aliases ?? []), ...newAlias.split(/[,，]+/)],
        capabilities: [...current.capabilities, newCapability],
      }, peers, t.roster);
      if (isNew) {
        await onSavePeer(profile);
        if (!mounted.current) return;
        dispatch({ type: "hydrate", snapshot: profile });
        setNewDraft(null);
        setNewAlias("");
        setNewCapability("");
        selectPeer(profile);
      } else {
        // Commit staged tags to the local draft. Keep the other fields verbatim
        // until acknowledgement so a rejected write cannot trim the user's input.
        if (newAlias.trim() || newCapability.trim()) {
          dispatch({ type: "edit", peerId: selectedId, patch: {
            aliases: profile.aliases, capabilities: profile.capabilities,
          } });
          setNewAlias("");
          setNewCapability("");
        }
        dispatch({ type: "saveRequested", peerId: selectedId });
        const request = getPeerDraft(latest.current, selectedId)?.save;
        if (request) {
          const { requestId } = request;
          try {
            const payload = normalizeProfile(request.profile, peers, t.roster);
            await onSavePeer(payload);
            if (!mounted.current) return;
            dispatch({ type: "saveSucceeded", peerId: selectedId, requestId, snapshot: payload });
          } catch (error) {
            if (!mounted.current) return;
            dispatch({ type: "saveFailed", peerId: selectedId, requestId, error: errorMessage(error) });
            throw error;
          }
        }
      }
      toast.success(fmt(t.roster.savedFeedback, { id: profile.id }));
      if (target) {
        setPendingLeave(null);
        applyLeaveTarget(target);
      }
    } catch (error) {
      if (mounted.current) toast.error(errorMessage(error));
    } finally {
      writeLock.current = false;
      if (mounted.current) setWriting(false);
    }
  }

  function submit(event: FormEvent) {
    event.preventDefault();
    void save();
  }

  function discardAndContinue() {
    if (!pendingLeave || locked()) return;
    if (selectedId) dispatch({ type: "discard", peerId: selectedId });
    setPendingLeave(null);
    applyLeaveTarget(pendingLeave);
  }

  async function confirmDelete() {
    if (locked() || !selectedId || isNew || pendingLeave || !deleteOpen) return;
    writeLock.current = true;
    setWriting(true);
    try {
      await onDeletePeer(selectedId);
      if (!mounted.current) return;
      setDeleteOpen(false);
      setSelectedId("");
      setShowDetail(false);
    } finally {
      writeLock.current = false;
      if (mounted.current) setWriting(false);
    }
  }

  return {
    activeTab, tabCounts, filteredPeers, selectedId, selectedPeer, selectedRecord, current, isNew,
    showDetail, setShowDetail, newAlias, setNewAlias, newCapability, setNewCapability,
    updateCurrent, updatePermission, codexPermission, writing, busy, submit, deleteOpen, setDeleteOpen, confirmDelete,
    requestLeave,
    leaveDialog: {
      open: pendingLeave !== null,
      busy: writing,
      stay: () => { if (!locked()) setPendingLeave(null); },
      discard: discardAndContinue,
      save: () => { if (pendingLeave) void save(pendingLeave); },
    },
  };
}
