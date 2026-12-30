import {
  ArrowUpRight,
  BookOpen,
  Check,
  Cloud,
  ExternalLink,
  Plus,
  Save,
  Shield,
  Trash2,
  Users,
  X,
} from "lucide-react";
import { toast } from "sonner";
import { usePreferences } from "../../../PreferencesContext";
import {
  getHarnessLabel,
  getHarnessMeta,
  LOCAL_HARNESS_KINDS,
  resolvePeerHarnessKind,
} from "../../../harnesses";
import { fmt } from "../../../i18n";
import { handleExternalLinkClick } from "../../../lib/externalUrl";
import type {
  DispatchPreference,
  ElicitationPolicy,
  HarnessDetection,
  HarnessKind,
  PeerEndpoint,
  PeerProfile,
  PeerStatusSummary,
} from "../../../types";
import {
  Badge,
  Button,
  Field,
  MultiSelectDropdown,
  PeerIdentity,
  SelectDropdown,
  SplitPane,
  UiSwitch,
  ConfirmDialog,
  type DropdownOption,
} from "../../../components/ui";
import { normalizeProfile, useRosterEditor } from "./useRosterEditor";
import { RosterLeaveDialog } from "./RosterLeaveDialog";
import { getRosterDocsOverviewUrl, getRosterViewMessages } from "./messages";
import styles from "./RosterPage.module.css";

export interface RosterPageProps {
  peers: PeerStatusSummary[];
  harnesses?: HarnessDetection[];
  onSavePeer: (peer: PeerProfile) => Promise<void>;
  onDeletePeer: (id: string) => Promise<void>;
  peerAvatars?: Record<string, string>;
  /** RouteTarget.peerId, forwarded by the shell for links from a Hub. */
  peerId?: string;
  onOpenHub?: (hubId: string) => void;
}

function endpointForKind(current: PeerEndpoint, kind: HarnessKind): PeerEndpoint {
  if (kind === "cloud") return current.kind === "cloud_pull" ? current : { kind: "cloud_pull" };
  if (kind === "remote") return current.kind === "remote" ? current : { kind: "remote", url: "" };
  return { kind: "local" };
}

function statusTone(peer: PeerStatusSummary): "success" | "warning" | "neutral" {
  if (peer.online) return "success";
  if (peer.busy || (peer.unacked_deliveries ?? 0) > 0) return "warning";
  return "neutral";
}

function inboundTone(mode: PeerStatusSummary["inbound_mode"]): "success" | "info" | "warning" {
  if (mode === "push_gui") return "success";
  if (mode === "push_cli") return "info";
  return "warning";
}

// SplitPane may mount the directory after measuring the container.
function revealSelection(row: HTMLButtonElement | null) {
  row?.scrollIntoView({ block: "nearest" });
}

