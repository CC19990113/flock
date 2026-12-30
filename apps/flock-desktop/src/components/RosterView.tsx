import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  BookOpen,
  Check,
  ChevronDown,
  Clock3,
  Folder,
  Plus,
  RefreshCw,
  Save,
  Search,
  Shield,
  TerminalSquare,
  Trash2,
  Users,
  X,
} from "lucide-react";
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
import { cn } from "@/lib/utils";
import { PeerAvatar } from "./PeerAvatar";
import {
  effectiveCodexPermissionMode,
  type ImmediatePermissionKey as BooleanPermissionKey,
} from "../features/roster/model";
import { useRosterEditor } from "../features/roster/view/useRosterEditor";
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
  SessionRef,
} from "../types";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  CollapsibleContent,
  CollapsibleRoot,
  CollapsibleTrigger,
} from "@/components/ui/Collapsible";
import {
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogRoot,
  DialogTitle,
} from "@/components/ui/Dialog";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { ScrollArea } from "@/components/ui/scroll-area";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/Switch";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Textarea } from "@/components/ui/textarea";

function AllowedCallersPicker({
  values,
  options,
  onChange,
  placeholder,
  emptyText,
  clearLabel,
  ariaLabel,
  searchPlaceholder,
}: {
  values: string[];
  options: Array<{ value: string; label: string; description: string; icon?: React.ReactNode }>;
  onChange: (next: string[]) => void;
  placeholder: string;
  emptyText: string;
  clearLabel: string;
  ariaLabel: string;
  searchPlaceholder: string;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const selectedSet = useMemo(() => new Set(values), [values]);
  const optionMap = useMemo(
    () => new Map(options.map((opt) => [opt.value, opt])),
    [options]
  );
  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return options;
    return options.filter((opt) =>
      `${opt.label} ${opt.description} ${opt.value}`.toLowerCase().includes(q)
    );
  }, [options, query]);

  function toggle(value: string) {
    if (selectedSet.has(value)) {
      onChange(values.filter((v) => v !== value));
    } else {
      onChange([...values, value]);
    }
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          role="combobox"
          aria-expanded={open}
          aria-label={ariaLabel}
          className={cn(
            "flex min-h-9 w-full cursor-pointer flex-wrap items-center justify-between gap-1.5 rounded-md border border-input bg-background/60 px-2.5 py-1.5 text-left text-xs text-foreground shadow-xs transition-[color,box-shadow,border-color] outline-none",
            "focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/35"
          )}
        >
          <span className="flex min-w-0 flex-1 flex-wrap items-center gap-1">
            {values.length === 0 ? (
              <span className="text-muted-foreground">{placeholder}</span>
            ) : (
              values.map((val) => {
                const opt = optionMap.get(val);
                return (
                  <Badge key={val} variant="secondary" className="gap-1 pr-1 font-normal">
                    {opt?.label ?? val}
                    <span
                      role="button"
                      tabIndex={0}
                      className="inline-flex size-3.5 cursor-pointer items-center justify-center rounded-full text-muted-foreground hover:bg-background/80 hover:text-foreground"
                      onClick={(e) => {
                        e.stopPropagation();
                        onChange(values.filter((v) => v !== val));
                      }}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          e.stopPropagation();
                          onChange(values.filter((v) => v !== val));
                        }
                      }}
                    >
                      <X className="size-2.5" aria-hidden="true" />
                    </span>
                  </Badge>
                );
              })
            )}
          </span>
          <ChevronDown className="size-3.5 shrink-0 opacity-60" aria-hidden="true" />
        </button>
      </PopoverTrigger>
      <PopoverContent align="start" className="w-[var(--radix-popover-trigger-width)] min-w-64 p-2">
        <div className="flex flex-col gap-2">
          <div className="relative">
            <Search
              className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={searchPlaceholder}
              className="h-8 pl-8 text-xs"
            />
          </div>
          <div className="max-h-52 overflow-y-auto">
            {filtered.length === 0 ? (
              <div className="py-4 text-center text-xs text-muted-foreground">{emptyText}</div>
            ) : (
              <ul className="flex flex-col gap-0.5">
                {filtered.map((opt) => {
                  const selected = selectedSet.has(opt.value);
                  return (
                    <li key={opt.value}>
                      <button
                        type="button"
                        onClick={() => toggle(opt.value)}
                        className={cn(
                          "flex w-full cursor-pointer items-center justify-between gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors hover:bg-accent",
                          selected && "bg-primary/10 text-foreground"
                        )}
                      >
                        <span className="flex min-w-0 items-center gap-2">
                          {opt.icon}
                          <span className="truncate font-medium">{opt.label}</span>
                          <span className="truncate font-mono text-[11px] text-muted-foreground">
                            {opt.description}
                          </span>
                        </span>
                        {selected && <Check className="size-3.5 shrink-0 text-primary" aria-hidden="true" />}
                      </button>
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
          {values.length > 0 && (
            <Button
              variant="ghost"
              size="sm"
              className="w-full justify-center text-xs"
              onClick={() => onChange([])}
            >
              {clearLabel}
            </Button>
          )}
        </div>
      </PopoverContent>
    </Popover>
  );
}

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

function inboundBadgeVariant(mode: PeerStatusSummary["inbound_mode"]): "success" | "secondary" | "warning" {
  if (mode === "push_gui") return "success";
  if (mode === "push_cli") return "secondary";
  return "warning";
}

function sessionStateBadgeVariant(state: SessionRef["run_state"]): "default" | "success" | "warning" | "secondary" {
  if (state === "busy") return "warning";
  if (state === "waiting_approval") return "default";
  if (state === "idle") return "success";
  return "secondary";
}

function PeerSessionsPanel({ peerId, zh }: { peerId: string; zh: boolean }) {
  const { resolvedLocale } = usePreferences();
  const [open, setOpen] = useState(false);
  const [sessions, setSessions] = useState<SessionRef[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const abortRef = useRef<AbortController | null>(null);

  const load = useCallback(async () => {
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;
    setLoading(true);
    setError(null);
    try {
      const list = await api.listPeerSessions(peerId, { limit: 50, signal: controller.signal });
      if (!controller.signal.aborted) setSessions(list);
    } catch (err) {
      if (!controller.signal.aborted) {
        setError(err instanceof Error ? err.message : String(err));
      }
    } finally {
      if (!controller.signal.aborted) setLoading(false);
    }
  }, [peerId]);

  useEffect(() => {
    if (!open) return;
    void load();
    return () => abortRef.current?.abort();
  }, [open, load]);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    if (!q) return sessions;
    return sessions.filter((s) =>
      [s.session_id, s.title, s.workspace_path, s.summary, s.run_state]
        .filter(Boolean)
        .join(" ")
        .toLowerCase()
        .includes(q)
    );
  }, [sessions, search]);

  const stateLabel = (state: SessionRef["run_state"]) => {
    if (zh) {
      if (state === "busy") return "运行中";
      if (state === "waiting_approval") return "待审批";
      if (state === "idle") return "空闲";
      return "离线";
    }
    return state.replace("_", " ");
  };

  return (
    <CollapsibleRoot
      open={open}
      onOpenChange={setOpen}
      className="overflow-hidden rounded-xl border border-border bg-card"
    >
      <CollapsibleTrigger asChild>
        <button
          type="button"
          className="flex w-full cursor-pointer items-center justify-between gap-2 px-5 py-3.5 text-left transition-colors hover:bg-secondary/40"
        >
          <span className="flex items-center gap-2 text-sm font-semibold text-foreground">
            <TerminalSquare className="size-4 text-primary" aria-hidden="true" />
            {zh ? "会话查看" : "Sessions"}
            {sessions.length > 0 && (
              <Badge variant="secondary" className="tabular-nums">
                {sessions.length}
              </Badge>
            )}
          </span>
          <ChevronDown
            className={cn("size-4 text-muted-foreground transition-transform", open && "rotate-180")}
            aria-hidden="true"
          />
        </button>
      </CollapsibleTrigger>

      <CollapsibleContent className="border-t border-border/70 px-5 py-4">
        <div className="flex flex-col gap-3">
          <div className="flex items-center gap-2">
            <div className="relative flex-1">
              <Search
                className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
                aria-hidden="true"
              />
              <Input
                value={search}
                onChange={(e) => setSearch(e.target.value)}
                placeholder={zh ? "搜索会话 ID、标题或工作区…" : "Search session ID, title, or workspace…"}
                className="h-8 pl-8 pr-8 text-xs"
              />
              {search && (
                <Button
                  variant="ghost"
                  size="icon-xs"
                  aria-label={zh ? "清空搜索" : "Clear search"}
                  className="absolute top-1/2 right-1 -translate-y-1/2"
                  onClick={() => setSearch("")}
                >
                  <X className="size-3" aria-hidden="true" />
                </Button>
              )}
            </div>
            <Button variant="outline" size="sm" disabled={loading} onClick={() => void load()}>
              <RefreshCw className={cn("size-3.5", loading && "animate-spin")} aria-hidden="true" />
              {zh ? "刷新" : "Refresh"}
            </Button>
          </div>

          {error && (
            <div
              role="alert"
              className="rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive"
            >
              {error}
            </div>
          )}

          {loading ? (
            <div className="flex flex-col gap-2">
              <Skeleton className="h-12 w-full" />
              <Skeleton className="h-12 w-full" />
            </div>
          ) : filtered.length === 0 ? (
            <p className="py-5 text-center text-xs text-muted-foreground">
              {sessions.length === 0
                ? zh
                  ? "该节点暂无已记录会话"
                  : "No sessions recorded for this peer yet"
                : zh
                  ? "没有匹配的会话"
                  : "No matching sessions"}
            </p>
          ) : (
            <ul className="divide-y divide-border rounded-lg border border-border/70 bg-background/40">
              {filtered.map((session) => (
                <li key={session.session_id} className="flex flex-col gap-1.5 px-3.5 py-2.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2">
                      <span className="truncate text-xs font-medium text-foreground">
                        {session.title || session.session_id}
                      </span>
                      <Badge variant={sessionStateBadgeVariant(session.run_state)}>
                        {stateLabel(session.run_state)}
                      </Badge>
                      {session.stalled && (
                        <Badge variant="destructive">{zh ? "停滞" : "Stalled"}</Badge>
                      )}
                    </div>
                    <span className="inline-flex items-center gap-1 text-[11px] text-muted-foreground tabular-nums">
                      <Clock3 className="size-3" aria-hidden="true" />
                      {formatDateTime(session.updated_at, resolvedLocale)}
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-muted-foreground">
                    <code className="font-mono">{session.session_id}</code>
                    {session.workspace_path && (
                      <span className="inline-flex min-w-0 items-center gap-1 truncate font-mono">
                        <Folder className="size-3 shrink-0" aria-hidden="true" />
                        <span className="truncate">{session.workspace_path}</span>
                      </span>
                    )}
                  </div>
                  {session.summary && (
                    <p className="line-clamp-2 text-[11px] text-muted-foreground">{session.summary}</p>
                  )}
                </li>
              ))}
            </ul>
          )}
        </div>
      </CollapsibleContent>
    </CollapsibleRoot>
  );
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
  const zh = resolvedLocale.toLowerCase().startsWith("zh");
  const rm = getRosterViewMessages(resolvedLocale);
  const docsUrl = getRosterDocsOverviewUrl(resolvedLocale);
  const {
    activeTab,
    selectedId,
    selectedPeer,
    filteredPeers,
    tabCounts,
    current: draft,
    selectedRecord,
    isNew,
    newAlias,
    setNewAlias,
    newCapability: newCap,
    setNewCapability: setNewCap,
    updateCurrent,
    updatePermission,
    codexPermission,
    busy,
    writing: saving,
    submit: handleSave,
    confirmDelete: handleDelete,
    deleteOpen: deleteConfirmOpen,
    setDeleteOpen: setDeleteConfirmOpen,
    requestLeave,
    leaveDialog,
  } = useRosterEditor({ peers, peerId, onSavePeer, onDeletePeer });

  const [peerQuery, setPeerQuery] = useState("");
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
    if (cap) return cap.supportsGui && cap.supportsCli;
    const pref = draft.permissions.dispatch_preference;
    return pref === "app_only" || pref === "cli_only";
  }, [draft, harnessCapabilitiesByKind]);

  const draftSupportsElicitationPolicy =
    draft !== null && getHarnessMeta(draft.harness_kind).kind === "chatgpt";

  // kimi is intentionally excluded because --prompt and --yolo/--auto are mutually exclusive; pi uses zero-interference -p mode
  const draftSupportsSkipPermissions =
    draft !== null &&
    [
      "antigravity",
      "claude",
      "grok",
      "codebuddy_cn",
      "zcode",
      "qoder",
    ].includes(getHarnessMeta(draft.harness_kind).kind);

  const resolveAvatarUrl = (targetId: string, kind: HarnessKind) => {
    if (!peerAvatars) return undefined;
    if (peerAvatars[targetId]) return peerAvatars[targetId];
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

  const visiblePeers = useMemo(() => {
    const q = peerQuery.trim().toLowerCase();
    if (!q) return filteredPeers;
    return filteredPeers.filter((p) => {
      const hay = [
        p.id,
        p.display_name,
        p.harness_kind,
        ...(p.aliases ?? []),
        ...p.capabilities,
      ]
        .join(" ")
        .toLowerCase();
      return hay.includes(q);
    });
  }, [filteredPeers, peerQuery]);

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
    if (changed) updateCurrent({ aliases: current });
    setNewAlias("");
  };

  const removeAlias = (alias: string) => {
    if (!draft) return;
    updateCurrent({ aliases: (draft.aliases ?? []).filter((a) => a !== alias) });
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
    updateCurrent({ capabilities: draft.capabilities.filter((c) => c !== tag) });
  };

  const callerOptions = useMemo(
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

  const harnessKindOptions = useMemo(
    () =>
      [...LOCAL_HARNESS_KINDS, "remote" as HarnessKind, "cloud" as HarnessKind].map((kind) => ({
        value: kind,
        label: getHarnessLabel(t, kind),
        description: kind,
      })),
    [t]
  );

  const emptyTabText =
    activeTab === "local"
      ? t.roster.emptyTabLocal
      : activeTab === "remote"
        ? t.roster.emptyTabRemote
        : t.roster.emptyTabCloud;

  const draftEffectiveKind =
    draft &&
    draft.harness_kind === "remote" &&
    draft.endpoint.kind === "remote" &&
    draft.endpoint.remote_harness_kind
      ? draft.endpoint.remote_harness_kind
      : draft?.harness_kind;

  return (
    <div className="flex h-full min-h-0 flex-col bg-background lg:flex-row">
      {/* Peer Roster Directory */}
      <aside className="flex w-full shrink-0 flex-col border-b border-border bg-sidebar lg:w-80 lg:border-r lg:border-b-0">
        <div className="flex items-center justify-between gap-2 px-4 pt-4 pb-3">
          <span className="text-xs font-semibold tracking-tight text-foreground">
            {fmt(t.roster.peersHeading, { count: peers.length })}
          </span>
          <Button
            size="sm"
            disabled={busy}
            onClick={() => requestLeave({ type: "new" })}
          >
            <Plus className="size-3.5" aria-hidden="true" />
            {t.roster.addBtn}
          </Button>
        </div>

        <div className="px-3 pb-2.5">
          <Tabs
            value={activeTab}
            onValueChange={(next) => {
              if (!busy && (next === "local" || next === "remote" || next === "cloud")) {
                requestLeave({ type: "tab", tab: next });
              }
            }}
          >
            <TabsList className="grid w-full grid-cols-3" aria-label={t.roster.tabsAria}>
              {(
                [
                  { id: "local" as const, label: t.roster.tabLocal, count: tabCounts.local },
                  { id: "remote" as const, label: t.roster.tabRemote, count: tabCounts.remote },
                  { id: "cloud" as const, label: t.roster.tabCloud, count: tabCounts.cloud },
                ]
              ).map((tab) => (
                <TabsTrigger key={tab.id} value={tab.id} disabled={busy} className="gap-1 px-1.5">
                  <span className="truncate">{tab.label}</span>
                  <span className="rounded-full bg-background/70 px-1.5 text-[10px] tabular-nums text-muted-foreground">
                    {tab.count}
                  </span>
                </TabsTrigger>
              ))}
            </TabsList>
          </Tabs>
        </div>

        <div className="px-3 pb-3">
          <div className="relative">
            <Search
              className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
              aria-hidden="true"
            />
            <Input
              value={peerQuery}
              onChange={(e) => setPeerQuery(e.target.value)}
              placeholder={zh ? "搜索节点名称、@id 或能力…" : "Search name, @id, or capability…"}
              className="h-8 pl-8 pr-8 text-xs"
            />
            {peerQuery && (
              <Button
                variant="ghost"
                size="icon-xs"
                aria-label={zh ? "清空搜索" : "Clear search"}
                className="absolute top-1/2 right-1 -translate-y-1/2"
                onClick={() => setPeerQuery("")}
              >
                <X className="size-3" aria-hidden="true" />
              </Button>
            )}
          </div>
        </div>

        <ScrollArea className="min-h-0 flex-1 border-t border-border/60">
          <div className="flex flex-col gap-0.5 p-2">
            {visiblePeers.length === 0 ? (
              <div className="flex flex-col items-center gap-1.5 px-4 py-10 text-center text-xs text-muted-foreground">
                <Users className="size-5 opacity-50" aria-hidden="true" />
                <span>
                  {filteredPeers.length === 0
                    ? emptyTabText
                    : zh
                      ? "没有匹配的节点"
                      : "No matching peers"}
                </span>
              </div>
            ) : (
              visiblePeers.map((peer) => {
                const visualKind = resolvePeerHarnessKind(peer.id, peers);
                const isCloudPeer = isCloudPullEndpoint(peer);
                const peerBusy = Boolean(peer.busy) || (peer.unacked_deliveries ?? 0) > 0;
                const inboundMode = peer.inbound_mode;
                const inboundLabel = inboundMode ? rm.inboundMode[inboundMode] : undefined;
                const isActive = !isNew && selectedId === peer.id;
                const skipsPermissions = peer.harness_kind === "chatgpt"
                  ? effectiveCodexPermissionMode(peer.permissions) === "dangerously_bypass"
                  : peer.permissions.skip_permissions;

                return (
                  <button
                    key={peer.id}
                    type="button"
                    aria-current={isActive ? "true" : undefined}
                    data-active={isActive}
                    disabled={busy}
                    onClick={() => requestLeave({ type: "peer", id: peer.id })}
                    className={cn(
                      "flex w-full cursor-pointer flex-col gap-1.5 rounded-lg px-2.5 py-2.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50",
                      isActive
                        ? "bg-primary/12 text-foreground"
                        : "text-foreground/90 hover:bg-secondary/70"
                    )}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex min-w-0 items-center gap-2">
                        <span
                          className={cn(
                            "size-2 shrink-0 rounded-full",
                            peer.online ? "bg-emerald-500" : "bg-muted-foreground/40"
                          )}
                          aria-hidden="true"
                        />
                        <PeerAvatar
                          peerId={peer.id}
                          harnessKind={visualKind}
                          avatarUrl={resolveAvatarUrl(peer.id, visualKind)}
                          size={20}
                        />
                        <span className="truncate text-xs font-semibold">{peer.display_name}</span>
                      </div>
                      <Badge variant="outline" className="shrink-0 text-[10px]">
                        {getHarnessShortLabel(t, visualKind)}
                      </Badge>
                    </div>

                    <div className="flex items-center justify-between gap-2 text-[11px] text-muted-foreground">
                      <span className="min-w-0 truncate font-mono">
                        @{peer.id}
                        {peer.aliases && peer.aliases.length > 0
                          ? ` · ${peer.aliases.join(", ")}`
                          : ""}
                      </span>
                      <span className="shrink-0 tabular-nums">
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

                    {(inboundLabel ||
                      skipsPermissions ||
                      peer.endpoint.kind === "remote" ||
                      isCloudPeer ||
                      (peer.stalled_sessions ?? 0) > 0 ||
                      (peer.remote_waiting_deliveries ?? 0) > 0) && (
                      <div className="flex flex-wrap items-center gap-1 pt-0.5">
                        {inboundLabel && (
                          <Badge
                            variant={inboundBadgeVariant(inboundMode)}
                            data-inbound-mode={inboundMode}
                            title={inboundMode}
                            className="px-1.5 py-0 text-[10px]"
                          >
                            {inboundLabel}
                          </Badge>
                        )}
                        {skipsPermissions && (
                          <Badge variant="warning" className="px-1.5 py-0 text-[10px]">
                            {t.roster.skipPermissionsBadge}
                          </Badge>
                        )}
                        {peer.endpoint.kind === "remote" && (
                          <Badge variant="secondary" className="px-1.5 py-0 text-[10px]">
                            {t.roster.remoteBadge}
                          </Badge>
                        )}
                        {isCloudPeer && (
                          <Badge variant="warning" className="px-1.5 py-0 text-[10px]">
                            {t.roster.cloudBadge}
                          </Badge>
                        )}
                        {isCloudPeer && peerBusy && (
                          <Badge variant="warning" className="px-1.5 py-0 text-[10px]">
                            {t.roster.cloudBusyBadge}
                            {(peer.unacked_deliveries ?? 0) > 0
                              ? ` · ${fmt(t.roster.cloudUnackedLabel, {
                                  count: peer.unacked_deliveries ?? 0,
                                })}`
                              : ""}
                          </Badge>
                        )}
                        {(peer.stalled_sessions ?? 0) > 0 && (
                          <Badge variant="destructive" className="px-1.5 py-0 text-[10px]">
                            {fmt(t.roster.stalledBadge, {
                              count: peer.stalled_sessions ?? 0,
                            })}
                          </Badge>
                        )}
                        {(peer.remote_waiting_deliveries ?? 0) > 0 && (
                          <Badge variant="warning" className="px-1.5 py-0 text-[10px]">
                            {fmt(t.roster.remoteWaitingBadge, {
                              count: peer.remote_waiting_deliveries ?? 0,
                            })}
                          </Badge>
                        )}
                      </div>
                    )}
                  </button>
                );
              })
            )}
          </div>
        </ScrollArea>
      </aside>

      {/* Profile, Permissions & Sessions Editor */}
      <ScrollArea className="min-h-0 flex-1">
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-5 px-5 py-6 sm:px-7">
          {!draft ? (
            <div className="flex flex-col items-center justify-center gap-2 py-20 text-center text-muted-foreground">
              <Users className="size-7 opacity-40" aria-hidden="true" />
              <div className="text-sm font-semibold text-foreground">{t.roster.emptyTitle}</div>
              <p className="max-w-sm text-xs">{t.roster.emptyDesc}</p>
            </div>
          ) : (
            <form
              key={isNew ? "__new__" : selectedId || "__draft__"}
              onSubmit={handleSave}
              className="flex flex-col gap-5"
            >
              {/* Header */}
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <h2 className="text-lg font-semibold tracking-tight text-foreground">
                      {isNew ? t.roster.newPeerTitle : draft.display_name}
                    </h2>
                    {draftEffectiveKind && (
                      <Badge variant="outline">{getHarnessLabel(t, draftEffectiveKind)}</Badge>
                    )}
                    {draft.endpoint.kind === "remote" && (
                      <Badge variant="secondary">{t.roster.remoteBadge}</Badge>
                    )}
                    {selectedInboundLabel && selectedInboundMode && (
                      <Badge
                        variant={inboundBadgeVariant(selectedInboundMode)}
                        data-inbound-mode={selectedInboundMode}
                        title={selectedInboundMode}
                      >
                        {selectedInboundLabel}
                      </Badge>
                    )}
                    {draftIsCloudPull && (
                      <Badge variant="warning">{t.roster.cloudBadge}</Badge>
                    )}
                  </div>
                  <p className="mt-1 font-mono text-xs text-muted-foreground">
                    @{draft.id || "new-peer"} · {draft.harness_kind}
                  </p>
                </div>

                <div className="flex flex-wrap items-center gap-2">
                  <Button variant="ghost" size="sm" asChild>
                    <a
                      href={docsUrl}
                      target="_blank"
                      rel="noopener noreferrer"
                      onClick={handleExternalLinkClick}
                    >
                      <BookOpen className="size-3.5" aria-hidden="true" />
                      {rm.docsLinkLabel}
                    </a>
                  </Button>
                  {!isNew && (
                    <Button
                      variant="outline"
                      size="sm"
                      className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                      disabled={busy}
                      onClick={() => setDeleteConfirmOpen(true)}
                    >
                      <Trash2 className="size-3.5" aria-hidden="true" />
                      {t.roster.deleteBtn}
                    </Button>
                  )}
                  <Button
                    type="submit"
                    size="sm"
                    disabled={busy || !draft.id.trim()}
                  >
                    <Save className="size-3.5" aria-hidden="true" />
                    {saving ? t.roster.savingBtn : t.roster.saveBtn}
                  </Button>
                </div>
              </div>

              {selectedRecord?.permission.error && (
                <div
                  role="alert"
                  className="rounded-lg border border-destructive/30 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive"
                >
                  {selectedRecord.permission.error}
                </div>
              )}
              {selectedRecord?.saveError && (
                <div
                  role="alert"
                  className="rounded-lg border border-destructive/30 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive"
                >
                  {selectedRecord.saveError}
                </div>
              )}

              {draftIsCloudPull && (
                <div
                  role="alert"
                  className="flex flex-col gap-1 rounded-xl border border-amber-500/30 bg-amber-500/10 px-4 py-3 text-xs text-amber-800 dark:text-amber-200"
                >
                  <div className="flex items-center gap-1.5 font-semibold">
                    <AlertTriangle className="size-3.5 shrink-0" aria-hidden="true" />
                    <span>{t.roster.cloudWarningTitle}</span>
                  </div>
                  <p className="opacity-90">{t.roster.cloudWarningDesc}</p>
                </div>
              )}

              {selectedCloudPeer && (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border/70 bg-secondary/40 px-4 py-2.5 text-xs">
                  <span className="font-medium text-foreground">{t.roster.cloudStatusTitle}</span>
                  <div className="flex flex-wrap items-center gap-2">
                    <Badge variant={selectedCloudPeer.online ? "success" : "secondary"}>
                      {selectedCloudPeer.online
                        ? t.roster.cloudStatusOnline
                        : t.roster.cloudStatusOffline}
                    </Badge>
                    {(selectedCloudPeer.busy ||
                      (selectedCloudPeer.unacked_deliveries ?? 0) > 0) && (
                      <Badge variant="warning">
                        {t.roster.cloudBusyBadge}
                        {(selectedCloudPeer.unacked_deliveries ?? 0) > 0
                          ? ` · ${fmt(t.roster.cloudUnackedLabel, {
                              count: selectedCloudPeer.unacked_deliveries ?? 0,
                            })}`
                          : ""}
                      </Badge>
                    )}
                    <span className="text-muted-foreground">
                      {selectedCloudPeer.last_poll_at
                        ? fmt(t.roster.cloudLastPollLabel, {
                            time: formatDateTime(selectedCloudPeer.last_poll_at, resolvedLocale),
                          })
                        : t.roster.cloudNeverPolled}
                    </span>
                  </div>
                </div>
              )}

              {!isNew &&
                draft.endpoint.kind === "remote" &&
                Boolean(draft.endpoint.remote_hub_id) && (
                  <div className="flex flex-col gap-1.5 rounded-xl border border-border/70 bg-secondary/40 px-4 py-3 text-xs">
                    <span className="font-medium text-foreground">{t.roster.remoteEndpointTitle}</span>
                    <div className="flex flex-wrap gap-x-4 gap-y-1 font-mono text-[11px] text-muted-foreground">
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

              {/* Group 1: Identity & Endpoint */}
              <section className="overflow-hidden rounded-xl border border-border bg-card">
                <div className="grid grid-cols-1 gap-4 p-5 sm:grid-cols-2">
                  <div className="flex flex-col gap-1.5">
                    <label htmlFor="roster-peer-id" className="text-xs font-medium text-foreground">
                      {t.roster.peerIdLabel}
                    </label>
                    <Input
                      id="roster-peer-id"
                      className="font-mono"
                      value={draft.id}
                      disabled={!isNew}
                      placeholder={t.roster.peerIdPlaceholder}
                      onChange={(e) => updateCurrent({ id: e.target.value })}
                    />
                  </div>

                  <div className="flex flex-col gap-1.5">
                    <label htmlFor="roster-display-name" className="text-xs font-medium text-foreground">
                      {t.roster.displayNameLabel}
                    </label>
                    <Input
                      id="roster-display-name"
                      value={draft.display_name}
                      placeholder={t.roster.displayNamePlaceholder}
                      onChange={(e) => updateCurrent({ display_name: e.target.value })}
                    />
                  </div>

                  {isNew && (
                    <div className="flex flex-col gap-1.5 sm:col-span-2">
                      <label htmlFor="roster-harness-kind" className="text-xs font-medium text-foreground">
                        {t.roster.harnessKindLabel}
                      </label>
                      <Select
                        value={draft.harness_kind}
                        onValueChange={(val) => {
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
                            permissions: kind === "cloud" ? { can_be_called: false } : undefined,
                          });
                        }}
                      >
                        <SelectTrigger id="roster-harness-kind" className="w-full">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          {harnessKindOptions.map((opt) => (
                            <SelectItem key={opt.value} value={opt.value}>
                              {opt.label} ({opt.description})
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                    </div>
                  )}

                  {draft.endpoint.kind === "cloud_pull" && (() => {
                    const cloudEndpoint = draft.endpoint;
                    return (
                      <>
                        <div className="flex flex-col gap-1.5">
                          <label htmlFor="roster-cloud-node-id" className="text-xs font-medium text-foreground">
                            {t.roster.cloudNodeIdLabel}
                          </label>
                          <Input
                            id="roster-cloud-node-id"
                            className="font-mono"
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
                        </div>
                        <div className="flex flex-col gap-1.5">
                          <label htmlFor="roster-cloud-token-id" className="text-xs font-medium text-foreground">
                            {t.roster.cloudTokenIdLabel}
                          </label>
                          <Input
                            id="roster-cloud-token-id"
                            className="font-mono"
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
                          <span className="text-[11px] text-muted-foreground">
                            {t.roster.cloudTokenIdHint}
                          </span>
                        </div>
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
                          <div className="flex flex-col gap-1.5 sm:col-span-2">
                            <label htmlFor="roster-remote-url" className="text-xs font-medium text-foreground">
                              {t.roster.remoteUrlLabel}
                            </label>
                            <Input
                              id="roster-remote-url"
                              className="font-mono"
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
                          </div>
                          <div className="flex flex-col gap-1.5">
                            <label htmlFor="roster-remote-peer-id" className="text-xs font-medium text-foreground">
                              {t.roster.remotePeerIdLabel}
                            </label>
                            <Input
                              id="roster-remote-peer-id"
                              className="font-mono"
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
                          </div>
                          <div className="flex flex-col gap-1.5">
                            <label htmlFor="roster-remote-auth" className="text-xs font-medium text-foreground">
                              {t.roster.remoteAuthRefLabel}
                            </label>
                            <Input
                              id="roster-remote-auth"
                              type="password"
                              autoComplete="new-password"
                              className="font-mono"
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
                            <span className="text-[11px] text-muted-foreground">
                              {t.roster.remoteAuthRefHint}
                            </span>
                          </div>
                        </>
                      );
                    })()}

                  <div className="flex flex-col gap-1.5 sm:col-span-2">
                    <label htmlFor="roster-description" className="text-xs font-medium text-foreground">
                      {t.roster.descriptionLabel}
                    </label>
                    <Textarea
                      id="roster-description"
                      rows={2}
                      value={draft.description}
                      placeholder={t.roster.descriptionPlaceholder}
                      onChange={(e) => updateCurrent({ description: e.target.value })}
                    />
                  </div>

                  {/* Aliases */}
                  <div className="flex flex-col gap-2 sm:col-span-2">
                    <span className="text-xs font-medium text-foreground">
                      {t.roster.aliasesLabel}
                    </span>
                    {(draft.aliases ?? []).length > 0 && (
                      <div className="flex flex-wrap gap-1.5">
                        {(draft.aliases ?? []).map((alias) => (
                          <Badge key={alias} variant="secondary" className="gap-1 pr-1 font-mono">
                            {alias}
                            <button
                              type="button"
                              className="cursor-pointer rounded-full p-0.5 text-muted-foreground hover:bg-background/80 hover:text-foreground"
                              onClick={() => removeAlias(alias)}
                              aria-label={fmt(t.roster.removeAliasAria, { alias })}
                            >
                              <X className="size-3" aria-hidden="true" />
                            </button>
                          </Badge>
                        ))}
                      </div>
                    )}
                    <div className="flex gap-2">
                      <Input
                        className="flex-1 font-mono"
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
                      <Button variant="outline" onClick={addAliases}>
                        {t.roster.addAliasBtn}
                      </Button>
                    </div>
                    <span className="text-[11px] text-muted-foreground">{t.roster.aliasesHint}</span>
                  </div>

                  {/* Capabilities */}
                  <div className="flex flex-col gap-2 sm:col-span-2">
                    <span className="text-xs font-medium text-foreground">
                      {t.roster.capabilitiesLabel}
                    </span>
                    {draft.capabilities.length > 0 && (
                      <div className="flex flex-wrap gap-1.5">
                        {draft.capabilities.map((cap) => (
                          <Badge key={cap} variant="secondary" className="gap-1 pr-1">
                            {cap}
                            <button
                              type="button"
                              className="cursor-pointer rounded-full p-0.5 text-muted-foreground hover:bg-background/80 hover:text-foreground"
                              onClick={() => removeCapability(cap)}
                              aria-label={fmt(t.roster.removeCapabilityAria, { cap })}
                            >
                              <X className="size-3" aria-hidden="true" />
                            </button>
                          </Badge>
                        ))}
                      </div>
                    )}
                    <div className="flex gap-2">
                      <Input
                        className="flex-1"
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
                      <Button variant="outline" onClick={addCapability}>
                        {t.roster.addTagBtn}
                      </Button>
                    </div>
                  </div>
                </div>
              </section>

              {/* Group 2: Communication Permissions */}
              <section className="overflow-hidden rounded-xl border border-border bg-card">
                <div className="flex items-center gap-2 border-b border-border/70 px-5 py-3.5 text-sm font-semibold text-foreground">
                  <Shield className="size-4 text-primary" aria-hidden="true" />
                  <span>{t.roster.permissionsHeading}</span>
                </div>

                <div className="divide-y divide-border/70">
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
                      <div key={key} className="flex items-center justify-between gap-4 px-5 py-3.5">
                        <label htmlFor={switchId} className="flex-1 cursor-pointer">
                          <div className="text-sm font-medium text-foreground">{title}</div>
                          <div className="mt-0.5 text-xs text-muted-foreground">{desc}</div>
                        </label>
                        <Switch
                          id={switchId}
                          checked={Boolean(draft.permissions[key])}
                          disabled={saving || selectedRecord?.permission.inFlight?.key === key}
                          onCheckedChange={(checked) => void updatePermission(key, checked)}
                        />
                      </div>
                    );
                  })}
                </div>

                <div className="grid grid-cols-1 gap-4 border-t border-border/70 p-5 sm:grid-cols-2">
                  {codexPermission && (
                    <div className="flex flex-col gap-1.5 sm:col-span-2">
                      <label htmlFor="roster-codex-permission-mode" className="text-xs font-medium text-foreground">
                        {codexPermission.label}
                      </label>
                      <Select
                        value={codexPermission.selected.value}
                        onValueChange={codexPermission.onChange}
                        disabled={saving}
                      >
                        <SelectTrigger
                          id="roster-codex-permission-mode"
                          aria-describedby="roster-codex-permission-hint"
                          className="h-auto min-h-9 w-full text-left whitespace-normal"
                        >
                          <SelectValue>{codexPermission.selected.label}</SelectValue>
                        </SelectTrigger>
                        <SelectContent>
                          {codexPermission.options.map(({ value, label, description }) => (
                            <SelectItem key={value} value={value} textValue={label}>
                              <span className={value === "dangerously_bypass" ? "text-destructive" : undefined}>
                                {label}
                              </span>
                              <span className="block text-[11px] text-muted-foreground">{description}</span>
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                      <span id="roster-codex-permission-hint" className="text-[11px] text-muted-foreground">
                        {codexPermission.selected.description}
                      </span>
                    </div>
                  )}

                  <div className="flex flex-col gap-1.5">
                    <label htmlFor="roster-max-hops" className="text-xs font-medium text-foreground">
                      {t.roster.maxHopsLabel}
                    </label>
                    <Input
                      id="roster-max-hops"
                      type="number"
                      min={1}
                      max={64}
                      className="font-mono"
                      value={draft.permissions.max_autonomous_hops}
                      onChange={(e) =>
                        updateCurrent({
                          permissions: { max_autonomous_hops: Number(e.target.value) },
                        })
                      }
                    />
                  </div>

                  <div className="flex flex-col gap-1.5">
                    <label htmlFor="roster-debounce" className="text-xs font-medium text-foreground">
                      {t.roster.debounceLabel}
                    </label>
                    <Input
                      id="roster-debounce"
                      type="number"
                      min={0}
                      step={250}
                      className="font-mono"
                      value={draft.permissions.debounce_ms}
                      onChange={(e) =>
                        updateCurrent({
                          permissions: { debounce_ms: Number(e.target.value) },
                        })
                      }
                    />
                  </div>

                  {draftSupportsDualMode && (
                    <div className="flex flex-col gap-1.5 sm:col-span-2">
                      <label htmlFor="roster-dispatch-mode" className="text-xs font-medium text-foreground">
                        {t.harnesses.dispatchModeLabel}
                      </label>
                      <Select
                        value={draft.permissions.dispatch_preference ?? "app_first"}
                        onValueChange={(val) =>
                          updateCurrent({
                            permissions: { dispatch_preference: val as DispatchPreference },
                          })
                        }
                      >
                        <SelectTrigger id="roster-dispatch-mode" className="w-full">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectItem value="app_first">{t.harnesses.dispatchModes.app_first}</SelectItem>
                          <SelectItem value="app_only">{t.harnesses.dispatchModes.app_only}</SelectItem>
                          <SelectItem value="cli_only">{t.harnesses.dispatchModes.cli_only}</SelectItem>
                        </SelectContent>
                      </Select>
                    </div>
                  )}

                  {draftSupportsElicitationPolicy && (
                    <div className="flex flex-col gap-1.5 sm:col-span-2">
                      <label htmlFor="roster-elicitation-policy" className="text-xs font-medium text-foreground">
                        {t.roster.elicitationPolicyLabel}
                      </label>
                      <Select
                        value={draft.permissions.elicitation_policy ?? "approve_computer_use"}
                        onValueChange={(val) =>
                          updateCurrent({
                            permissions: { elicitation_policy: val as ElicitationPolicy },
                          })
                        }
                      >
                        <SelectTrigger id="roster-elicitation-policy" className="w-full">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectContent>
                          <SelectItem value="approve_computer_use">
                            {t.roster.elicitationPolicies.approve_computer_use.label}
                          </SelectItem>
                          <SelectItem value="approve_all">
                            {t.roster.elicitationPolicies.approve_all.label}
                          </SelectItem>
                          <SelectItem value="deny_all">
                            {t.roster.elicitationPolicies.deny_all.label}
                          </SelectItem>
                        </SelectContent>
                      </Select>
                      <span className="text-[11px] text-muted-foreground">
                        {t.roster.elicitationPolicyHint}
                      </span>
                    </div>
                  )}

                  <div className="flex flex-col gap-1.5 sm:col-span-2">
                    <span className="text-xs font-medium text-foreground">
                      {t.roster.allowedCallersLabel}
                    </span>
                    <AllowedCallersPicker
                      values={allowedCallers}
                      options={callerOptions}
                      onChange={(values) =>
                        updateCurrent({
                          permissions: { allowed_callers: values.length ? values : null },
                        })
                      }
                      placeholder={t.roster.allowedCallersPlaceholder}
                      emptyText={t.roster.allowedCallersEmpty}
                      clearLabel={t.roster.clearSelection}
                      ariaLabel={t.roster.allowedCallersLabel}
                      searchPlaceholder={zh ? "筛选节点…" : "Filter peers…"}
                    />
                  </div>
                </div>
              </section>

              {/* Group 3: Sessions Viewer */}
              {!isNew && draft.id && <PeerSessionsPanel key={draft.id} peerId={draft.id} zh={zh} />}
            </form>
          )}
        </div>
      </ScrollArea>

      {/* Unsaved Changes Leave Dialog (shadcn Dialog) */}
      <DialogRoot
        open={leaveDialog.open}
        onOpenChange={(next) => {
          if (!next && !leaveDialog.busy) leaveDialog.stay();
        }}
      >
        <DialogContent showCloseButton={!leaveDialog.busy}>
          <DialogHeader>
            <DialogTitle>{rm.unsavedTitle}</DialogTitle>
            <DialogDescription>{rm.unsavedDescription}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" disabled={leaveDialog.busy} onClick={leaveDialog.stay}>
              {rm.stayHere}
            </Button>
            <Button
              variant="destructive"
              disabled={leaveDialog.busy}
              onClick={leaveDialog.discard}
            >
              {rm.discardAndContinue}
            </Button>
            <Button disabled={leaveDialog.busy} onClick={leaveDialog.save}>
              {rm.saveAndContinue}
            </Button>
          </DialogFooter>
        </DialogContent>
      </DialogRoot>

      {/* Delete Peer AlertDialog */}
      <AlertDialog
        open={deleteConfirmOpen && draft !== null && !isNew}
        onOpenChange={(open) => {
          if (!open && !saving) setDeleteConfirmOpen(false);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t.roster.deletePeerTitle}</AlertDialogTitle>
            <AlertDialogDescription>
              {draft ? fmt(t.roster.deletePeerConfirm, { id: draft.id }) : ""}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={saving}>{t.roster.cancel}</AlertDialogCancel>
            <AlertDialogAction
              disabled={saving}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
              onClick={(e) => {
                e.preventDefault();
                void handleDelete();
              }}
            >
              {t.roster.deleteBtn}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
};

// Keep both public exports available to the routed and fallback entries.
export { RosterPage } from "../features/roster";
export type { RosterPageProps } from "../features/roster";
