import React, { useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle, BookOpen, Plus, Save, Shield, Trash2, Users } from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../api";
import { usePreferences } from "../PreferencesContext";
import {
  getHarnessLabel,
  getHarnessMeta,
  getHarnessShortLabel,
  LOCAL_HARNESS_KINDS,
  resolvePeerHarnessKind,
} from "../harnesses";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { MultiSelectDropdown, SelectDropdown, type DropdownOption } from "./Dropdown";
import { PeerAvatar } from "./PeerAvatar";
import { ConfirmDialog } from "./ui/AlertDialog";
import { UiSwitch } from "./ui/Switch";
import type { ImmediatePermissionKey as BooleanPermissionKey } from "../features/roster/model";
import { useRosterEditor } from "../features/roster/view/useRosterEditor";
import { RosterLeaveDialog } from "../features/roster/view/RosterLeaveDialog";
import {
  getRosterDocsOverviewUrl,
  getRosterViewMessages,
} from "../features/roster/view/messages";
import type {
  DispatchPreference,
  ElicitationPolicy,
  HarnessDetection,
  HarnessKind,
  PeerEndpoint,
  PeerProfile,
  PeerStatusSummary,
} from "../types";

interface RosterViewProps {
  peers: PeerStatusSummary[];
  peerId?: string;
  harnesses?: HarnessDetection[];
  onSavePeer: (peer: PeerProfile) => Promise<void>;
  onDeletePeer: (id: string) => Promise<void>;
  peerAvatars?: Record<string, string>;
}

function isCloudPullEndpoint(peer: {
  harness_kind: HarnessKind;
  endpoint: PeerEndpoint;
}): boolean {
  return peer.endpoint.kind === "cloud_pull" || peer.harness_kind === "cloud";
}

