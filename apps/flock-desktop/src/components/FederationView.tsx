import React, { useEffect, useRef, useState } from "react";
import {
  Activity,
  BookOpen,
  Check,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Cloud,
  Copy,
  Download,
  Globe,
  KeyRound,
  Laptop,
  Link2,
  Pencil,
  Plus,
  Radio,
  RefreshCw,
  Settings2,
  ShieldAlert,
  ShieldCheck,
  Trash2,
  Wifi,
  X,
} from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../api";
import { bridgeCommand, bridgeScopes, cloudDefaults, gptBotsSchema, toolScopes, type CloudKit } from "../cloudKits";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import type {
  CreateFederationInviteResponse,
  CreateFederationTokenResponse,
  FederationInboundTokenSummary,
  FederationInviteSummary,
  FederationListenMode,
  FederationStatusResponse,
  IrohRelayMode,
  PairRequestsResponse,
  PeerProfile,
  PeerStatusSummary,
  RemoteHubSummary,
} from "../types";
import { SelectDropdown } from "./Dropdown";
import { ConfirmDialog } from "./ui/AlertDialog";
import { UiSwitch } from "./ui/Switch";
import { WorkspaceStorageCard } from "./WorkspaceStorageCard";

interface FederationViewProps {
  online: boolean;
  status: FederationStatusResponse | null;
  peers?: PeerStatusSummary[];
  onSavePeer?: (profile: PeerProfile) => Promise<void>;
  onRefresh: (opts?: { checkUpdate?: boolean }) => Promise<void>;
}

async function copyText(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // fallback below
  }
  try {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(ta);
    return ok;
  } catch {
    return false;
  }
}

const FEDERATION_GUIDE_PREF_KEY = "flock.desktop.federationGuideOpen.v1";

const FULL_FEDERATION_SCOPES = ["federation"];
const CLOUD_PEER_MINIMAL_SCOPES = [...toolScopes, ...bridgeScopes];

type FederationTab = "computers" | "cloud" | "advanced";
type TokenScopePreset = "full" | "cloud_peer";
type FederationGuideMode = "iroh" | "lan" | "tunnel";

function isCloudToken(tok: FederationInboundTokenSummary): boolean {
  const scopes = tok.scopes ?? [];
  return scopes.length > 0 && !scopes.includes("federation");
}

