import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  Check,
  Code2,
  Eye,
  FolderSearch,
  Lock,
  Pencil,
  PlugZap,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Server,
  Trash2,
  Unplug,
  Wrench,
} from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../api";
import { getHarnessMeta, getHarnessShortLabel } from "../harnesses";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import {
  ASSET_PEERS,
  type AssetMutationResult,
  type DiscoveredMcpGroup,
  type ManagedMcpServer,
  type McpListedTool,
  type McpServerView,
  type McpToolsSchemaResponse,
  type McpTransport,
  type UpsertMcpServerRequest,
} from "../types";
import {
  AssetMutationPreviewBody,
  ExternalSourcesModal,
  formatSourceHarnessLabel,
  inferPeersFromHarnesses,
  isExternalSourceHarness,
  PeerToggleMatrix,
  toAssetPeerId,
  togglePeerInList,
} from "./AssetMatrixShared";
import { SelectDropdown } from "./Dropdown";
import { PeerAvatar } from "./PeerAvatar";
import { ConfirmDialog } from "./ui/AlertDialog";
import { ModalDialog } from "./ui/Dialog";
import { UiSwitch } from "./ui/Switch";
import { UiTooltip } from "./ui/Tooltip";

interface McpHubViewProps {
  online: boolean;
  peerAvatars?: Record<string, string>;
}

interface KeyValueRow {
  key: string;
  value: string;
}

interface McpFormState {
  isEdit: boolean;
  id: string;
  description: string;
  transportType: "stdio" | "http" | "sse";
  command: string;
  argsText: string;
  cwd: string;
  url: string;
  envRows: KeyValueRow[];
  headerRows: KeyValueRow[];
  enabledPeers: string[];
  keepAlive: boolean;
  idleTimeoutSecs: number;
  callTimeoutSecs: number;
}

function recordToRows(rec?: Record<string, string>): KeyValueRow[] {
  if (!rec) return [];
  return Object.entries(rec).map(([key, value]) => ({ key, value }));
}

function rowsToRecord(rows: KeyValueRow[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const row of rows) {
    const k = row.key.trim();
    if (k) out[k] = row.value;
  }
  return out;
}

function buildInitialForm(server?: ManagedMcpServer | null): McpFormState {
  if (!server) {
    return {
      isEdit: false,
      id: "",
      description: "",
      transportType: "stdio",
      command: "",
      argsText: "",
      cwd: "",
      url: "",
      envRows: [],
      headerRows: [],
      enabledPeers: [...ASSET_PEERS],
      keepAlive: false,
      idleTimeoutSecs: 600,
      callTimeoutSecs: 60,
    };
  }
  const t = server.transport;
  return {
    isEdit: true,
    id: server.id,
    description: server.description ?? "",
    transportType: t.type,
    command: t.type === "stdio" ? t.command : "",
    argsText: t.type === "stdio" ? t.args.join("\n") : "",
    cwd: t.type === "stdio" ? t.cwd ?? "" : "",
    url: t.type !== "stdio" ? t.url : "",
    envRows: t.type === "stdio" ? recordToRows(t.env) : [],
    headerRows: t.type !== "stdio" ? recordToRows(t.headers) : [],
    enabledPeers: [...server.enabled_peers],
    keepAlive: server.keep_alive,
    idleTimeoutSecs: server.idle_timeout_secs || 600,
    callTimeoutSecs: server.call_timeout_secs || 60,
  };
}

function formToPayload(form: McpFormState): UpsertMcpServerRequest {
  const transport: McpTransport =
    form.transportType === "stdio"
      ? {
          type: "stdio",
          command: form.command.trim(),
          args: form.argsText
            .split("\n")
            .map((s) => s.trim())
            .filter(Boolean),
          env: rowsToRecord(form.envRows),
          cwd: form.cwd.trim() ? form.cwd.trim() : null,
        }
      : {
          type: form.transportType,
          url: form.url.trim(),
          headers: rowsToRecord(form.headerRows),
        };

  return {
    id: form.id.trim(),
    description: form.description.trim() ? form.description.trim() : null,
    transport,
    enabled_peers: form.enabledPeers,
    keep_alive: form.keepAlive,
    idle_timeout_secs: Math.max(10, Number(form.idleTimeoutSecs) || 600),
    call_timeout_secs: Math.max(5, Number(form.callTimeoutSecs) || 60),
  };
}

function normalizeStringMap(raw: unknown): Record<string, string> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
    if (k.trim()) out[k.trim()] = v == null ? "" : String(v);
  }
  return out;
}

function parseRawMcpJson(
  rawText: string,
  fallback: McpFormState
): UpsertMcpServerRequest {
  const parsed = JSON.parse(rawText) as Record<string, unknown>;
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("Expected a JSON object");
  }

  let candidate = parsed;
  let inferredId =
    typeof parsed.id === "string" && parsed.id.trim()
      ? parsed.id.trim()
      : fallback.id.trim();

  if (
    parsed.mcpServers &&
    typeof parsed.mcpServers === "object" &&
    !Array.isArray(parsed.mcpServers)
  ) {
    const entries = Object.entries(parsed.mcpServers as Record<string, unknown>);
    if (entries.length === 0) {
      throw new Error("mcpServers object is empty");
    }
    const [firstId, firstVal] = entries[0];
    if (!inferredId) inferredId = firstId;
    if (!firstVal || typeof firstVal !== "object" || Array.isArray(firstVal)) {
      throw new Error("Invalid mcpServers entry");
    }
    candidate = firstVal as Record<string, unknown>;
  }

  const rawTransport =
    candidate.transport &&
    typeof candidate.transport === "object" &&
    !Array.isArray(candidate.transport)
      ? (candidate.transport as Record<string, unknown>)
      : candidate;

  const rawType =
    typeof rawTransport.type === "string"
      ? rawTransport.type.trim().toLowerCase()
      : typeof rawTransport.command === "string"
        ? "stdio"
        : typeof rawTransport.url === "string"
          ? "http"
          : "";

  let transport: McpTransport;
  if (rawType === "stdio") {
    const command =
      typeof rawTransport.command === "string" ? rawTransport.command.trim() : "";
    if (!command) throw new Error("Missing `command` for stdio transport");
    const args = Array.isArray(rawTransport.args)
      ? rawTransport.args.map((a) => String(a))
      : [];
    const env = normalizeStringMap(rawTransport.env);
    const cwd =
      typeof rawTransport.cwd === "string" && rawTransport.cwd.trim()
        ? rawTransport.cwd.trim()
        : null;
    transport = { type: "stdio", command, args, env, cwd };
  } else if (rawType === "http" || rawType === "sse") {
    const url = typeof rawTransport.url === "string" ? rawTransport.url.trim() : "";
    if (!url) throw new Error(`Missing \`url\` for ${rawType} transport`);
    const headers = normalizeStringMap(rawTransport.headers);
    transport = { type: rawType, url, headers };
  } else {
    throw new Error("Could not determine transport type (`stdio`, `http`, or `sse`)");
  }

  const enabledPeers = Array.isArray(candidate.enabled_peers)
    ? candidate.enabled_peers.map((p) => String(p).trim().toLowerCase()).filter(Boolean)
    : fallback.enabledPeers;

  return {
    id: fallback.isEdit ? fallback.id : inferredId,
    description:
      typeof candidate.description === "string"
        ? candidate.description.trim() || null
        : fallback.description.trim() || null,
    transport,
    enabled_peers: enabledPeers,
    keep_alive:
      typeof candidate.keep_alive === "boolean"
        ? candidate.keep_alive
        : fallback.keepAlive,
    idle_timeout_secs:
      typeof candidate.idle_timeout_secs === "number"
        ? candidate.idle_timeout_secs
        : fallback.idleTimeoutSecs,
    call_timeout_secs:
      typeof candidate.call_timeout_secs === "number"
        ? candidate.call_timeout_secs
        : fallback.callTimeoutSecs,
  };
}

function summarizeTransport(t: McpTransport): string {
  if (t.type === "stdio") {
    return t.args.length > 0 ? `${t.command} ${t.args.join(" ")}` : t.command;
  }
  return t.url;
}

function statusPillTone(status: string): string {
  const norm = status.trim().toLowerCase();
  if (norm === "running" || norm === "connected") return "green";
  if (norm === "cached") return "blue";
  if (norm === "error" || norm === "failed") return "red";
  return "slate";
}

function transportPillTone(kind: McpTransport["type"]): string {
  if (kind === "stdio") return "purple";
  if (kind === "http") return "teal";
  return "amber";
}

