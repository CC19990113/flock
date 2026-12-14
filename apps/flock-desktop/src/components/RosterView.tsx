import React, { useEffect, useMemo, useRef, useState } from "react";
import { Plus, Save, Shield, Trash2, Users } from "lucide-react";
import { toast } from "sonner";
import { api } from "../api";
import { usePreferences } from "../PreferencesContext";
import {
  getHarnessLabel,
  getHarnessMeta,
  getHarnessShortLabel,
  LOCAL_HARNESS_KINDS,
} from "../harnesses";
import { fmt } from "../i18n";
import { MultiSelectDropdown, SelectDropdown, type DropdownOption } from "./Dropdown";
import { PeerAvatar } from "./PeerAvatar";
import { ConfirmDialog } from "./ui/AlertDialog";
import { UiSwitch } from "./ui/Switch";
import type {
  DispatchPreference,
  ElicitationPolicy,
  HarnessDetection,
  HarnessKind,
  PeerProfile,
  PeerStatusSummary,
} from "../types";

interface RosterViewProps {
  peers: PeerStatusSummary[];
  harnesses?: HarnessDetection[];
  onSavePeer: (peer: PeerProfile) => Promise<void>;
  onDeletePeer: (id: string) => Promise<void>;
  peerAvatars?: Record<string, string>;
}