export const RosterView: React.FC<RosterViewProps> = ({
  peers,
  peerId,
  harnesses,
  onSavePeer,
  onDeletePeer,
  peerAvatars,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const rm = getRosterViewMessages(resolvedLocale);
  const docsUrl = getRosterDocsOverviewUrl(resolvedLocale);
  const {
    activeTab, selectedId, selectedPeer, filteredPeers, tabCounts, current: draft, selectedRecord, isNew,
    newAlias, setNewAlias, newCapability: newCap, setNewCapability: setNewCap,
    updateCurrent, updatePermission,
    busy, writing: saving, submit: handleSave, confirmDelete: handleDelete,
    deleteOpen: deleteConfirmOpen, setDeleteOpen: setDeleteConfirmOpen,
    requestLeave, leaveDialog,
  } = useRosterEditor({ peers, peerId, onSavePeer, onDeletePeer });
  const allowedCallers = draft?.permissions.allowed_callers ?? [];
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

  // Note: kimi is intentionally excluded because --prompt and --yolo/--auto are mutually exclusive; pi uses zero-interference -p mode without skip flags
  const draftSupportsSkipPermissions =
    draft !== null &&
    [
      "antigravity",
      "chatgpt",
      "claude",
      "grok",
      "codebuddy_cn",
      "zcode",
      "qoder",
    ].includes(getHarnessMeta(draft.harness_kind).kind);

  const resolveAvatarUrl = (peerId: string, kind: HarnessKind) => {
    if (!peerAvatars) return undefined;
    if (peerAvatars[peerId]) return peerAvatars[peerId];
    const defaultId = getHarnessMeta(kind).defaultPeerId;
    return peerAvatars[defaultId];
  };

  const draftIsCloudPull = draft !== null && isCloudPullEndpoint(draft);
  const selectedCloudPeer = useMemo(() => {
    if (!draft || isNew) return undefined;
    const found = peers.find((p) => p.id === draft.id);
    return found && isCloudPullEndpoint(found) ? found : undefined;
  }, [peers, draft, isNew]);
  const selectedInboundMode = selectedPeer?.inbound_mode;
  const selectedInboundLabel = selectedInboundMode ? rm.inboundMode[selectedInboundMode] : undefined;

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
      updateCurrent({ aliases: current });
    }
    setNewAlias("");
  };

  const removeAlias = (alias: string) => {
    if (!draft) return;
    updateCurrent({
      aliases: (draft.aliases ?? []).filter((a) => a !== alias),
    });
  };

  const addCapability = () => {
    const tag = newCap.trim();
    if (!tag || !draft) return;
    if (!draft.capabilities.includes(tag)) {
      updateCurrent({ capabilities: [...draft.capabilities, tag] });
    }
    setNewCap("");
  };

  const removeCapability = (tag: string) => {
    if (!draft) return;
    updateCurrent({
      capabilities: draft.capabilities.filter((c) => c !== tag),
    });
  };

  const callerOptions: DropdownOption[] = useMemo(
    () =>
      peers
        .filter((p) => !draft || p.id !== draft.id)
        .map((p) => {
          const visKind = resolvePeerHarnessKind(p.id, peers);
          return {
            value: p.id,
            label: p.display_name,
            description: `@${p.id}`,
            icon: (
              <PeerAvatar
                peerId={p.id}
                harnessKind={visKind}
                avatarUrl={resolveAvatarUrl(p.id, visKind)}
                size={18}
              />
            ),
          };
        }),
    [peers, draft?.id, peerAvatars]
  );

  const harnessKindOptions: DropdownOption[] = useMemo(
    () =>
      [...LOCAL_HARNESS_KINDS, "remote" as HarnessKind, "cloud" as HarnessKind].map((kind) => ({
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

  const emptyTabText =
    activeTab === "local"
      ? t.roster.emptyTabLocal
      : activeTab === "remote"
        ? t.roster.emptyTabRemote
        : t.roster.emptyTabCloud;

  return (
    <div className="split-view roster-split-view">
      {/* Peer Roster List */}
      <aside className="list-pane">
        <div className="pane-header">
          <span>{fmt(t.roster.peersHeading, { count: peers.length })}</span>
          <button type="button" className="btn btn-sm" disabled={busy} onClick={() => requestLeave({ type: "new" })}>
            <Plus size={13} />
            {t.roster.addBtn}
          </button>
        </div>
        <div className="roster-tabs" role="tablist" aria-label={t.roster.tabsAria}>
          {(
            [
              { id: "local" as const, label: t.roster.tabLocal, count: tabCounts.local },
              { id: "remote" as const, label: t.roster.tabRemote, count: tabCounts.remote },
              { id: "cloud" as const, label: t.roster.tabCloud, count: tabCounts.cloud },
            ]
          ).map((tab) => {
            const active = activeTab === tab.id;
            return (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={active}
                className={`roster-tab-btn ${active ? "active" : ""}`}
                disabled={busy}
                onClick={() => requestLeave({ type: "tab", tab: tab.id })}
              >
                <span>{tab.label}</span>
                <span className="roster-tab-count">{tab.count}</span>
              </button>
            );
          })}
        </div>
        <div className="scroll-list">
          {filteredPeers.length === 0 ? (
            <div className="roster-tab-empty">{emptyTabText}</div>
          ) : (
            filteredPeers.map((peer) => {
            const visualKind = resolvePeerHarnessKind(peer.id, peers);
            const meta = getHarnessMeta(visualKind);
            const isCloudPeer = isCloudPullEndpoint(peer);
            const peerBusy =
              Boolean(peer.busy) || (peer.unacked_deliveries ?? 0) > 0;
            const inboundMode = peer.inbound_mode;
            const inboundLabel = inboundMode ? rm.inboundMode[inboundMode] : undefined;
            return (
              <button
                key={peer.id}
                type="button"
                className={`list-row ${!isNew && selectedId === peer.id ? "active" : ""}`}
                disabled={busy}
                onClick={() => requestLeave({ type: "peer", id: peer.id })}
              >
                <div className="list-row-top">
                  <span className="list-row-title" style={{ display: "flex", alignItems: "center", gap: 6 }}>
                    <span className={`dot ${peer.online ? "green" : "gray"}`} />
                    <PeerAvatar
                      peerId={peer.id}
                      harnessKind={visualKind}
                      avatarUrl={resolveAvatarUrl(peer.id, visualKind)}
                      size={20}
                    />
                    {peer.display_name}
                  </span>
                  <div style={{ display: "flex", alignItems: "center", gap: 4, flexWrap: "wrap", justifyContent: "flex-end" }}>
                    {inboundLabel && (
                      <span
                        className={`pill ${inboundMode === "push_gui" ? "green" : inboundMode === "push_cli" ? "blue" : "amber"}`}
                        data-inbound-mode={inboundMode}
                        title={inboundMode}
                        style={{
                          fontSize: 10,
                          padding: "1px 6px",
                        }}
                      >
                        {inboundLabel}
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
                    {peer.endpoint.kind === "remote" && (
                      <span className="pill teal" style={{ fontSize: 10, padding: "1px 6px" }}>
                        {t.roster.remoteBadge}
                      </span>
                    )}
                    {isCloudPeer && (
                      <span
                        className="pill"
                        style={{
                          fontSize: 10,
                          padding: "1px 6px",
                          background: "rgba(245, 158, 11, 0.14)",
                          color: "#d97706",
                        }}
                      >
                        {t.roster.cloudBadge}
                      </span>
                    )}
                    {isCloudPeer && peerBusy && (
                      <span className="pill amber" style={{ fontSize: 10, padding: "1px 6px" }}>
                        {t.roster.cloudBusyBadge}
                        {(peer.unacked_deliveries ?? 0) > 0
                          ? ` · ${fmt(t.roster.cloudUnackedLabel, {
                              count: peer.unacked_deliveries ?? 0,
                            })}`
                          : ""}
                      </span>
                    )}
                    {(peer.stalled_sessions ?? 0) > 0 && (
                      <span className="pill red" style={{ fontSize: 10, padding: "1px 6px" }}>
                        {fmt(t.roster.stalledBadge, {
                          count: peer.stalled_sessions ?? 0,
                        })}
                      </span>
                    )}
                    {(peer.remote_waiting_deliveries ?? 0) > 0 && (
                      <span className="pill amber" style={{ fontSize: 10, padding: "1px 6px" }}>
                        {fmt(t.roster.remoteWaitingBadge, {
                          count: peer.remote_waiting_deliveries ?? 0,
                        })}
                      </span>
                    )}
                    <span className={`pill ${meta.tone}`}>
                      {getHarnessShortLabel(t, visualKind)}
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
                    {isCloudPeer && peer.last_poll_at
                      ? fmt(t.roster.cloudLastPollLabel, {
                          time: formatDateTime(peer.last_poll_at, resolvedLocale),
                        })
                      : fmt(t.roster.peerSubStats, {
                          sessions: peer.active_sessions,
                          queued: peer.queued_deliveries,
                        })}
                  </span>
                </div>
              </button>
            );
          })
          )}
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
                    <span className={`pill ${getHarnessMeta(draft.harness_kind === "remote" && draft.endpoint.kind === "remote" && draft.endpoint.remote_harness_kind ? draft.endpoint.remote_harness_kind : draft.harness_kind).tone}`}>
                      {getHarnessLabel(t, draft.harness_kind === "remote" && draft.endpoint.kind === "remote" && draft.endpoint.remote_harness_kind ? draft.endpoint.remote_harness_kind : draft.harness_kind)}
                    </span>
                    {draft.endpoint.kind === "remote" && (
                      <span className="pill teal">{t.roster.remoteBadge}</span>
                    )}
                    {selectedInboundLabel && selectedInboundMode && (
                      <span
                        className={`pill ${selectedInboundMode === "push_gui" ? "green" : selectedInboundMode === "push_cli" ? "blue" : "amber"}`}
                        data-inbound-mode={selectedInboundMode}
                        title={selectedInboundMode}
                      >
                        {selectedInboundLabel}
                      </span>
                    )}
                    {draftIsCloudPull && (
                      <span
                        className="pill"
                        style={{
                          background: "rgba(245, 158, 11, 0.14)",
                          color: "#d97706",
                        }}
                      >
                        {t.roster.cloudBadge}
                      </span>
                    )}
                  </div>
                  <div className="mono" style={{ color: "var(--text-muted)" }}>
                    @{draft.id || "new-peer"} · {draft.harness_kind}
                  </div>
                </div>
                <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
                  <a
                    href={docsUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                    onClick={handleExternalLinkClick}
                    className="pill slate"
                    style={{
                      display: "inline-flex",
                      alignItems: "center",
                      gap: 4,
                      fontSize: 11,
                      textDecoration: "none",
                      color: "var(--accent)",
                    }}
                  >
                    <BookOpen size={11} aria-hidden="true" />
                    {rm.docsLinkLabel}
                  </a>
                  {!isNew && (
                    <button
                      type="button"
                      className="btn btn-danger btn-sm"
                      onClick={() => setDeleteConfirmOpen(true)}
                      disabled={busy}
                    >
                      <Trash2 size={13} />
                      {t.roster.deleteBtn}
                    </button>
                  )}
                  <button
                    type="submit"
                    className="btn btn-primary btn-sm"
                    disabled={busy || !draft.id.trim()}
                  >
                    <Save size={13} />
                    {saving ? t.roster.savingBtn : t.roster.saveBtn}
                  </button>
                </div>
              </div>

              {selectedRecord?.permission.error && <div role="alert">{selectedRecord.permission.error}</div>}
              {selectedRecord?.saveError && <div role="alert">{selectedRecord.saveError}</div>}

              {draftIsCloudPull && (
                <div
                  role="alert"
                  style={{
                    marginBottom: 14,
                    padding: 10,
                    borderRadius: 8,
                    border: "1px solid var(--amber)",
                    background: "var(--amber-soft)",
                    display: "flex",
                    flexDirection: "column",
                    gap: 4,
                  }}
                >
                  <div
                    style={{
                      display: "flex",
                      alignItems: "center",
                      gap: 6,
                      fontWeight: 650,
                      fontSize: "var(--text-sm)",
                    }}
                  >
                    <AlertTriangle size={14} />
                    <span>{t.roster.cloudWarningTitle}</span>
                  </div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
                    {t.roster.cloudWarningDesc}
                  </div>
                </div>
              )}

              {selectedCloudPeer && (
                <div
                  style={{
                    marginBottom: 14,
                    padding: 10,
                    borderRadius: 8,
                    background: "var(--bg-subtle)",
                    display: "flex",
                    flexDirection: "column",
                    gap: 6,
                    fontSize: "var(--text-xs)",
                  }}
                >
                  <div style={{ fontWeight: 650, color: "var(--text-secondary)" }}>
                    {t.roster.cloudStatusTitle}
                  </div>
                  <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                    <span className={`pill ${selectedCloudPeer.online ? "green" : "slate"}`}>
                      {selectedCloudPeer.online
                        ? t.roster.cloudStatusOnline
                        : t.roster.cloudStatusOffline}
                    </span>
                    {(selectedCloudPeer.busy ||
                      (selectedCloudPeer.unacked_deliveries ?? 0) > 0) && (
                      <span className="pill amber">
                        {t.roster.cloudBusyBadge}
                        {(selectedCloudPeer.unacked_deliveries ?? 0) > 0
                          ? ` · ${fmt(t.roster.cloudUnackedLabel, {
                              count: selectedCloudPeer.unacked_deliveries ?? 0,
                            })}`
                          : ""}
                      </span>
                    )}
                    <span style={{ color: "var(--text-muted)" }}>
                      {selectedCloudPeer.last_poll_at
                        ? fmt(t.roster.cloudLastPollLabel, {
                            time: formatDateTime(
                              selectedCloudPeer.last_poll_at,
                              resolvedLocale
                            ),
                          })
                        : t.roster.cloudNeverPolled}
                    </span>
                  </div>
                </div>
              )}

              {!isNew &&
                draft.endpoint.kind === "remote" &&
                Boolean(draft.endpoint.remote_hub_id) && (
                  <div
                    style={{
                      marginBottom: 14,
                      padding: 10,
                      borderRadius: 8,
                      background: "var(--bg-subtle)",
                      display: "flex",
                      flexDirection: "column",
                      gap: 4,
                      fontSize: "var(--text-xs)",
                    }}
                  >
                    <div style={{ fontWeight: 650, color: "var(--text-secondary)" }}>
                      {t.roster.remoteEndpointTitle}
                    </div>
                    <div className="mono" style={{ display: "flex", flexWrap: "wrap", gap: 12 }}>
                      {draft.endpoint.remote_hub_id && (
                        <span>
                          {t.roster.remoteHubIdLabel}: {draft.endpoint.remote_hub_id}
                        </span>
                      )}
                      {draft.endpoint.remote_peer_id && (
                        <span>
                          {t.roster.remotePeerIdLabel}: {draft.endpoint.remote_peer_id}
                        </span>
                      )}
                      <span>
                        {t.roster.remoteUrlLabel}: {draft.endpoint.url}
                      </span>
                      {draft.endpoint.auth_ref && (
                        <span>
                          {t.roster.remoteAuthRefLabel}:{" "}
                          {draft.endpoint.auth_ref === "***"
                            ? t.roster.remoteAuthConfiguredValue
                            : draft.endpoint.auth_ref}
                        </span>
                      )}
                    </div>
                  </div>
                )}

              <div className="form-grid">
                <label className="field">
                  <span className="field-label">{t.roster.peerIdLabel}</span>
                  <input
                    className="input mono"
                    value={draft.id}
                    disabled={!isNew}
                    placeholder={t.roster.peerIdPlaceholder}
                    onChange={(e) => updateCurrent({ id: e.target.value })}
                  />
                </label>

                <label className="field">
                  <span className="field-label">{t.roster.displayNameLabel}</span>
                  <input
                    className="input"
                    value={draft.display_name}
                    placeholder={t.roster.displayNamePlaceholder}
                    onChange={(e) =>
                      updateCurrent({ display_name: e.target.value })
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
                        let nextEndpoint: PeerEndpoint;
                        if (kind === "cloud") {
                          nextEndpoint =
                            draft.endpoint.kind === "cloud_pull"
                              ? draft.endpoint
                              : { kind: "cloud_pull" };
                        } else if (kind === "remote") {
                          nextEndpoint =
                            draft.endpoint.kind === "remote"
                              ? draft.endpoint
                              : { kind: "remote", url: "" };
                        } else {
                          nextEndpoint = { kind: "local" };
                        }
                        updateCurrent({
                          harness_kind: kind,
                          endpoint: nextEndpoint,
                          permissions:
                            kind === "cloud"
                              ? { can_be_called: false }
                              : undefined,
                        });
                      }}
                    />
                  </div>
                )}

                {draft.endpoint.kind === "cloud_pull" &&
                  (() => {
                    const cloudEndpoint = draft.endpoint;
                    return (
                      <>
                        <label className="field">
                          <span className="field-label">{t.roster.cloudNodeIdLabel}</span>
                          <input
                            className="input mono"
                            value={cloudEndpoint.node_id ?? ""}
                            placeholder={t.roster.cloudNodeIdPlaceholder}
                            onChange={(e) =>
                              updateCurrent({
                                endpoint: {
                                  ...cloudEndpoint,
                                  node_id: e.target.value || undefined,
                                },
                              })
                            }
                          />
                        </label>

                        <label className="field">
                          <span className="field-label">{t.roster.cloudTokenIdLabel}</span>
                          <input
                            className="input mono"
                            value={cloudEndpoint.token_id ?? ""}
                            placeholder={t.roster.cloudTokenIdPlaceholder}
                            onChange={(e) =>
                              updateCurrent({
                                endpoint: {
                                  ...cloudEndpoint,
                                  token_id: e.target.value || undefined,
                                },
                              })
                            }
                          />
                          <span className="field-hint">{t.roster.cloudTokenIdHint}</span>
                        </label>
                      </>
                    );
                  })()}

                {draft.endpoint.kind === "remote" &&
                  (isNew || !draft.endpoint.remote_hub_id) && (() => {
                    const remoteEndpoint = draft.endpoint;
                    const serverPeer = !isNew
                      ? peers.find((p) => p.id === draft.id)
                      : undefined;
                    const hasSavedRemoteAuth =
                      serverPeer?.endpoint.kind === "remote" &&
                      serverPeer.endpoint.auth_ref === "***";
                    const authInputValue =
                      remoteEndpoint.auth_ref === "***"
                        ? ""
                        : (remoteEndpoint.auth_ref ?? "");
                    return (
                      <>
                        <label className="field full">
                          <span className="field-label">{t.roster.remoteUrlLabel}</span>
                          <input
                            className="input mono"
                            required
                            value={remoteEndpoint.url}
                            placeholder={t.roster.remoteUrlPlaceholder}
                            onChange={(e) =>
                              updateCurrent({
                                endpoint: {
                                  ...remoteEndpoint,
                                  url: e.target.value,
                                },
                              })
                            }
                          />
                        </label>

                        <label className="field">
                          <span className="field-label">{t.roster.remotePeerIdLabel}</span>
                          <input
                            className="input mono"
                            value={remoteEndpoint.remote_peer_id ?? ""}
                            placeholder={t.roster.remotePeerIdPlaceholder}
                            onChange={(e) =>
                              updateCurrent({
                                endpoint: {
                                  ...remoteEndpoint,
                                  remote_peer_id: e.target.value || undefined,
                                },
                              })
                            }
                          />
                        </label>

                        <label className="field">
                          <span className="field-label">{t.roster.remoteAuthRefLabel}</span>
                          <input
                            type="password"
                            autoComplete="new-password"
                            className="input mono"
                            value={authInputValue}
                            placeholder={
                              hasSavedRemoteAuth || remoteEndpoint.auth_ref === "***"
                                ? t.roster.remoteAuthRefKeepPlaceholder
                                : t.roster.remoteAuthRefPlaceholder
                            }
                            onChange={(e) => {
                              const nextVal = e.target.value;
                              updateCurrent({
                                endpoint: {
                                  ...remoteEndpoint,
                                  auth_ref: nextVal
                                    ? nextVal
                                    : hasSavedRemoteAuth
                                      ? "***"
                                      : undefined,
                                },
                              });
                            }}
                          />
                          <span className="field-hint">{t.roster.remoteAuthRefHint}</span>
                        </label>
                      </>
                    );
                  })()}

                <label className="field full">
                  <span className="field-label">{t.roster.descriptionLabel}</span>
                  <input
                    className="input"
                    value={draft.description}
                    placeholder={t.roster.descriptionPlaceholder}
                    onChange={(e) =>
                      updateCurrent({ description: e.target.value })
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
                {(
                  [
                    {
                      key: "can_be_called",
                      title: t.roster.canBeCalledTitle,
                      desc: t.roster.canBeCalledDesc,
                    },
                    {
                      key: "can_initiate",
                      title: t.roster.canInitiateTitle,
                      desc: t.roster.canInitiateDesc,
                    },
                    {
                      key: "allow_new_session",
                      title: t.roster.allowNewSessionTitle,
                      desc: t.roster.allowNewSessionDesc,
                    },
                    {
                      key: "allow_reuse_session",
                      title: t.roster.allowReuseSessionTitle,
                      desc: t.roster.allowReuseSessionDesc,
                    },
                    ...(draftSupportsSkipPermissions
                      ? [
                          {
                            key: "skip_permissions" as const,
                            title: t.roster.skipPermissionsTitle,
                            desc: fmt(t.roster.skipPermissionsDesc, {
                              flags:
                                t.roster.skipPermissionsFlags[
                                  getHarnessMeta(draft.harness_kind).kind
                                ] ?? "--dangerously-skip-permissions",
                            }),
                          },
                        ]
                      : []),
                  ] satisfies Array<{
                    key: BooleanPermissionKey;
                    title: string;
                    desc: string;
                  }>
                ).map(({ key, title, desc }) => {
                  const switchId = `roster-perm-${key}`;
                  return (
                    <div key={key} className="toggle-row">
                      <label
                        htmlFor={switchId}
                        style={{ flex: 1, cursor: "pointer" }}
                      >
                        <div style={{ fontWeight: 600 }}>{title}</div>
                        <div
                          style={{
                            fontSize: "var(--text-xs)",
                            color: "var(--text-muted)",
                          }}
                        >
                          {desc}
                        </div>
                      </label>
                      <UiSwitch
                        id={switchId}
                        checked={Boolean(draft.permissions[key])}
                        disabled={saving || selectedRecord?.permission.inFlight?.key === key}
                        onCheckedChange={(checked) =>
                          void updatePermission(key, checked)
                        }
                      />
                    </div>
                  );
                })}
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
                      updateCurrent({
                        permissions: {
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
                      updateCurrent({
                        permissions: {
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
                        updateCurrent({
                          permissions: {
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
                        updateCurrent({
                          permissions: {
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
                    onChange={values => updateCurrent({ permissions: { allowed_callers: values.length ? values : null } })}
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

      <RosterLeaveDialog {...leaveDialog} />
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

// Keep both public exports available to the routed and fallback entries.
export { RosterPage } from "../features/roster";
export type { RosterPageProps } from "../features/roster";