export function RosterPage(props: RosterPageProps) {
  const { peers, harnesses = [], peerAvatars, onOpenHub } = props;
  const { t, resolvedLocale } = usePreferences();
  const rm = getRosterViewMessages(resolvedLocale);
  const docsUrl = getRosterDocsOverviewUrl(resolvedLocale);
  const {
    activeTab, tabCounts, filteredPeers, selectedId, selectedPeer, selectedRecord, current, isNew,
    showDetail, setShowDetail, newAlias, setNewAlias, newCapability, setNewCapability,
    updateCurrent, updatePermission, codexPermission, writing, busy, submit, deleteOpen, setDeleteOpen, confirmDelete,
    requestLeave, leaveDialog,
  } = useRosterEditor(props);

  const hubId = current?.endpoint.kind === "remote" ? current.endpoint.remote_hub_id : undefined;
  const supportsElicitation = current !== null && getHarnessMeta(current.harness_kind).kind === "chatgpt";
  const supportsSkipPermissions = current !== null && [
    "antigravity", "claude", "grok", "codebuddy_cn", "zcode", "qoder",
  ].includes(getHarnessMeta(current.harness_kind).kind);
  const supportsDualMode = current !== null && (() => {
    const detection = harnesses.find(item => getHarnessMeta(item.id).kind === current.harness_kind);
    if (detection) return Boolean(detection.supports_gui && detection.supports_cli);
    const preference = current.permissions.dispatch_preference;
    return preference === "app_only" || preference === "cli_only";
  })();

  const avatarUrl = (peerId: string, kind: HarnessKind) =>
    peerAvatars?.[peerId] ?? peerAvatars?.[getHarnessMeta(kind).defaultPeerId];

  const callerOptions: DropdownOption[] = peers
    .filter(peer => !current || peer.id !== current.id)
    .map(peer => ({
      value: peer.id,
      label: peer.display_name || peer.id,
      description: `@${peer.id}`,
      icon: (
        <span aria-hidden="true">
          <span className={styles.dot} data-online={peer.online} />
        </span>
      ),
    }));

  const harnessOptions: DropdownOption[] = [
    ...LOCAL_HARNESS_KINDS,
    "remote" as HarnessKind,
    "cloud" as HarnessKind,
  ].map(kind => ({
    value: kind,
    label: getHarnessLabel(t, kind),
    description: kind,
  }));

  function updateRemoteEndpoint(patch: Partial<Extract<PeerEndpoint, { kind: "remote" }>>) {
    if (current?.endpoint.kind !== "remote") return;
    updateCurrent({ endpoint: { ...current.endpoint, ...patch } });
  }

  function updateCloudEndpoint(patch: Partial<Extract<PeerEndpoint, { kind: "cloud_pull" }>>) {
    if (current?.endpoint.kind !== "cloud_pull") return;
    updateCurrent({ endpoint: { ...current.endpoint, ...patch } });
  }

  function addAlias() {
    const alias = newAlias.trim().replace(/^@+/, "").toLowerCase();
    if (!alias || !current) return;
    try {
      normalizeProfile({ ...current, aliases: [...(current.aliases ?? []), alias] }, peers, t.roster);
      if (!(current.aliases ?? []).includes(alias)) updateCurrent({ aliases: [...(current.aliases ?? []), alias] });
      setNewAlias("");
    } catch (error) {
      toast.error(error instanceof Error ? error.message : String(error));
    }
  }

  function addCapability() {
    const value = newCapability.trim();
    if (!value || !current || current.capabilities.includes(value)) return;
    updateCurrent({ capabilities: [...current.capabilities, value] });
    setNewCapability("");
  }

  function removeAlias(alias: string) {
    if (!current) return;
    updateCurrent({ aliases: (current.aliases ?? []).filter(item => item !== alias) });
  }

  function removeCapability(value: string) {
    if (!current) return;
    updateCurrent({ capabilities: current.capabilities.filter(item => item !== value) });
  }

  const emptyText = activeTab === "local"
    ? t.roster.emptyTabLocal
    : activeTab === "remote" ? t.roster.emptyTabRemote : t.roster.emptyTabCloud;
  const selectedInboundMode = selectedPeer?.inbound_mode;
  const selectedInboundLabel = selectedInboundMode ? rm.inboundMode[selectedInboundMode] : undefined;

  const directory = (
    <div className={`${styles.pane} ${styles.directory}`}>
      <div className={styles.paneHeader}>
        <div className={styles.heading}>
          <strong>{fmt(t.roster.peersHeading, { count: peers.length })}</strong>
          <span className={styles.muted}>{t.roster.peerSubStats.replace("{sessions}", String(peers.reduce((sum, peer) => sum + peer.active_sessions, 0))).replace("{queued}", String(peers.reduce((sum, peer) => sum + peer.queued_deliveries, 0)))}</span>
        </div>
        <Button variant="primary" disabled={busy} onClick={() => requestLeave({ type: "new" })}>
          <Plus size={14} aria-hidden="true" />
          {t.roster.addBtn}
        </Button>
      </div>

      <div className={styles.tabs} role="tablist" aria-label={t.roster.tabsAria}>
        {([
          ["local", t.roster.tabLocal, tabCounts.local],
          ["remote", t.roster.tabRemote, tabCounts.remote],
          ["cloud", t.roster.tabCloud, tabCounts.cloud],
        ] as const).map(([tab, label, count]) => (
          <button
            key={tab}
            type="button"
            role="tab"
            className={styles.tab}
            aria-selected={activeTab === tab}
            disabled={busy}
            onClick={() => requestLeave({ type: "tab", tab })}
          >
            {label}<span className={styles.tabCount}>{count}</span>
          </button>
        ))}
      </div>

      <div className={styles.list} role="list" aria-label={t.roster.tabsAria}>
        {filteredPeers.length === 0 ? (
          <div className={styles.empty} role="status">{emptyText}</div>
        ) : filteredPeers.map(peer => {
          const kind = resolvePeerHarnessKind(peer.id, peers);
          const peerBusy = Boolean(peer.busy) || (peer.unacked_deliveries ?? 0) > 0;
          const inboundMode = peer.inbound_mode;
          const inboundLabel = inboundMode ? rm.inboundMode[inboundMode] : undefined;
          return (
            <button
              key={peer.id}
              type="button"
              role="listitem"
              className={styles.listRow}
              ref={selectedId === peer.id ? revealSelection : undefined}
              aria-current={selectedId === peer.id || undefined}
              data-active={!isNew && selectedId === peer.id}
              disabled={busy}
              onClick={() => requestLeave({ type: "peer", id: peer.id })}
            >
              <div className={styles.rowTop}>
                <div className={styles.identity}>
                  <PeerIdentity
                    peerId={peer.id}
                    harnessKind={kind}
                    avatarUrl={avatarUrl(peer.id, kind)}
                    name={peer.display_name || peer.id}
                    detail={`@${peer.id}`}
                  />
                </div>
                <span className={styles.dot} data-online={peer.online} aria-label={peer.online ? t.roster.cloudStatusOnline : t.roster.cloudStatusOffline} />
              </div>
              <div className={styles.rowBottom}>
                <span>{getHarnessLabel(t, kind)}</span>
                <span className={styles.statusLine}>
                  {inboundLabel && (
                    <Badge
                      className={styles.modePill}
                      tone={inboundTone(inboundMode)}
                      data-inbound-mode={inboundMode}
                      title={inboundMode}
                    >
                      {inboundLabel}
                    </Badge>
                  )}
                  <Badge tone={statusTone(peer)}>{peerBusy ? t.roster.cloudBusyBadge : peer.online ? t.roster.cloudStatusOnline : t.roster.cloudStatusOffline}</Badge>
                  {peer.endpoint.kind === "remote" && peer.endpoint.remote_hub_id && <ExternalLink size={13} aria-hidden="true" />}
                </span>
              </div>
            </button>
          );
        })}
      </div>
    </div>
  );

  const detail = current ? (
    <form className={`${styles.pane} ${styles.detail}`} onSubmit={submit}>
      <div className={styles.detailHeader}>
        <div className={styles.detailIdentity}>
          <PeerIdentity
            peerId={current.id || "new-peer"}
            harnessKind={current.harness_kind}
            avatarUrl={avatarUrl(current.id, current.harness_kind)}
            name={current.display_name || current.id || t.roster.newPeerTitle}
            detail={current.id ? `@${current.id}` : t.roster.newPeerTitle}
          />
          {selectedInboundLabel && selectedInboundMode && (
            <Badge
              className={styles.modePill}
              tone={inboundTone(selectedInboundMode)}
              data-inbound-mode={selectedInboundMode}
              title={selectedInboundMode}
            >
              {selectedInboundLabel}
            </Badge>
          )}
        </div>
        <div className={styles.actions}>
          <a
            className={styles.docsLink}
            href={docsUrl}
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
          >
            <BookOpen size={13} aria-hidden="true" />{rm.docsLinkLabel}
          </a>
          {!isNew && <Button variant="danger" onClick={() => setDeleteOpen(true)} disabled={busy}>
            <Trash2 size={14} aria-hidden="true" />{t.roster.deleteBtn}
          </Button>}
          <Button variant="primary" type="submit" busy={writing} disabled={busy || !current.id.trim()}>
            <Save size={14} aria-hidden="true" />{writing ? t.roster.savingBtn : t.roster.saveBtn}
          </Button>
        </div>
      </div>

      {selectedRecord?.permission.error && <div className={styles.error} role="alert">{selectedRecord.permission.error}</div>}
      {selectedRecord?.saveError && <div className={styles.error} role="alert">{selectedRecord.saveError}</div>}

      {current.endpoint.kind === "cloud_pull" && (
        <div className={styles.cloudWarning} role="note">
          <strong>{t.roster.cloudWarningTitle}</strong>
          <span className={styles.muted}>{t.roster.cloudWarningDesc}</span>
        </div>
      )}

      <section className={styles.section} aria-labelledby="roster-identity-heading">
        <div className={styles.sectionTitle} id="roster-identity-heading"><Users size={15} aria-hidden="true" />{t.roster.newPeerTitle}</div>
        <div className={styles.fieldGrid}>
          <Field label={t.roster.peerIdLabel} htmlFor="roster-peer-id" hint={isNew ? t.roster.peerIdPlaceholder : undefined}>
            <input
              id="roster-peer-id"
              className={styles.input}
              value={current.id}
              readOnly={!isNew}
              placeholder={t.roster.peerIdPlaceholder}
              onChange={event => {
                if (isNew) updateCurrent({ id: event.target.value });
              }}
            />
          </Field>
          <Field label={t.roster.harnessKindLabel} htmlFor="roster-harness-kind">
            <SelectDropdown
              id="roster-harness-kind"
              value={current.harness_kind}
              options={harnessOptions}
              onChange={value => {
                const kind = value as HarnessKind;
                updateCurrent({
                  harness_kind: kind,
                  endpoint: endpointForKind(current.endpoint, kind),
                  permissions: kind === "cloud" ? { can_be_called: false } : undefined,
                });
              }}
              ariaLabel={t.roster.harnessKindLabel}
            />
          </Field>
          <Field label={t.roster.displayNameLabel} htmlFor="roster-display-name">
            <input id="roster-display-name" className={styles.input} value={current.display_name} placeholder={t.roster.displayNamePlaceholder} onChange={event => updateCurrent({ display_name: event.target.value })} />
          </Field>
          <Field label={t.roster.descriptionLabel} htmlFor="roster-description" hint={t.roster.descriptionPlaceholder}>
            <textarea id="roster-description" className={styles.textarea} value={current.description} placeholder={t.roster.descriptionPlaceholder} onChange={event => updateCurrent({ description: event.target.value })} />
          </Field>
        </div>
      </section>

      {current.endpoint.kind === "remote" && (
        <section className={styles.section} aria-labelledby="roster-remote-heading">
          <div className={styles.sectionTitle} id="roster-remote-heading"><ArrowUpRight size={15} aria-hidden="true" />{t.roster.remoteEndpointTitle}</div>
          {!isNew && hubId && (
            <div className={styles.remoteCard}>
              <span className={styles.label}>{t.roster.remoteHubIdLabel}</span>
              {onOpenHub ? (
                <Button
                  className={styles.hubButton}
                  variant="ghost"
                  disabled={busy}
                  onClick={() => requestLeave({ type: "hub", hubId })}
                >
                  <ExternalLink size={14} aria-hidden="true" />{hubId}
                </Button>
              ) : <span className={styles.muted}>{hubId}</span>}
              {current.endpoint.remote_peer_id && <span className={styles.muted}>{t.roster.remotePeerIdLabel}: {current.endpoint.remote_peer_id}</span>}
            </div>
          )}
          <div className={styles.fieldGrid}>
            <Field label={t.roster.remoteUrlLabel} htmlFor="roster-remote-url" hint={t.roster.remoteUrlPlaceholder}>
              <input id="roster-remote-url" className={styles.input} required value={current.endpoint.url} placeholder={t.roster.remoteUrlPlaceholder} onChange={event => updateRemoteEndpoint({ url: event.target.value })} />
            </Field>
            <Field label={t.roster.remotePeerIdLabel} htmlFor="roster-remote-peer-id" hint={t.roster.remotePeerIdPlaceholder}>
              <input id="roster-remote-peer-id" className={styles.input} value={current.endpoint.remote_peer_id ?? ""} placeholder={t.roster.remotePeerIdPlaceholder} onChange={event => updateRemoteEndpoint({ remote_peer_id: event.target.value })} />
            </Field>
            <Field label={t.roster.remoteAuthRefLabel} htmlFor="roster-remote-auth" hint={t.roster.remoteAuthRefHint}>
              <input id="roster-remote-auth" className={styles.input} type="password" value={current.endpoint.auth_ref === "***" ? "" : current.endpoint.auth_ref ?? ""} placeholder={current.endpoint.auth_ref === "***" ? t.roster.remoteAuthRefKeepPlaceholder : t.roster.remoteAuthRefPlaceholder} onChange={event => updateRemoteEndpoint({ auth_ref: event.target.value || (current.endpoint.kind === "remote" && current.endpoint.auth_ref === "***" ? "***" : undefined) })} />
            </Field>
          </div>
        </section>
      )}

      {current.endpoint.kind === "cloud_pull" && (
        <section className={styles.section} aria-labelledby="roster-cloud-heading">
          <div className={styles.sectionTitle} id="roster-cloud-heading"><Cloud size={15} aria-hidden="true" />{t.roster.cloudStatusTitle}</div>
          <div className={styles.fieldGrid}>
            <Field label={t.roster.cloudNodeIdLabel} htmlFor="roster-cloud-node-id" hint={t.roster.cloudNodeIdPlaceholder}>
              <input id="roster-cloud-node-id" className={styles.input} value={current.endpoint.node_id ?? ""} placeholder={t.roster.cloudNodeIdPlaceholder} onChange={event => updateCloudEndpoint({ node_id: event.target.value })} />
            </Field>
            <Field label={t.roster.cloudTokenIdLabel} htmlFor="roster-cloud-token-id" hint={t.roster.cloudTokenIdHint}>
              <input id="roster-cloud-token-id" className={styles.input} value={current.endpoint.token_id ?? ""} placeholder={t.roster.cloudTokenIdPlaceholder} onChange={event => updateCloudEndpoint({ token_id: event.target.value })} />
            </Field>
          </div>
          {selectedPeer && <div className={styles.statusLine}><Badge tone={statusTone(selectedPeer)}>{selectedPeer.online ? t.roster.cloudStatusOnline : t.roster.cloudStatusOffline}</Badge>{selectedPeer.busy && <Badge tone="warning">{t.roster.cloudBusyBadge}</Badge>}</div>}
        </section>
      )}

      <section className={styles.section} aria-labelledby="roster-tags-heading">
        <div className={styles.sectionTitle} id="roster-tags-heading"><Check size={15} aria-hidden="true" />{t.roster.capabilitiesLabel}</div>
        <div className={styles.chipRow}>
          {(current.aliases ?? []).map(alias => <span className={styles.chip} key={alias}>{alias}<button type="button" aria-label={fmt(t.roster.removeAliasAria, { alias })} onClick={() => removeAlias(alias)}><X size={12} aria-hidden="true" /></button></span>)}
        </div>
        <div className={styles.addRow}>
          <input className={styles.input} value={newAlias} placeholder={t.roster.aliasPlaceholder} onChange={event => setNewAlias(event.target.value)} onKeyDown={event => { if (event.key === "Enter") { event.preventDefault(); addAlias(); } }} />
          <Button type="button" onClick={addAlias}>{t.roster.addAliasBtn}</Button>
        </div>
        <span className={styles.hint}>{t.roster.aliasesHint}</span>
        <div className={styles.chipRow}>
          {current.capabilities.map(capability => <span className={styles.chip} key={capability}>{capability}<button type="button" aria-label={fmt(t.roster.removeCapabilityAria, { cap: capability })} onClick={() => removeCapability(capability)}><X size={12} aria-hidden="true" /></button></span>)}
        </div>
        <div className={styles.addRow}>
          <input className={styles.input} value={newCapability} placeholder={t.roster.capabilityPlaceholder} onChange={event => setNewCapability(event.target.value)} onKeyDown={event => { if (event.key === "Enter") { event.preventDefault(); addCapability(); } }} />
          <Button type="button" onClick={addCapability}>{t.roster.addTagBtn}</Button>
        </div>
      </section>

      <section className={styles.section} aria-labelledby="roster-permissions-heading">
        <div className={styles.sectionTitle} id="roster-permissions-heading"><Shield size={15} aria-hidden="true" />{t.roster.permissionsHeading}</div>
        <div className={styles.permissionList}>
          {([
            ["can_be_called", t.roster.canBeCalledTitle, t.roster.canBeCalledDesc],
            ["can_initiate", t.roster.canInitiateTitle, t.roster.canInitiateDesc],
            ["allow_new_session", t.roster.allowNewSessionTitle, t.roster.allowNewSessionDesc],
            ["allow_reuse_session", t.roster.allowReuseSessionTitle, t.roster.allowReuseSessionDesc],
          ] as const).map(([key, title, description]) => (
            <div className={styles.permissionRow} key={key}>
              <div className={styles.permissionText}><strong>{title}</strong><span>{description}</span></div>
              <UiSwitch checked={Boolean(current.permissions[key])} onCheckedChange={value => updatePermission(key, value)} disabled={writing || selectedRecord?.permission.inFlight?.key === key} ariaLabel={title} />
            </div>
          ))}
          {supportsSkipPermissions && (
            <div className={styles.permissionRow}>
              <div className={styles.permissionText}><strong>{t.roster.skipPermissionsTitle}</strong><span>{fmt(t.roster.skipPermissionsDesc, { flags: t.roster.skipPermissionsFlags[getHarnessMeta(current.harness_kind).kind] ?? "--dangerously-skip-permissions" })}</span></div>
              <UiSwitch checked={Boolean(current.permissions.skip_permissions)} onCheckedChange={value => updatePermission("skip_permissions", value)} disabled={writing || selectedRecord?.permission.inFlight?.key === "skip_permissions"} ariaLabel={t.roster.skipPermissionsTitle} />
            </div>
          )}
        </div>
        {codexPermission && (
          <Field label={codexPermission.label} htmlFor="roster-codex-permission-mode" hint={codexPermission.selected.description}>
            <SelectDropdown
              id="roster-codex-permission-mode"
              value={codexPermission.selected.value}
              options={codexPermission.options}
              onChange={codexPermission.onChange}
              disabled={writing}
              ariaLabel={codexPermission.label}
            />
          </Field>
        )}
        <div className={styles.fieldGrid}>
          <Field label={t.roster.maxHopsLabel} htmlFor="roster-max-hops">
            <input id="roster-max-hops" className={styles.input} type="number" min={1} max={64} value={current.permissions.max_autonomous_hops} onChange={event => updateCurrent({ permissions: { max_autonomous_hops: Number(event.target.value) } })} />
          </Field>
          <Field label={t.roster.debounceLabel} htmlFor="roster-debounce">
            <input id="roster-debounce" className={styles.input} type="number" min={0} step={250} value={current.permissions.debounce_ms} onChange={event => updateCurrent({ permissions: { debounce_ms: Number(event.target.value) } })} />
          </Field>
          {supportsDualMode && <Field label={t.harnesses.dispatchModeLabel} htmlFor="roster-dispatch-mode">
            <SelectDropdown id="roster-dispatch-mode" value={current.permissions.dispatch_preference ?? "app_first"} options={[
              { value: "app_first", label: t.harnesses.dispatchModes.app_first },
              { value: "app_only", label: t.harnesses.dispatchModes.app_only },
              { value: "cli_only", label: t.harnesses.dispatchModes.cli_only },
            ]} onChange={value => updateCurrent({ permissions: { dispatch_preference: value as DispatchPreference } })} ariaLabel={t.harnesses.dispatchModeLabel} />
          </Field>}
          {supportsElicitation && <Field label={t.roster.elicitationPolicyLabel} htmlFor="roster-elicitation-policy" hint={t.roster.elicitationPolicyHint}>
            <SelectDropdown id="roster-elicitation-policy" value={current.permissions.elicitation_policy ?? "approve_computer_use"} options={([
              "approve_computer_use", "approve_all", "deny_all",
            ] as ElicitationPolicy[]).map(value => ({ value, label: t.roster.elicitationPolicies[value].label, description: t.roster.elicitationPolicies[value].desc }))} onChange={value => updateCurrent({ permissions: { elicitation_policy: value as ElicitationPolicy } })} ariaLabel={t.roster.elicitationPolicyLabel} />
          </Field>}
          <Field label={t.roster.allowedCallersLabel} htmlFor="roster-allowed-callers" hint={t.roster.allowedCallersEmpty}>
            <MultiSelectDropdown id="roster-allowed-callers" values={current.permissions.allowed_callers ?? []} options={callerOptions} onChange={values => updateCurrent({ permissions: { allowed_callers: values.length ? values : null } })} placeholder={t.roster.allowedCallersPlaceholder} emptyText={t.roster.allowedCallersEmpty} ariaLabel={t.roster.allowedCallersLabel} />
          </Field>
        </div>
      </section>
    </form>
  ) : (
    <div className={`${styles.pane} ${styles.empty}`}>
      <strong>{t.roster.emptyTitle}</strong>
      <span>{t.roster.emptyDesc}</span>
    </div>
  );

  return (
    <div className={styles.page}>
      <SplitPane
        primary={directory}
        secondary={detail}
        labels={{ primary: t.roster.peersHeading, secondary: t.roster.emptyTitle }}
        activePane={showDetail ? "secondary" : "primary"}
        onPaneChange={pane => setShowDetail(pane === "secondary")}
        busy={busy}
      />
      <ConfirmDialog
        open={deleteOpen}
        onOpenChange={setDeleteOpen}
        title={t.roster.deletePeerTitle}
        description={selectedId ? fmt(t.roster.deletePeerConfirm, { id: selectedId }) : ""}
        confirmLabel={t.roster.deleteBtn}
        cancelLabel={t.roster.cancel}
        destructive
        busy={writing}
        onConfirm={confirmDelete}
      />
      <RosterLeaveDialog {...leaveDialog} />
    </div>
  );
}