const DEFAULT_NEW_PEER: PeerProfile = {
  id: "",
  display_name: "",
  aliases: [],
  harness_kind: "remote",
  capabilities: ["chat"],
  description: "",
  endpoint: { kind: "remote", url: "http://127.0.0.1:47200" },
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

export const RosterView: React.FC<RosterViewProps> = ({
  peers,
  harnesses,
  onSavePeer,
  onDeletePeer,
  peerAvatars,
}) => {
  const { t } = usePreferences();
  const [selectedId, setSelectedId] = useState<string>("");
  const [draft, setDraft] = useState<PeerProfile | null>(null);
  const [isNew, setIsNew] = useState(false);
  const [newAlias, setNewAlias] = useState("");
  const [newCap, setNewCap] = useState("");
  const [allowedCallers, setAllowedCallers] = useState<string[]>([]);
  const [saving, setSaving] = useState(false);
  const [deleteConfirmOpen, setDeleteConfirmOpen] = useState(false);
  const [fetchedHarnesses, setFetchedHarnesses] = useState<HarnessDetection[]>([]);
  const fallbackFetchedRef = useRef(false);

  useEffect(() => {
    if (harnesses && harnesses.length > 0) return;
    if (fallbackFetchedRef.current) return;
    fallbackFetchedRef.current = true;
    let cancelled = false;
    void api
      .listHarnesses()
      .then((list) => {
        if (!cancelled) setFetchedHarnesses(list);
      })
      .catch(() => {
        // Fallback silently when daemon is unavailable
      });
    return () => {
      cancelled = true;
    };
  }, [harnesses]);

  const effectiveHarnesses =
    harnesses && harnesses.length > 0 ? harnesses : fetchedHarnesses;

  const harnessCapabilitiesByKind = useMemo(() => {
    const map = new Map<
      HarnessKind,
      { supportsGui: boolean; supportsCli: boolean }
    >();
    for (const h of effectiveHarnesses) {
      map.set(getHarnessMeta(h.id).kind, {
        supportsGui: Boolean(h.supports_gui),
        supportsCli: Boolean(h.supports_cli),
      });
    }
    return map;
  }, [effectiveHarnesses]);

  const draftSupportsDualMode = useMemo(() => {
    if (!draft) return false;
    const cap = harnessCapabilitiesByKind.get(draft.harness_kind);
    if (cap) {
      return cap.supportsGui && cap.supportsCli;
    }
    const pref = draft.permissions.dispatch_preference;
    return pref === "app_only" || pref === "cli_only";
  }, [draft, harnessCapabilitiesByKind]);

  const draftSupportsElicitationPolicy =
    draft !== null && getHarnessMeta(draft.harness_kind).kind === "chatgpt";

  const draftSupportsSkipPermissions =
    draft !== null &&
    [
      "antigravity",
      "chatgpt",
      "claude",
      "grok",
      "codebuddy_cn",
      "zcode",
    ].includes(getHarnessMeta(draft.harness_kind).kind);

  const resolveAvatarUrl = (peerId: string, kind: HarnessKind) => {
    if (!peerAvatars) return undefined;
    if (peerAvatars[peerId]) return peerAvatars[peerId];
    const defaultId = getHarnessMeta(kind).defaultPeerId;
    return peerAvatars[defaultId];
  };

  useEffect(() => {
    if (isNew) return;
    if (peers.length === 0) {
      if (selectedId) setSelectedId("");
      return;
    }
    if (!selectedId || !peers.some((p) => p.id === selectedId)) {
      setSelectedId(peers[0].id);
    }
  }, [peers, selectedId, isNew]);

  useEffect(() => {
    if (isNew) return;
    const found = peers.find((p) => p.id === selectedId);
    if (found) {
      const profile: PeerProfile = {
        id: found.id,
        display_name: found.display_name,
        aliases: [...(found.aliases ?? [])],
        harness_kind: found.harness_kind,
        capabilities: [...found.capabilities],
        description: found.description,
        endpoint: found.endpoint,
        permissions: { ...found.permissions },
      };
      setDraft(profile);
      setNewAlias("");
      setAllowedCallers(
        profile.permissions.allowed_callers
          ? [...profile.permissions.allowed_callers]
          : []
      );
    } else {
      setDraft(null);
      setAllowedCallers([]);
    }
  }, [selectedId, peers, isNew]);

  const startNewPeer = () => {
    setIsNew(true);
    setSelectedId("");
    setDraft(structuredClone(DEFAULT_NEW_PEER));
    setNewAlias("");
    setAllowedCallers([]);
  };

  const selectExistingPeer = (id: string) => {
    setIsNew(false);
    setNewAlias("");
    setSelectedId(id);
  };

  const validateSingleAlias = (raw: string, selfId: string): string | null => {
    const cleaned = raw.trim().replace(/^@+/, "").trim().toLowerCase();
    if (!cleaned) return null;
    if (/\s/.test(cleaned)) {
      toast.error(fmt(t.roster.aliasInvalidError, { alias: cleaned }));
      return null;
    }
    if (cleaned === "human" || cleaned === "all") {
      toast.error(fmt(t.roster.aliasReservedError, { alias: cleaned }));
      return null;
    }
    if (selfId && cleaned === selfId.trim().toLowerCase()) {
      toast.error(t.roster.aliasSelfError);
      return null;
    }
    for (const p of peers) {
      if (p.id === selfId) continue;
      if (p.id.toLowerCase() === cleaned) {
        toast.error(fmt(t.roster.aliasConflictIdError, { alias: cleaned, peer: p.id }));
        return null;
      }
      if ((p.aliases ?? []).some((a) => a.trim().toLowerCase() === cleaned)) {
        toast.error(fmt(t.roster.aliasConflictPeerError, { alias: cleaned, peer: p.id }));
        return null;
      }
    }
    return cleaned;
  };

  const addAliases = () => {
    if (!draft || !newAlias.trim()) return;
    const parts = newAlias
      .split(/[,，]+/)
      .map((s) => s.trim())
      .filter(Boolean);
    const current = [...(draft.aliases ?? [])];
    let changed = false;
    for (const part of parts) {
      const valid = validateSingleAlias(part, draft.id.trim());
      if (valid && !current.includes(valid)) {
        current.push(valid);
        changed = true;
      }
    }
    if (changed) {
      setDraft({ ...draft, aliases: current });
    }
    setNewAlias("");
  };

  const removeAlias = (alias: string) => {
    if (!draft) return;
    setDraft({
      ...draft,
      aliases: (draft.aliases ?? []).filter((a) => a !== alias),
    });
  };

  const addCapability = () => {
    const tag = newCap.trim();
    if (!tag || !draft) return;
    if (!draft.capabilities.includes(tag)) {
      setDraft({ ...draft, capabilities: [...draft.capabilities, tag] });
    }
    setNewCap("");
  };

  const removeCapability = (tag: string) => {
    if (!draft) return;
    setDraft({
      ...draft,
      capabilities: draft.capabilities.filter((c) => c !== tag),
    });
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!draft || !draft.id.trim()) return;
    setSaving(true);
    try {
      const callers = Array.from(
        new Set(allowedCallers.map((s) => s.trim()).filter(Boolean))
      );

      const normalizedAliases: string[] = [];
      for (const raw of draft.aliases ?? []) {
        const valid = validateSingleAlias(raw, draft.id.trim());
        if (!valid) {
          setSaving(false);
          return;
        }
        if (!normalizedAliases.includes(valid)) {
          normalizedAliases.push(valid);
        }
      }

      const payload: PeerProfile = {
        ...draft,
        id: draft.id.trim(),
        display_name: draft.display_name.trim() || draft.id.trim(),
        aliases: normalizedAliases,
        permissions: {
          ...draft.permissions,
          allowed_callers: callers.length > 0 ? callers : null,
          max_autonomous_hops: Math.max(1, Number(draft.permissions.max_autonomous_hops) || 8),
          debounce_ms: Math.max(0, Number(draft.permissions.debounce_ms) || 0),
        },
      };

      await onSavePeer(payload);
      setIsNew(false);
      setSelectedId(payload.id);
      toast.success(fmt(t.roster.savedFeedback, { id: payload.id }));
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async () => {
    if (!draft || isNew) return;
    setSaving(true);
    try {
      await onDeletePeer(draft.id);
      setDeleteConfirmOpen(false);
      setDraft(null);
      setSelectedId("");
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const callerOptions: DropdownOption[] = useMemo(
    () =>
      peers
        .filter((p) => !draft || p.id !== draft.id)
        .map((p) => ({
          value: p.id,
          label: p.display_name,
          description: `@${p.id}`,
          icon: (
            <PeerAvatar
              peerId={p.id}
              harnessKind={p.harness_kind}
              avatarUrl={resolveAvatarUrl(p.id, p.harness_kind)}
              size={18}
            />
          ),
        })),
    [peers, draft?.id, peerAvatars]
  );

  const harnessKindOptions: DropdownOption[] = useMemo(
    () =>
      [...LOCAL_HARNESS_KINDS, "remote" as HarnessKind].map((kind) => ({
        value: kind,
        label: getHarnessLabel(t, kind),
        description: kind,
        icon: (
          <PeerAvatar
            peerId={getHarnessMeta(kind).defaultPeerId}
            harnessKind={kind}
            avatarUrl={resolveAvatarUrl(getHarnessMeta(kind).defaultPeerId, kind)}
            size={18}
          />
        ),
      })),
    [t, peerAvatars]
  );

  return (
    <div className="split-view">
      {/* Peer Roster List */}
      <aside className="list-pane">
        <div className="pane-header">
          <span>{fmt(t.roster.peersHeading, { count: peers.length })}</span>
          <button type="button" className="btn btn-sm" onClick={startNewPeer}>
            <Plus size={13} />
            {t.roster.addBtn}
          </button>
        </div>
        <div className="scroll-list">
          {peers.map((peer) => {
            const meta = getHarnessMeta(peer.harness_kind);
            return (
              <button
                key={peer.id}
                type="button"
                className={`list-row ${!isNew && selectedId === peer.id ? "active" : ""}`}
                onClick={() => selectExistingPeer(peer.id)}
              >
                <div className="list-row-top">
                  <span className="list-row-title" style={{ display: "flex", alignItems: "center", gap: 6 }}>
                    <span className={`dot ${peer.online ? "green" : "gray"}`} />
                    {peer.display_name}
                  </span>
                  <div style={{ display: "flex", alignItems: "center", gap: 4 }}>
                    {peer.inbound_mode === "pull_inbox" && (
                      <span
                        className="pill"
                        style={{
                          fontSize: 10,
                          padding: "1px 6px",
                          background: "rgba(245, 158, 11, 0.14)",
                          color: "#d97706",
                        }}
                      >
                        Pull-Inbox
                      </span>
                    )}
                    {peer.permissions.skip_permissions && (
                      <span
                        className="pill"
                        style={{
                          fontSize: 10,
                          padding: "1px 6px",
                          background: "rgba(245, 158, 11, 0.14)",
                          color: "#d97706",
                        }}
                      >
                        {t.roster.skipPermissionsBadge}
                      </span>
                    )}
                    <span className={`pill ${meta.tone}`}>
                      {getHarnessShortLabel(t, peer.harness_kind)}
                    </span>
                  </div>
                </div>
                <div className="list-row-sub">
                  <span className="mono">
                    @{peer.id}
                    {peer.aliases && peer.aliases.length > 0
                      ? ` · ${peer.aliases.join(", ")}`
                      : ""}
                  </span>
                  <span>
                    {fmt(t.roster.peerSubStats, {
                      sessions: peer.active_sessions,
                      queued: peer.queued_deliveries,
                    })}
                  </span>
                </div>
              </button>
            );
          })}
        </div>
      </aside>

      {/* Profile & Permissions Editor (Communication-Only) */}
      <section className="page-scroll">
        {!draft ? (
          <div key="__empty__" className="empty-state detail-stage">
            <Users size={26} />
            <div style={{ fontWeight: 600 }}>{t.roster.emptyTitle}</div>
            <div>{t.roster.emptyDesc}</div>
          </div>
        ) : (
          <form
            key={isNew ? "__new__" : selectedId || "__draft__"}
            className="detail-stage"
            onSubmit={handleSave}
            style={{ display: "flex", flexDirection: "column", gap: 16 }}
          >
            <div className="card">
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  justifyContent: "space-between",
                  flexWrap: "wrap",
                  gap: 10,
                  marginBottom: 14,
                }}
              >
                <div>
                  <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                    <span style={{ fontSize: "var(--text-lg)", fontWeight: 650 }}>
                      {isNew ? t.roster.newPeerTitle : draft.display_name}
                    </span>
                    <span className={`pill ${getHarnessMeta(draft.harness_kind).tone}`}>
                      {getHarnessLabel(t, draft.harness_kind)}
                    </span>
                  </div>
                  <div className="mono" style={{ color: "var(--text-muted)" }}>
                    @{draft.id || "new-peer"} · {draft.harness_kind}
                  </div>
                </div>
                <div style={{ display: "flex", gap: 8 }}>
                  {!isNew && (
                    <button
                      type="button"
                      className="btn btn-danger btn-sm"
                      onClick={() => setDeleteConfirmOpen(true)}
                      disabled={saving}
                    >
                      <Trash2 size={13} />
                      {t.roster.deleteBtn}
                    </button>
                  )}
                  <button
                    type="submit"
                    className="btn btn-primary btn-sm"
                    disabled={saving || !draft.id.trim()}
                  >
                    <Save size={13} />
                    {saving ? t.roster.savingBtn : t.roster.saveBtn}
                  </button>
                </div>
              </div>

              <div className="form-grid">
                <label className="field">
                  <span className="field-label">{t.roster.peerIdLabel}</span>
                  <input
                    className="input mono"
                    value={draft.id}
                    disabled={!isNew}
                    placeholder={t.roster.peerIdPlaceholder}
                    onChange={(e) => setDraft({ ...draft, id: e.target.value })}
                  />
                </label>

                <label className="field">
                  <span className="field-label">{t.roster.displayNameLabel}</span>
                  <input
                    className="input"
                    value={draft.display_name}
                    placeholder={t.roster.displayNamePlaceholder}
                    onChange={(e) =>
                      setDraft({ ...draft, display_name: e.target.value })
                    }
                  />
                </label>

                {isNew && (
                  <div className="field full">
                    <span className="field-label">{t.roster.harnessKindLabel}</span>
                    <SelectDropdown
                      value={draft.harness_kind}
                      options={harnessKindOptions}
                      ariaLabel={t.roster.harnessKindLabel}
                      onChange={(val) => {
                        const kind = val as HarnessKind;
                        setDraft({
                          ...draft,
                          harness_kind: kind,
                          endpoint:
                            kind === "remote"
                              ? { kind: "remote", url: "http://127.0.0.1:47200" }
                              : { kind: "local" },
                        });
                      }}
                    />
                  </div>
                )}

                <label className="field full">
                  <span className="field-label">{t.roster.descriptionLabel}</span>
                  <input
                    className="input"
                    value={draft.description}
                    placeholder={t.roster.descriptionPlaceholder}
                    onChange={(e) =>
                      setDraft({ ...draft, description: e.target.value })
                    }
                  />
                </label>

                <div className="field full">
                  <span className="field-label">{t.roster.aliasesLabel}</span>
                  {(draft.aliases ?? []).length > 0 && (
                    <div className="tag-list">
                      {(draft.aliases ?? []).map((alias) => (
                        <span key={alias} className="tag-chip mono">
                          {alias}
                          <button
                            type="button"
                            className="tag-remove"
                            onClick={() => removeAlias(alias)}
                            aria-label={fmt(t.roster.removeAliasAria, { alias })}
                          >
                            ×
                          </button>
                        </span>
                      ))}
                    </div>
                  )}
                  <div style={{ display: "flex", gap: 8, marginTop: 4 }}>
                    <input
                      className="input mono"
                      style={{ flex: 1 }}
                      value={newAlias}
                      placeholder={t.roster.aliasPlaceholder}
                      onChange={(e) => setNewAlias(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          addAliases();
                        }
                      }}
                    />
                    <button type="button" className="btn" onClick={addAliases}>
                      {t.roster.addAliasBtn}
                    </button>
                  </div>
                  <span className="field-hint">{t.roster.aliasesHint}</span>
                </div>

                <div className="field full">
                  <span className="field-label">{t.roster.capabilitiesLabel}</span>
                  <div className="tag-list">
                    {draft.capabilities.map((cap) => (
                      <span key={cap} className="tag-chip">
                        {cap}
                        <button
                          type="button"
                          className="tag-remove"
                          onClick={() => removeCapability(cap)}
                          aria-label={fmt(t.roster.removeCapabilityAria, { cap })}
                        >
                          ×
                        </button>
                      </span>
                    ))}
                  </div>
                  <div style={{ display: "flex", gap: 8, marginTop: 4 }}>
                    <input
                      className="input"
                      style={{ flex: 1 }}
                      value={newCap}
                      placeholder={t.roster.capabilityPlaceholder}
                      onChange={(e) => setNewCap(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          addCapability();
                        }
                      }}
                    />
                    <button type="button" className="btn" onClick={addCapability}>
                      {t.roster.addTagBtn}
                    </button>
                  </div>
                </div>
              </div>
            </div>

            {/* Communication Permissions Card */}
            <div className="card">
              <div
                style={{
                  display: "flex",
                  alignItems: "center",
                  gap: 8,
                  fontWeight: 650,
                  marginBottom: 12,
                }}
              >
                <Shield size={15} />
                <span>{t.roster.permissionsHeading}</span>
              </div>

              <div className="toggle-grid" style={{ marginBottom: 14 }}>
                <label className="toggle-row">
                  <div>
                    <div style={{ fontWeight: 600 }}>{t.roster.canBeCalledTitle}</div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {t.roster.canBeCalledDesc}
                    </div>
                  </div>
                  <UiSwitch
                    checked={draft.permissions.can_be_called}
                    onCheckedChange={(checked) =>
                      setDraft({
                        ...draft,
                        permissions: {
                          ...draft.permissions,
                          can_be_called: checked,
                        },
                      })
                    }
                  />
                </label>

                <label className="toggle-row">
                  <div>
                    <div style={{ fontWeight: 600 }}>{t.roster.canInitiateTitle}</div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {t.roster.canInitiateDesc}
                    </div>
                  </div>
                  <UiSwitch
                    checked={draft.permissions.can_initiate}
                    onCheckedChange={(checked) =>
                      setDraft({
                        ...draft,
                        permissions: {
                          ...draft.permissions,
                          can_initiate: checked,
                        },
                      })
                    }
                  />
                </label>

                <label className="toggle-row">
                  <div>
                    <div style={{ fontWeight: 600 }}>{t.roster.allowNewSessionTitle}</div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {t.roster.allowNewSessionDesc}
                    </div>
                  </div>
                  <UiSwitch
                    checked={draft.permissions.allow_new_session}
                    onCheckedChange={(checked) =>
                      setDraft({
                        ...draft,
                        permissions: {
                          ...draft.permissions,
                          allow_new_session: checked,
                        },
                      })
                    }
                  />
                </label>

                <label className="toggle-row">
                  <div>
                    <div style={{ fontWeight: 600 }}>{t.roster.allowReuseSessionTitle}</div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {t.roster.allowReuseSessionDesc}
                    </div>
                  </div>
                  <UiSwitch
                    checked={draft.permissions.allow_reuse_session}
                    onCheckedChange={(checked) =>
                      setDraft({
                        ...draft,
                        permissions: {
                          ...draft.permissions,
                          allow_reuse_session: checked,
                        },
                      })
                    }
                  />
                </label>

                {draftSupportsSkipPermissions && (
                  <label className="toggle-row">
                    <div>
                      <div style={{ fontWeight: 600 }}>{t.roster.skipPermissionsTitle}</div>
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                        {fmt(t.roster.skipPermissionsDesc, {
                          flags:
                            t.roster.skipPermissionsFlags[
                              getHarnessMeta(draft.harness_kind).kind
                            ] ?? "--dangerously-skip-permissions",
                        })}
                      </div>
                    </div>
                    <UiSwitch
                      checked={Boolean(draft.permissions.skip_permissions)}
                      onCheckedChange={(checked) =>
                        setDraft({
                          ...draft,
                          permissions: {
                            ...draft.permissions,
                            skip_permissions: checked,
                          },
                        })
                      }
                    />
                  </label>
                )}
              </div>

              <div className="form-grid">
                <label className="field">
                  <span className="field-label">{t.roster.maxHopsLabel}</span>
                  <input
                    type="number"
                    min={1}
                    max={64}
                    className="input mono"
                    value={draft.permissions.max_autonomous_hops}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        permissions: {
                          ...draft.permissions,
                          max_autonomous_hops: Number(e.target.value),
                        },
                      })
                    }
                  />
                </label>

                <label className="field">
                  <span className="field-label">{t.roster.debounceLabel}</span>
                  <input
                    type="number"
                    min={0}
                    step={250}
                    className="input mono"
                    value={draft.permissions.debounce_ms}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        permissions: {
                          ...draft.permissions,
                          debounce_ms: Number(e.target.value),
                        },
                      })
                    }
                  />
                </label>

                {draftSupportsDualMode && (
                  <div className="field full">
                    <span className="field-label">{t.harnesses.dispatchModeLabel}</span>
                    <SelectDropdown
                      value={draft.permissions.dispatch_preference ?? "app_first"}
                      options={[
                        { value: "app_first", label: t.harnesses.dispatchModes.app_first },
                        { value: "app_only", label: t.harnesses.dispatchModes.app_only },
                        { value: "cli_only", label: t.harnesses.dispatchModes.cli_only },
                      ]}
                      onChange={(val) =>
                        setDraft({
                          ...draft,
                          permissions: {
                            ...draft.permissions,
                            dispatch_preference: val as DispatchPreference,
                          },
                        })
                      }
                      ariaLabel={t.harnesses.dispatchModeLabel}
                    />
                  </div>
                )}

                {draftSupportsElicitationPolicy && (
                  <div className="field full">
                    <span className="field-label">{t.roster.elicitationPolicyLabel}</span>
                    <SelectDropdown
                      value={draft.permissions.elicitation_policy ?? "approve_computer_use"}
                      options={[
                        {
                          value: "approve_computer_use",
                          label: t.roster.elicitationPolicies.approve_computer_use.label,
                          description: t.roster.elicitationPolicies.approve_computer_use.desc,
                        },
                        {
                          value: "approve_all",
                          label: t.roster.elicitationPolicies.approve_all.label,
                          description: t.roster.elicitationPolicies.approve_all.desc,
                        },
                        {
                          value: "deny_all",
                          label: t.roster.elicitationPolicies.deny_all.label,
                          description: t.roster.elicitationPolicies.deny_all.desc,
                        },
                      ]}
                      onChange={(val) =>
                        setDraft({
                          ...draft,
                          permissions: {
                            ...draft.permissions,
                            elicitation_policy: val as ElicitationPolicy,
                          },
                        })
                      }
                      ariaLabel={t.roster.elicitationPolicyLabel}
                    />
                    <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {t.roster.elicitationPolicyHint}
                    </span>
                  </div>
                )}

                <div className="field full">
                  <span className="field-label">{t.roster.allowedCallersLabel}</span>
                  <MultiSelectDropdown
                    values={allowedCallers}
                    options={callerOptions}
                    onChange={setAllowedCallers}
                    placeholder={t.roster.allowedCallersPlaceholder}
                    emptyText={t.roster.allowedCallersEmpty}
                    clearLabel={t.roster.clearSelection}
                    ariaLabel={t.roster.allowedCallersLabel}
                  />
                </div>
              </div>
            </div>
          </form>
        )}
      </section>

      <ConfirmDialog
        open={deleteConfirmOpen && draft !== null && !isNew}
        onOpenChange={setDeleteConfirmOpen}
        title={t.roster.deletePeerTitle}
        description={
          draft
            ? fmt(t.roster.deletePeerConfirm, { id: draft.id })
            : ""
        }
        confirmLabel={t.roster.deleteBtn}
        cancelLabel={t.roster.cancel}
        destructive
        busy={saving}
        onConfirm={handleDelete}
      />
    </div>
  );
};