function normalizeAgentSlug(raw: string): string {
  return raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

export const FederationView: React.FC<FederationViewProps> = ({
  online,
  status,
  peers,
  onSavePeer,
  onRefresh,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const cloudPeers = (peers ?? []).filter(
    (p) => p.endpoint.kind === "cloud_pull" || p.harness_kind === "cloud"
  );
  const getCloudPeerNodeId = (peer: PeerStatusSummary): string =>
    peer.endpoint.kind === "cloud_pull"
      ? peer.endpoint.node_id?.trim() || peer.id
      : peer.id;

  const [activeTab, setActiveTab] = useState<FederationTab>("computers");
  const [moreComputersOpen, setMoreComputersOpen] = useState(false);

  // Local node settings form state
  const [displayName, setDisplayName] = useState("");
  const [enabled, setEnabled] = useState(false);
  const [listenMode, setListenMode] = useState<FederationListenMode>("loopback_only");
  const [discoverable, setDiscoverable] = useState(true);
  const [allowLanPairing, setAllowLanPairing] = useState(true);
  const [externalUrl, setExternalUrl] = useState("");
  const [allowedHosts, setAllowedHosts] = useState("");
  const [allowAnyTunnelHost, setAllowAnyTunnelHost] = useState(false);
  const [allowRemoteVerifyCmd, setAllowRemoteVerifyCmd] = useState(false);
  const [workspaceProjectionEnabled, setWorkspaceProjectionEnabled] = useState(false);
  const [projectionAutoApply, setProjectionAutoApply] = useState(true);
  const [projectionMaxMb, setProjectionMaxMb] = useState(200);
  const [projectionTotalMaxMb, setProjectionTotalMaxMb] = useState(2048);
  const [projectionTtlHours, setProjectionTtlHours] = useState(24);
  const [irohEnabled, setIrohEnabled] = useState(true);
  const [irohRelayMode, setIrohRelayMode] = useState<IrohRelayMode>("default");
  const [irohCustomRelayUrl, setIrohCustomRelayUrl] = useState("");
  const [savingConfig, setSavingConfig] = useState(false);
  const [irohModuleBusy, setIrohModuleBusy] = useState(false);

  // One-time invite state (Computers tab)
  const [activeInvites, setActiveInvites] = useState<FederationInviteSummary[]>([]);
  const [inviteLabel, setInviteLabel] = useState("");
  const [creatingInvite, setCreatingInvite] = useState(false);
  const [generatedInvite, setGeneratedInvite] =
    useState<CreateFederationInviteResponse | null>(null);
  const [revokingInviteId, setRevokingInviteId] = useState<string | null>(null);
  const [connectCodeInput, setConnectCodeInput] = useState("");
  const [connectPrefixInput, setConnectPrefixInput] = useState("");
  const [connectingInvite, setConnectingInvite] = useState(false);

  // Cloud AI tab state
  const [savingCloudUrl, setSavingCloudUrl] = useState(false);
  const [cloudKit, setCloudKit] = useState<CloudKit>("generic");
  const [cloudAgentName, setCloudAgentName] = useState("");
  const [creatingCloudKit, setCreatingCloudKit] = useState(false);
  const [createdCloudKit, setCreatedCloudKit] =
    useState<CreateFederationTokenResponse | null>(null);

  // Advanced inbound tokens state
  const [tokenModalOpen, setTokenModalOpen] = useState(false);
  const [newTokenLabel, setNewTokenLabel] = useState("");
  const [newTokenRemoteNodeId, setNewTokenRemoteNodeId] = useState("");
  const [newTokenScopePreset, setNewTokenScopePreset] =
    useState<TokenScopePreset>("full");
  const [newTokenGrantWorkspaceSync, setNewTokenGrantWorkspaceSync] = useState(false);
  const [creatingToken, setCreatingToken] = useState(false);
  const [createdToken, setCreatedToken] = useState<CreateFederationTokenResponse | null>(null);
  const [revokingTokenId, setRevokingTokenId] = useState<string | null>(null);
  const [confirmRevokeToken, setConfirmRevokeToken] =
    useState<FederationInboundTokenSummary | null>(null);

  // LAN pairing state
  const [pairRequests, setPairRequests] = useState<PairRequestsResponse>({
    incoming: [],
    outgoing: [],
  });
  const [manualPairUrl, setManualPairUrl] = useState("");
  const [pairPrefixByTarget, setPairPrefixByTarget] = useState<Record<string, string>>({});
  const [pairingTarget, setPairingTarget] = useState<string | null>(null);
  const [pairActionId, setPairActionId] = useState<string | null>(null);

  // Manual / edit hub modal state
  const [hubModalOpen, setHubModalOpen] = useState(false);
  const [editingHub, setEditingHub] = useState<RemoteHubSummary | null>(null);
  const [hubName, setHubName] = useState("");
  const [hubUrl, setHubUrl] = useState("");
  const [hubFallbackUrls, setHubFallbackUrls] = useState("");
  const [hubToken, setHubToken] = useState("");
  const [hubPrefix, setHubPrefix] = useState("");
  const [hubEnabled, setHubEnabled] = useState(true);
  const [hubAutoSync, setHubAutoSync] = useState(true);
  const [savingHub, setSavingHub] = useState(false);

  const [testingHubId, setTestingHubId] = useState<string | null>(null);
  const [syncingHubId, setSyncingHubId] = useState<string | null>(null);
  const [confirmDeleteHub, setConfirmDeleteHub] = useState<RemoteHubSummary | null>(null);
  const [deletingHub, setDeletingHub] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [guideUserPref, setGuideUserPref] = useState<boolean | null>(() => {
    if (typeof window === "undefined") return null;
    try {
      const saved = window.localStorage.getItem(FEDERATION_GUIDE_PREF_KEY);
      if (saved === "1") return true;
      if (saved === "0") return false;
      return null;
    } catch {
      return null;
    }
  });
  const [guideMode, setGuideMode] = useState<FederationGuideMode>("iroh");
  const lastSyncedConfigKeyRef = useRef<string>("");

  const guideOpen =
    guideUserPref !== null ? guideUserPref : (status?.hubs.length ?? 0) === 0;

  const setGuideOpen = (next: boolean) => {
    setGuideUserPref(next);
    try {
      window.localStorage.setItem(FEDERATION_GUIDE_PREF_KEY, next ? "1" : "0");
    } catch {
      // ignore storage errors
    }
  };

  useEffect(() => {
    if (!status) return;
    const cfg = status.config;
    const key = JSON.stringify(cfg);
    if (key === lastSyncedConfigKeyRef.current) return;
    lastSyncedConfigKeyRef.current = key;
    setDisplayName(cfg.display_name);
    setEnabled(cfg.enabled);
    setListenMode(cfg.listen_mode);
    setDiscoverable(cfg.discoverable);
    setAllowLanPairing(cfg.allow_lan_pairing);
    setExternalUrl(cfg.external_url ?? "");
    setAllowedHosts(cfg.allowed_hosts.join(", "));
    setAllowAnyTunnelHost(cfg.allow_any_tunnel_host);
    setAllowRemoteVerifyCmd(cfg.allow_remote_verify_cmd);
    setWorkspaceProjectionEnabled(cfg.workspace_projection_enabled ?? false);
    setProjectionAutoApply(cfg.projection_auto_apply ?? true);
    setProjectionMaxMb(
      Math.max(1, Math.round((cfg.projection_max_bytes ?? 200 * 1024 * 1024) / (1024 * 1024)))
    );
    setProjectionTotalMaxMb(
      Math.max(
        1,
        Math.round((cfg.projection_max_total_bytes ?? 2048 * 1024 * 1024) / (1024 * 1024))
      )
    );
    setProjectionTtlHours(
      Math.max(1, Math.round((cfg.projection_sandbox_ttl_secs ?? 86400) / 3600))
    );
    setIrohEnabled(cfg.iroh_enabled ?? true);
    setIrohRelayMode(cfg.iroh_relay_mode ?? "default");
    setIrohCustomRelayUrl(cfg.iroh_custom_relay_url ?? "");
  }, [status]);

  const refreshSideState = async () => {
    if (!online) return;
    try {
      const [pairRes, invitesRes] = await Promise.all([
        api.listPairRequests(),
        api.listFederationInvites(),
      ]);
      setPairRequests(pairRes);
      setActiveInvites(invitesRes);
    } catch {
      // ignore transient poll error
    }
  };

  useEffect(() => {
    void refreshSideState();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [online, status]);

  const updateCheckedRef = useRef(false);
  useEffect(() => {
    if (!online) {
      updateCheckedRef.current = false;
      return;
    }
    if (updateCheckedRef.current) return;
    updateCheckedRef.current = true;
    void onRefresh({ checkUpdate: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [online]);

  const handleRefreshAll = async () => {
    setRefreshing(true);
    try {
      await Promise.all([onRefresh({ checkUpdate: true }), refreshSideState()]);
    } finally {
      setRefreshing(false);
    }
  };

  const handleSaveConfig = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingConfig(true);
    try {
      const parsedHosts = allowedHosts
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s.length > 0);
      const trimmedExt = externalUrl.trim();
      const trimmedIrohRelay = irohCustomRelayUrl.trim();
      await api.updateFederationConfig({
        display_name: displayName.trim() || undefined,
        enabled,
        listen_mode: listenMode,
        discoverable,
        allow_lan_pairing: allowLanPairing,
        external_url: trimmedExt.length > 0 ? trimmedExt : null,
        allowed_hosts: parsedHosts,
        allow_any_tunnel_host: allowAnyTunnelHost,
        allow_remote_verify_cmd: allowRemoteVerifyCmd,
        workspace_projection_enabled: workspaceProjectionEnabled,
        projection_auto_apply: projectionAutoApply,
        projection_max_bytes: Math.max(1, projectionMaxMb) * 1024 * 1024,
        projection_max_total_bytes: Math.max(1, projectionTotalMaxMb) * 1024 * 1024,
        projection_sandbox_ttl_secs: Math.max(1, projectionTtlHours) * 3600,
        iroh_enabled: irohEnabled,
        iroh_relay_mode: irohRelayMode,
        iroh_custom_relay_url: trimmedIrohRelay.length > 0 ? trimmedIrohRelay : null,
      });
      await onRefresh();
      toast.success(t.federation.configSavedToast);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingConfig(false);
    }
  };

  const handleSaveCloudUrl = async (e: React.FormEvent) => {
    e.preventDefault();
    const trimmed = externalUrl.trim();
    if (!trimmed) {
      setSavingCloudUrl(true);
      try {
        await api.updateFederationConfig({ external_url: null });
        await onRefresh();
        toast.success(t.federation.configSavedToast);
      } catch (err) {
        toast.error(err instanceof Error ? err.message : String(err));
      } finally {
        setSavingCloudUrl(false);
      }
      return;
    }

    let parsedHost = "";
    try {
      const u = new URL(trimmed);
      if (u.protocol !== "https:" && u.protocol !== "http:") {
        toast.error(t.federation.cloudUrlInvalidToast);
        return;
      }
      parsedHost = u.host;
    } catch {
      toast.error(t.federation.cloudUrlInvalidToast);
      return;
    }

    setSavingCloudUrl(true);
    try {
      const currentHosts = allowedHosts
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s.length > 0);
      const nextHosts = Array.from(new Set([...currentHosts, parsedHost]));
      await api.updateFederationConfig({
        enabled: true,
        external_url: trimmed.replace(/\/+$/, ""),
        allowed_hosts: nextHosts,
      });
      setEnabled(true);
      setExternalUrl(trimmed.replace(/\/+$/, ""));
      setAllowedHosts(nextHosts.join(", "));
      await onRefresh();
      toast.success(t.federation.cloudUrlSavedToast);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingCloudUrl(false);
    }
  };

  const handleCreateInvite = async () => {
    setCreatingInvite(true);
    try {
      const res = await api.createFederationInvite({
        label: inviteLabel.trim() || undefined,
      });
      setGeneratedInvite(res);
      setInviteLabel("");
      await Promise.all([onRefresh(), refreshSideState()]);
      if (await copyText(res.invite_code)) {
        toast.success(t.federation.copiedToast);
      }
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setCreatingInvite(false);
    }
  };

  const handleRevokeInvite = async (inviteId: string) => {
    setRevokingInviteId(inviteId);
    try {
      await api.revokeFederationInvite(inviteId);
      if (generatedInvite?.summary.invite_id === inviteId) {
        setGeneratedInvite(null);
      }
      toast.info(t.federation.inviteRevokedToast);
      await refreshSideState();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setRevokingInviteId(null);
    }
  };

  const handleConnectInvite = async (e: React.FormEvent) => {
    e.preventDefault();
    const code = connectCodeInput.trim();
    if (!code) return;
    setConnectingInvite(true);
    try {
      const res = await api.connectFederationInvite({
        invite_code: code,
        peer_prefix: connectPrefixInput.trim() || undefined,
      });
      setConnectCodeInput("");
      setConnectPrefixInput("");
      await Promise.all([onRefresh(), refreshSideState()]);
      toast.success(
        fmt(
          res.bidirectional
            ? t.federation.inviteConnectedToast
            : t.federation.inviteConnectedOneWayToast,
          { name: res.hub.display_name, count: res.synced_peers }
        )
      );
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setConnectingInvite(false);
    }
  };

  const cloudDefaultName = cloudDefaults[cloudKit];
  const cloudNodeId = normalizeAgentSlug(cloudAgentName.trim() || cloudDefaultName) || "cloud-agent";
  const isTool = cloudKit === "gptbots-tool";
  const command = bridgeCommand(cloudKit, cloudNodeId);
  const isBridge = command !== null;
  const bridgeHints: Partial<Record<CloudKit, string>> = {
    "gptbots-bridge": t.federation.gptBotsHint,
    "grok-bridge": t.federation.grokHint,
  };
  const cloudKitOptions = [
    { value: "generic", label: t.federation.genericCloudKit },
    { value: "gptbots-tool", label: t.federation.gptBotsTool },
    { value: "gptbots-bridge", label: t.federation.gptBotsBridge },
    { value: "grok-bridge", label: t.federation.grokBridge },
  ];
  const toolSchema = isTool ? gptBotsSchema(status?.config.external_url || "", cloudNodeId) : null;

  const handleCreateCloudKit = async (e: React.FormEvent) => {
    e.preventDefault();
    const rawName = cloudAgentName.trim() || cloudDefaultName;
    setCreatingCloudKit(true);
    try {
      const res = await api.createFederationToken({
        label: cloudKit === "generic" ? rawName : `${rawName} (${cloudKit})`,
        remote_node_id: cloudNodeId,
        preset: "cloud_peer",
        scopes: isTool ? toolScopes : isBridge ? bridgeScopes : [...CLOUD_PEER_MINIMAL_SCOPES],
      });
      setCreatedCloudKit(res);
      if (onSavePeer) {
        try {
          const existing = (peers ?? []).find((p) => p.id === cloudNodeId);
          if (!existing) {
            await onSavePeer({
              id: cloudNodeId,
              display_name: rawName,
              aliases: [],
              harness_kind: "cloud",
              capabilities: ["chat"],
              description: `Cloud AI (${cloudKit})`,
              endpoint: { kind: "cloud_pull", node_id: cloudNodeId },
              permissions: {
                can_be_called: !isTool,
                can_initiate: true,
                allow_new_session: true,
                allow_reuse_session: true,
                allowed_callers: null,
                max_autonomous_hops: 8,
                debounce_ms: 0,
              },
            });
            toast.success(
              fmt(t.federation.cloudPeerAutoRegisteredToast, { id: cloudNodeId })
            );
          } else if (
            existing.endpoint.kind === "cloud_pull" ||
            existing.harness_kind === "cloud"
          ) {
            const needsNormalize =
              existing.endpoint.kind !== "cloud_pull" ||
              existing.endpoint.node_id?.trim() !== cloudNodeId ||
              Boolean(existing.endpoint.token_id);
            if (needsNormalize) {
              await onSavePeer({
                id: existing.id,
                display_name: existing.display_name,
                aliases: existing.aliases,
                harness_kind: existing.harness_kind,
                capabilities: existing.capabilities,
                description: existing.description,
                endpoint: { kind: "cloud_pull", node_id: cloudNodeId },
                permissions: existing.permissions,
              });
            }
          }
        } catch (peerErr) {
          toast.warning(
            peerErr instanceof Error ? peerErr.message : String(peerErr)
          );
        }
      }
      if (cloudKit === "generic") setCloudAgentName("");
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setCreatingCloudKit(false);
    }
  };

  const handleInstallIrohModule = async () => {
    setIrohModuleBusy(true);
    try {
      const res = await api.installIrohModule();
      toast.success(
        res.installed ? res.message : t.federation.irohDownloadStartedToast
      );
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setIrohModuleBusy(false);
    }
  };

  const handleUpdateIrohModule = async () => {
    setIrohModuleBusy(true);
    try {
      await api.updateFederationIrohModule();
      toast.success(t.federation.irohUpdateStartedToast);
      await onRefresh();
    } catch (err) {
      toast.error(
        fmt(t.federation.irohUpdateFailedToast, {
          error: err instanceof Error ? err.message : String(err),
        })
      );
    } finally {
      setIrohModuleBusy(false);
    }
  };

  const handleUninstallIrohModule = async () => {
    setIrohModuleBusy(true);
    try {
      await api.uninstallIrohModule();
      toast.success(t.federation.irohUninstalledToast);
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setIrohModuleBusy(false);
    }
  };

  const openTokenModal = () => {
    setNewTokenLabel("");
    setNewTokenRemoteNodeId("");
    setNewTokenScopePreset("full");
    setNewTokenGrantWorkspaceSync(false);
    setTokenModalOpen(true);
  };

  const handleCreateToken = async (e: React.FormEvent) => {
    e.preventDefault();
    const label = newTokenLabel.trim() || "remote-node";
    const remoteNodeId = newTokenRemoteNodeId.trim();
    setCreatingToken(true);
    try {
      const useExplicitWorkspaceScopes =
        newTokenGrantWorkspaceSync && newTokenScopePreset === "cloud_peer";
      const res = await api.createFederationToken({
        label,
        ...(remoteNodeId ? { remote_node_id: remoteNodeId } : {}),
        ...(useExplicitWorkspaceScopes ? {} : { preset: newTokenScopePreset }),
        scopes: [
          ...(newTokenScopePreset === "cloud_peer"
            ? CLOUD_PEER_MINIMAL_SCOPES
            : FULL_FEDERATION_SCOPES),
          ...(newTokenGrantWorkspaceSync
            ? [
                "federation:workspace:seed",
                "federation:workspace:fetch",
                "federation:workspace:submit",
              ]
            : []),
        ],
      });
      setCreatedToken(res);
      setTokenModalOpen(false);
      setNewTokenLabel("");
      setNewTokenRemoteNodeId("");
      setNewTokenScopePreset("full");
      setNewTokenGrantWorkspaceSync(false);
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setCreatingToken(false);
    }
  };

  const handleRevokeToken = async (id: string) => {
    setRevokingTokenId(id);
    try {
      await api.deleteFederationToken(id);
      if (createdToken?.summary.id === id) {
        setCreatedToken(null);
      }
      if (createdCloudKit?.summary.id === id) {
        setCreatedCloudKit(null);
      }
      setConfirmRevokeToken(null);
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setRevokingTokenId(null);
    }
  };

  const handleInitiatePairing = async (targetUrl: string, prefixKey?: string) => {
    const cleanUrl = targetUrl.trim();
    if (!cleanUrl) return;
    setPairingTarget(cleanUrl);
    try {
      const prefix = prefixKey ? pairPrefixByTarget[prefixKey]?.trim() || undefined : undefined;
      const tracker = await api.initiatePairing({
        target_url: cleanUrl,
        ...(prefix ? { peer_prefix: prefix } : {}),
      });
      toast.success(
        fmt(t.federation.pairStartedToast, { code: tracker.verification_code })
      );
      setManualPairUrl("");
      await Promise.all([onRefresh(), refreshSideState()]);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setPairingTarget(null);
    }
  };

  const handleApprovePair = async (requestId: string, fromName: string) => {
    setPairActionId(requestId);
    try {
      await api.approvePairRequest(requestId);
      toast.success(fmt(t.federation.approvedToast, { name: fromName }));
      await Promise.all([onRefresh(), refreshSideState()]);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setPairActionId(null);
    }
  };

  const handleRejectPair = async (requestId: string) => {
    setPairActionId(requestId);
    try {
      await api.rejectPairRequest(requestId);
      toast.info(t.federation.rejectedToast);
      await Promise.all([onRefresh(), refreshSideState()]);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setPairActionId(null);
    }
  };

  const openAddHubModal = () => {
    setEditingHub(null);
    setHubName("");
    setHubUrl("");
    setHubFallbackUrls("");
    setHubToken("");
    setHubPrefix("");
    setHubEnabled(true);
    setHubAutoSync(true);
    setHubModalOpen(true);
  };

  const openEditHubModal = (hub: RemoteHubSummary) => {
    setEditingHub(hub);
    setHubName(hub.display_name);
    setHubUrl(hub.url);
    setHubFallbackUrls(hub.fallback_urls.join("\n"));
    setHubToken("");
    setHubPrefix(hub.peer_prefix);
    setHubEnabled(hub.enabled);
    setHubAutoSync(hub.auto_sync_peers);
    setHubModalOpen(true);
  };

  const handleSaveHub = async (e: React.FormEvent) => {
    e.preventDefault();
    setSavingHub(true);
    try {
      const fallbacks = hubFallbackUrls
        .split(/[\n,]+/)
        .map((s) => s.trim())
        .filter((s) => s.length > 0);
      if (editingHub) {
        await api.updateRemoteHub(editingHub.id, {
          display_name: hubName.trim(),
          url: hubUrl.trim(),
          fallback_urls: fallbacks,
          ...(hubToken.trim() ? { auth_token: hubToken.trim() } : {}),
          peer_prefix: hubPrefix.trim() || undefined,
          enabled: hubEnabled,
          auto_sync_peers: hubAutoSync,
        });
      } else {
        await api.createRemoteHub({
          display_name: hubName.trim() || "Remote Hub",
          url: hubUrl.trim(),
          fallback_urls: fallbacks,
          auth_token: hubToken.trim(),
          peer_prefix: hubPrefix.trim() || undefined,
          enabled: hubEnabled,
          auto_sync_peers: hubAutoSync,
        });
      }
      toast.success(t.federation.hubSavedToast);
      setHubModalOpen(false);
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setSavingHub(false);
    }
  };

  const handleTestHub = async (id: string) => {
    setTestingHubId(id);
    try {
      const res = await api.testRemoteHub(id);
      if (res.ok) {
        toast.success(
          fmt(t.federation.testSuccessToast, {
            url: res.connected_url ?? "-",
            ms: res.latency_ms ?? 0,
            count: res.remote_peers.length,
          })
        );
      } else {
        toast.error(
          fmt(t.federation.testFailedToast, { err: res.error ?? "unreachable" })
        );
      }
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setTestingHubId(null);
    }
  };

  const handleSyncHub = async (id: string) => {
    setSyncingHubId(id);
    try {
      await api.syncRemoteHub(id);
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setSyncingHubId(null);
    }
  };

  const handleDeleteHub = async () => {
    if (!confirmDeleteHub) return;
    setDeletingHub(true);
    try {
      await api.deleteRemoteHub(confirmDeleteHub.id);
      toast.info(t.federation.hubDeletedToast);
      setConfirmDeleteHub(null);
      await onRefresh();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setDeletingHub(false);
    }
  };

  const cfg = status?.config;
  const hubs = status?.hubs ?? [];
  const lanNodes = status?.discovered_lan_nodes ?? [];
  const pendingIncoming = (status?.pending_pair_requests ?? []).filter(
    (p) => p.status === "pending"
  );
  const outgoingTrackers = pairRequests.outgoing.slice(0, 6);
  const allTokens = cfg?.inbound_tokens ?? [];
  const cloudTokens = allTokens.filter(isCloudToken);
  const bindIsLoopback =
    !!status?.bind_addr &&
    (status.bind_addr.startsWith("127.0.0.1:") || status.bind_addr.startsWith("[::1]:"));
  const needsRestartForListen =
    !status?.bind_error &&
    Boolean(cfg?.enabled && cfg.listen_mode === "lan_all_interfaces" && bindIsLoopback);
  const suggestedConnectUrl =
    cfg?.external_url ||
    (status?.iroh_online && status.iroh_url ? status.iroh_url : null) ||
    status?.lan_urls[0] ||
    (status?.bind_addr &&
    !status.bind_addr.startsWith("0.0.0.0:") &&
    !status.bind_addr.startsWith("[::]:")
      ? `http://${status.bind_addr}`
      : "http://127.0.0.1:47200");
  const cloudBaseUrl =
    cfg?.external_url ||
    externalUrl.trim().replace(/\/+$/, "") ||
    suggestedConnectUrl;
  const irohUpdateAvailable = Boolean(
    status?.iroh_module_installed && status?.iroh_module_update_available
  );
  const canGenerateInvite =
    Boolean(status?.iroh_module_installed) ||
    Boolean(cfg?.external_url) ||
    Boolean(cfg?.relay_url) ||
    (Boolean(cfg?.enabled) && !bindIsLoopback && (status?.lan_urls.length ?? 0) > 0);

  const renderTokenRow = (tok: FederationInboundTokenSummary) => (
    <div
      key={tok.id}
      style={{
        display: "flex",
        alignItems: "center",
        justifyContent: "space-between",
        gap: 8,
        padding: "6px 10px",
        borderRadius: 8,
        background: "var(--bg-subtle)",
      }}
    >
      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap", minWidth: 0 }}>
        <span style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>{tok.label}</span>
        <span className="pill slate mono">{tok.token_preview}</span>
        {tok.remote_node_id && (
          <span className="pill blue mono">
            {fmt(t.federation.tokenRemoteNodeBadgePrefix, {
              id: tok.remote_node_id,
            })}
          </span>
        )}
        {(tok.scopes ?? []).map((scope) => (
          <span
            key={scope}
            className="pill slate mono"
            title={t.federation.tokenScopesLabel}
          >
            {scope}
          </span>
        ))}
        <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
          {formatDateTime(tok.created_at, resolvedLocale)}
        </span>
      </div>
      <button
        type="button"
        className="btn btn-danger btn-sm"
        disabled={revokingTokenId === tok.id}
        onClick={() => setConfirmRevokeToken(tok)}
      >
        <Trash2 size={11} />
        {t.federation.revokeTokenBtn}
      </button>
    </div>
  );

  const renderIrohModuleCard = () => {
    if (!status) return null;
    return (
      <div
        style={{
          padding: "10px 12px",
          borderRadius: 8,
          border: `1px solid ${
            status.iroh_error || status.iroh_module_download_error
              ? "var(--red)"
              : "var(--border-subtle)"
          }`,
          background: "var(--bg-subtle)",
          display: "flex",
          flexDirection: "column",
          gap: 8,
        }}
      >
        <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <span style={{ fontWeight: 600, fontSize: "var(--text-xs)" }}>
              {t.federation.irohAddressLabel}
            </span>
            {status.iroh_module_installed ? (
              <>
                <span className={`pill ${status.iroh_online ? "green" : "slate"}`}>
                  {status.iroh_online ? t.federation.irohOnlineBadge : t.federation.irohOfflineBadge}
                </span>
                {status.iroh_module_version && (
                  <span className="pill slate mono">v{status.iroh_module_version}</span>
                )}
                {irohUpdateAvailable && (
                  <span className="pill amber">
                    {t.federation.irohUpdateBadge}
                    {status.iroh_module_latest_version
                      ? ` v${status.iroh_module_latest_version.replace(/^v/i, "")}`
                      : ""}
                  </span>
                )}
                {status.iroh_home_relay && (
                  <span className="pill slate mono">
                    {t.federation.irohHomeRelayLabel}: {status.iroh_home_relay}
                  </span>
                )}
              </>
            ) : (
              <span className="pill amber">
                {status.iroh_module_downloading
                  ? fmt(t.federation.irohDownloadingBtn, {
                      pct: status.iroh_module_download_progress ?? 0,
                    })
                  : t.federation.irohNotInstalledBadge}
              </span>
            )}
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
            {!status.iroh_module_installed ? (
              <button
                type="button"
                className="btn btn-primary btn-sm"
                disabled={!online || irohModuleBusy || Boolean(status.iroh_module_downloading)}
                onClick={() => void handleInstallIrohModule()}
              >
                <Download size={12} />
                {status.iroh_module_downloading
                  ? fmt(t.federation.irohDownloadingBtn, {
                      pct: status.iroh_module_download_progress ?? 0,
                    })
                  : t.federation.irohDownloadBtn}
              </button>
            ) : (
              <>
                {status.iroh_url && (
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={async () => {
                      if (status.iroh_url && (await copyText(status.iroh_url))) {
                        toast.success(t.federation.copiedToast);
                      }
                    }}
                  >
                    <Copy size={12} />
                    {t.federation.copyIrohUrlBtn}
                  </button>
                )}
                {(irohUpdateAvailable || status.iroh_module_downloading) && (
                  <button
                    type="button"
                    className="btn btn-primary btn-sm"
                    disabled={!online || irohModuleBusy || Boolean(status.iroh_module_downloading)}
                    onClick={() => void handleUpdateIrohModule()}
                  >
                    <Download size={12} />
                    {status.iroh_module_downloading
                      ? fmt(t.federation.irohUpdatingBtn, {
                          pct: status.iroh_module_download_progress ?? 0,
                        })
                      : t.federation.irohUpdateBtn}
                  </button>
                )}
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={!online || irohModuleBusy || Boolean(status.iroh_module_downloading)}
                  onClick={() => void handleUninstallIrohModule()}
                >
                  <Trash2 size={11} />
                  {irohModuleBusy ? t.federation.irohUninstallingBtn : t.federation.irohUninstallBtn}
                </button>
              </>
            )}
          </div>
        </div>

        {!status.iroh_module_installed && (
          <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
            {t.federation.irohNotInstalledHint}
          </div>
        )}

        {status.iroh_module_downloading && (
          <div
            style={{
              height: 6,
              borderRadius: 999,
              background: "var(--border-subtle)",
              overflow: "hidden",
            }}
          >
            <div
              style={{
                height: "100%",
                width: `${Math.max(4, status.iroh_module_download_progress ?? 0)}%`,
                background: "var(--accent)",
                transition: "width 200ms ease",
              }}
            />
          </div>
        )}

        {status.iroh_module_installed && status.iroh_url && (
          <div className="mono" style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)", wordBreak: "break-all" }}>
            {status.iroh_url}
          </div>
        )}

        {(status.iroh_module_download_error || status.iroh_error) && (
          <div style={{ fontSize: "var(--text-xs)", color: "var(--red)" }}>
            {status.iroh_module_download_error || status.iroh_error}
          </div>
        )}
      </div>
    );
  };

  return (
    <div className="page-scroll" style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      {/* Compact Single-Row Header Toolbar: Tabs Left, Status Right */}
      <div className="fed-header-strip">
        <div className="fed-subtabs" role="tablist" aria-label={t.federation.tabComputers}>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "computers"}
            className={`fed-subtab-btn ${activeTab === "computers" ? "active" : ""}`}
            onClick={() => setActiveTab("computers")}
          >
            <Laptop size={13} />
            <span>{t.federation.tabComputers}</span>
            {pendingIncoming.length > 0 && (
              <span className="pill amber" style={{ marginLeft: 2, padding: "0 5px" }}>
                {pendingIncoming.length}
              </span>
            )}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "cloud"}
            className={`fed-subtab-btn ${activeTab === "cloud" ? "active" : ""}`}
            onClick={() => setActiveTab("cloud")}
          >
            <Cloud size={13} />
            <span>{t.federation.tabCloudAi}</span>
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={activeTab === "advanced"}
            className={`fed-subtab-btn ${activeTab === "advanced" ? "active" : ""}`}
            onClick={() => setActiveTab("advanced")}
          >
            <Settings2 size={13} />
            <span>{t.federation.tabAdvanced}</span>
          </button>
        </div>

        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
          {status && (
            <>
              <span className="pill slate" style={{ fontWeight: 600 }}>
                {status.config.display_name}
              </span>
              <span
                className={`pill ${
                  status.iroh_online
                    ? "green"
                    : status.iroh_module_installed
                      ? "slate"
                      : "amber"
                }`}
                style={{ display: "inline-flex", alignItems: "center", gap: 5 }}
              >
                <span
                  className={`dot ${
                    status.iroh_online
                      ? "green"
                      : status.iroh_module_installed
                        ? "gray"
                        : "amber"
                  }`}
                />
                {status.iroh_online
                  ? t.federation.irohOnlineBadge
                  : status.iroh_module_installed
                    ? t.federation.irohOfflineBadge
                    : t.federation.irohNotInstalledBadge}
              </span>
              <span className="pill blue">
                {fmt(t.federation.statusConnectedCount, { count: hubs.length })}
              </span>
            </>
          )}
          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || refreshing}
            onClick={() => void handleRefreshAll()}
          >
            <RefreshCw size={13} className={refreshing ? "spin" : ""} />
            {t.federation.refreshBtn}
          </button>
        </div>
      </div>

      {status?.bind_error && (
        <div className="banner paused">
          <div className="banner-left">
            <span>{status.bind_error}</span>
          </div>
        </div>
      )}

      {/* ================= TAB 1: COMPUTERS (DEFAULT, ZERO-JARGON) ================= */}
      {activeTab === "computers" && (
        <>
          {pendingIncoming.length > 0 && (
            <section
              className="card"
              style={{
                border: "1px solid var(--amber)",
                background: "var(--amber-soft)",
                display: "flex",
                flexDirection: "column",
                gap: 8,
              }}
            >
              <div style={{ fontWeight: 650, fontSize: "var(--text-sm)" }}>
                {fmt(t.federation.incomingPairTitle, { count: pendingIncoming.length })}
              </div>
              {pendingIncoming.map((req) => (
                <div
                  key={req.request_id}
                  style={{
                    display: "flex",
                    alignItems: "center",
                    justifyContent: "space-between",
                    gap: 10,
                    flexWrap: "wrap",
                    padding: "8px 10px",
                    borderRadius: 6,
                    background: "var(--bg-surface)",
                  }}
                >
                  <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
                    <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                      <span style={{ fontWeight: 650 }}>{req.from_name}</span>
                      <span className="pill slate">{req.from_os}</span>
                      <span className="pill amber mono">
                        {t.federation.verifyCodeLabel}: {req.verification_code}
                      </span>
                    </div>
                    <div className="mono" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {req.from_ip} · {req.from_url}
                    </div>
                  </div>
                  <div style={{ display: "flex", gap: 8 }}>
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      disabled={pairActionId === req.request_id}
                      onClick={() => void handleApprovePair(req.request_id, req.from_name)}
                    >
                      <Check size={12} />
                      {t.federation.approveBtn}
                    </button>
                    <button
                      type="button"
                      className="btn btn-danger btn-sm"
                      disabled={pairActionId === req.request_id}
                      onClick={() => void handleRejectPair(req.request_id)}
                    >
                      <X size={12} />
                      {t.federation.rejectBtn}
                    </button>
                  </div>
                </div>
              ))}
            </section>
          )}

          {status && !status.iroh_module_installed && !cfg?.external_url && (
            <section className="card" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
              <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
                {t.federation.inviteNeedP2pHint}
              </div>
              {renderIrohModuleCard()}
            </section>
          )}

          {/* One-Click Bidirectional Invite Pair */}
          <div className="fed-quick-grid">
            {/* Left: Generate one-time invite code */}
            <section className="card" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
              <div>
                <div style={{ display: "flex", alignItems: "center", gap: 8, fontWeight: 650, fontSize: "var(--text-md)" }}>
                  <Link2 size={16} />
                  <span>{t.federation.inviteCreateTitle}</span>
                </div>
                <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 3, lineHeight: 1.5 }}>
                  {t.federation.inviteCreateDesc}
                </div>
              </div>

              <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <input
                  className="input"
                  style={{ flex: "1 1 0", minWidth: 0 }}
                  placeholder={t.federation.inviteLabelPlaceholder}
                  value={inviteLabel}
                  onChange={(e) => setInviteLabel(e.target.value)}
                />
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  style={{ flexShrink: 0, whiteSpace: "nowrap" }}
                  disabled={!online || creatingInvite || !canGenerateInvite}
                  onClick={() => void handleCreateInvite()}
                >
                  <Plus size={13} />
                  {creatingInvite ? t.federation.inviteGeneratingBtn : t.federation.inviteGenerateBtn}
                </button>
              </div>

              {generatedInvite && (
                <div className="fed-invite-result">
                  <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
                    <div style={{ display: "flex", alignItems: "center", gap: 6, fontWeight: 650, fontSize: "var(--text-sm)", color: "var(--green)" }}>
                      <Check size={14} />
                      <span>{t.federation.inviteCreatedTitle}</span>
                    </div>
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      onClick={async () => {
                        if (await copyText(generatedInvite.invite_code)) {
                          toast.success(t.federation.copiedToast);
                        }
                      }}
                    >
                      <Copy size={12} />
                      {t.federation.inviteCopyCodeBtn}
                    </button>
                  </div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
                    {t.federation.inviteCreatedHint}
                  </div>
                  <div
                    className="fed-invite-code-line mono"
                    title={generatedInvite.invite_code}
                    onClick={async () => {
                      if (await copyText(generatedInvite.invite_code)) {
                        toast.success(t.federation.copiedToast);
                      }
                    }}
                  >
                    {generatedInvite.invite_code}
                  </div>
                </div>
              )}

              {activeInvites.length > 0 && (
                <div style={{ display: "flex", flexDirection: "column", gap: 6, borderTop: "1px solid var(--border-subtle)", paddingTop: 10 }}>
                  <div style={{ fontSize: "var(--text-xs)", fontWeight: 600, color: "var(--text-muted)" }}>
                    {fmt(t.federation.inviteActiveListTitle, { count: activeInvites.length })}
                  </div>
                  {activeInvites.map((inv) => {
                    const displayLabel =
                      inv.label === "One-time Connect"
                        ? t.federation.inviteDefaultLabel
                        : inv.label;
                    return (
                      <div key={inv.invite_id} className="fed-invite-row">
                        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap", minWidth: 0 }}>
                          <span style={{ fontWeight: 600 }}>{displayLabel}</span>
                          <span className="pill slate mono">
                            {fmt(t.federation.inviteExpiresAt, {
                              time: formatDateTime(inv.expires_at, resolvedLocale),
                            })}
                          </span>
                        </div>
                        <button
                          type="button"
                          className="btn btn-sm"
                          style={{ flexShrink: 0 }}
                          disabled={revokingInviteId === inv.invite_id}
                          onClick={() => void handleRevokeInvite(inv.invite_id)}
                        >
                          <Trash2 size={11} />
                          {t.federation.inviteRevokeBtn}
                        </button>
                      </div>
                    );
                  })}
                </div>
              )}
            </section>

            {/* Right: Paste & connect */}
            <form
              className="card"
              onSubmit={handleConnectInvite}
              style={{ display: "flex", flexDirection: "column", gap: 12 }}
            >
              <div>
                <div style={{ display: "flex", alignItems: "center", gap: 8, fontWeight: 650, fontSize: "var(--text-md)" }}>
                  <Laptop size={16} />
                  <span>{t.federation.inviteRedeemTitle}</span>
                </div>
                <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 3, lineHeight: 1.5 }}>
                  {t.federation.inviteRedeemDesc}
                </div>
              </div>

              <input
                className="input mono"
                placeholder={t.federation.inviteCodePlaceholder}
                value={connectCodeInput}
                onChange={(e) => setConnectCodeInput(e.target.value)}
              />

              <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
                <input
                  className="input mono"
                  style={{ flex: "1 1 0", minWidth: 0 }}
                  placeholder={t.federation.invitePrefixPlaceholder}
                  value={connectPrefixInput}
                  onChange={(e) => setConnectPrefixInput(e.target.value)}
                />
                <button
                  type="submit"
                  className="btn btn-primary btn-sm"
                  style={{ flexShrink: 0, whiteSpace: "nowrap" }}
                  disabled={!online || connectingInvite || !connectCodeInput.trim()}
                >
                  <Check size={13} />
                  {connectingInvite ? t.federation.inviteConnectingBtn : t.federation.inviteConnectBtn}
                </button>
              </div>
            </form>
          </div>

          {/* Connected Computers List */}
          <section className="card" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
              <div style={{ display: "flex", alignItems: "center", gap: 8, fontWeight: 650, fontSize: "var(--text-md)" }}>
                <Activity size={16} />
                <span>{fmt(t.federation.remoteHubsTitle, { count: hubs.length })}</span>
              </div>
            </div>

            {hubs.length === 0 ? (
              <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                {t.federation.remoteHubsEmpty}
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
                {hubs.map((hub) => (
                  <div
                    key={hub.id}
                    style={{
                      padding: 12,
                      borderRadius: 10,
                      border: "1px solid var(--border-subtle)",
                      background: "var(--bg-elevated)",
                      display: "flex",
                      flexDirection: "column",
                      gap: 8,
                    }}
                  >
                    <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10, flexWrap: "wrap" }}>
                      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                        <span className={`dot ${!hub.enabled ? "gray" : hub.online ? "green" : "red"}`} />
                        <span style={{ fontWeight: 650 }}>{hub.display_name}</span>
                        {hub.os && <span className="pill slate">{hub.os}</span>}
                        <span className={`pill ${hub.mode === "paired" ? "teal" : "blue"}`}>
                          {hub.mode === "paired" ? t.federation.hubModePaired : t.federation.hubModeManual}
                        </span>
                        <span className="pill slate mono">
                          {t.federation.hubPrefixLabel}: {hub.peer_prefix}:*
                        </span>
                        <span className={`pill ${!hub.enabled ? "slate" : hub.online ? "green" : "red"}`}>
                          {!hub.enabled
                            ? t.federation.hubDisabled
                            : hub.online
                              ? t.federation.hubOnline
                              : t.federation.hubOffline}
                        </span>
                        {hub.online && hub.transport_kind && (
                          <span
                            className={`pill ${
                              hub.transport_kind === "iroh_direct"
                                ? "green"
                                : hub.transport_kind === "iroh_relay" ||
                                    hub.transport_kind === "wss-relay"
                                  ? "amber"
                                  : "blue"
                            }`}
                          >
                            {hub.transport_kind === "iroh_direct"
                              ? t.federation.transportIrohDirect
                              : hub.transport_kind === "iroh_relay"
                                ? t.federation.transportIrohRelay
                                : hub.transport_kind === "wss-relay"
                                  ? t.federation.transportWssRelay
                                  : t.federation.transportWs}
                          </span>
                        )}
                        {hub.online && hub.latency_ms != null && (
                          <span className="pill slate mono">
                            {fmt(t.federation.hubLatency, { ms: hub.latency_ms })}
                          </span>
                        )}
                      </div>

                      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={testingHubId === hub.id}
                          onClick={() => void handleTestHub(hub.id)}
                        >
                          {t.federation.testBtn}
                        </button>
                        <button
                          type="button"
                          className="btn btn-sm"
                          disabled={syncingHubId === hub.id}
                          onClick={() => void handleSyncHub(hub.id)}
                        >
                          {t.federation.syncBtn}
                        </button>
                        <button
                          type="button"
                          className="btn btn-sm"
                          onClick={() => openEditHubModal(hub)}
                        >
                          <Pencil size={11} />
                          {t.federation.editHubBtn}
                        </button>
                        <button
                          type="button"
                          className="btn btn-danger btn-sm"
                          onClick={() => setConfirmDeleteHub(hub)}
                        >
                          <Trash2 size={11} />
                          {t.federation.deleteBtn}
                        </button>
                      </div>
                    </div>

                    <div className="mono" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", wordBreak: "break-all" }}>
                      {hub.connected_url || hub.url}
                      {hub.fallback_urls.length > 0 ? ` (+${hub.fallback_urls.length} fallback)` : ""}
                      {hub.token_preview ? ` · ${hub.token_preview}` : ""}
                    </div>

                    {hub.last_error && (
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--red)" }}>
                        {hub.last_error}
                      </div>
                    )}

                    {hub.remote_peers.length > 0 && (
                      <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
                        {hub.remote_peers.map((rp) => (
                          <span key={rp.id} className="pill slate mono" style={{ display: "inline-flex", alignItems: "center", gap: 5 }}>
                            <span className={`dot ${rp.online ? "green" : "gray"}`} />
                            {hub.peer_prefix}:{rp.id}
                          </span>
                        ))}
                      </div>
                    )}
                  </div>
                ))}
              </div>
            )}
          </section>

          {/* Collapsible Drawer: Same Wi-Fi Nearby Computers & Iroh Module */}
          <section className="card" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
            <button
              type="button"
              className="fed-collapsible-header"
              onClick={() => setMoreComputersOpen((v) => !v)}
              aria-expanded={moreComputersOpen}
            >
              <div>
                <div style={{ display: "flex", alignItems: "center", gap: 8, fontWeight: 600, fontSize: "var(--text-sm)" }}>
                  {moreComputersOpen ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                  <Radio size={14} />
                  <span>{t.federation.moreComputersToggle}</span>
                  {(irohUpdateAvailable || lanNodes.length > 0) && (
                    <span className="pill green" style={{ padding: "0 6px" }}>
                      {irohUpdateAvailable ? t.federation.irohUpdateBadge : lanNodes.length}
                    </span>
                  )}
                </div>
                <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2, paddingLeft: 22 }}>
                  {t.federation.moreComputersDesc}
                </div>
              </div>
            </button>

            {moreComputersOpen && (
              <div style={{ display: "flex", flexDirection: "column", gap: 12, borderTop: "1px solid var(--border-subtle)", paddingTop: 12 }}>
                {renderIrohModuleCard()}

                {lanNodes.length === 0 ? (
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.lanEmpty}
                  </div>
                ) : (
                  <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
                    {lanNodes.map((node) => (
                      <div
                        key={node.node_id}
                        style={{
                          display: "flex",
                          alignItems: "center",
                          justifyContent: "space-between",
                          gap: 10,
                          flexWrap: "wrap",
                          padding: "8px 12px",
                          borderRadius: 8,
                          border: "1px solid var(--border-subtle)",
                          background: "var(--bg-elevated)",
                        }}
                      >
                        <div style={{ display: "flex", flexDirection: "column", gap: 2 }}>
                          <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
                            <Wifi size={14} />
                            <span style={{ fontWeight: 650 }}>{node.display_name}</span>
                            <span className="pill slate">{node.os}</span>
                            <span className="pill slate">{node.peer_count} peers</span>
                            {node.already_paired && (
                              <span className="pill green">{t.federation.pairedBadge}</span>
                            )}
                            {!node.allow_pairing && (
                              <span className="pill slate">{t.federation.pairingDisabledBadge}</span>
                            )}
                          </div>
                          <div className="mono" style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                            {node.url} · v{node.version}
                          </div>
                        </div>
                        {!node.already_paired && node.allow_pairing && (
                          <div style={{ display: "flex", gap: 6, alignItems: "center" }}>
                            <input
                              className="input mono"
                              style={{ width: 150 }}
                              placeholder={t.federation.pairPromptPrefixLabel}
                              value={pairPrefixByTarget[node.node_id] ?? ""}
                              onChange={(e) =>
                                setPairPrefixByTarget((prev) => ({
                                  ...prev,
                                  [node.node_id]: e.target.value,
                                }))
                              }
                            />
                            <button
                              type="button"
                              className="btn btn-primary btn-sm"
                              disabled={pairingTarget === node.url}
                              onClick={() => void handleInitiatePairing(node.url, node.node_id)}
                            >
                              <Link2 size={12} />
                              {pairingTarget === node.url ? t.federation.pairingBtn : t.federation.pairBtn}
                            </button>
                          </div>
                        )}
                      </div>
                    ))}
                  </div>
                )}

                <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
                  <input
                    className="input mono"
                    style={{ flex: "1 1 260px" }}
                    placeholder={t.federation.manualPairUrlPlaceholder}
                    value={manualPairUrl}
                    onChange={(e) => setManualPairUrl(e.target.value)}
                  />
                  <button
                    type="button"
                    className="btn btn-sm"
                    disabled={!online || !manualPairUrl.trim() || pairingTarget === manualPairUrl.trim()}
                    onClick={() => void handleInitiatePairing(manualPairUrl)}
                  >
                    <Link2 size={12} />
                    {t.federation.manualPairBtn}
                  </button>
                </div>

                {outgoingTrackers.length > 0 && (
                  <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                    <div style={{ fontSize: "var(--text-xs)", fontWeight: 600, color: "var(--text-muted)" }}>
                      {t.federation.outgoingPairTitle}
                    </div>
                    {outgoingTrackers.map((tr) => (
                      <div
                        key={tr.request_id}
                        style={{
                          display: "flex",
                          alignItems: "center",
                          justifyContent: "space-between",
                          gap: 8,
                          padding: "6px 10px",
                          borderRadius: 6,
                          background: "var(--bg-subtle)",
                          fontSize: "var(--text-xs)",
                        }}
                      >
                        <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                          <span style={{ fontWeight: 600 }}>{tr.target_name}</span>
                          <span className="mono">{tr.target_url}</span>
                          <span className="pill amber mono">
                            {t.federation.verifyCodeLabel}: {tr.verification_code}
                          </span>
                        </div>
                        <span
                          className={`pill ${
                            tr.status === "approved"
                              ? "green"
                              : tr.status === "rejected" || tr.status === "expired"
                                ? "red"
                                : "blue"
                          }`}
                        >
                          {tr.status}
                        </span>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </section>
        </>
      )}

      {/* ================= TAB 2: CLOUD AI (MUSE / HTTPS AGENTS) ================= */}
      {activeTab === "cloud" && (
        <>
          <div className="fed-cloud-intro">
            <Cloud size={15} style={{ color: "var(--blue)", flexShrink: 0, marginTop: 1 }} />
            <span>{isBridge ? t.federation.bridgeIntro : t.federation.cloudIntroText}</span>
          </div>

          <SelectDropdown
            value={cloudKit}
            ariaLabel={t.federation.cloudKitCardTitle}
            disabled={creatingCloudKit}
            options={cloudKitOptions}
            onChange={(value) => {
              setCloudKit(value as CloudKit);
              setCreatedCloudKit(null);
              setCloudAgentName("");
            }}
          />

          {!isBridge && <form
            className="card"
            onSubmit={handleSaveCloudUrl}
            style={{ display: "flex", flexDirection: "column", gap: 10 }}
          >
            <div>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                {t.federation.cloudUrlCardTitle}
              </div>
              <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 3 }}>
                {t.federation.cloudUrlCardDesc}
              </div>
            </div>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
              <input
                className="input mono"
                style={{ flex: "1 1 280px" }}
                placeholder={t.federation.cloudUrlPlaceholder}
                value={externalUrl}
                onChange={(e) => setExternalUrl(e.target.value)}
              />
              <button
                type="submit"
                className="btn btn-primary btn-sm"
                disabled={!online || savingCloudUrl}
              >
                <ShieldCheck size={13} />
                {savingCloudUrl ? t.federation.savingConfigBtn : t.federation.cloudUrlSaveBtn}
              </button>
            </div>
          </form>}

          <form
            className="card"
            onSubmit={handleCreateCloudKit}
            style={{ display: "flex", flexDirection: "column", gap: 12 }}
          >
            <div>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                {isBridge ? cloudKitOptions.find((opt) => opt.value === cloudKit)?.label : t.federation.cloudKitCardTitle}
              </div>
              <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 3 }}>
                {isTool ? t.federation.gptBotsToolDesc : isBridge
                  ? fmt(t.federation.bridgeDesc, { id: cloudNodeId })
                  : t.federation.cloudKitCardDesc}
              </div>
            </div>

            <div style={{ display: "flex", gap: 8, flexWrap: "wrap", alignItems: "center" }}>
              <input
                className="input"
                style={{ flex: "1 1 220px", maxWidth: 320 }}
                placeholder={cloudKit === "generic" ? t.federation.cloudAgentNamePlaceholder : cloudDefaultName}
                value={cloudAgentName}
                disabled={creatingCloudKit}
                onChange={(e) => {
                  setCloudAgentName(e.target.value);
                  if (cloudKit !== "generic") setCreatedCloudKit(null);
                }}
              />
              <button
                type="submit"
                className="btn btn-primary btn-sm"
                disabled={!online || creatingCloudKit || (isTool && !toolSchema)}
              >
                <Plus size={13} />
                {creatingCloudKit ? t.federation.cloudGeneratingKitBtn : t.federation.cloudGenerateKitBtn}
              </button>
              <button
                type="button"
                className="btn btn-sm"
                disabled={isTool && !toolSchema}
                onClick={async () => {
                  const guide = isTool ? toolSchema : isBridge
                    ? command
                    : fmt(t.federation.cloudGuidePromptTemplate, { url: cloudBaseUrl });
                  if (!guide) return;
                  if (await copyText(guide)) toast.success(t.federation.copiedToast);
                }}
              >
                <Copy size={12} />
                {isTool ? t.federation.copyOpenApi : isBridge ? t.federation.copyBridge : t.federation.copyCloudGuideBtn}
              </button>
            </div>

            {cloudPeers.length > 0 && (
              <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap", marginTop: -2 }}>
                <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                  {t.federation.cloudQuickFillPeerHint}
                </span>
                {cloudPeers.map((peer) => {
                  const peerNodeId = getCloudPeerNodeId(peer);
                  return (
                    <button
                      key={peer.id}
                      type="button"
                      className="btn btn-sm"
                      style={{
                        fontSize: "var(--text-xs)",
                        padding: "2px 8px",
                        borderRadius: 999,
                        height: "auto",
                      }}
                      disabled={creatingCloudKit}
                      onClick={() => {
                        setCloudAgentName(peerNodeId);
                        if (cloudKit !== "generic") setCreatedCloudKit(null);
                      }}
                    >
                      {peer.display_name || peer.id}
                    </button>
                  );
                })}
              </div>
            )}

            {isTool && !toolSchema && <span className="pill amber">{t.federation.gptBotsHttps}</span>}
            {isBridge && (
              <>
                <span style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
                  {bridgeHints[cloudKit]}
                </span>
                <code className="mono" style={{ overflowWrap: "anywhere" }}>{command}</code>
              </>
            )}

            {createdCloudKit && (
              <div className="fed-invite-result">
                <div style={{ fontWeight: 650, fontSize: "var(--text-sm)" }}>
                  {t.federation.cloudKitCreatedTitle} — {createdCloudKit.summary.label}
                </div>
                <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
                  {isBridge ? t.federation.bridgeTokenHint : t.federation.cloudKitCreatedHint}
                </div>
                <div
                  className="mono"
                  style={{
                    fontSize: "var(--text-xs)",
                    lineHeight: 1.55,
                    wordBreak: "break-all",
                    padding: "8px 10px",
                    borderRadius: 6,
                    background: "var(--bg-canvas)",
                    border: "1px solid var(--border-subtle)",
                  }}
                >
                  {!isBridge && <div>Base URL: {cloudBaseUrl}</div>}
                  <div>Node ID: {createdCloudKit.summary.remote_node_id || createdCloudKit.summary.label}</div>
                  <div>Token: {createdCloudKit.token}</div>
                  {cloudKit === "generic" && <div>Skill: {cloudBaseUrl}/api/v1/federation/skill</div>}
                </div>
                <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                  {cloudKit === "generic" && <button
                    type="button"
                    className="btn btn-primary btn-sm"
                    onClick={async () => {
                      const kit = [
                        `Base URL: ${cloudBaseUrl}`,
                        `Node ID: ${createdCloudKit.summary.remote_node_id || createdCloudKit.summary.label}`,
                        `Bearer Token: ${createdCloudKit.token}`,
                        `Skill URL: ${cloudBaseUrl}/api/v1/federation/skill`,
                      ].join("\n");
                      if (await copyText(kit)) toast.success(t.federation.copiedToast);
                    }}
                  >
                    <Copy size={12} />
                    {t.federation.cloudCopyFullKitBtn}
                  </button>}
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={async () => {
                      if (await copyText(createdCloudKit.token)) {
                        toast.success(t.federation.copiedToast);
                      }
                    }}
                  >
                    <Copy size={12} />
                    {t.federation.copyTokenBtn}
                  </button>
                </div>
              </div>
            )}
          </form>

          <section className="card" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div style={{ display: "flex", alignItems: "center", gap: 6, fontWeight: 650, fontSize: "var(--text-sm)" }}>
              <KeyRound size={14} />
              <span>{t.federation.cloudTokensTitle}</span>
            </div>
            {cloudTokens.length === 0 ? (
              <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                {t.federation.cloudNoTokensHint}
              </div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                {cloudTokens.map(renderTokenRow)}
              </div>
            )}
          </section>
        </>
      )}

      {/* ================= TAB 3: ADVANCED (POWER USERS) ================= */}
      {activeTab === "advanced" && (
        <>
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10, flexWrap: "wrap" }}>
            <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
              {status && (
                <>
                  <span className="pill slate mono">
                    {t.federation.nodeIdLabel}: {status.config.node_id.slice(0, 14)}
                  </span>
                  <span className="pill slate mono">
                    {t.federation.bindAddrLabel}: {status.bind_addr}
                  </span>
                  {status.lan_urls.slice(0, 2).map((u) => (
                    <button
                      key={u}
                      type="button"
                      className="pill accent mono"
                      style={{ cursor: "pointer", border: "none" }}
                      onClick={async () => {
                        if (await copyText(u)) toast.success(t.federation.copiedToast);
                      }}
                    >
                      <Copy size={11} />
                      {u}
                    </button>
                  ))}
                </>
              )}
            </div>
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => setGuideOpen(!guideOpen)}
              >
                <BookOpen size={13} />
                {guideOpen ? t.federation.guideBtnHide : t.federation.guideBtnShow}
              </button>
              <button
                type="button"
                className="btn btn-primary btn-sm"
                disabled={!online}
                onClick={openAddHubModal}
              >
                <Plus size={13} />
                {t.federation.addManualHubBtn}
              </button>
            </div>
          </div>

          {guideOpen && (() => {
            const activeSummary =
              guideMode === "iroh"
                ? t.federation.guideModeIrohSummary
                : guideMode === "lan"
                  ? t.federation.guideModeLanSummary
                  : t.federation.guideModeTunnelSummary;
            const activeSteps =
              guideMode === "iroh"
                ? t.federation.guideModeIrohSteps
                : guideMode === "lan"
                  ? t.federation.guideModeLanSteps
                  : t.federation.guideModeTunnelSteps;
            return (
              <section className="card fed-guide-card" aria-label={t.federation.guideTitle}>
                <div className="fed-guide-header">
                  <div>
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        gap: 8,
                        fontWeight: 650,
                        fontSize: "var(--text-md)",
                      }}
                    >
                      <BookOpen size={16} style={{ color: "var(--blue)" }} />
                      <span>{t.federation.guideTitle}</span>
                    </div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 3 }}>
                      {t.federation.guideSubtitle}
                    </div>
                  </div>
                  <button type="button" className="btn btn-sm" onClick={() => setGuideOpen(false)}>
                    <ChevronUp size={13} />
                    {t.federation.guideBtnHide}
                  </button>
                </div>

                <div className="fed-guide-tabs" role="tablist">
                  <button
                    type="button"
                    role="tab"
                    aria-selected={guideMode === "iroh"}
                    className={`fed-guide-tab ${guideMode === "iroh" ? "active" : ""}`}
                    onClick={() => setGuideMode("iroh")}
                  >
                    <Globe size={13} />
                    <span>{t.federation.guideModeIrohTab}</span>
                    <span className="pill green">{t.federation.guideModeIrohBadge}</span>
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={guideMode === "lan"}
                    className={`fed-guide-tab ${guideMode === "lan" ? "active" : ""}`}
                    onClick={() => setGuideMode("lan")}
                  >
                    <Wifi size={13} />
                    <span>{t.federation.guideModeLanTab}</span>
                    <span className="pill slate">{t.federation.guideModeLanBadge}</span>
                  </button>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={guideMode === "tunnel"}
                    className={`fed-guide-tab ${guideMode === "tunnel" ? "active" : ""}`}
                    onClick={() => setGuideMode("tunnel")}
                  >
                    <Link2 size={13} />
                    <span>{t.federation.guideModeTunnelTab}</span>
                    <span className="pill slate">{t.federation.guideModeTunnelBadge}</span>
                  </button>
                </div>

                <div className="fed-guide-summary">{activeSummary}</div>

                <div className="fed-guide-steps">
                  {activeSteps.map((step, idx) => (
                    <div key={step.title} className="fed-guide-step">
                      <span className="fed-guide-step-num">{idx + 1}</span>
                      <div>
                        <div className="fed-guide-step-title">{step.title}</div>
                        <div className="fed-guide-step-detail">{step.detail}</div>
                      </div>
                    </div>
                  ))}
                </div>

                <div className="fed-guide-usage">
                  <div style={{ fontWeight: 650, fontSize: "var(--text-xs)" }}>
                    {t.federation.guideUsageTitle}
                  </div>
                  <div className="fed-guide-usage-grid">
                    {t.federation.guideUsageItems.map((item) => (
                      <div key={item.label} className="fed-guide-usage-item">
                        <div style={{ fontWeight: 600, fontSize: "var(--text-xs)", color: "var(--text-primary)" }}>
                          {item.label}
                        </div>
                        <div style={{ marginTop: 3, fontSize: "var(--text-xs)", color: "var(--text-muted)", lineHeight: 1.5 }}>
                          {item.detail}
                        </div>
                      </div>
                    ))}
                  </div>
                </div>

                <div className="fed-guide-security">
                  <ShieldAlert size={14} style={{ color: "var(--amber)", flexShrink: 0, marginTop: 1 }} />
                  <span>{t.federation.guideSecurityNote}</span>
                </div>
              </section>
            );
          })()}

          <form className="card" onSubmit={handleSaveConfig} style={{ display: "flex", flexDirection: "column", gap: 14 }}>
            <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 12, flexWrap: "wrap" }}>
              <div>
                <div style={{ display: "flex", alignItems: "center", gap: 8, fontWeight: 650, fontSize: "var(--text-md)" }}>
                  <Globe size={16} />
                  <span>{t.federation.localCardTitle}</span>
                </div>
                <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 3 }}>
                  {t.federation.localCardDesc}
                </div>
              </div>
              <button
                type="submit"
                className="btn btn-primary btn-sm"
                disabled={!online || savingConfig}
              >
                <ShieldCheck size={13} />
                {savingConfig ? t.federation.savingConfigBtn : t.federation.saveConfigBtn}
              </button>
            </div>

            <div className="toggle-grid">
              <div className="toggle-row">
                <label htmlFor="fed-enabled" style={{ flex: 1, cursor: "pointer" }}>
                  <div style={{ fontWeight: 600 }}>{t.federation.enabledLabel}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.enabledDesc}
                  </div>
                </label>
                <UiSwitch id="fed-enabled" checked={enabled} onCheckedChange={setEnabled} />
              </div>

              <div className="toggle-row">
                <label htmlFor="fed-discoverable" style={{ flex: 1, cursor: "pointer" }}>
                  <div style={{ fontWeight: 600 }}>{t.federation.discoverableLabel}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.discoverableDesc}
                  </div>
                </label>
                <UiSwitch id="fed-discoverable" checked={discoverable} onCheckedChange={setDiscoverable} />
              </div>

              <div className="toggle-row">
                <label htmlFor="fed-lan-pair" style={{ flex: 1, cursor: "pointer" }}>
                  <div style={{ fontWeight: 600 }}>{t.federation.allowLanPairingLabel}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.allowLanPairingDesc}
                  </div>
                </label>
                <UiSwitch id="fed-lan-pair" checked={allowLanPairing} onCheckedChange={setAllowLanPairing} />
              </div>

              <div className="toggle-row">
                <label htmlFor="fed-any-host" style={{ flex: 1, cursor: "pointer" }}>
                  <div style={{ fontWeight: 600 }}>{t.federation.allowAnyTunnelHostLabel}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.allowAnyTunnelHostDesc}
                  </div>
                </label>
                <UiSwitch id="fed-any-host" checked={allowAnyTunnelHost} onCheckedChange={setAllowAnyTunnelHost} />
              </div>

              <div className="toggle-row">
                <label htmlFor="fed-remote-verify" style={{ flex: 1, cursor: "pointer" }}>
                  <div style={{ fontWeight: 600 }}>{t.federation.allowRemoteVerifyLabel}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.allowRemoteVerifyDesc}
                  </div>
                </label>
                <UiSwitch id="fed-remote-verify" checked={allowRemoteVerifyCmd} onCheckedChange={setAllowRemoteVerifyCmd} />
              </div>

              <div className="toggle-row">
                <label htmlFor="fed-workspace-proj" style={{ flex: 1, cursor: "pointer" }}>
                  <div style={{ fontWeight: 600 }}>{t.federation.workspaceProjectionLabel}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.workspaceProjectionDesc}
                  </div>
                </label>
                <UiSwitch
                  id="fed-workspace-proj"
                  checked={workspaceProjectionEnabled}
                  onCheckedChange={setWorkspaceProjectionEnabled}
                />
              </div>

              <div
                style={{
                  padding: "8px 10px",
                  borderRadius: 6,
                  border: "1px solid var(--amber)",
                  background: "var(--amber-soft)",
                  fontSize: "var(--text-xs)",
                  color: "var(--text-primary)",
                }}
              >
                {t.federation.workspaceProjectionWarning}
              </div>

              <div className="toggle-row">
                <label htmlFor="fed-workspace-auto-apply" style={{ flex: 1, cursor: "pointer" }}>
                  <div style={{ fontWeight: 600 }}>{t.federation.workspaceAutoApplyLabel}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.workspaceAutoApplyDesc}
                  </div>
                </label>
                <UiSwitch
                  id="fed-workspace-auto-apply"
                  checked={projectionAutoApply}
                  onCheckedChange={setProjectionAutoApply}
                />
              </div>

              <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(160px, 1fr))", gap: 8 }}>
                <label className="field">
                  <span className="field-label">{t.federation.workspaceMaxMbLabel}</span>
                  <input
                    type="number"
                    min={1}
                    className="input mono"
                    value={projectionMaxMb}
                    onChange={(e) => setProjectionMaxMb(Number(e.target.value) || 200)}
                  />
                </label>
                <label className="field">
                  <span className="field-label">{t.federation.workspaceTotalMaxMbLabel}</span>
                  <input
                    type="number"
                    min={1}
                    className="input mono"
                    value={projectionTotalMaxMb}
                    onChange={(e) => setProjectionTotalMaxMb(Number(e.target.value) || 2048)}
                  />
                </label>
                <label className="field">
                  <span className="field-label">{t.federation.workspaceTtlHoursLabel}</span>
                  <input
                    type="number"
                    min={1}
                    className="input mono"
                    value={projectionTtlHours}
                    onChange={(e) => setProjectionTtlHours(Number(e.target.value) || 24)}
                  />
                </label>
              </div>

              <div className="toggle-row">
                <label htmlFor="fed-iroh-enabled" style={{ flex: 1, cursor: "pointer" }}>
                  <div style={{ fontWeight: 600 }}>{t.federation.irohEnabledLabel}</div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {t.federation.irohEnabledDesc}
                  </div>
                </label>
                <UiSwitch id="fed-iroh-enabled" checked={irohEnabled} onCheckedChange={setIrohEnabled} />
              </div>
            </div>

            {renderIrohModuleCard()}

            <div className="form-grid">
              <label className="field">
                <span className="field-label">{t.federation.displayNameLabel}</span>
                <input
                  className="input"
                  value={displayName}
                  onChange={(e) => setDisplayName(e.target.value)}
                />
              </label>

              <div className="field">
                <span className="field-label">{t.federation.listenModeLabel}</span>
                <SelectDropdown
                  value={listenMode}
                  options={[
                    { value: "loopback_only", label: t.federation.listenLoopback },
                    { value: "lan_all_interfaces", label: t.federation.listenLan },
                  ]}
                  onChange={(v) => setListenMode(v as FederationListenMode)}
                  ariaLabel={t.federation.listenModeLabel}
                />
                {needsRestartForListen && (
                  <span style={{ fontSize: "var(--text-xs)", color: "var(--amber)" }}>
                    {t.federation.restartRequiredHint}
                  </span>
                )}
              </div>

              <label className="field">
                <span className="field-label">{t.federation.externalUrlLabel}</span>
                <input
                  className="input mono"
                  placeholder={t.federation.externalUrlPlaceholder}
                  value={externalUrl}
                  onChange={(e) => setExternalUrl(e.target.value)}
                />
              </label>

              <label className="field">
                <span className="field-label">{t.federation.allowedHostsLabel}</span>
                <input
                  className="input mono"
                  placeholder={t.federation.allowedHostsPlaceholder}
                  value={allowedHosts}
                  onChange={(e) => setAllowedHosts(e.target.value)}
                />
              </label>

              <div className="field">
                <span className="field-label">{t.federation.irohRelayModeLabel}</span>
                <SelectDropdown
                  value={irohRelayMode}
                  options={[
                    { value: "default", label: t.federation.irohRelayDefault },
                    { value: "custom", label: t.federation.irohRelayCustom },
                    { value: "disabled", label: t.federation.irohRelayDisabled },
                  ]}
                  onChange={(v) => setIrohRelayMode(v as IrohRelayMode)}
                  ariaLabel={t.federation.irohRelayModeLabel}
                />
              </div>

              {irohRelayMode === "custom" && (
                <label className="field">
                  <span className="field-label">{t.federation.irohCustomRelayUrlLabel}</span>
                  <input
                    className="input mono"
                    placeholder={t.federation.irohCustomRelayUrlPlaceholder}
                    value={irohCustomRelayUrl}
                    onChange={(e) => setIrohCustomRelayUrl(e.target.value)}
                  />
                </label>
              )}
            </div>

            {/* Full Inbound Share Tokens Management */}
            <div style={{ borderTop: "1px solid var(--border-subtle)", paddingTop: 12, display: "flex", flexDirection: "column", gap: 10 }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
                <div style={{ display: "flex", alignItems: "center", gap: 6, fontWeight: 600 }}>
                  <KeyRound size={14} />
                  <span>{t.federation.tokensTitle}</span>
                </div>
                <button
                  type="button"
                  className="btn btn-sm btn-primary"
                  disabled={!online}
                  onClick={openTokenModal}
                >
                  <Plus size={12} />
                  {t.federation.createTokenBtn}
                </button>
              </div>

              {createdToken && (
                <div
                  style={{
                    padding: 10,
                    borderRadius: 8,
                    border: "1px solid var(--green)",
                    background: "var(--green-soft)",
                    display: "flex",
                    flexDirection: "column",
                    gap: 6,
                  }}
                >
                  <div style={{ fontWeight: 650, fontSize: "var(--text-sm)" }}>
                    {t.federation.tokenCreatedTitle} — {createdToken.summary.label}
                  </div>
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-secondary)" }}>
                    {t.federation.tokenCreatedHint}
                  </div>
                  <div className="mono" style={{ fontSize: "var(--text-xs)", wordBreak: "break-all" }}>
                    {createdToken.token}
                  </div>
                  <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
                    <button
                      type="button"
                      className="btn btn-sm"
                      onClick={async () => {
                        if (await copyText(createdToken.token)) {
                          toast.success(t.federation.copiedToast);
                        }
                      }}
                    >
                      <Copy size={11} />
                      {t.federation.copyTokenBtn}
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm"
                      onClick={async () => {
                        const snippet = `flock federation add --name "${displayName || "Remote"}" --hub-url "${suggestedConnectUrl}" --token "${createdToken.token}"`;
                        if (await copyText(snippet)) {
                          toast.success(t.federation.copiedToast);
                        }
                      }}
                    >
                      <Copy size={11} />
                      {t.federation.copyConnectSnippetBtn}
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm"
                      onClick={async () => {
                        const guide = fmt(t.federation.cloudGuidePromptTemplate, {
                          url: suggestedConnectUrl,
                        });
                        if (await copyText(guide)) {
                          toast.success(t.federation.copiedToast);
                        }
                      }}
                    >
                      <Copy size={11} />
                      {t.federation.copyCloudGuideBtn}
                    </button>
                  </div>
                </div>
              )}

              {allTokens.length === 0 ? (
                <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                  {t.federation.noTokensHint}
                </div>
              ) : (
                <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                  {allTokens.map(renderTokenRow)}
                </div>
              )}
            </div>
          </form>

          <WorkspaceStorageCard online={online} />
        </>
      )}

      {/* Generate Inbound Token Modal */}
      {tokenModalOpen && (
        <div className="modal-backdrop" role="dialog" aria-modal="true">
          <div className="modal-panel" style={{ maxWidth: 480, width: "92%" }}>
            <div className="modal-header">
              <div className="modal-title-wrap">
                <KeyRound size={15} />
                <span style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                  {t.federation.tokenModalTitle}
                </span>
              </div>
              <button
                type="button"
                className="btn btn-sm"
                disabled={creatingToken}
                onClick={() => setTokenModalOpen(false)}
              >
                <X size={14} />
              </button>
            </div>
            <form onSubmit={handleCreateToken}>
              <div className="modal-body" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                <label className="field">
                  <span className="field-label">{t.federation.tokenLabelLabel}</span>
                  <input
                    className="input"
                    autoFocus
                    placeholder={t.federation.tokenLabelPlaceholder}
                    value={newTokenLabel}
                    onChange={(e) => setNewTokenLabel(e.target.value)}
                  />
                </label>
                <label className="field">
                  <span className="field-label">{t.federation.tokenRemoteNodeLabel}</span>
                  <input
                    className="input mono"
                    placeholder={t.federation.tokenRemoteNodePlaceholder}
                    value={newTokenRemoteNodeId}
                    onChange={(e) => setNewTokenRemoteNodeId(e.target.value)}
                  />
                </label>
                {(hubs.some((h) => h.remote_node_id) || cloudPeers.length > 0) && (
                  <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap", marginTop: -4 }}>
                    <span style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {t.federation.tokenQuickFillNodeHint}
                    </span>
                    {hubs
                      .filter((h): h is RemoteHubSummary & { remote_node_id: string } =>
                        Boolean(h.remote_node_id),
                      )
                      .map((hub) => (
                        <button
                          key={hub.id}
                          type="button"
                          className="btn btn-sm"
                          style={{
                            fontSize: "var(--text-xs)",
                            padding: "2px 8px",
                            borderRadius: 999,
                            height: "auto",
                          }}
                          onClick={() => {
                            setNewTokenRemoteNodeId(hub.remote_node_id);
                            if (!newTokenLabel.trim()) {
                              setNewTokenLabel(hub.display_name);
                            }
                          }}
                        >
                          {hub.display_name}
                        </button>
                      ))}
                    {cloudPeers.map((peer) => {
                      const peerNodeId = getCloudPeerNodeId(peer);
                      return (
                        <button
                          key={`cloud-${peer.id}`}
                          type="button"
                          className="btn btn-sm"
                          style={{
                            fontSize: "var(--text-xs)",
                            padding: "2px 8px",
                            borderRadius: 999,
                            height: "auto",
                          }}
                          onClick={() => {
                            setNewTokenRemoteNodeId(peerNodeId);
                            if (!newTokenLabel.trim()) {
                              setNewTokenLabel(peer.display_name || peer.id);
                            }
                          }}
                        >
                          {peer.display_name || peer.id}
                        </button>
                      );
                    })}
                  </div>
                )}
                <div className="field">
                  <span className="field-label">{t.federation.tokenScopePresetLabel}</span>
                  <SelectDropdown
                    value={newTokenScopePreset}
                    options={[
                      {
                        value: "full",
                        label: t.federation.tokenScopePresetFull,
                        description: t.federation.tokenScopePresetFullDesc,
                      },
                      {
                        value: "cloud_peer",
                        label: t.federation.tokenScopePresetCloudPeer,
                        description: t.federation.tokenScopePresetCloudPeerDesc,
                      },
                    ]}
                    onChange={(v) => setNewTokenScopePreset(v as TokenScopePreset)}
                    ariaLabel={t.federation.tokenScopePresetLabel}
                    size="sm"
                  />
                  <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                    {newTokenScopePreset === "full"
                      ? t.federation.tokenScopePresetFullDesc
                      : t.federation.tokenScopePresetCloudPeerDesc}
                  </div>
                </div>
                <div className="toggle-row">
                  <label htmlFor="fed-token-ws-scope" style={{ flex: 1, cursor: "pointer" }}>
                    <div style={{ fontWeight: 600, fontSize: "var(--text-xs)" }}>
                      {t.federation.workspaceTokenGrantScopesLabel}
                    </div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {t.federation.workspaceTokenGrantScopesDesc}
                    </div>
                  </label>
                  <UiSwitch
                    id="fed-token-ws-scope"
                    checked={newTokenGrantWorkspaceSync}
                    onCheckedChange={setNewTokenGrantWorkspaceSync}
                  />
                </div>
              </div>
              <div className="modal-footer">
                <button
                  type="button"
                  className="btn"
                  disabled={creatingToken}
                  onClick={() => setTokenModalOpen(false)}
                >
                  {t.federation.cancelBtn}
                </button>
                <button
                  type="submit"
                  className="btn btn-primary"
                  disabled={!online || creatingToken}
                >
                  <Plus size={12} />
                  {t.federation.createTokenBtn}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* Manual / Edit Hub Modal (available from all tabs) */}
      {hubModalOpen && (
        <div className="modal-backdrop" role="dialog" aria-modal="true">
          <div className="modal-panel" style={{ maxWidth: 520, width: "92%" }}>
            <div className="modal-header">
              <div className="modal-title-wrap">
                <span style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                  {editingHub
                    ? fmt(t.federation.hubModalEditTitle, { name: editingHub.display_name })
                    : t.federation.hubModalAddTitle}
                </span>
              </div>
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => setHubModalOpen(false)}
              >
                <X size={14} />
              </button>
            </div>
            <form onSubmit={handleSaveHub}>
              <div className="modal-body" style={{ display: "flex", flexDirection: "column", gap: 12 }}>
                <label className="field">
                  <span className="field-label">{t.federation.hubNameLabel}</span>
                  <input
                    className="input"
                    required
                    value={hubName}
                    onChange={(e) => setHubName(e.target.value)}
                    placeholder="Windows PC"
                  />
                </label>
                <label className="field">
                  <span className="field-label">{t.federation.hubUrlLabel}</span>
                  <input
                    className="input mono"
                    required
                    value={hubUrl}
                    onChange={(e) => setHubUrl(e.target.value)}
                    placeholder="iroh://<EndpointId> or https://win-flock.trycloudflare.com"
                  />
                </label>
                <label className="field">
                  <span className="field-label">{t.federation.hubFallbackUrlsLabel}</span>
                  <textarea
                    className="input mono"
                    rows={2}
                    value={hubFallbackUrls}
                    onChange={(e) => setHubFallbackUrls(e.target.value)}
                    placeholder={t.federation.hubFallbackUrlsPlaceholder}
                  />
                </label>
                <label className="field">
                  <span className="field-label">{t.federation.hubTokenLabel}</span>
                  <input
                    type="password"
                    className="input mono"
                    required={!editingHub}
                    value={hubToken}
                    onChange={(e) => setHubToken(e.target.value)}
                    placeholder={editingHub ? t.federation.hubTokenKeepPlaceholder : "flk_fed_..."}
                  />
                </label>
                <label className="field">
                  <span className="field-label">{t.federation.hubPrefixLabel}</span>
                  <input
                    className="input mono"
                    value={hubPrefix}
                    onChange={(e) => setHubPrefix(e.target.value)}
                    placeholder="win"
                  />
                </label>
                <div className="toggle-row">
                  <label htmlFor="hub-modal-enabled" style={{ flex: 1, cursor: "pointer" }}>
                    <div style={{ fontWeight: 600 }}>{t.federation.hubOnline}</div>
                  </label>
                  <UiSwitch id="hub-modal-enabled" checked={hubEnabled} onCheckedChange={setHubEnabled} />
                </div>
                <div className="toggle-row">
                  <label htmlFor="hub-modal-autosync" style={{ flex: 1, cursor: "pointer" }}>
                    <div style={{ fontWeight: 600 }}>{t.federation.hubAutoSyncLabel}</div>
                  </label>
                  <UiSwitch id="hub-modal-autosync" checked={hubAutoSync} onCheckedChange={setHubAutoSync} />
                </div>
              </div>
              <div className="modal-footer">
                <button
                  type="button"
                  className="btn"
                  onClick={() => setHubModalOpen(false)}
                >
                  {t.federation.cancelBtn}
                </button>
                <button
                  type="submit"
                  className="btn btn-primary"
                  disabled={savingHub || !hubUrl.trim() || (!editingHub && !hubToken.trim())}
                >
                  {t.federation.saveHubBtn}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      <ConfirmDialog
        open={confirmDeleteHub !== null}
        onOpenChange={(open) => {
          if (!open) setConfirmDeleteHub(null);
        }}
        title={t.federation.confirmDeleteHubTitle}
        description={
          confirmDeleteHub
            ? fmt(t.federation.confirmDeleteHubDesc, { name: confirmDeleteHub.display_name })
            : ""
        }
        confirmLabel={t.federation.deleteBtn}
        cancelLabel={t.federation.cancelBtn}
        destructive
        busy={deletingHub}
        onConfirm={handleDeleteHub}
      />

      <ConfirmDialog
        open={confirmRevokeToken !== null}
        onOpenChange={(open) => {
          if (!open && revokingTokenId === null) setConfirmRevokeToken(null);
        }}
        title={t.federation.confirmRevokeTokenTitle}
        description={
          confirmRevokeToken
            ? fmt(t.federation.confirmRevokeTokenDesc, {
                label: confirmRevokeToken.label || confirmRevokeToken.id,
                preview: confirmRevokeToken.token_preview,
              })
            : ""
        }
        confirmLabel={t.federation.revokeTokenBtn}
        cancelLabel={t.federation.cancelBtn}
        destructive
        busy={revokingTokenId !== null}
        onConfirm={() => {
          if (confirmRevokeToken) {
            return handleRevokeToken(confirmRevokeToken.id);
          }
        }}
      />
    </div>
  );
};