export const McpHubView: React.FC<McpHubViewProps> = ({
  online,
  peerAvatars,
}) => {
  const { preferences, resolvedLocale: locale, t } = usePreferences();
  const uiStyle = preferences.uiStyle;

  const [managed, setManaged] = useState<McpServerView[]>([]);
  const [discovered, setDiscovered] = useState<DiscoveredMcpGroup[]>([]);
  const [loading, setLoading] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [filterMode, setFilterMode] = useState<"all" | "managed" | "unmanaged">("all");

  // Add/Edit MCP Modal
  const [formModalOpen, setFormModalOpen] = useState(false);
  const [formTab, setFormTab] = useState<"form" | "json">("form");
  const [formState, setFormState] = useState<McpFormState>(() => buildInitialForm());
  const [rawJsonText, setRawJsonText] = useState("");
  const [formError, setFormError] = useState<string | null>(null);

  // Tool & Schema Inspector Modal
  const [inspectorServerId, setInspectorServerId] = useState<string | null>(null);
  const [inspectorQuery, setInspectorQuery] = useState("");
  const [inspectorTools, setInspectorTools] = useState<McpListedTool[]>([]);
  const [inspectorLoading, setInspectorLoading] = useState(false);
  const [selectedTool, setSelectedTool] = useState<McpListedTool | null>(null);
  const [toolSchema, setToolSchema] = useState<McpToolsSchemaResponse | null>(null);
  const [schemaLoading, setSchemaLoading] = useState(false);

  // Adopt & Take Over Modal
  const [adoptGroup, setAdoptGroup] = useState<DiscoveredMcpGroup | null>(null);
  const [adoptSourceHarness, setAdoptSourceHarness] = useState<string>("");
  const [adoptPeers, setAdoptPeers] = useState<string[]>([]);
  const [adoptTakeOverHarnesses, setAdoptTakeOverHarnesses] = useState<string[]>([]);
  const [adoptPreview, setAdoptPreview] = useState<AssetMutationResult | null>(null);

  // Rollback Dry-Run Modal
  const [rollbackTarget, setRollbackTarget] = useState<{
    serverId: string | null;
    result: AssetMutationResult;
  } | null>(null);

  // Delete Confirm Modal
  const [deleteTargetId, setDeleteTargetId] = useState<string | null>(null);
  const [sourcesOpen, setSourcesOpen] = useState(false);

  const loadOverview = useCallback(async () => {
    setLoading(true);
    try {
      const ov = await api.getMcpOverview();
      setManaged(ov.managed);
      setDiscovered(ov.discovered);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (online) {
      void loadOverview();
    }
  }, [online, loadOverview]);

  const builtinGatewayGroup = useMemo(
    () =>
      discovered.find((g) => g.id.toLowerCase() === "flock" && g.locked) ?? null,
    [discovered]
  );

  const unmanagedDiscovered = useMemo(
    () =>
      discovered.filter((g) => !(g.id.toLowerCase() === "flock" && g.locked)),
    [discovered]
  );

  const builtinGatewayPeers = useMemo(() => {
    if (!builtinGatewayGroup) return [] as string[];
    const seen = new Set<string>();
    const list: string[] = [];
    for (const inst of builtinGatewayGroup.instances) {
      if (!seen.has(inst.harness)) {
        seen.add(inst.harness);
        list.push(inst.harness);
      }
    }
    return list;
  }, [builtinGatewayGroup]);

  const builtinGatewayEndpoint = useMemo(() => {
    if (!builtinGatewayGroup) return "http://127.0.0.1:47200/mcp";
    for (const inst of builtinGatewayGroup.instances) {
      const tr = inst.transport;
      if (tr.type === "http" || tr.type === "sse") {
        return tr.url.split("?")[0] || tr.url;
      }
    }
    return "http://127.0.0.1:47200/mcp";
  }, [builtinGatewayGroup]);

  const queryNorm = query.trim().toLowerCase();

  const showBuiltinGateway = useMemo(() => {
    if (!builtinGatewayGroup) return false;
    if (!queryNorm) return true;
    const hay = [
      builtinGatewayGroup.id,
      t.mcp.builtinGatewayBadge,
      t.mcp.builtinGatewayDesc,
      builtinGatewayEndpoint,
      ...builtinGatewayPeers.flatMap((h) => [h, formatSourceHarnessLabel(t, h)]),
    ]
      .join(" ")
      .toLowerCase();
    return hay.includes(queryNorm);
  }, [builtinGatewayGroup, queryNorm, t, builtinGatewayEndpoint, builtinGatewayPeers]);

  const filteredManaged = useMemo(() => {
    if (!queryNorm) return managed;
    return managed.filter((item) => {
      const hay = [
        item.server.id,
        item.server.description ?? "",
        summarizeTransport(item.server.transport),
        item.runtime_status,
      ]
        .join(" ")
        .toLowerCase();
      return hay.includes(queryNorm);
    });
  }, [managed, queryNorm]);

  const filteredDiscovered = useMemo(() => {
    if (!queryNorm) return unmanagedDiscovered;
    return unmanagedDiscovered.filter((g) => {
      const hay = [
        g.id,
        ...g.instances.map((i) => `${i.harness} ${i.raw_summary} ${i.config_path}`),
      ]
        .join(" ")
        .toLowerCase();
      return hay.includes(queryNorm);
    });
  }, [unmanagedDiscovered, queryNorm]);

  const managedTotalCount = managed.length + (builtinGatewayGroup ? 1 : 0);
  const filteredManagedCount = filteredManaged.length + (showBuiltinGateway ? 1 : 0);

  const showManagedSection =
    uiStyle !== "graphite" || filterMode === "all" || filterMode === "managed";
  const showDiscoveredSection =
    uiStyle !== "graphite" || filterMode === "all" || filterMode === "unmanaged";

  const activeCount = useMemo(
    () =>
      managed.filter((m) => {
        const s = m.runtime_status.toLowerCase();
        return s === "running" || s === "connected" || s === "cached";
      }).length + (builtinGatewayGroup && online ? 1 : 0),
    [managed, builtinGatewayGroup, online]
  );

  const totalToolsCount = useMemo(
    () => managed.reduce((sum, m) => sum + (m.tool_count || 0), 0),
    [managed]
  );

  const hasAnyStashed = useMemo(
    () => managed.some((m) => m.stashed_harnesses.length > 0),
    [managed]
  );

  // Form helpers
  const openAddModal = () => {
    const init = buildInitialForm();
    setFormState(init);
    setRawJsonText(JSON.stringify(formToPayload(init), null, 2));
    setFormTab("form");
    setFormError(null);
    setFormModalOpen(true);
  };

  const openEditModal = (server: ManagedMcpServer) => {
    const init = buildInitialForm(server);
    setFormState(init);
    setRawJsonText(JSON.stringify(formToPayload(init), null, 2));
    setFormTab("form");
    setFormError(null);
    setFormModalOpen(true);
  };

  const switchFormTab = (nextTab: "form" | "json") => {
    setFormError(null);
    if (nextTab === "json") {
      setRawJsonText(JSON.stringify(formToPayload(formState), null, 2));
      setFormTab("json");
      return;
    }
    try {
      const parsed = parseRawMcpJson(rawJsonText, formState);
      setFormState((prev) => ({
        ...prev,
        id: prev.isEdit ? prev.id : parsed.id,
        description: parsed.description ?? "",
        transportType: parsed.transport.type,
        command: parsed.transport.type === "stdio" ? parsed.transport.command : "",
        argsText:
          parsed.transport.type === "stdio" ? parsed.transport.args.join("\n") : "",
        cwd: parsed.transport.type === "stdio" ? parsed.transport.cwd ?? "" : "",
        url: parsed.transport.type !== "stdio" ? parsed.transport.url : "",
        envRows:
          parsed.transport.type === "stdio" ? recordToRows(parsed.transport.env) : [],
        headerRows:
          parsed.transport.type !== "stdio"
            ? recordToRows(parsed.transport.headers)
            : [],
        enabledPeers: parsed.enabled_peers,
        keepAlive: parsed.keep_alive,
        idleTimeoutSecs: parsed.idle_timeout_secs ?? 600,
        callTimeoutSecs: parsed.call_timeout_secs ?? 60,
      }));
      setFormTab("form");
    } catch (err) {
      setFormError(
        fmt(t.mcp.rawJsonInvalid, {
          error: err instanceof Error ? err.message : String(err),
        })
      );
    }
  };

  const handleSaveServer = async (e: React.FormEvent) => {
    e.preventDefault();
    setFormError(null);
    let payload: UpsertMcpServerRequest;

    if (formTab === "json") {
      try {
        payload = parseRawMcpJson(rawJsonText, formState);
      } catch (err) {
        setFormError(
          fmt(t.mcp.rawJsonInvalid, {
            error: err instanceof Error ? err.message : String(err),
          })
        );
        return;
      }
      if (!payload.id.trim()) {
        setFormError(t.mcp.validationIdRequired);
        return;
      }
    } else {
      if (!formState.id.trim()) {
        setFormError(t.mcp.validationIdRequired);
        return;
      }
      if (formState.transportType === "stdio" && !formState.command.trim()) {
        setFormError(t.mcp.validationCommandRequired);
        return;
      }
      if (formState.transportType !== "stdio" && !formState.url.trim()) {
        setFormError(t.mcp.validationUrlRequired);
        return;
      }
      payload = formToPayload(formState);
    }

    setBusyKey("save-server");
    try {
      const saved = await api.upsertMcpServer(payload);
      toast.success(fmt(t.mcp.savedToast, { id: saved.id }));
      setFormModalOpen(false);
      await loadOverview();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleTogglePeer = async (serverId: string, currentPeers: string[], peerId: string) => {
    const nextPeers = togglePeerInList(currentPeers, peerId);
    setBusyKey(`peer:${serverId}`);
    try {
      const saved = await api.setMcpServerPeers(serverId, nextPeers);
      setManaged((prev) =>
        prev.map((m) => (m.server.id === serverId ? { ...m, server: saved } : m))
      );
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleToggleKeepAlive = async (server: ManagedMcpServer, nextKeepAlive: boolean) => {
    setBusyKey(`keepalive:${server.id}`);
    try {
      const saved = await api.upsertMcpServer({
        id: server.id,
        description: server.description ?? null,
        transport: server.transport,
        enabled_peers: server.enabled_peers,
        keep_alive: nextKeepAlive,
        idle_timeout_secs: server.idle_timeout_secs,
        call_timeout_secs: server.call_timeout_secs,
      });
      setManaged((prev) =>
        prev.map((m) => (m.server.id === server.id ? { ...m, server: saved } : m))
      );
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleRefreshTools = async (serverId: string) => {
    setBusyKey(`refresh:${serverId}`);
    try {
      const res = await api.refreshMcpServer(serverId);
      toast.success(
        fmt(t.mcp.refreshedToolsToast, { id: serverId, count: res.tools.length })
      );
      await loadOverview();
      if (inspectorServerId === serverId) {
        void fetchInspectorTools(serverId, inspectorQuery);
      }
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleDisconnectServer = async (serverId: string) => {
    setBusyKey(`disconnect:${serverId}`);
    try {
      await api.disconnectMcpServer(serverId);
      toast.success(fmt(t.mcp.disconnectedToast, { id: serverId }));
      await loadOverview();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleDeleteServer = async () => {
    if (!deleteTargetId) return;
    const id = deleteTargetId;
    setBusyKey(`delete:${id}`);
    try {
      await api.deleteMcpServer(id);
      toast.success(fmt(t.mcp.deletedToast, { id }));
      setDeleteTargetId(null);
      await loadOverview();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  // Tool & Schema Inspector
  const fetchInspectorTools = useCallback(async (serverId: string, q: string) => {
    setInspectorLoading(true);
    try {
      const res = await api.listMcpTools({
        server: serverId,
        query: q.trim() || undefined,
      });
      setInspectorTools(res.tools);
      setSelectedTool((prev) => {
        if (prev && res.tools.some((item) => item.tool === prev.tool)) return prev;
        return res.tools[0] ?? null;
      });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
      setInspectorTools([]);
    } finally {
      setInspectorLoading(false);
    }
  }, []);

  const openInspector = (serverId: string) => {
    setInspectorServerId(serverId);
    setInspectorQuery("");
    setSelectedTool(null);
    setToolSchema(null);
    void fetchInspectorTools(serverId, "");
  };

  useEffect(() => {
    if (!inspectorServerId || !selectedTool) {
      setToolSchema(null);
      return;
    }
    let cancelled = false;
    setSchemaLoading(true);
    api
      .getMcpToolSchema({
        server: selectedTool.server,
        tool: selectedTool.tool,
      })
      .then((res) => {
        if (!cancelled) setToolSchema(res);
      })
      .catch((err) => {
        if (!cancelled) {
          toast.error(err instanceof Error ? err.message : String(err));
          setToolSchema(null);
        }
      })
      .finally(() => {
        if (!cancelled) setSchemaLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [inspectorServerId, selectedTool]);

  // Adopt & Take Over
  const openAdoptModal = (group: DiscoveredMcpGroup) => {
    const preferredSource =
      group.instances.find((i) => i.takeover_supported && !i.locked)?.harness ??
      group.instances[0]?.harness ??
      "";
    const takeOverDefaults = group.instances
      .filter((i) => i.takeover_supported && !i.locked)
      .map((i) => i.harness);
    const inferredPeers = inferPeersFromHarnesses(
      group.instances.map((i) => i.harness)
    );
    setAdoptGroup(group);
    setAdoptSourceHarness(preferredSource);
    setAdoptPeers(inferredPeers.length > 0 ? inferredPeers : [...ASSET_PEERS]);
    setAdoptTakeOverHarnesses(takeOverDefaults);
    setAdoptPreview(null);
  };

  const handleAdoptDryRun = async () => {
    if (!adoptGroup || !adoptSourceHarness) return;
    setBusyKey(`adopt:dry:${adoptGroup.id}`);
    try {
      const res = await api.adoptMcp({
        server_id: adoptGroup.id,
        source_harness: adoptSourceHarness,
        enabled_peers: adoptPeers,
        take_over_harnesses: adoptTakeOverHarnesses,
        dry_run: true,
      });
      setAdoptPreview(res);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleAdoptConfirm = async () => {
    if (!adoptGroup || !adoptSourceHarness) return;
    setBusyKey(`adopt:exec:${adoptGroup.id}`);
    try {
      const res = await api.adoptMcp({
        server_id: adoptGroup.id,
        source_harness: adoptSourceHarness,
        enabled_peers: adoptPeers,
        take_over_harnesses: adoptTakeOverHarnesses,
        dry_run: false,
      });
      toast.success(res.message);
      setAdoptGroup(null);
      setAdoptPreview(null);
      await loadOverview();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  // Rollback (Dry-Run -> Confirm)
  const handleRollbackDryRun = async (serverId: string | null) => {
    setBusyKey(`rollback:dry:${serverId ?? "all"}`);
    try {
      const result = await api.rollbackMcp({
        server_id: serverId,
        dry_run: true,
      });
      setRollbackTarget({ serverId, result });
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const handleRollbackConfirm = async () => {
    if (!rollbackTarget) return;
    setBusyKey(`rollback:exec:${rollbackTarget.serverId ?? "all"}`);
    try {
      const result = await api.rollbackMcp({
        server_id: rollbackTarget.serverId,
        dry_run: false,
      });
      toast.success(result.message);
      setRollbackTarget(null);
      await loadOverview();
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyKey(null);
    }
  };

  const renderRuntimeBadge = (status: string) => {
    const key = status.trim().toLowerCase();
    const label = t.mcp.runtimeStatuses[key] ?? status;
    return (
      <span className={`pill ${statusPillTone(status)}`}>
        <span
          className={`dot ${
            key === "running" || key === "connected"
              ? "green"
              : key === "error" || key === "failed"
                ? "red"
                : "gray"
          }`}
        />
        {label}
      </span>
    );
  };

  const renderToolCountPill = (item: McpServerView) => {
    const countLabel =
      item.tool_count === 1
        ? fmt(t.mcp.toolCountSingular, { count: item.tool_count })
        : fmt(t.mcp.toolCount, { count: item.tool_count });
    return (
      <UiTooltip content={t.mcp.toolsInspectorTooltip} side="top">
        <button
          type="button"
          className="asset-tool-count-btn"
          onClick={() => openInspector(item.server.id)}
        >
          <Wrench size={11} />
          <span>{countLabel}</span>
        </button>
      </UiTooltip>
    );
  };

  const renderManagedActions = (item: McpServerView) => {
    const srv = item.server;
    const isConnected =
      item.runtime_status.toLowerCase() === "running" ||
      item.runtime_status.toLowerCase() === "connected";
    return (
      <div className="asset-card-actions">
        <button
          type="button"
          className="btn btn-sm"
          disabled={!online || busyKey !== null}
          onClick={() => void handleRefreshTools(srv.id)}
        >
          <RefreshCw
            size={12}
            className={busyKey === `refresh:${srv.id}` ? "spin" : ""}
          />
          {t.mcp.refreshTools}
        </button>
        {isConnected && (
          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || busyKey !== null}
            onClick={() => void handleDisconnectServer(srv.id)}
          >
            <Unplug size={12} />
            {t.mcp.disconnect}
          </button>
        )}
        <button
          type="button"
          className="btn btn-sm"
          disabled={!online || busyKey !== null}
          onClick={() => openEditModal(srv)}
        >
          <Pencil size={12} />
          {t.mcp.edit}
        </button>
        {item.stashed_harnesses.length > 0 && (
          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || busyKey !== null}
            onClick={() => void handleRollbackDryRun(srv.id)}
          >
            <RotateCcw size={12} />
            {t.mcp.rollback}
          </button>
        )}
        <button
          type="button"
          className="btn btn-danger btn-sm"
          disabled={!online || busyKey !== null}
          onClick={() => setDeleteTargetId(srv.id)}
        >
          <Trash2 size={12} />
          {t.mcp.deleteBtn}
        </button>
      </div>
    );
  };

  const renderKeepAliveControl = (srv: ManagedMcpServer) => (
    <UiTooltip content={t.mcp.keepAliveTooltip} side="top">
      <label className="asset-keepalive-toggle">
        <span className="asset-keepalive-label">{t.mcp.keepAliveLabel}</span>
        <UiSwitch
          size="sm"
          checked={srv.keep_alive}
          disabled={!online || busyKey !== null}
          ariaLabel={`${t.mcp.keepAliveLabel} ${srv.id}`}
          onCheckedChange={(checked) => void handleToggleKeepAlive(srv, checked)}
        />
      </label>
    </UiTooltip>
  );

  const renderManagedItemBadges = (item: McpServerView) => (
    <div className="harness-badges">
      <span className={`pill ${transportPillTone(item.server.transport.type)}`}>
        {item.server.transport.type}
      </span>
      {renderRuntimeBadge(item.runtime_status)}
      {renderToolCountPill(item)}
      {item.stashed_harnesses.length > 0 && (
        <span className="pill slate">
          {fmt(t.mcp.stashedBadge, { count: item.stashed_harnesses.length })}
        </span>
      )}
    </div>
  );

  const renderBuiltinBadges = () => (
    <div className="harness-badges">
      <span className="pill accent">http</span>
      <span className="pill green">{t.mcp.builtinGatewayBadge}</span>
      <UiTooltip content={builtinGatewayGroup?.lock_reason ?? undefined} side="top">
        <span className="pill slate">
          <Lock size={11} />
          {t.mcp.lockedBadge}
        </span>
      </UiTooltip>
    </div>
  );

  const renderBuiltinPeers = (compact = false) => (
    <div className={`asset-peer-matrix ${compact ? "compact" : ""}`}>
      {builtinGatewayPeers.map((harnessId) => {
        const meta = getHarnessMeta(harnessId);
        const avatarUrl =
          peerAvatars?.[harnessId] ?? peerAvatars?.[meta.target];
        return (
          <span
            key={harnessId}
            className="asset-peer-pill active"
            style={{ cursor: "default" }}
          >
            <PeerAvatar
              peerId={harnessId}
              harnessKind={meta.kind}
              avatarUrl={avatarUrl}
              size={15}
            />
            <span className="asset-peer-pill-label">
              {formatSourceHarnessLabel(t, harnessId)}
            </span>
            <Check size={11} className="asset-peer-pill-check" />
          </span>
        );
      })}
    </div>
  );

  const renderBuiltinFooter = () => (
    <span className="pill slate">
      <Lock size={11} />
      {t.mcp.builtinGatewayManagedBy}
    </span>
  );

  const renderKeyValueEditor = (
    label: string,
    rows: KeyValueRow[],
    onChange: (next: KeyValueRow[]) => void
  ) => (
    <div className="field full">
      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
        <span className="field-label">{label}</span>
        <button
          type="button"
          className="btn btn-sm"
          onClick={() => onChange([...rows, { key: "", value: "" }])}
        >
          <Plus size={12} />
          {t.mcp.addPairBtn}
        </button>
      </div>
      {rows.length > 0 && (
        <div className="asset-kv-editor">
          {rows.map((row, idx) => (
            <div key={idx} className="asset-kv-editor-row">
              <input
                type="text"
                className="input mono"
                placeholder={t.mcp.keyPlaceholder}
                value={row.key}
                onChange={(e) => {
                  const next = [...rows];
                  next[idx] = { ...row, key: e.target.value };
                  onChange(next);
                }}
              />
              <input
                type="text"
                className="input mono"
                placeholder={t.mcp.valuePlaceholder}
                value={row.value}
                onChange={(e) => {
                  const next = [...rows];
                  next[idx] = { ...row, value: e.target.value };
                  onChange(next);
                }}
              />
              <button
                type="button"
                className="btn btn-sm"
                aria-label={t.mcp.deleteBtn}
                onClick={() => onChange(rows.filter((_, i) => i !== idx))}
              >
                <Trash2 size={12} />
              </button>
            </div>
          ))}
        </div>
      )}
    </div>
  );

  return (
    <div className="page-scroll">
      {/* Ledger KPI Strip */}
      {uiStyle === "ledger" && (
        <div className="ledger-kpi-strip">
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(managedTotalCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.mcp.kpiManaged}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num is-live">{String(activeCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.mcp.kpiActive}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(totalToolsCount).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.mcp.kpiTools}</div>
          </div>
          <div className="ledger-kpi-cell">
            <div className="ledger-kpi-num">{String(unmanagedDiscovered.length).padStart(2, "0")}</div>
            <div className="ledger-kpi-label">{t.mcp.kpiDiscovered}</div>
          </div>
        </div>
      )}

      {/* Header Toolbar */}
      <div className="card asset-header-bar">
        <div style={{ minWidth: 0 }}>
          <div style={{ fontSize: "var(--text-lg)", fontWeight: 650 }}>
            {t.mcp.headerTitle}
          </div>
          <div style={{ color: "var(--text-muted)", fontSize: "var(--text-sm)" }}>
            {t.mcp.headerDesc}
          </div>
        </div>

        <div className="harness-toolbar-actions">
          {uiStyle === "graphite" && (
            <div className="harness-segmented" role="group">
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "all" ? "active" : ""}`}
                onClick={() => setFilterMode("all")}
              >
                {fmt(t.mcp.filterAll, { count: managedTotalCount + unmanagedDiscovered.length })}
              </button>
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "managed" ? "active" : ""}`}
                onClick={() => setFilterMode("managed")}
              >
                {fmt(t.mcp.filterManaged, { count: managedTotalCount })}
              </button>
              <button
                type="button"
                className={`harness-seg-btn ${filterMode === "unmanaged" ? "active" : ""}`}
                onClick={() => setFilterMode("unmanaged")}
              >
                {fmt(t.mcp.filterUnmanaged, { count: unmanagedDiscovered.length })}
              </button>
            </div>
          )}

          <div className="asset-search-wrap">
            <Search size={13} className="asset-search-icon" />
            <input
              type="text"
              className="input asset-search-input"
              placeholder={t.mcp.searchPlaceholder}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>

          <button
            type="button"
            className="btn btn-sm"
            disabled={!online || loading}
            onClick={() => void loadOverview()}
          >
            <RefreshCw size={13} className={loading ? "spin" : ""} />
            {t.mcp.refreshScan}
          </button>

          <button
            type="button"
            className="btn btn-sm"
            disabled={!online}
            onClick={() => setSourcesOpen(true)}
          >
            <FolderSearch size={13} />
            {t.mcp.externalSourcesBtn}
          </button>

          <button
            type="button"
            className="btn btn-primary btn-sm"
            disabled={!online || busyKey !== null}
            onClick={openAddModal}
          >
            <Plus size={13} />
            {t.mcp.addMcp}
          </button>

          <button
            type="button"
            className="btn btn-danger btn-sm"
            disabled={!online || busyKey !== null || !hasAnyStashed}
            onClick={() => void handleRollbackDryRun(null)}
          >
            <RotateCcw size={13} />
            {t.mcp.globalRollback}
          </button>
        </div>
      </div>

      {/* Section 1: Managed MCP Gateway */}
      {showManagedSection && (
        <section className="asset-section">
          <div className="asset-section-title">
            <Server size={15} />
            <span>{fmt(t.mcp.managedHeading, { count: filteredManagedCount })}</span>
          </div>

          {!loading && filteredManagedCount === 0 ? (
            <div className="card empty-state" style={{ padding: "28px 20px" }}>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)", color: "var(--text-primary)" }}>
                {t.mcp.managedEmptyTitle}
              </div>
              <div style={{ fontSize: "var(--text-base)" }}>{t.mcp.managedEmptyDesc}</div>
            </div>
          ) : uiStyle === "ledger" ? (
            <div className="ledger-table">
              <div className="asset-ledger-head">
                <span>{t.mcp.colServer}</span>
                <span>{t.mcp.colTransportStatus}</span>
                <span>{t.mcp.colPeersMatrix}</span>
                <span style={{ textAlign: "right" }}>{t.mcp.colActions}</span>
              </div>
              {showBuiltinGateway && builtinGatewayGroup && (
                <div key="__builtin-flock__" className="asset-ledger-row">
                  <div style={{ minWidth: 0 }}>
                    <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                      {builtinGatewayGroup.id}
                    </div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2 }}>
                      {t.mcp.builtinGatewayDesc}
                    </div>
                  </div>
                  <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                    {renderBuiltinBadges()}
                    <div className="mono asset-endpoint-text">{builtinGatewayEndpoint}</div>
                  </div>
                  <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                    {renderBuiltinPeers(true)}
                  </div>
                  <div className="asset-ledger-actions">{renderBuiltinFooter()}</div>
                </div>
              )}
              {filteredManaged.map((item) => {
                const srv = item.server;
                return (
                  <div key={srv.id} className="asset-ledger-row">
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {srv.id}
                      </div>
                      {srv.description && (
                        <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2 }}>
                          {srv.description}
                        </div>
                      )}
                      {item.last_error && (
                        <div className="asset-error-note">{item.last_error}</div>
                      )}
                    </div>

                    <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                      {renderManagedItemBadges(item)}
                      <div className="mono asset-endpoint-text">
                        {summarizeTransport(srv.transport)}
                      </div>
                    </div>

                    <div style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
                      <PeerToggleMatrix
                        t={t}
                        compact
                        enabledPeers={srv.enabled_peers}
                        peerAvatars={peerAvatars}
                        disabled={!online || busyKey !== null}
                        onToggle={(peerId) =>
                          void handleTogglePeer(srv.id, srv.enabled_peers, peerId)
                        }
                      />
                    </div>

                    <div className="asset-ledger-actions">
                      {renderKeepAliveControl(srv)}
                      {renderManagedActions(item)}
                    </div>
                  </div>
                );
              })}
            </div>
          ) : uiStyle === "instrument" ? (
            <div className="harness-matrix-instrument">
              {showBuiltinGateway && builtinGatewayGroup && (
                <article key="__builtin-flock__" className="inst-card">
                  <div className="inst-head">
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {builtinGatewayGroup.id}
                      </div>
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2 }}>
                        {t.mcp.builtinGatewayDesc}
                      </div>
                    </div>
                    {renderBuiltinBadges()}
                  </div>

                  <div className="kv-table">
                    <div className="kv-row">
                      <span className="kv-key">{t.mcp.kvCommandUrl}</span>
                      <span className="kv-val">{builtinGatewayEndpoint}</span>
                    </div>
                    <div className="asset-matrix-block">
                      <div className="asset-matrix-header">
                        <span className="kv-key">{t.mcp.builtinGatewayPeersLabel}</span>
                      </div>
                      {renderBuiltinPeers(true)}
                    </div>
                  </div>

                  <div className="inst-foot">{renderBuiltinFooter()}</div>
                </article>
              )}
              {filteredManaged.map((item) => {
                const srv = item.server;
                return (
                  <article key={srv.id} className="inst-card">
                    <div className="inst-head">
                      <div style={{ minWidth: 0 }}>
                        <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                          {srv.id}
                        </div>
                        {srv.description && (
                          <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 2 }}>
                            {srv.description}
                          </div>
                        )}
                      </div>
                      {renderManagedItemBadges(item)}
                    </div>

                    <div className="kv-table">
                      <div className="kv-row">
                        <span className="kv-key">{t.mcp.kvCommandUrl}</span>
                        <span className="kv-val">{summarizeTransport(srv.transport)}</span>
                      </div>
                      {item.last_used_at && (
                        <div className="kv-row">
                          <span className="kv-key">{t.mcp.kvStatus}</span>
                          <span className="kv-val">
                            {fmt(t.mcp.lastUsedLabel, {
                              time: formatDateTime(item.last_used_at, locale),
                            })}
                          </span>
                        </div>
                      )}
                      {item.last_error && (
                        <div className="asset-error-note">{item.last_error}</div>
                      )}
                      <div className="asset-matrix-block">
                        <div className="asset-matrix-header">
                          <span className="kv-key">{t.mcp.peerAccessLabel}</span>
                          {renderKeepAliveControl(srv)}
                        </div>
                        <PeerToggleMatrix
                          t={t}
                          compact
                          enabledPeers={srv.enabled_peers}
                          peerAvatars={peerAvatars}
                          disabled={!online || busyKey !== null}
                          onToggle={(peerId) =>
                            void handleTogglePeer(srv.id, srv.enabled_peers, peerId)
                          }
                        />
                      </div>
                    </div>

                    <div className="inst-foot">{renderManagedActions(item)}</div>
                  </article>
                );
              })}
            </div>
          ) : (
            <div className="harness-matrix-graphite">
              {showBuiltinGateway && builtinGatewayGroup && (
                <article key="__builtin-flock__" className="card graphite-card">
                  <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 10 }}>
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {builtinGatewayGroup.id}
                      </div>
                      <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)", marginTop: 2 }}>
                        {t.mcp.builtinGatewayDesc}
                      </div>
                    </div>
                    {renderBuiltinBadges()}
                  </div>

                  <div className="path-well">
                    <div className="mono asset-endpoint-text">{builtinGatewayEndpoint}</div>
                  </div>

                  <div className="asset-matrix-block">
                    <div className="asset-matrix-header">
                      <span className="field-label">{t.mcp.builtinGatewayPeersLabel}</span>
                    </div>
                    {renderBuiltinPeers(false)}
                  </div>

                  <div className="graphite-foot">{renderBuiltinFooter()}</div>
                </article>
              )}
              {filteredManaged.map((item) => {
                const srv = item.server;
                return (
                  <article key={srv.id} className="card graphite-card">
                    <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 10 }}>
                      <div style={{ minWidth: 0 }}>
                        <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                          {srv.id}
                        </div>
                        {srv.description && (
                          <div style={{ fontSize: "var(--text-sm)", color: "var(--text-muted)", marginTop: 2 }}>
                            {srv.description}
                          </div>
                        )}
                      </div>
                      {renderManagedItemBadges(item)}
                    </div>

                    <div className="path-well">
                      <div className="mono asset-endpoint-text">
                        {summarizeTransport(srv.transport)}
                      </div>
                      {(item.tools_updated_at || item.last_used_at) && (
                        <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)", marginTop: 6 }}>
                          {item.tools_updated_at
                            ? fmt(t.mcp.toolsUpdatedLabel, {
                                time: formatDateTime(item.tools_updated_at, locale),
                              })
                            : ""}
                          {item.tools_updated_at && item.last_used_at ? " · " : ""}
                          {item.last_used_at
                            ? fmt(t.mcp.lastUsedLabel, {
                                time: formatDateTime(item.last_used_at, locale),
                              })
                            : ""}
                        </div>
                      )}
                      {item.last_error && (
                        <div className="asset-error-note" style={{ marginTop: 6 }}>
                          {item.last_error}
                        </div>
                      )}
                    </div>

                    <div className="asset-matrix-block">
                      <div className="asset-matrix-header">
                        <span className="field-label">{t.mcp.peerAccessLabel}</span>
                        {renderKeepAliveControl(srv)}
                      </div>
                      <PeerToggleMatrix
                        t={t}
                        enabledPeers={srv.enabled_peers}
                        peerAvatars={peerAvatars}
                        disabled={!online || busyKey !== null}
                        onToggle={(peerId) =>
                          void handleTogglePeer(srv.id, srv.enabled_peers, peerId)
                        }
                      />
                    </div>

                    <div className="graphite-foot">{renderManagedActions(item)}</div>
                  </article>
                );
              })}
            </div>
          )}
        </section>
      )}

      {/* Section 2: Discovered Unmanaged MCPs */}
      {showDiscoveredSection && (
        <section className="asset-section">
          <div className="asset-section-title">
            <PlugZap size={15} />
            <span>
              {fmt(t.mcp.discoveredHeading, { count: filteredDiscovered.length })}
            </span>
          </div>

          {!loading && filteredDiscovered.length === 0 ? (
            <div className="card empty-state" style={{ padding: "24px 20px" }}>
              <div style={{ fontWeight: 650, fontSize: "var(--text-md)", color: "var(--text-primary)" }}>
                {t.mcp.discoveredEmptyTitle}
              </div>
              <div style={{ fontSize: "var(--text-base)" }}>{t.mcp.discoveredEmptyDesc}</div>
            </div>
          ) : (
            <div
              className={
                uiStyle === "instrument"
                  ? "harness-matrix-instrument"
                  : uiStyle === "graphite"
                    ? "harness-matrix-graphite"
                    : "asset-discovered-stack"
              }
            >
              {filteredDiscovered.map((group) => (
                <article
                  key={group.id}
                  className={
                    uiStyle === "instrument"
                      ? "inst-card"
                      : "card graphite-card"
                  }
                >
                  <div
                    className={uiStyle === "instrument" ? "inst-head" : ""}
                    style={
                      uiStyle === "instrument"
                        ? undefined
                        : {
                            display: "flex",
                            alignItems: "flex-start",
                            justifyContent: "space-between",
                            gap: 10,
                          }
                    }
                  >
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontWeight: 650, fontSize: "var(--text-md)" }}>
                        {group.id}
                      </div>
                    </div>
                    <div className="harness-badges">
                      {group.has_conflict && (
                        <span className="pill amber">
                          <AlertTriangle size={11} />
                          {t.mcp.conflictBadge}
                        </span>
                      )}
                      {group.locked && (
                        <UiTooltip content={group.lock_reason ?? undefined} side="top">
                          <span className="pill slate">
                            <Lock size={11} />
                            {t.mcp.lockedBadge}
                          </span>
                        </UiTooltip>
                      )}
                    </div>
                  </div>

                  <div
                    className={uiStyle === "instrument" ? "kv-table" : ""}
                    style={{ display: "flex", flexDirection: "column", gap: 8, flex: 1 }}
                  >
                    {group.lock_reason && group.locked && (
                      <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                        {group.lock_reason}
                      </div>
                    )}

                    <div className="asset-instance-list">
                      {group.instances.map((inst, idx) => {
                        const meta = getHarnessMeta(inst.harness);
                        return (
                          <div
                            key={`${inst.harness}-${inst.config_path}-${idx}`}
                            className="asset-instance-item"
                          >
                            <div className="asset-instance-top">
                              <div style={{ display: "flex", alignItems: "center", gap: 7, minWidth: 0 }}>
                                {isExternalSourceHarness(inst.harness) ? (
                                  <FolderSearch size={16} style={{ flexShrink: 0, color: "var(--accent-primary)" }} />
                                ) : (
                                  <PeerAvatar
                                    peerId={inst.harness}
                                    harnessKind={meta.kind}
                                    avatarUrl={peerAvatars?.[meta.defaultPeerId]}
                                    size={18}
                                  />
                                )}
                                <span style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>
                                  {formatSourceHarnessLabel(t, inst.harness)}
                                </span>
                                <span className={`pill ${transportPillTone(inst.transport.type)}`}>
                                  {inst.transport.type}
                                </span>
                              </div>
                              <div style={{ display: "flex", gap: 4, flexWrap: "wrap" }}>
                                {!inst.takeover_supported && (
                                  <span className="pill slate">{t.mcp.readOnlyBadge}</span>
                                )}
                                {inst.locked && (
                                  <UiTooltip content={inst.lock_reason ?? undefined} side="top">
                                    <span className="pill slate">
                                      <Lock size={10} />
                                      {t.mcp.lockedBadge}
                                    </span>
                                  </UiTooltip>
                                )}
                              </div>
                            </div>
                            <div className="mono asset-endpoint-text" style={{ marginTop: 4 }}>
                              {inst.raw_summary || summarizeTransport(inst.transport)}
                            </div>
                            <div
                              className="mono"
                              style={{ color: "var(--text-muted)", marginTop: 2, overflowWrap: "anywhere" }}
                            >
                              {inst.config_path}
                            </div>
                          </div>
                        );
                      })}
                    </div>

                    {group.diff_summary.length > 0 && (
                      <div className={`asset-diff-callout ${group.has_conflict ? "conflict" : ""}`}>
                        {group.diff_summary.map((line, i) => (
                          <div key={i} className="mono">
                            {line}
                          </div>
                        ))}
                      </div>
                    )}
                  </div>

                  <div
                    className={
                      uiStyle === "instrument" ? "inst-foot" : "graphite-foot"
                    }
                    style={{ display: "flex", justifyContent: "flex-end" }}
                  >
                    <button
                      type="button"
                      className="btn btn-primary btn-sm"
                      disabled={!online || busyKey !== null || group.locked}
                      onClick={() => openAdoptModal(group)}
                    >
                      <PlugZap size={12} />
                      {t.mcp.adoptBtn}
                    </button>
                  </div>
                </article>
              ))}
            </div>
          )}
        </section>
      )}

      {/* Add / Edit MCP Modal */}
      <ModalDialog
        open={formModalOpen}
        onOpenChange={(open) => {
          if (!open && busyKey !== "save-server") setFormModalOpen(false);
        }}
        closeLabel={t.mcp.close}
        title={
          formState.isEdit
            ? fmt(t.mcp.formModalEditTitle, { id: formState.id })
            : t.mcp.formModalAddTitle
        }
        footer={
          <>
            <button
              type="button"
              className="btn"
              disabled={busyKey === "save-server"}
              onClick={() => setFormModalOpen(false)}
            >
              {t.mcp.cancel}
            </button>
            <button
              type="submit"
              form="mcp-server-form"
              className="btn btn-primary"
              disabled={busyKey === "save-server"}
            >
              {busyKey === "save-server" ? t.mcp.savingBtn : t.mcp.saveServerBtn}
            </button>
          </>
        }
      >
        <div className="harness-segmented" role="tablist" style={{ alignSelf: "flex-start" }}>
          <button
            type="button"
            role="tab"
            aria-selected={formTab === "form"}
            className={`harness-seg-btn ${formTab === "form" ? "active" : ""}`}
            onClick={() => switchFormTab("form")}
          >
            {t.mcp.tabForm}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={formTab === "json"}
            className={`harness-seg-btn ${formTab === "json" ? "active" : ""}`}
            onClick={() => switchFormTab("json")}
          >
            <Code2 size={12} style={{ marginRight: 4, verticalAlign: "-2px" }} />
            {t.mcp.tabRawJson}
          </button>
        </div>

        {formError && <div className="asset-form-error">{formError}</div>}

        <form id="mcp-server-form" onSubmit={(e) => void handleSaveServer(e)}>
          {formTab === "form" ? (
            <div className="form-grid">
              <div className="field">
                <label className="field-label" htmlFor="mcp-id-input">
                  {t.mcp.serverIdLabel}
                </label>
                <input
                  id="mcp-id-input"
                  type="text"
                  className="input mono"
                  disabled={formState.isEdit}
                  placeholder={t.mcp.serverIdPlaceholder}
                  value={formState.id}
                  onChange={(e) =>
                    setFormState((s) => ({ ...s, id: e.target.value }))
                  }
                />
              </div>

              <div className="field">
                <span className="field-label">{t.mcp.transportTypeLabel}</span>
                <SelectDropdown
                  value={formState.transportType}
                  ariaLabel={t.mcp.transportTypeLabel}
                  options={[
                    { value: "stdio", label: "stdio" },
                    { value: "http", label: "http" },
                    { value: "sse", label: "sse" },
                  ]}
                  onChange={(val) =>
                    setFormState((s) => ({
                      ...s,
                      transportType: val as "stdio" | "http" | "sse",
                    }))
                  }
                />
              </div>

              <div className="field full">
                <label className="field-label" htmlFor="mcp-desc-input">
                  {t.mcp.descriptionLabel}
                </label>
                <input
                  id="mcp-desc-input"
                  type="text"
                  className="input"
                  placeholder={t.mcp.descriptionPlaceholder}
                  value={formState.description}
                  onChange={(e) =>
                    setFormState((s) => ({ ...s, description: e.target.value }))
                  }
                />
              </div>

              {formState.transportType === "stdio" ? (
                <>
                  <div className="field">
                    <label className="field-label" htmlFor="mcp-cmd-input">
                      {t.mcp.commandLabel}
                    </label>
                    <input
                      id="mcp-cmd-input"
                      type="text"
                      className="input mono"
                      placeholder={t.mcp.commandPlaceholder}
                      value={formState.command}
                      onChange={(e) =>
                        setFormState((s) => ({ ...s, command: e.target.value }))
                      }
                    />
                  </div>
                  <div className="field">
                    <label className="field-label" htmlFor="mcp-cwd-input">
                      {t.mcp.cwdLabel}
                    </label>
                    <input
                      id="mcp-cwd-input"
                      type="text"
                      className="input mono"
                      placeholder={t.mcp.cwdPlaceholder}
                      value={formState.cwd}
                      onChange={(e) =>
                        setFormState((s) => ({ ...s, cwd: e.target.value }))
                      }
                    />
                  </div>
                  <div className="field full">
                    <label className="field-label" htmlFor="mcp-args-input">
                      {t.mcp.argsLabel}
                    </label>
                    <textarea
                      id="mcp-args-input"
                      className="input mono asset-textarea"
                      rows={3}
                      placeholder={t.mcp.argsPlaceholder}
                      value={formState.argsText}
                      onChange={(e) =>
                        setFormState((s) => ({ ...s, argsText: e.target.value }))
                      }
                    />
                  </div>
                  {renderKeyValueEditor(t.mcp.envVarsLabel, formState.envRows, (next) =>
                    setFormState((s) => ({ ...s, envRows: next }))
                  )}
                </>
              ) : (
                <>
                  <div className="field full">
                    <label className="field-label" htmlFor="mcp-url-input">
                      {t.mcp.urlLabel}
                    </label>
                    <input
                      id="mcp-url-input"
                      type="text"
                      className="input mono"
                      placeholder={t.mcp.urlPlaceholder}
                      value={formState.url}
                      onChange={(e) =>
                        setFormState((s) => ({ ...s, url: e.target.value }))
                      }
                    />
                  </div>
                  {renderKeyValueEditor(
                    t.mcp.headersLabel,
                    formState.headerRows,
                    (next) => setFormState((s) => ({ ...s, headerRows: next }))
                  )}
                </>
              )}

              <div className="field">
                <label className="field-label" htmlFor="mcp-idle-timeout">
                  {t.mcp.idleTimeoutLabel}
                </label>
                <input
                  id="mcp-idle-timeout"
                  type="number"
                  min={10}
                  className="input mono"
                  value={formState.idleTimeoutSecs}
                  onChange={(e) =>
                    setFormState((s) => ({
                      ...s,
                      idleTimeoutSecs: Number(e.target.value) || 600,
                    }))
                  }
                />
              </div>

              <div className="field">
                <label className="field-label" htmlFor="mcp-call-timeout">
                  {t.mcp.callTimeoutLabel}
                </label>
                <input
                  id="mcp-call-timeout"
                  type="number"
                  min={5}
                  className="input mono"
                  value={formState.callTimeoutSecs}
                  onChange={(e) =>
                    setFormState((s) => ({
                      ...s,
                      callTimeoutSecs: Number(e.target.value) || 60,
                    }))
                  }
                />
              </div>

              <div className="field full">
                <div className="toggle-row">
                  <div>
                    <div style={{ fontWeight: 600, fontSize: "var(--text-sm)" }}>
                      {t.mcp.keepAliveLabel}
                    </div>
                    <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                      {t.mcp.keepAliveTooltip}
                    </div>
                  </div>
                  <UiSwitch
                    checked={formState.keepAlive}
                    ariaLabel={t.mcp.keepAliveLabel}
                    onCheckedChange={(checked) =>
                      setFormState((s) => ({ ...s, keepAlive: checked }))
                    }
                  />
                </div>
              </div>

              <div className="field full">
                <span className="field-label">{t.mcp.peerAccessLabel}</span>
                <PeerToggleMatrix
                  t={t}
                  enabledPeers={formState.enabledPeers}
                  peerAvatars={peerAvatars}
                  onToggle={(peerId) =>
                    setFormState((s) => ({
                      ...s,
                      enabledPeers: togglePeerInList(s.enabledPeers, peerId),
                    }))
                  }
                />
              </div>
            </div>
          ) : (
            <div className="field full">
              <label className="field-label" htmlFor="mcp-raw-json">
                {t.mcp.rawJsonLabel}
              </label>
              <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                {t.mcp.rawJsonHint}
              </div>
              <textarea
                id="mcp-raw-json"
                className="input mono asset-textarea"
                rows={15}
                value={rawJsonText}
                onChange={(e) => setRawJsonText(e.target.value)}
              />
            </div>
          )}
        </form>
      </ModalDialog>

      {/* Tool & Schema Inspector Modal */}
      <ModalDialog
        open={inspectorServerId !== null}
        onOpenChange={(open) => {
          if (!open) setInspectorServerId(null);
        }}
        closeLabel={t.mcp.close}
        panelClassName="asset-inspector-panel"
        title={
          inspectorServerId
            ? fmt(t.mcp.inspectorTitle, { id: inspectorServerId })
            : ""
        }
        footer={
          <>
            {inspectorServerId && (
              <button
                type="button"
                className="btn"
                disabled={!online || busyKey !== null}
                onClick={() => void handleRefreshTools(inspectorServerId)}
              >
                <RefreshCw
                  size={13}
                  className={
                    busyKey === `refresh:${inspectorServerId}` ? "spin" : ""
                  }
                />
                {t.mcp.refreshTools}
              </button>
            )}
            <button
              type="button"
              className="btn btn-primary"
              onClick={() => setInspectorServerId(null)}
            >
              {t.mcp.close}
            </button>
          </>
        }
      >
        {inspectorServerId && (
          <>
            <div style={{ display: "flex", gap: 8 }}>
              <div className="asset-search-wrap" style={{ flex: 1 }}>
                <Search size={13} className="asset-search-icon" />
                <input
                  type="text"
                  className="input asset-search-input"
                  style={{ width: "100%" }}
                  placeholder={t.mcp.inspectorSearchPlaceholder}
                  value={inspectorQuery}
                  onChange={(e) => {
                    const next = e.target.value;
                    setInspectorQuery(next);
                    void fetchInspectorTools(inspectorServerId, next);
                  }}
                />
              </div>
            </div>

            <div className="asset-inspector-grid">
              <div className="asset-inspector-list">
                {inspectorLoading ? (
                  <div className="empty-state" style={{ padding: 20 }}>
                    {t.mcp.inspectorLoading}
                  </div>
                ) : inspectorTools.length === 0 ? (
                  <div className="empty-state" style={{ padding: 20 }}>
                    {t.mcp.inspectorEmptyTools}
                  </div>
                ) : (
                  inspectorTools.map((tool) => {
                    const active = selectedTool?.tool === tool.tool;
                    return (
                      <button
                        key={`${tool.server}-${tool.tool}`}
                        type="button"
                        className={`list-row ${active ? "active" : ""}`}
                        onClick={() => setSelectedTool(tool)}
                      >
                        <div className="list-row-title mono">{tool.tool}</div>
                        {tool.description && (
                          <div
                            style={{
                              fontSize: "var(--text-xs)",
                              color: "var(--text-muted)",
                              overflow: "hidden",
                              textOverflow: "ellipsis",
                              whiteSpace: "nowrap",
                            }}
                          >
                            {tool.description}
                          </div>
                        )}
                      </button>
                    );
                  })
                )}
              </div>

              <div className="asset-inspector-schema">
                {!selectedTool ? (
                  <div className="empty-state" style={{ padding: 24 }}>
                    {t.mcp.inspectorSelectTool}
                  </div>
                ) : schemaLoading ? (
                  <div className="empty-state" style={{ padding: 24 }}>
                    {t.mcp.inspectorLoading}
                  </div>
                ) : (
                  <>
                    <div style={{ fontWeight: 650 }} className="mono">
                      {toolSchema?.tool ?? selectedTool.tool}
                    </div>
                    {(toolSchema?.description ?? selectedTool.description) && (
                      <div style={{ fontSize: "var(--text-sm)", color: "var(--text-secondary)" }}>
                        {toolSchema?.description ?? selectedTool.description}
                      </div>
                    )}
                    <div className="field-label" style={{ marginTop: 4 }}>
                      {t.mcp.inspectorInputSchema}
                    </div>
                    <pre className="diff-box" style={{ margin: 0, flex: 1 }}>
                      {JSON.stringify(toolSchema?.inputSchema ?? {}, null, 2)}
                    </pre>
                  </>
                )}
              </div>
            </div>
          </>
        )}
      </ModalDialog>

      {/* Adopt & Take Over Modal */}
      <ModalDialog
        open={adoptGroup !== null}
        onOpenChange={(open) => {
          if (!open) {
            setAdoptGroup(null);
            setAdoptPreview(null);
          }
        }}
        closeLabel={t.mcp.close}
        title={adoptGroup ? fmt(t.mcp.adoptTitle, { id: adoptGroup.id }) : ""}
        footer={
          adoptGroup ? (
            adoptPreview ? (
              <>
                <button
                  type="button"
                  className="btn"
                  disabled={busyKey !== null}
                  onClick={() => setAdoptPreview(null)}
                >
                  {t.mcp.back}
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  disabled={busyKey !== null}
                  onClick={() => void handleAdoptConfirm()}
                >
                  <Check size={13} />
                  {t.mcp.adoptConfirmBtn}
                </button>
              </>
            ) : (
              <>
                <button
                  type="button"
                  className="btn"
                  disabled={busyKey !== null}
                  onClick={() => setAdoptGroup(null)}
                >
                  {t.mcp.cancel}
                </button>
                <button
                  type="button"
                  className="btn btn-primary"
                  disabled={busyKey !== null || !adoptSourceHarness}
                  onClick={() => void handleAdoptDryRun()}
                >
                  <Eye size={13} />
                  {t.mcp.adoptPreviewBtn}
                </button>
              </>
            )
          ) : null
        }
      >
        {adoptGroup &&
          (adoptPreview ? (
            <AssetMutationPreviewBody
              result={adoptPreview}
              actionsHeading={fmt(t.mcp.mutationPreviewActions, {
                count: adoptPreview.actions.length,
              })}
              emptyMessage={t.mcp.discoveredEmptyDesc}
              t={t}
            />
          ) : (
            <>
              {(adoptGroup.has_conflict || adoptGroup.diff_summary.length > 0) && (
                <div className="asset-diff-callout conflict">
                  <div style={{ fontWeight: 650, display: "flex", alignItems: "center", gap: 6, marginBottom: 4 }}>
                    <AlertTriangle size={13} />
                    {t.mcp.adoptConflictTitle}
                  </div>
                  {adoptGroup.diff_summary.map((line, i) => (
                    <div key={i} className="mono">
                      {line}
                    </div>
                  ))}
                </div>
              )}

              <div className="field">
                <span className="field-label">{t.mcp.adoptSourceLabel}</span>
                <div className="asset-radio-list">
                  {adoptGroup.instances.map((inst) => {
                    const selected = adoptSourceHarness === inst.harness;
                    const meta = getHarnessMeta(inst.harness);
                    return (
                      <label
                        key={`${inst.harness}-${inst.config_path}`}
                        className={`asset-radio-card ${selected ? "selected" : ""}`}
                      >
                        <input
                          type="radio"
                          name="mcp-adopt-source"
                          checked={selected}
                          onChange={() => setAdoptSourceHarness(inst.harness)}
                        />
                        <div style={{ flex: 1, minWidth: 0 }}>
                          <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
                            {isExternalSourceHarness(inst.harness) ? (
                              <FolderSearch size={15} style={{ flexShrink: 0, color: "var(--accent-primary)" }} />
                            ) : (
                              <PeerAvatar
                                peerId={inst.harness}
                                harnessKind={meta.kind}
                                avatarUrl={peerAvatars?.[meta.defaultPeerId]}
                                size={16}
                              />
                            )}
                            <span style={{ fontWeight: 600 }}>
                              {formatSourceHarnessLabel(t, inst.harness)}
                            </span>
                            <span className={`pill ${transportPillTone(inst.transport.type)}`}>
                              {inst.transport.type}
                            </span>
                            {!inst.takeover_supported && (
                              <span className="pill slate">{t.mcp.readOnlyBadge}</span>
                            )}
                          </div>
                          <div className="mono asset-endpoint-text" style={{ marginTop: 4 }}>
                            {inst.raw_summary || summarizeTransport(inst.transport)}
                          </div>
                          <div className="mono" style={{ color: "var(--text-muted)", marginTop: 2 }}>
                            {inst.config_path}
                          </div>
                        </div>
                      </label>
                    );
                  })}
                </div>
              </div>

              <div className="field">
                <span className="field-label">{t.mcp.adoptPeersLabel}</span>
                <PeerToggleMatrix
                  t={t}
                  enabledPeers={adoptPeers}
                  peerAvatars={peerAvatars}
                  onToggle={(peerId) =>
                    setAdoptPeers((prev) => togglePeerInList(prev, peerId))
                  }
                />
              </div>

              <div className="field">
                <span className="field-label">{t.mcp.adoptTakeOverLabel}</span>
                <div style={{ fontSize: "var(--text-xs)", color: "var(--text-muted)" }}>
                  {t.mcp.adoptTakeOverHint}
                </div>
                <div className="asset-checkbox-grid">
                  {adoptGroup.instances.map((inst) => {
                    const supported = inst.takeover_supported && !inst.locked;
                    const checked = adoptTakeOverHarnesses.includes(inst.harness);
                    const peerId = toAssetPeerId(inst.harness);
                    return (
                      <label
                        key={`takeover-${inst.harness}-${inst.config_path}`}
                        className={`toggle-row ${!supported ? "disabled" : ""}`}
                        style={{ opacity: supported ? 1 : 0.6 }}
                      >
                        <div style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0 }}>
                          <input
                            type="checkbox"
                            disabled={!supported}
                            checked={checked}
                            onChange={(e) => {
                              const on = e.target.checked;
                              setAdoptTakeOverHarnesses((prev) =>
                                on
                                  ? Array.from(new Set([...prev, inst.harness]))
                                  : prev.filter((h) => h !== inst.harness)
                              );
                            }}
                          />
                          <span style={{ fontWeight: 600 }}>
                            {getHarnessShortLabel(t, peerId ?? inst.harness) || inst.harness}
                          </span>
                        </div>
                        {!inst.takeover_supported && (
                          <span className="pill slate">{t.mcp.readOnlyBadge}</span>
                        )}
                      </label>
                    );
                  })}
                </div>
              </div>
            </>
          ))}
      </ModalDialog>

      {/* Rollback Dry-Run Preview Modal */}
      <ModalDialog
        open={rollbackTarget !== null}
        onOpenChange={(open) => {
          if (!open && busyKey === null) setRollbackTarget(null);
        }}
        closeLabel={t.mcp.close}
        title={
          rollbackTarget
            ? rollbackTarget.serverId
              ? fmt(t.mcp.rollbackSingleTitle, { id: rollbackTarget.serverId })
              : t.mcp.rollbackGlobalTitle
            : t.mcp.rollbackPreviewTitle
        }
        footer={
          rollbackTarget ? (
            <>
              <button
                type="button"
                className="btn"
                disabled={busyKey !== null}
                onClick={() => setRollbackTarget(null)}
              >
                {rollbackTarget.result.actions.length > 0 ? t.mcp.cancel : t.mcp.close}
              </button>
              {rollbackTarget.result.actions.length > 0 && (
                <button
                  type="button"
                  className="btn btn-danger"
                  disabled={busyKey !== null}
                  onClick={() => void handleRollbackConfirm()}
                >
                  <RotateCcw size={13} />
                  {t.mcp.rollbackConfirmBtn}
                </button>
              )}
            </>
          ) : null
        }
      >
        {rollbackTarget && (
          <AssetMutationPreviewBody
            result={rollbackTarget.result}
            actionsHeading={fmt(t.mcp.mutationPreviewActions, {
              count: rollbackTarget.result.actions.length,
            })}
            emptyMessage={t.mcp.rollbackNoActions}
            t={t}
          />
        )}
      </ModalDialog>

      {/* Delete Confirmation */}
      <ConfirmDialog
        open={deleteTargetId !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTargetId(null);
        }}
        title={t.mcp.deleteTitle}
        description={
          deleteTargetId
            ? fmt(t.mcp.deleteConfirm, { id: deleteTargetId })
            : ""
        }
        confirmLabel={t.mcp.deleteBtn}
        cancelLabel={t.mcp.cancel}
        destructive
        busy={deleteTargetId !== null && busyKey === `delete:${deleteTargetId}`}
        onConfirm={handleDeleteServer}
      />

      <ExternalSourcesModal
        open={sourcesOpen}
        onOpenChange={setSourcesOpen}
        kind="mcp"
        t={t}
        onChanged={loadOverview}
      />
    </div>
  );
};
