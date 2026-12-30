import {
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type FC,
  type ReactNode,
} from "react";
import {
  AlertTriangle,
  ArrowDownLeft,
  ArrowUpRight,
  BookOpen,
  ChevronDown,
  Cloud,
  Copy,
  Download,
  ExternalLink,
  HardDrive,
  KeyRound,
  Laptop,
  Link2,
  Plus,
  RefreshCw,
  Search,
  Settings2,
  Trash2,
  Wifi,
  X,
} from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../api";
import {
  bridgeCommand,
  bridgeScopes,
  cloudDefaults,
  cloudTarget,
  cloudTokenRequest,
  toolScopes,
  type CloudKit,
} from "../cloudKits";
import { fmt } from "../i18n";
import { handleExternalLinkClick } from "../lib/externalUrl";
import { cn } from "@/lib/utils";
import { usePreferences } from "../PreferencesContext";
import { useDesktop, useViewState } from "../runtime";
import type {
  CreateFederationInviteResponse,
  CreateFederationTokenResponse,
  FederationConfigView,
  FederationInboundTokenSummary,
  FederationInviteSummary,
  FederationListenMode,
  FederationStatusResponse,
  IrohRelayMode,
  PeerProfile,
  PeerStatusSummary,
  RemoteHubSummary,
} from "../types";
import {
  reduceProvision,
  validateProviderUrl,
  type ProvisionState,
} from "../features/federation/cloud/model";
import { cloudMessages } from "../features/federation/cloud/view/messages";
import {
  addressPlan,
  isCloudPeer,
  registrationFor,
  registrationIntent,
  runProvision,
} from "../features/federation/cloud/view/provision";
import type { PairQueueItem } from "../features/federation/pair/model";
import { pairMessages } from "../features/federation/pair/view/messages";
import {
  checkStatus,
  linkedMembers,
  networkFields,
  type NetworkDraft,
} from "../features/federation/pair/view/state";
import {
  useFederation,
  type ReadyProps,
} from "../features/federation/pair/view/useFederation";
import {
  selectPolicy,
  type ProjectionDraft,
} from "../features/federation/storage/model";
import { storageMessages } from "../features/federation/storage/view/messages";
import { WorkspaceStorageCard } from "./WorkspaceStorageCard";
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
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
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
import { ScrollArea } from "@/components/ui/scroll-area";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/Switch";
import { Tabs, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Textarea } from "@/components/ui/textarea";

interface FederationViewProps {
  online: boolean;
  status: FederationStatusResponse | null;
  peers?: PeerStatusSummary[];
  onSavePeer?: (profile: PeerProfile) => Promise<void>;
  onRefresh: (opts?: { checkUpdate?: boolean }) => Promise<void>;
}

type Controller = ReturnType<typeof useFederation>;

function SearchInput({
  value,
  onChange,
  placeholder,
  clearLabel,
}: {
  value: string;
  onChange: (value: string) => void;
  placeholder: string;
  clearLabel: string;
}) {
  return (
    <div className="relative">
      <Search
        className="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
        aria-hidden="true"
      />
      <Input
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        className="h-8 pl-8 pr-8 text-xs"
      />
      {value && (
        <Button
          variant="ghost"
          size="icon-xs"
          aria-label={clearLabel}
          className="absolute top-1/2 right-1 -translate-y-1/2"
          onClick={() => onChange("")}
        >
          <X className="size-3" aria-hidden="true" />
        </Button>
      )}
    </div>
  );
}

function copyWithFallback(text: string): Promise<boolean> {
  return navigator.clipboard
    .writeText(text)
    .then(() => true)
    .catch(() => {
      const field = document.createElement("textarea");
      field.value = text;
      field.setAttribute("readonly", "true");
      field.style.position = "fixed";
      field.style.opacity = "0";
      document.body.appendChild(field);
      try {
        field.select();
        return document.execCommand("copy");
      } catch {
        return false;
      } finally {
        field.value = "";
        field.remove();
      }
    });
}

function CopyTextButton({
  label,
  text,
  variant = "outline",
}: {
  label: string;
  text: () => string;
  variant?: "outline" | "secondary" | "ghost";
}) {
  const { t, resolvedLocale } = usePreferences();
  return (
    <Button
      variant={variant}
      size="sm"
      onClick={async () => {
        if (await copyWithFallback(text())) toast.success(t.federation.copiedToast);
        else toast.error(cloudMessages[resolvedLocale].copyFailed);
      }}
    >
      <Copy className="size-3.5" aria-hidden="true" />
      {label}
    </Button>
  );
}

function PairQueueSection({ c }: { c: Controller }) {
  const { queue, pairs, f, m, locale } = c;
  const [decision, setDecision] = useState<{ row: PairQueueItem; approve: boolean } | null>(null);
  const ready = pairs.resource.status === "ready" && !pairs.resource.refreshing && c.online;
  const pendingCount = queue.filter((row) => row.needsDecision).length;

  async function confirmDecision() {
    if (!decision) return;
    const { row, approve } = decision;
    const current = queue.find((item) => item.key === row.key);
    if (
      !ready ||
      !current?.needsDecision ||
      current.nodeId !== row.nodeId ||
      current.verificationCode !== row.verificationCode ||
      current.expiresAt !== row.expiresAt ||
      current.expiresAt <= Date.now()
    ) {
      throw new Error(m.changed);
    }
    await c.run(
      () => (approve ? api.approvePairRequest(row.requestId) : api.rejectPairRequest(row.requestId)),
      (result) => {
        if (
          result?.request_id !== row.requestId ||
          result.status !== (approve ? "approved" : "rejected")
        ) {
          throw new Error(m.changed);
        }
        setDecision(null);
        toast.success(approve ? fmt(f.approvedToast, { name: row.name }) : f.rejectedToast);
      },
      pairs.readBack
    );
  }

  return (
    <Card aria-label={m.queue}>
      <CardHeader className="flex-row items-center justify-between gap-2 border-b border-border/70 py-3.5">
        <CardTitle className="flex items-center gap-2 text-sm">
          <span>{m.queue}</span>
          <Badge variant="secondary" className="tabular-nums">
            {queue.length}
          </Badge>
        </CardTitle>
        {pendingCount > 0 && (
          <CardAction>
            <Badge variant="warning">{fmt(f.incomingPairTitle, { count: pendingCount })}</Badge>
          </CardAction>
        )}
      </CardHeader>
      <CardContent className="pt-4">
        {queue.length === 0 ? (
          <p className="py-4 text-center text-xs text-muted-foreground">{m.empty}</p>
        ) : (
          <ul
            aria-label={m.queue}
            className="divide-y divide-border overflow-hidden rounded-lg border border-border/80 bg-background/40"
          >
            {queue.map((row) => {
              const incoming = row.direction === "incoming";
              const Icon = incoming ? ArrowDownLeft : ArrowUpRight;
              const tone =
                row.status === "approved"
                  ? "success"
                  : row.status === "rejected"
                    ? "destructive"
                    : row.status === "expired"
                      ? "secondary"
                      : row.needsDecision
                        ? "warning"
                        : "outline";
              return (
                <li
                  key={row.key}
                  data-pair-key={row.key}
                  className="flex flex-wrap items-center justify-between gap-3 px-4 py-3"
                >
                  <div className="flex min-w-0 flex-1 flex-col gap-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <Badge variant="outline" className="gap-1">
                        <Icon className="size-3" aria-hidden="true" />
                        {m[row.direction]}
                      </Badge>
                      <span className="text-sm font-medium text-foreground">
                        {row.name || row.nodeId}
                      </span>
                      <Badge variant={tone}>{m[row.status]}</Badge>
                      {row.status === "pending" && (
                        <span className="text-xs text-muted-foreground">
                          {f.verifyCodeLabel}{" "}
                          <code className="rounded bg-secondary px-1.5 py-0.5 font-mono font-semibold text-foreground">
                            {row.verificationCode}
                          </code>
                        </span>
                      )}
                    </div>
                    <div className="text-xs text-muted-foreground">
                      {[row.nodeId, row.os, row.ip, row.url].filter(Boolean).join(" · ")}
                    </div>
                    <div className="text-[11px] text-muted-foreground tabular-nums">
                      {m.expires} {formatDateTime(row.expiresAt, locale)}
                    </div>
                    {row.error && (
                      <div className="text-xs text-destructive">{row.error}</div>
                    )}
                  </div>

                  <div className="flex shrink-0 items-center gap-2">
                    {row.hubId && (
                      <Button variant="ghost" size="sm" onClick={() => c.setHubId(row.hubId)}>
                        {m.linked}
                      </Button>
                    )}
                    {row.needsDecision && (
                      <>
                        <Button
                          variant="outline"
                          size="sm"
                          disabled={!ready || c.busy}
                          onClick={() => setDecision({ row, approve: false })}
                        >
                          {f.rejectBtn}
                        </Button>
                        <Button
                          size="sm"
                          disabled={!ready || c.busy}
                          onClick={() => setDecision({ row, approve: true })}
                        >
                          {f.approveBtn}
                        </Button>
                      </>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </CardContent>

      <AlertDialog
        open={decision !== null}
        onOpenChange={(open) => {
          if (!open && !c.busy) setDecision(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {decision?.approve ? f.approveBtn : f.rejectBtn}
            </AlertDialogTitle>
            <AlertDialogDescription asChild>
              <div className="flex flex-col gap-2 text-sm text-muted-foreground">
                {decision && (
                  <>
                    <span className="font-medium text-foreground">
                      {decision.row.name} · {decision.row.nodeId}
                    </span>
                    <span className="font-mono text-xs">
                      {decision.row.ip} {decision.row.url}
                    </span>
                    <span>
                      {f.verifyCodeLabel}{" "}
                      <code className="rounded bg-secondary px-1.5 py-0.5 font-mono text-foreground">
                        {decision.row.verificationCode}
                      </code>
                    </span>
                    <span>{decision.approve ? m.approval : m.rejection}</span>
                  </>
                )}
              </div>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={c.busy}>{f.cancelBtn}</AlertDialogCancel>
            <AlertDialogAction
              disabled={c.busy}
              className={cn(
                decision && !decision.approve && "bg-destructive text-destructive-foreground hover:bg-destructive/90"
              )}
              onClick={(e) => {
                e.preventDefault();
                void confirmDecision();
              }}
            >
              {decision?.approve ? f.approveBtn : f.rejectBtn}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  );
}

function InvitesSection({ c }: { c: Controller }) {
  const { f, m, status, invites, locale } = c;
  const [label, setLabel] = useState("");
  const [code, setCode] = useState("");
  const [prefix, setPrefix] = useState("");
  const [generated, setGenerated] = useState<CreateFederationInviteResponse | null>(null);
  const [revokeTarget, setRevokeTarget] = useState<FederationInviteSummary | null>(null);
  const id = useId();
  const loopback = /^(127\.0\.0\.1|\[::1\]):/.test(status.bind_addr);
  const canCreate =
    status.iroh_module_installed ||
    Boolean(status.config.external_url) ||
    Boolean(status.config.relay_url) ||
    (status.config.enabled && !loopback && status.lan_urls.length > 0);
  const active = (invites.resource.data ?? []).filter(
    (item) => !item.consumed && item.expires_at > Date.now()
  );

  function generate() {
    if (!canCreate) return;
    void c.run(
      () => api.createFederationInvite({ label: label.trim() || undefined }),
      (result) => {
        setGenerated(result);
        setLabel("");
        void c.copy(result.invite_code);
      },
      invites.readBack
    );
  }

  function connect() {
    if (!code.trim()) return;
    void c.run(
      () =>
        api.connectFederationInvite({
          invite_code: code.trim(),
          peer_prefix: prefix.trim() || undefined,
        }),
      (result) => {
        setCode("");
        setPrefix("");
        toast.success(
          fmt(result.bidirectional ? f.inviteConnectedToast : f.inviteConnectedOneWayToast, {
            name: result.hub.display_name,
            count: result.synced_peers,
          })
        );
      },
      invites.readBack
    );
  }

  return (
    <Card aria-label={m.connect}>
      <CardContent className="flex flex-col gap-5 pt-5">
        <div className="grid grid-cols-1 gap-5 md:grid-cols-2">
          <form
            className="flex flex-col gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              generate();
            }}
          >
            <div>
              <h3 className="text-sm font-semibold text-foreground">{f.inviteCreateTitle}</h3>
              <p className="mt-1 text-xs text-muted-foreground">
                {canCreate ? f.inviteCreateDesc : f.inviteNeedP2pHint}
              </p>
            </div>
            <div className="flex flex-col gap-1.5">
              <label htmlFor={`${id}-label`} className="text-xs font-medium text-foreground">
                {m.label}
              </label>
              <Input
                id={`${id}-label`}
                disabled={c.busy}
                value={label}
                onChange={(e) => setLabel(e.target.value)}
                placeholder={f.inviteLabelPlaceholder}
              />
            </div>
            <Button
              type="submit"
              size="sm"
              className="w-fit"
              disabled={c.blocked || !canCreate}
            >
              <Link2 className="size-3.5" aria-hidden="true" />
              {f.inviteGenerateBtn}
            </Button>
          </form>

          <form
            className="flex flex-col gap-3 md:border-l md:border-border/70 md:pl-5"
            onSubmit={(e) => {
              e.preventDefault();
              connect();
            }}
          >
            <div>
              <h3 className="text-sm font-semibold text-foreground">{f.inviteRedeemTitle}</h3>
              <p className="mt-1 text-xs text-muted-foreground">{f.inviteRedeemDesc}</p>
            </div>
            <div className="flex flex-col gap-1.5">
              <label htmlFor={`${id}-code`} className="text-xs font-medium text-foreground">
                {m.code}
              </label>
              <Input
                id={`${id}-code`}
                disabled={c.busy}
                autoComplete="off"
                className="font-mono"
                value={code}
                onChange={(e) => setCode(e.target.value)}
                placeholder={f.inviteCodePlaceholder}
              />
            </div>
            <div className="flex flex-col gap-1.5">
              <label htmlFor={`${id}-prefix`} className="text-xs font-medium text-foreground">
                {m.prefix}
              </label>
              <Input
                id={`${id}-prefix`}
                disabled={c.busy}
                className="font-mono"
                value={prefix}
                onChange={(e) => setPrefix(e.target.value)}
                placeholder={f.invitePrefixPlaceholder}
              />
            </div>
            <Button
              type="submit"
              variant="secondary"
              size="sm"
              className="w-fit"
              disabled={c.blocked || !code.trim()}
            >
              {f.inviteConnectBtn}
            </Button>
          </form>
        </div>

        {generated &&
          generated.summary.expires_at > Date.now() &&
          (c.busy || active.some((item) => item.invite_id === generated.summary.invite_id)) && (
            <div className="flex flex-col gap-2 rounded-lg border border-primary/30 bg-primary/8 px-4 py-3 text-xs">
              <strong className="text-foreground">{f.inviteCreatedTitle}</strong>
              <p className="text-muted-foreground">{f.inviteCreatedHint}</p>
              <div className="flex flex-wrap items-center gap-2">
                <code className="min-w-0 flex-1 break-all rounded bg-background/80 px-2.5 py-1.5 font-mono text-xs text-foreground">
                  {generated.invite_code}
                </code>
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => void c.copy(generated.invite_code)}
                >
                  <Copy className="size-3.5" aria-hidden="true" />
                  {f.inviteCopyCodeBtn}
                </Button>
              </div>
            </div>
          )}

        {active.length > 0 && (
          <div className="flex flex-col gap-2 border-t border-border/70 pt-4">
            <span className="text-xs font-medium text-muted-foreground">
              {fmt(f.inviteActiveListTitle, { count: active.length })}
            </span>
            <ul className="divide-y divide-border rounded-lg border border-border/70 bg-background/40">
              {active.map((item) => (
                <li
                  key={item.invite_id}
                  className="flex items-center justify-between gap-3 px-3.5 py-2 text-xs"
                >
                  <span className="min-w-0 truncate text-foreground">
                    {item.label || f.inviteDefaultLabel}{" "}
                    <span className="text-muted-foreground">
                      · {fmt(f.inviteExpiresAt, { time: formatDateTime(item.expires_at, locale) })}
                    </span>
                  </span>
                  <Button
                    variant="ghost"
                    size="sm"
                    className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                    disabled={c.blocked || invites.resource.status !== "ready"}
                    onClick={() => setRevokeTarget(item)}
                  >
                    {f.inviteRevokeBtn}
                  </Button>
                </li>
              ))}
            </ul>
          </div>
        )}
      </CardContent>

      <AlertDialog
        open={revokeTarget !== null}
        onOpenChange={(open) => {
          if (!open && !c.busy) setRevokeTarget(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{f.inviteRevokeBtn}</AlertDialogTitle>
            <AlertDialogDescription>
              {revokeTarget ? `${revokeTarget.label || revokeTarget.invite_id} · ${m.revoke}` : ""}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={c.busy}>{f.cancelBtn}</AlertDialogCancel>
            <AlertDialogAction
              disabled={c.busy}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
              onClick={async (e) => {
                e.preventDefault();
                if (!revokeTarget) return;
                if (
                  c.blocked ||
                  invites.resource.status !== "ready" ||
                  revokeTarget.expires_at <= Date.now() ||
                  !active.some((item) => item.invite_id === revokeTarget.invite_id)
                ) {
                  toast.error(m.changed);
                  return;
                }
                await c.run(
                  () => api.revokeFederationInvite(revokeTarget.invite_id),
                  () => {
                    if (generated?.summary.invite_id === revokeTarget.invite_id) {
                      setGenerated(null);
                    }
                    setRevokeTarget(null);
                    toast.info(f.inviteRevokedToast);
                  },
                  invites.readBack
                );
              }}
            >
              {f.inviteRevokeBtn}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  );
}

function HubEditorDialog({
  c,
  hub,
  open,
  onOpenChange,
}: {
  c: Controller;
  hub?: RemoteHubSummary;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const { f, m } = c;
  const formId = useId();
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [fallback, setFallback] = useState("");
  const [token, setToken] = useState("");
  const [prefix, setPrefix] = useState("");
  const [enabled, setEnabled] = useState(true);
  const [sync, setSync] = useState(true);

  useEffect(() => {
    if (!open) return;
    setName(hub?.display_name ?? "");
    setUrl(hub?.url ?? "");
    setFallback(hub?.fallback_urls.join("\n") ?? "");
    setToken("");
    setPrefix(hub?.peer_prefix ?? "");
    setEnabled(hub?.enabled ?? true);
    setSync(hub?.auto_sync_peers ?? true);
  }, [open, hub]);

  function submit(e: React.FormEvent) {
    e.preventDefault();
    const trimmedUrl = url.trim();
    const trimmedToken = token.trim();
    if (!trimmedUrl || (!hub && !trimmedToken)) return;
    const patch = {
      display_name: name.trim() || "Remote Hub",
      url: trimmedUrl,
      fallback_urls: fallback
        .split(/[\n,]+/)
        .map((s) => s.trim())
        .filter(Boolean),
      peer_prefix: prefix.trim() || undefined,
      enabled,
      auto_sync_peers: sync,
    };
    void c.run(
      () =>
        hub
          ? api.updateRemoteHub(hub.id, {
              ...patch,
              ...(trimmedToken ? { auth_token: trimmedToken } : {}),
            })
          : api.createRemoteHub({ ...patch, auth_token: trimmedToken }),
      () => {
        onOpenChange(false);
        toast.success(f.hubSavedToast);
      }
    );
  }

  return (
    <DialogRoot
      open={open}
      onOpenChange={(next) => {
        if (!next && !c.busy) onOpenChange(false);
      }}
    >
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>
            {hub ? fmt(f.hubModalEditTitle, { name: hub.display_name }) : f.hubModalAddTitle}
          </DialogTitle>
          <DialogDescription>{m.nodes}</DialogDescription>
        </DialogHeader>
        <form id={formId} onSubmit={submit} className="flex flex-col gap-3.5">
          <div className="flex flex-col gap-1.5">
            <label htmlFor={`${formId}-name`} className="text-xs font-medium text-foreground">
              {f.hubNameLabel}
            </label>
            <Input
              id={`${formId}-name`}
              disabled={c.busy}
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </div>
          <div className="flex flex-col gap-1.5">
            <label htmlFor={`${formId}-url`} className="text-xs font-medium text-foreground">
              {f.hubUrlLabel}
            </label>
            <Input
              id={`${formId}-url`}
              className="font-mono"
              required
              disabled={c.busy}
              value={url}
              onChange={(e) => setUrl(e.target.value)}
            />
          </div>
          <div className="flex flex-col gap-1.5">
            <label htmlFor={`${formId}-fallback`} className="text-xs font-medium text-foreground">
              {f.hubFallbackUrlsLabel}
            </label>
            <Textarea
              id={`${formId}-fallback`}
              rows={2}
              className="font-mono text-xs"
              disabled={c.busy}
              value={fallback}
              placeholder={f.hubFallbackUrlsPlaceholder}
              onChange={(e) => setFallback(e.target.value)}
            />
          </div>
          <div className="flex flex-col gap-1.5">
            <label htmlFor={`${formId}-token`} className="text-xs font-medium text-foreground">
              {f.hubTokenLabel}
            </label>
            <Input
              id={`${formId}-token`}
              type="password"
              autoComplete="new-password"
              className="font-mono"
              required={!hub}
              disabled={c.busy}
              value={token}
              placeholder={hub ? f.hubTokenKeepPlaceholder : "flk_fed_…"}
              onChange={(e) => setToken(e.target.value)}
            />
          </div>
          <div className="flex flex-col gap-1.5">
            <label htmlFor={`${formId}-prefix`} className="text-xs font-medium text-foreground">
              {f.hubPrefixLabel}
            </label>
            <Input
              id={`${formId}-prefix`}
              className="font-mono"
              disabled={c.busy}
              value={prefix}
              onChange={(e) => setPrefix(e.target.value)}
            />
          </div>
          <div className="divide-y divide-border/70 rounded-lg border border-border/70">
            <div className="flex items-center justify-between gap-3 px-3.5 py-2.5">
              <label htmlFor={`${formId}-enabled`} className="text-xs font-medium text-foreground">
                {m.enabled}
              </label>
              <Switch
                id={`${formId}-enabled`}
                disabled={c.busy}
                checked={enabled}
                onCheckedChange={setEnabled}
              />
            </div>
            <div className="flex items-center justify-between gap-3 px-3.5 py-2.5">
              <label htmlFor={`${formId}-sync`} className="text-xs font-medium text-foreground">
                {f.hubAutoSyncLabel}
              </label>
              <Switch
                id={`${formId}-sync`}
                disabled={c.busy}
                checked={sync}
                onCheckedChange={setSync}
              />
            </div>
          </div>
        </form>
        <DialogFooter>
          <Button variant="outline" disabled={c.busy} onClick={() => onOpenChange(false)}>
            {f.cancelBtn}
          </Button>
          <Button type="submit" form={formId} disabled={!c.online || c.busy}>
            {f.saveHubBtn}
          </Button>
        </DialogFooter>
      </DialogContent>
    </DialogRoot>
  );
}

function HubDirectorySection({ c }: { c: Controller }) {
  const { status: { hubs }, f, m, locale } = c;
  const zh = locale.toLowerCase().startsWith("zh");
  const [query, setQuery] = useState("");
  const [editorState, setEditorState] = useState<{ open: boolean; hub?: RemoteHubSummary }>({
    open: false,
  });
  const [deleting, setDeleting] = useState<RemoteHubSummary | null>(null);

  const filteredHubs = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return hubs;
    return hubs.filter((hub) =>
      [hub.display_name, hub.id, hub.remote_node_id, hub.peer_prefix, hub.url, hub.connected_url]
        .filter(Boolean)
        .join(" ")
        .toLowerCase()
        .includes(q)
    );
  }, [hubs, query]);

  function probe(hub: RemoteHubSummary, sync: boolean) {
    void c.run(
      () => (sync ? api.syncRemoteHub(hub.id) : api.testRemoteHub(hub.id)),
      (result) => {
        if (!result.ok) toast.error(fmt(f.testFailedToast, { err: result.error || f.hubOffline }));
        else {
          toast.success(
            fmt(f.testSuccessToast, {
              url: result.connected_url ?? hub.url,
              ms: result.latency_ms ?? "–",
              count: result.remote_peers.length,
            })
          );
        }
      }
    );
  }

  return (
    <Card aria-label={m.nodes}>
      <CardHeader className="flex-row flex-wrap items-center justify-between gap-2 border-b border-border/70 py-3.5">
        <CardTitle className="text-sm">{fmt(f.remoteHubsTitle, { count: hubs.length })}</CardTitle>
        <CardAction>
          <Button
            size="sm"
            disabled={c.blocked}
            onClick={() => setEditorState({ open: true })}
          >
            <Plus className="size-3.5" aria-hidden="true" />
            {f.addManualHubBtn}
          </Button>
        </CardAction>
      </CardHeader>
      <CardContent className="flex flex-col gap-3 pt-4">
        {hubs.length > 0 && (
          <SearchInput
            value={query}
            onChange={setQuery}
            placeholder={zh ? "搜索 Hub 名称、地址、节点 ID 或前缀…" : "Search hub name, URL, node ID, or prefix…"}
            clearLabel={zh ? "清空搜索" : "Clear search"}
          />
        )}

        {hubs.length === 0 ? (
          <p className="py-6 text-center text-xs text-muted-foreground">{f.remoteHubsEmpty}</p>
        ) : filteredHubs.length === 0 ? (
          <p className="py-6 text-center text-xs text-muted-foreground">
            {zh ? "没有匹配的远端 Hub" : "No matching remote hubs"}
          </p>
        ) : (
          <ul className="divide-y divide-border overflow-hidden rounded-lg border border-border/80 bg-background/40">
            {filteredHubs.map((hub) => {
              const members = linkedMembers(c.props.peers ?? [], hub.id);
              const transport =
                hub.transport_kind === "iroh_direct"
                  ? f.transportIrohDirect
                  : hub.transport_kind === "iroh_relay"
                    ? f.transportIrohRelay
                    : hub.transport_kind === "wss-relay"
                      ? f.transportWssRelay
                      : hub.transport_kind === "ws"
                        ? f.transportWs
                        : hub.transport_kind;
              const statusTone = !hub.enabled ? "secondary" : hub.online ? "success" : "destructive";
              return (
                <li
                  key={hub.id}
                  data-hub-id={hub.id}
                  className={cn(
                    "flex flex-col gap-2.5 px-4 py-3.5 transition-colors",
                    c.hubId === hub.id && "bg-primary/8"
                  )}
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-sm font-semibold text-foreground">{hub.display_name}</span>
                      <Badge variant={statusTone}>
                        {!hub.enabled ? f.hubDisabled : hub.online ? f.hubOnline : f.hubOffline}
                      </Badge>
                      <Badge variant="outline">
                        {hub.mode === "paired" ? f.hubModePaired : f.hubModeManual}
                      </Badge>
                      {hub.os && <Badge variant="secondary">{hub.os}</Badge>}
                      {transport && <Badge variant="secondary">{transport}</Badge>}
                      {hub.latency_ms != null && (
                        <Badge variant="outline" className="tabular-nums">
                          {fmt(f.hubLatency, { ms: hub.latency_ms })}
                        </Badge>
                      )}
                    </div>

                    <div className="flex flex-wrap items-center gap-1.5">
                      <Button variant="outline" size="sm" disabled={c.blocked} onClick={() => probe(hub, false)}>
                        {f.testBtn}
                      </Button>
                      <Button variant="outline" size="sm" disabled={c.blocked} onClick={() => probe(hub, true)}>
                        {f.syncBtn}
                      </Button>
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={c.blocked}
                        onClick={() => setEditorState({ open: true, hub })}
                      >
                        {f.editHubBtn}
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                        disabled={c.blocked}
                        onClick={() => setDeleting(hub)}
                      >
                        {f.deleteBtn}
                      </Button>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-muted-foreground">
                    <span>{hub.remote_node_id || hub.id}</span>
                    <span>
                      {f.hubPrefixLabel}: {hub.peer_prefix}:*
                    </span>
                    <span className="truncate">{hub.connected_url || hub.url}</span>
                    {hub.last_seen_at != null && (
                      <span>{formatDateTime(hub.last_seen_at, locale)}</span>
                    )}
                  </div>

                  {hub.last_error && (
                    <div className="rounded-md bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive">
                      {hub.last_error}
                    </div>
                  )}

                  {(members.length > 0 || hub.remote_peers.length > 0) && (
                    <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                      {members.map((peer) => (
                        <Button
                          key={peer.id}
                          variant="secondary"
                          size="sm"
                          disabled={c.busy}
                          onClick={() => c.navigate({ tab: "roster", peerId: peer.id })}
                        >
                          {peer.display_name} · @{peer.id}
                          <ArrowUpRight className="size-3" aria-hidden="true" />
                        </Button>
                      ))}
                      {hub.remote_peers.map((peer) => (
                        <Badge key={peer.id} variant={peer.online ? "success" : "secondary"} className="font-mono">
                          {hub.peer_prefix}:{peer.id}
                        </Badge>
                      ))}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </CardContent>

      <HubEditorDialog
        c={c}
        hub={editorState.hub}
        open={editorState.open}
        onOpenChange={(open) => setEditorState((prev) => ({ ...prev, open }))}
      />

      <AlertDialog
        open={deleting !== null}
        onOpenChange={(open) => {
          if (!open && !c.busy) setDeleting(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{f.confirmDeleteHubTitle}</AlertDialogTitle>
            <AlertDialogDescription>
              {fmt(f.confirmDeleteHubDesc, { name: deleting?.display_name ?? "" })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={c.busy}>{f.cancelBtn}</AlertDialogCancel>
            <AlertDialogAction
              disabled={c.busy}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
              onClick={async (e) => {
                e.preventDefault();
                if (!deleting) return;
                await c.run(
                  () => api.deleteRemoteHub(deleting.id),
                  () => {
                    if (c.hubId === deleting.id) c.setHubId(null);
                    setDeleting(null);
                    toast.success(f.hubDeletedToast);
                  }
                );
              }}
            >
              {f.deleteBtn}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  );
}

function PairDiscoverySection({ c }: { c: Controller }) {
  const { status, m, f, pairs } = c;
  const [open, setOpen] = useState(false);
  const [url, setUrl] = useState("");
  const [prefixes, setPrefixes] = useState<Record<string, string>>({});
  const id = useId();
  const blocked = c.blocked || pairs.resource.status !== "ready" || pairs.resource.refreshing;

  function send(target: string, node?: string) {
    if (blocked || !target.trim()) return;
    const prefix = node ? prefixes[node]?.trim() : undefined;
    void c.run(
      () =>
        api.initiatePairing({
          target_url: target.trim(),
          peer_prefix: prefix || undefined,
        }),
      (tracker) => {
        if (!node) setUrl("");
        toast.success(fmt(f.pairStartedToast, { code: tracker.verification_code }));
      },
      pairs.readBack
    );
  }

  return (
    <Card>
      <CollapsibleRoot open={open} onOpenChange={setOpen}>
        <CollapsibleTrigger asChild>
          <button
            type="button"
            className="flex w-full cursor-pointer items-center justify-between gap-2 px-5 py-3.5 text-left transition-colors hover:bg-secondary/40"
          >
            <span className="flex items-center gap-2 text-sm font-semibold text-foreground">
              <Wifi className="size-4 text-primary" aria-hidden="true" />
              {m.pairing}
              <Badge variant="secondary" className="tabular-nums">
                {status.discovered_lan_nodes.length}
              </Badge>
            </span>
            <ChevronDown
              className={cn("size-4 text-muted-foreground transition-transform", open && "rotate-180")}
              aria-hidden="true"
            />
          </button>
        </CollapsibleTrigger>
        <CollapsibleContent className="border-t border-border/70 px-5 py-4">
          <div className="flex flex-col gap-3">
            <p className="text-xs text-muted-foreground">{f.lanDesc}</p>
            {status.discovered_lan_nodes.length === 0 ? (
              <p className="text-xs text-muted-foreground">{f.lanEmpty}</p>
            ) : (
              <ul className="divide-y divide-border rounded-lg border border-border/70 bg-background/40">
                {status.discovered_lan_nodes.map((node, index) => (
                  <li
                    key={node.node_id}
                    className="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5"
                  >
                    <div className="min-w-0">
                      <div className="text-xs font-medium text-foreground">
                        {node.display_name} · {node.os}
                      </div>
                      <div className="font-mono text-[11px] text-muted-foreground">
                        {node.url} · {m.members} {node.peer_count}
                      </div>
                    </div>
                    {node.already_paired || !node.allow_pairing ? (
                      <Badge variant="secondary">
                        {node.already_paired ? f.pairedBadge : f.pairingDisabledBadge}
                      </Badge>
                    ) : (
                      <div className="flex items-center gap-2">
                        <Input
                          id={`${id}-${index}`}
                          className="h-8 w-28 font-mono text-xs"
                          value={prefixes[node.node_id] ?? ""}
                          disabled={c.busy}
                          placeholder={f.pairPromptPrefixLabel}
                          onChange={(e) =>
                            setPrefixes({ ...prefixes, [node.node_id]: e.target.value })
                          }
                        />
                        <Button
                          size="sm"
                          disabled={blocked}
                          onClick={() => send(node.url, node.node_id)}
                        >
                          {f.pairBtn}
                        </Button>
                      </div>
                    )}
                  </li>
                ))}
              </ul>
            )}

            <form
              className="flex flex-wrap items-end gap-2 pt-1"
              onSubmit={(e) => {
                e.preventDefault();
                send(url);
              }}
            >
              <div className="flex min-w-52 flex-1 flex-col gap-1.5">
                <label htmlFor={`${id}-url`} className="text-xs font-medium text-foreground">
                  {m.address}
                </label>
                <Input
                  id={`${id}-url`}
                  required
                  className="font-mono text-xs"
                  placeholder={f.manualPairUrlPlaceholder}
                  value={url}
                  disabled={c.busy}
                  onChange={(e) => setUrl(e.target.value)}
                />
              </div>
              <Button type="submit" size="sm" disabled={blocked || !url.trim()}>
                {f.manualPairBtn}
              </Button>
            </form>
          </div>
        </CollapsibleContent>
      </CollapsibleRoot>
    </Card>
  );
}

function IrohModuleSection({ c }: { c: Controller }) {
  const { status: s, f, m } = c;
  const [confirmRemove, setConfirmRemove] = useState(false);
  const installed = s.iroh_module_installed;
  const blocked = c.blocked || Boolean(s.iroh_module_downloading);
  const progress = s.iroh_module_download_progress ?? null;

  return (
    <Card aria-label={f.irohAddressLabel}>
      <CardHeader className="flex-row flex-wrap items-center justify-between gap-2 py-3.5">
        <CardTitle className="flex flex-wrap items-center gap-2 text-sm">
          <span>Iroh</span>
          <Badge variant={s.iroh_online ? "success" : "secondary"}>
            {s.iroh_online
              ? f.irohOnlineBadge
              : installed
                ? f.irohOfflineBadge
                : f.irohNotInstalledBadge}
          </Badge>
          {s.iroh_module_version && (
            <code className="rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] font-normal text-muted-foreground">
              v{s.iroh_module_version}
            </code>
          )}
        </CardTitle>
        <CardAction>
          {!installed ? (
            <Button
              size="sm"
              disabled={blocked}
              onClick={() =>
                void c.run(api.installIrohModule, (res) =>
                  toast.success(res.installed ? res.message : f.irohDownloadStartedToast)
                )
              }
            >
              <Download className="size-3.5" aria-hidden="true" />
              {f.irohDownloadBtn}
            </Button>
          ) : (
            <>
              {s.iroh_module_update_available && (
                <Button
                  size="sm"
                  disabled={blocked}
                  onClick={() =>
                    void c.run(api.updateFederationIrohModule, () =>
                      toast.success(f.irohUpdateStartedToast)
                    )
                  }
                >
                  {f.irohUpdateBtn} {s.iroh_module_latest_version}
                </Button>
              )}
              <Button
                variant="outline"
                size="sm"
                disabled={blocked}
                onClick={() => setConfirmRemove(true)}
              >
                {f.irohUninstallBtn}
              </Button>
            </>
          )}
        </CardAction>
      </CardHeader>

      {(s.iroh_module_downloading ||
        !installed ||
        s.iroh_url ||
        s.iroh_home_relay ||
        s.iroh_error ||
        s.iroh_module_download_error) && (
        <CardContent className="flex flex-col gap-2.5 border-t border-border/70 pt-3.5">
          {s.iroh_module_downloading && (
            <div className="h-1.5 w-full overflow-hidden rounded-full bg-secondary">
              <div
                className={cn(
                  "h-full rounded-full bg-primary transition-all",
                  progress == null && "w-1/3 animate-pulse"
                )}
                style={progress != null ? { width: `${Math.min(100, Math.max(0, progress))}%` } : undefined}
              />
            </div>
          )}
          {!installed && (
            <p className="text-xs text-muted-foreground">{f.irohNotInstalledHint}</p>
          )}
          {s.iroh_url && (
            <div className="flex flex-wrap items-center gap-2">
              <code className="min-w-0 flex-1 truncate rounded bg-secondary/70 px-2.5 py-1.5 font-mono text-[11px] text-foreground">
                {s.iroh_url}
              </code>
              <Button variant="outline" size="sm" onClick={() => void c.copy(s.iroh_url!)}>
                <Copy className="size-3.5" aria-hidden="true" />
                {f.copyIrohUrlBtn}
              </Button>
            </div>
          )}
          {s.iroh_home_relay && (
            <p className="text-xs text-muted-foreground">
              {f.irohHomeRelayLabel} · <code className="font-mono">{s.iroh_home_relay}</code>
            </p>
          )}
          {s.iroh_error && (
            <div className="rounded-md bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive">
              {s.iroh_error}
            </div>
          )}
          {s.iroh_module_download_error && (
            <div className="rounded-md bg-destructive/10 px-2.5 py-1.5 text-xs text-destructive">
              {s.iroh_module_download_error}
            </div>
          )}
        </CardContent>
      )}

      <AlertDialog
        open={confirmRemove}
        onOpenChange={(open) => {
          if (!open && !c.busy) setConfirmRemove(false);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{f.irohUninstallBtn}</AlertDialogTitle>
            <AlertDialogDescription>{m.uninstall}</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={c.busy}>{f.cancelBtn}</AlertDialogCancel>
            <AlertDialogAction
              disabled={c.busy}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
              onClick={async (e) => {
                e.preventDefault();
                await c.run(api.uninstallIrohModule, () => {
                  setConfirmRemove(false);
                  toast.success(f.irohUninstalledToast);
                });
              }}
            >
              {f.irohUninstallBtn}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  );
}

function CloudSetupSection({
  props,
  onBusyChange,
}: {
  props: ReadyProps;
  onBusyChange: (busy: boolean) => void;
}) {
  const { scopeId } = useDesktop();
  const { status, peers, online, onSavePeer } = props;
  const { config } = status;
  const { t, resolvedLocale } = usePreferences();
  const zh = resolvedLocale.toLowerCase().startsWith("zh");
  const m = cloudMessages[resolvedLocale];
  const f = t.federation;
  const id = useId();
  const [state, publish] = useViewState<ProvisionState>(
    "federation",
    ["cloud.provision", config.node_id],
    { phase: "idle", requestId: 0, scopeId }
  );
  const [receiptId, setReceiptId] = useViewState<string | null>(
    "federation",
    ["cloud.receipt", config.node_id],
    null
  );
  const [kit, setKit] = useState<CloudKit>(state.phase === "idle" ? "generic" : state.target.provider);
  const [name, setName] = useState(state.phase === "idle" ? "" : state.target.displayName);
  const [draft, setDraft] = useState<string | null>(null);
  const [delivery, setDelivery] = useState<{ token: string; baseUrl: string | null } | null>(null);
  const [confirm, setConfirm] = useState<
    | { kind: "issue"; url: string | null; registration: ReturnType<typeof registrationIntent> }
    | { kind: "save"; previous: string }
    | { kind: "revoke"; id: string; label: string; preview: string }
    | null
  >(null);
  const [notice, setNotice] = useState<"saved" | "revoked" | "refreshFailed" | "changed" | null>(null);
  const [pending, setPending] = useState(false);
  const [tokenQuery, setTokenQuery] = useState("");
  const locked = useRef(false);
  const latest = useRef<ReadyProps | null>(null);
  const key = { scopeId, requestId: state.requestId };
  const busy = pending || state.phase === "issuing" || state.phase === "registering";
  const editable = state.phase === "idle" || state.phase === "issueFailed";
  const target = editable ? cloudTarget(kit, name) : state.target;
  const { nodeId, provider } = target;
  const address = addressPlan(status, target, draft);
  const command = bridgeCommand(provider, nodeId);
  const tool = provider === "gptbots-tool";
  const registration = registrationFor(target, peers);
  const intent = registrationIntent(registration);
  const obstacle =
    registration.kind === "conflict"
      ? fmt(m.conflict, { id: nodeId })
      : registration.kind === "unavailable" || (registration.kind === "save" && !onSavePeer)
        ? m.unavailable
        : null;
  const blocked = !online || busy;
  const canIssue = editable && !blocked && !obstacle && address.ready;
  const providers: Record<CloudKit, string> = {
    generic: f.genericCloudKit,
    "gptbots-tool": f.gptBotsTool,
    "gptbots-bridge": f.gptBotsBridge,
    "grok-bridge": f.grokBridge,
  };

  useLayoutEffect(() => {
    latest.current = props;
    return () => {
      latest.current = null;
    };
  }, [props]);

  useLayoutEffect(() => {
    if (!busy) return;
    onBusyChange(true);
    return () => onBusyChange(false);
  }, [busy, onBusyChange]);

  useLayoutEffect(() => {
    if (draft !== null && draft === (config.external_url ?? "")) setDraft(null);
  }, [draft, config.external_url]);

  async function refresh() {
    try {
      await latest.current?.onRefresh();
    } catch {
      setNotice("refreshFailed");
    }
  }

  function finish() {
    setDelivery(null);
    setReceiptId(null);
    publish(reduceProvision(state, { ...key, type: "reset" }));
  }

  async function perform(
    action: NonNullable<typeof confirm> | { kind: "retry" }
  ) {
    if (locked.current || busy) return;
    if (!latest.current?.online) throw new Error(m.offline);
    locked.current = true;
    setPending(true);
    setNotice(null);
    try {
      if (action.kind === "save") {
        if (!address.patch || (config.external_url ?? "") !== action.previous) {
          throw new Error(m.changed);
        }
        try {
          const result = await api.updateFederationConfig(address.patch);
          if ((result.external_url ?? null) !== address.patch.external_url) throw new Error();
        } catch {
          throw new Error(m.saveFailed);
        }
        setDraft(address.patch.external_url ?? "");
        setNotice("saved");
      } else if (action.kind === "revoke") {
        if (!config.inbound_tokens.some((item) => item.id === action.id)) throw new Error(m.changed);
        try {
          const result = await api.deleteFederationToken(action.id);
          if (!result.deleted || result.id !== action.id) throw new Error();
        } catch {
          throw new Error(m.revokeFailed);
        }
        if (receiptId === action.id) finish();
        setNotice("revoked");
      } else {
        if (obstacle) throw new Error(obstacle);
        if (
          action.kind === "issue" &&
          (!canIssue || !address.saved.ok || address.saved.baseUrl !== action.url || intent !== action.registration)
        ) {
          throw new Error(m.changed);
        }
        const event =
          action.kind === "retry"
            ? { ...key, type: "retryRegistration" as const }
            : { ...key, type: "start" as const, ...target, savedUrl: address.savedUrl, draftUrl: address.draftUrl };
        await runProvision(state, event, {
          publish,
          issue: api.createFederationToken,
          deliver: (tokenId, token) => {
            setReceiptId(tokenId);
            if (latest.current && action.kind === "issue") {
              setDelivery({ token, baseUrl: action.url });
            }
          },
          register: async (original) => {
            const live = latest.current;
            if (!live?.online) throw new Error(m.offline);
            const plan = registrationFor(original, live.peers);
            if (plan.kind === "existing") return;
            if (plan.kind !== "save" || !live.onSavePeer) throw new Error(m.unavailable);
            if (action.kind === "issue" && plan.mode !== action.registration) {
              throw new Error(m.changed);
            }
            await live.onSavePeer(plan.profile);
          },
        });
      }
      setConfirm(null);
      await refresh();
    } finally {
      locked.current = false;
      setPending(false);
    }
  }

  const cloudTokens = useMemo(
    () =>
      config.inbound_tokens.filter(
        (item) => item.scopes?.length && !item.scopes.includes("federation")
      ),
    [config.inbound_tokens]
  );

  const visibleTokens = useMemo(() => {
    const q = tokenQuery.trim().toLowerCase();
    if (!q) return cloudTokens;
    return cloudTokens.filter((item) =>
      [item.label, item.id, item.remote_node_id, item.token_preview, ...item.scopes]
        .filter(Boolean)
        .join(" ")
        .toLowerCase()
        .includes(q)
    );
  }, [cloudTokens, tokenQuery]);

  const base = address.ready && address.saved.ok ? address.saved.baseUrl : null;
  const guide =
    command ??
    (address.ready && address.saved.ok ? address.saved.schema : null) ??
    (base && !tool ? fmt(f.cloudGuidePromptTemplate, { url: base }) : null);
  const invalid = !address.address.ok && address.address.reason === "invalid";
  const knownPeers = peers?.filter(isCloudPeer) ?? [];
  const guideLabel = command ? f.copyBridge : tool ? f.copyOpenApi : f.copyCloudGuideBtn;
  const saveLabel = address.patch?.external_url === null ? m.clear : f.cloudUrlSaveBtn;
  const deliveryAddress = delivery
    ? validateProviderUrl(provider, delivery.baseUrl, nodeId)
    : null;
  const deliverySchema = deliveryAddress?.ok ? deliveryAddress.schema : null;
  const deliverySkill =
    provider === "generic" && delivery?.baseUrl
      ? `${delivery.baseUrl}/api/v1/federation/skill`
      : null;

  return (
    <div className="flex flex-col gap-5">
      <Card>
        <CardHeader className="flex-row items-center justify-between gap-2 border-b border-border/70 py-3.5">
          <CardTitle className="flex items-center gap-2 text-sm">
            <Cloud className="size-4 text-primary" aria-hidden="true" />
            <span>{m.setup}</span>
          </CardTitle>
          <CardAction>
            <Button
              variant="ghost"
              size="sm"
              disabled={blocked}
              onClick={() => {
                setNotice(null);
                void refresh();
              }}
            >
              <RefreshCw className="size-3.5" aria-hidden="true" />
              {f.refreshBtn}
            </Button>
          </CardAction>
        </CardHeader>

        <CardContent className="flex flex-col gap-4 pt-4">
          {!online && (
            <Badge variant="warning" role="status">
              {m.offline}
            </Badge>
          )}
          {notice && (
            <Badge
              variant={notice === "saved" || notice === "revoked" ? "success" : "warning"}
              role="status"
            >
              {m[notice]}
            </Badge>
          )}

          {!editable && state.phase !== "issuing" ? (
            <div className="flex flex-col gap-3">
              <div className="flex flex-wrap items-center gap-2">
                <strong className="text-sm text-foreground">{providers[provider]}</strong>
                <code className="rounded bg-secondary px-1.5 py-0.5 font-mono text-xs text-foreground">
                  {target.displayName}
                </code>
                <Badge
                  variant={
                    state.phase === "registrationFailed"
                      ? "warning"
                      : state.phase === "complete"
                        ? "success"
                        : "secondary"
                  }
                >
                  {fmt(
                    state.phase === "registering"
                      ? m.registering
                      : state.phase === "registrationFailed"
                        ? m.partial
                        : m.complete,
                    { id: nodeId }
                  )}
                </Badge>
              </div>
              {state.phase === "registrationFailed" && obstacle && (
                <Badge variant="destructive">{obstacle}</Badge>
              )}
              {state.phase === "registrationFailed" && intent === "normalize" && (
                <p className="text-xs text-muted-foreground">{m.normalize}</p>
              )}
              {!delivery && <p className="text-xs text-muted-foreground">{m.hidden}</p>}
              <div className="flex flex-wrap items-center gap-2">
                {state.phase === "registrationFailed" && (
                  <Button
                    size="sm"
                    disabled={blocked || Boolean(obstacle)}
                    onClick={() => void perform({ kind: "retry" }).catch(() => setNotice("changed"))}
                  >
                    {m.retry}
                  </Button>
                )}
                <Button variant="outline" size="sm" disabled={busy} onClick={finish}>
                  {state.phase === "registrationFailed"
                    ? m.abandon
                    : delivery
                      ? m.finish
                      : m.done}
                </Button>
              </div>
            </div>
          ) : (
            <div className="flex flex-col gap-4">
              <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
                <div className="flex flex-col gap-1.5">
                  <label htmlFor={`${id}-provider`} className="text-xs font-medium text-foreground">
                    {m.provider}
                  </label>
                  <Select
                    value={provider}
                    disabled={busy}
                    onValueChange={(value) => {
                      setKit(value as CloudKit);
                      setName("");
                    }}
                  >
                    <SelectTrigger id={`${id}-provider`} className="w-full">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {Object.entries(providers).map(([value, label]) => (
                        <SelectItem key={value} value={value}>
                          {label}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </div>

                <div className="flex flex-col gap-1.5">
                  <label htmlFor={`${id}-name`} className="text-xs font-medium text-foreground">
                    {m.name}
                  </label>
                  <Input
                    id={`${id}-name`}
                    value={name}
                    disabled={busy}
                    placeholder={cloudDefaults[provider]}
                    autoComplete="off"
                    onChange={(e) => setName(e.target.value)}
                  />
                  <span className={cn("text-[11px]", obstacle ? "text-destructive" : "text-muted-foreground")}>
                    {obstacle || fmt(f.tokenRemoteNodeBadgePrefix, { id: nodeId })}
                  </span>
                </div>
              </div>

              {knownPeers.length > 0 && (
                <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                  <span>{f.cloudQuickFillPeerHint}</span>
                  {knownPeers.map((peer) => {
                    const value =
                      peer.endpoint.kind === "cloud_pull"
                        ? peer.endpoint.node_id?.trim() || peer.id
                        : peer.id;
                    return (
                      <Button
                        key={peer.id}
                        variant="secondary"
                        size="sm"
                        disabled={busy}
                        onClick={() => setName(value)}
                      >
                        {value}
                      </Button>
                    );
                  })}
                </div>
              )}

              <p className="text-xs text-muted-foreground">
                {command ? f.bridgeIntro : tool ? f.gptBotsToolDesc : f.cloudKitCardDesc}
              </p>

              {command ? (
                <div className="flex flex-col gap-1.5 rounded-lg bg-secondary/50 px-3.5 py-3 text-xs">
                  <code className="break-all font-mono text-foreground">{command}</code>
                  <p className="text-muted-foreground">
                    {provider === "grok-bridge" ? f.grokHint : f.gptBotsHint}
                  </p>
                </div>
              ) : (
                <div className="flex flex-wrap items-end gap-2">
                  <div className="flex min-w-60 flex-1 flex-col gap-1.5">
                    <label htmlFor={`${id}-address`} className="text-xs font-medium text-foreground">
                      {m.address}
                    </label>
                    <Input
                      id={`${id}-address`}
                      value={address.input}
                      onChange={(e) => {
                        setDraft(e.target.value);
                        setNotice(null);
                      }}
                      disabled={busy}
                      inputMode="url"
                      autoComplete="off"
                      spellCheck={false}
                      className="font-mono text-xs"
                      placeholder={f.cloudUrlPlaceholder}
                    />
                    <span className={cn("text-[11px]", invalid ? "text-destructive" : "text-muted-foreground")}>
                      {tool ? f.gptBotsHttps : m.genericHint}
                    </span>
                  </div>
                  <Button
                    variant="outline"
                    size="sm"
                    disabled={blocked || !address.patch}
                    onClick={() => setConfirm({ kind: "save", previous: config.external_url ?? "" })}
                  >
                    {saveLabel}
                  </Button>
                </div>
              )}

              {!command && !config.external_url && base && (
                <p className="text-xs text-muted-foreground">{fmt(m.local, { url: base })}</p>
              )}
              {!address.ready && !invalid && (
                <p className="text-xs text-muted-foreground">{m.unsaved}</p>
              )}
              {state.phase === "issueFailed" && (
                <Badge variant="destructive" role="alert">
                  {m.issueFailed}
                </Badge>
              )}

              <div className="flex flex-wrap items-center gap-2 pt-1">
                <Button
                  size="sm"
                  disabled={!canIssue}
                  onClick={() =>
                    setConfirm({ kind: "issue", url: base, registration: intent })
                  }
                >
                  <KeyRound className="size-3.5" aria-hidden="true" />
                  {state.phase === "issuing" ? f.cloudGeneratingKitBtn : f.cloudGenerateKitBtn}
                </Button>
                {guide && <CopyTextButton label={guideLabel} text={() => guide} />}
              </div>
            </div>
          )}
        </CardContent>
      </Card>

      {/* Cloud Credentials List */}
      <Card>
        <CardHeader className="border-b border-border/70 py-3.5">
          <CardTitle className="flex items-center gap-2 text-sm">
            <KeyRound className="size-4 text-primary" aria-hidden="true" />
            <span>{f.cloudTokensTitle}</span>
            <Badge variant="secondary" className="tabular-nums">
              {cloudTokens.length}
            </Badge>
          </CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3 pt-4">
          {cloudTokens.length > 0 && (
            <SearchInput
              value={tokenQuery}
              onChange={setTokenQuery}
              placeholder={zh ? "搜索云端凭证名称、节点 ID 或权限…" : "Search cloud token label, node ID, or scope…"}
              clearLabel={zh ? "清空搜索" : "Clear search"}
            />
          )}
          {cloudTokens.length === 0 ? (
            <p className="py-6 text-center text-xs text-muted-foreground">{f.cloudNoTokensHint}</p>
          ) : visibleTokens.length === 0 ? (
            <p className="py-6 text-center text-xs text-muted-foreground">
              {zh ? "没有匹配的凭证" : "No matching credentials"}
            </p>
          ) : (
            <ul className="divide-y divide-border overflow-hidden rounded-lg border border-border/80 bg-background/40">
              {visibleTokens.map((item) => (
                <li
                  key={item.id}
                  className="flex flex-wrap items-center justify-between gap-3 px-4 py-3"
                >
                  <div className="flex min-w-0 flex-col gap-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-sm font-medium text-foreground">
                        {item.label || item.id}
                      </span>
                      <code className="rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground">
                        {item.token_preview}
                      </code>
                      {item.remote_node_id && (
                        <Badge variant="outline">
                          {fmt(f.tokenRemoteNodeBadgePrefix, { id: item.remote_node_id })}
                        </Badge>
                      )}
                    </div>
                    <span className="text-[11px] text-muted-foreground">
                      {formatDateTime(item.created_at, resolvedLocale)} · {item.scopes.join(", ")}
                    </span>
                  </div>
                  <Button
                    variant="ghost"
                    size="sm"
                    className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                    disabled={blocked}
                    onClick={() =>
                      setConfirm({
                        kind: "revoke",
                        id: item.id,
                        label: item.label || item.id,
                        preview: item.token_preview,
                      })
                    }
                  >
                    <Trash2 className="size-3.5" aria-hidden="true" />
                    {f.revokeTokenBtn}
                  </Button>
                </li>
              ))}
            </ul>
          )}
        </CardContent>
      </Card>

      {/* One-time Cloud Access Kit Dialog */}
      <DialogRoot
        open={delivery !== null}
        onOpenChange={(open) => {
          if (!open) setDelivery(null);
        }}
      >
        <DialogContent className="sm:max-w-lg">
          <DialogHeader>
            <DialogTitle>{providers[provider]}</DialogTitle>
            <DialogDescription>
              {command ? f.bridgeTokenHint : f.cloudKitCreatedHint}
            </DialogDescription>
          </DialogHeader>
          {delivery && (
            <div className="flex flex-col gap-3 text-xs">
              {delivery.baseUrl && (
                <code className="break-all rounded bg-secondary px-2.5 py-1.5 font-mono text-foreground">
                  {delivery.baseUrl}
                </code>
              )}
              {command && (
                <code className="break-all rounded bg-secondary px-2.5 py-1.5 font-mono text-foreground">
                  {command}
                </code>
              )}
              {deliverySkill && (
                <code className="break-all rounded bg-secondary px-2.5 py-1.5 font-mono text-foreground">
                  {m.skill} · {deliverySkill}
                </code>
              )}
              <div className="flex flex-col gap-1">
                <span className="font-medium text-foreground">{m.token}</span>
                <code className="break-all rounded-lg border border-primary/30 bg-primary/8 px-3 py-2 font-mono text-foreground">
                  {delivery.token}
                </code>
              </div>
              <div className="flex flex-wrap gap-2">
                <CopyTextButton label={f.copyTokenBtn} text={() => delivery.token} />
                {deliverySkill && (
                  <CopyTextButton
                    label={f.cloudCopyFullKitBtn}
                    text={() =>
                      [
                        `Base URL: ${delivery.baseUrl}`,
                        `Node ID: ${nodeId}`,
                        `Bearer Token: ${delivery.token}`,
                        `Skill URL: ${deliverySkill}`,
                      ].join("\n")
                    }
                  />
                )}
                {deliverySkill && delivery.baseUrl && (
                  <CopyTextButton
                    label={f.copyCloudGuideBtn}
                    text={() => fmt(f.cloudGuidePromptTemplate, { url: delivery.baseUrl! })}
                  />
                )}
                {deliverySchema && (
                  <CopyTextButton label={f.copyOpenApi} text={() => deliverySchema} />
                )}
                {command && <CopyTextButton label={f.copyBridge} text={() => command} />}
              </div>
            </div>
          )}
          <DialogFooter>
            <Button variant="outline" onClick={() => setDelivery(null)}>
              {m.hide}
            </Button>
          </DialogFooter>
        </DialogContent>
      </DialogRoot>

      {/* Confirmations */}
      <AlertDialog
        open={confirm !== null}
        onOpenChange={(open) => {
          if (!open && !pending) setConfirm(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>
              {confirm?.kind === "issue"
                ? m.issueTitle
                : confirm?.kind === "save"
                  ? saveLabel
                  : f.confirmRevokeTokenTitle}
            </AlertDialogTitle>
            <AlertDialogDescription asChild>
              <div className="flex flex-col gap-2 text-sm text-muted-foreground">
                {confirm?.kind === "revoke" &&
                  fmt(f.confirmRevokeTokenDesc, confirm)}
                {confirm?.kind === "save" &&
                  (address.address.ok && address.address.host
                    ? fmt(m.saveImpact, { url: address.address.baseUrl, host: address.address.host })
                    : fmt(m.clearImpact, { url: confirm.previous }))}
                {confirm?.kind === "issue" && (
                  <>
                    <strong className="text-foreground">{providers[provider]}</strong>
                    <span>{fmt(m.issueImpact, { id: nodeId })}</span>
                    {confirm.url && (
                      <code className="rounded bg-secondary px-2 py-1 font-mono text-xs text-foreground">
                        {confirm.url}
                      </code>
                    )}
                    {confirm.registration === "existing" && <span>{m.existing}</span>}
                    {confirm.registration === "normalize" && <span>{m.normalize}</span>}
                    <code className="text-[11px]">
                      {cloudTokenRequest(target).scopes?.join(" · ")}
                    </code>
                  </>
                )}
              </div>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={pending}>{f.cancelBtn}</AlertDialogCancel>
            <AlertDialogAction
              disabled={pending}
              className={cn(
                confirm &&
                  (confirm.kind === "revoke" ||
                    (confirm.kind === "save" && !address.input.trim())) &&
                  "bg-destructive text-destructive-foreground hover:bg-destructive/90"
              )}
              onClick={(e) => {
                e.preventDefault();
                if (confirm) void perform(confirm);
              }}
            >
              {confirm?.kind === "issue"
                ? f.cloudGenerateKitBtn
                : confirm?.kind === "save"
                  ? saveLabel
                  : f.revokeTokenBtn}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}

function NetworkSection({ c }: { c: Controller }) {
  const { f, m, status } = c;
  const original = networkFields(status.config);
  const values = { ...original, ...c.changes };
  const id = useId();
  const [confirmSave, setConfirmSave] = useState(false);
  const [guideOpen, setGuideOpen] = useState(() => !status.hubs.length);
  const [guideMode, setGuideMode] = useState<"iroh" | "lan" | "tunnel">("iroh");
  const invalid = !values.display_name.trim();

  useLayoutEffect(() => {
    if (!c.dirty) setConfirmSave(false);
  }, [c.dirty]);

  const toggles = [
    ["enabled", f.enabledLabel, f.enabledDesc],
    ["discoverable", f.discoverableLabel, f.discoverableDesc],
    ["allow_lan_pairing", f.allowLanPairingLabel, f.allowLanPairingDesc],
    ["allow_any_tunnel_host", f.allowAnyTunnelHostLabel, f.allowAnyTunnelHostDesc],
    ["allow_remote_verify_cmd", f.allowRemoteVerifyLabel, f.allowRemoteVerifyDesc],
    ["iroh_enabled", f.irohEnabledLabel, f.irohEnabledDesc],
  ] as const;

  const labels: Record<keyof NetworkDraft, string> = {
    display_name: f.displayNameLabel,
    allowed_hosts: f.allowedHostsLabel,
    external_url: f.externalUrlLabel,
    listen_mode: f.listenModeLabel,
    enabled: f.enabledLabel,
    discoverable: f.discoverableLabel,
    allow_lan_pairing: f.allowLanPairingLabel,
    allow_any_tunnel_host: f.allowAnyTunnelHostLabel,
    allow_remote_verify_cmd: f.allowRemoteVerifyLabel,
    iroh_enabled: f.irohEnabledLabel,
    iroh_relay_mode: f.irohRelayModeLabel,
    iroh_custom_relay_url: f.irohCustomRelayUrlLabel,
  };

  function edit<K extends keyof NetworkDraft>(key: K, value: NetworkDraft[K]) {
    c.setChanges((prev) => {
      const next = { ...prev, [key]: value };
      if (original[key] === value) delete next[key];
      return next;
    });
  }

  const guideSteps =
    guideMode === "iroh"
      ? f.guideModeIrohSteps
      : guideMode === "lan"
        ? f.guideModeLanSteps
        : f.guideModeTunnelSteps;

  return (
    <>
      <Card>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            if (!c.blocked && c.dirty) setConfirmSave(true);
          }}
        >
          <CardHeader className="flex-row flex-wrap items-center justify-between gap-2 border-b border-border/70 py-3.5">
            <div>
              <CardTitle className="text-sm">{f.localCardTitle}</CardTitle>
              <CardDescription className="mt-1">{f.localCardDesc}</CardDescription>
            </div>
            <CardAction>
              {c.dirty && (
                <Button variant="outline" size="sm" disabled={c.busy} onClick={() => c.setChanges({})}>
                  {m.discard}
                </Button>
              )}
              <Button type="submit" size="sm" disabled={c.blocked || invalid || !c.dirty}>
                {f.saveConfigBtn}
              </Button>
            </CardAction>
          </CardHeader>

          <CardContent className="flex flex-col gap-4 pt-4">
            <div className="flex flex-wrap items-center gap-2 text-xs">
              <code className="rounded bg-secondary px-2 py-1 font-mono text-muted-foreground">
                {f.nodeIdLabel}: {status.config.node_id}
              </code>
              <code className="rounded bg-secondary px-2 py-1 font-mono text-muted-foreground">
                {f.bindAddrLabel}: {status.bind_addr}
              </code>
              {status.lan_urls.map((url) => (
                <Button key={url} variant="outline" size="sm" onClick={() => void c.copy(url)}>
                  <Copy className="size-3" aria-hidden="true" />
                  {url}
                </Button>
              ))}
            </div>

            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <div className="flex flex-col gap-1.5">
                <label htmlFor={`${id}-name`} className="text-xs font-medium text-foreground">
                  {f.displayNameLabel}
                </label>
                <Input
                  id={`${id}-name`}
                  value={values.display_name}
                  required
                  onChange={(e) => edit("display_name", e.target.value)}
                />
              </div>

              <div className="flex flex-col gap-1.5">
                <label htmlFor={`${id}-mode`} className="text-xs font-medium text-foreground">
                  {f.listenModeLabel}
                </label>
                <Select
                  value={values.listen_mode}
                  onValueChange={(value) => edit("listen_mode", value as FederationListenMode)}
                >
                  <SelectTrigger id={`${id}-mode`} className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="loopback_only">{f.listenLoopback}</SelectItem>
                    <SelectItem value="lan_all_interfaces">{f.listenLan}</SelectItem>
                  </SelectContent>
                </Select>
              </div>
            </div>

            {(original.listen_mode !== values.listen_mode ||
              (original.enabled &&
                original.listen_mode === "lan_all_interfaces" &&
                /^(127\.0\.0\.1|\[::1\]):/.test(status.bind_addr))) && (
              <Badge variant="warning">{f.restartRequiredHint}</Badge>
            )}

            <div className="divide-y divide-border/70 rounded-xl border border-border/80">
              {toggles.map(([key, title, desc]) => (
                <div key={key} className="flex items-center justify-between gap-4 px-4 py-3">
                  <label htmlFor={`${id}-${key}`} className="flex-1 cursor-pointer">
                    <div className="text-sm font-medium text-foreground">{title}</div>
                    <div className="mt-0.5 text-xs text-muted-foreground">{desc}</div>
                  </label>
                  <Switch
                    id={`${id}-${key}`}
                    checked={values[key]}
                    onCheckedChange={(checked) => edit(key, checked)}
                  />
                </div>
              ))}
            </div>

            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <div className="flex flex-col gap-1.5">
                <label htmlFor={`${id}-ext`} className="text-xs font-medium text-foreground">
                  {f.externalUrlLabel}
                </label>
                <Input
                  id={`${id}-ext`}
                  className="font-mono text-xs"
                  value={values.external_url}
                  placeholder={f.externalUrlPlaceholder}
                  onChange={(e) => edit("external_url", e.target.value)}
                />
              </div>

              <div className="flex flex-col gap-1.5">
                <label htmlFor={`${id}-hosts`} className="text-xs font-medium text-foreground">
                  {f.allowedHostsLabel}
                </label>
                <Input
                  id={`${id}-hosts`}
                  className="font-mono text-xs"
                  value={values.allowed_hosts}
                  placeholder={f.allowedHostsPlaceholder}
                  onChange={(e) => edit("allowed_hosts", e.target.value)}
                />
              </div>

              <div className="flex flex-col gap-1.5">
                <label htmlFor={`${id}-relay`} className="text-xs font-medium text-foreground">
                  {f.irohRelayModeLabel}
                </label>
                <Select
                  value={values.iroh_relay_mode}
                  onValueChange={(value) => edit("iroh_relay_mode", value as IrohRelayMode)}
                >
                  <SelectTrigger id={`${id}-relay`} className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="default">{f.irohRelayDefault}</SelectItem>
                    <SelectItem value="custom">{f.irohRelayCustom}</SelectItem>
                    <SelectItem value="disabled">{f.irohRelayDisabled}</SelectItem>
                  </SelectContent>
                </Select>
              </div>

              {values.iroh_relay_mode === "custom" && (
                <div className="flex flex-col gap-1.5">
                  <label htmlFor={`${id}-custom-relay`} className="text-xs font-medium text-foreground">
                    {f.irohCustomRelayUrlLabel}
                  </label>
                  <Input
                    id={`${id}-custom-relay`}
                    className="font-mono text-xs"
                    value={values.iroh_custom_relay_url}
                    placeholder={f.irohCustomRelayUrlPlaceholder}
                    onChange={(e) => edit("iroh_custom_relay_url", e.target.value)}
                  />
                </div>
              )}
            </div>
          </CardContent>
        </form>

        <DialogRoot
          open={c.dirty && (confirmSave || Boolean(c.leaving))}
          onOpenChange={(open) => {
            if (!open && !c.busy) {
              setConfirmSave(false);
              c.setLeaving(null);
            }
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>{m.dirty}</DialogTitle>
              <DialogDescription>
                {status.config.display_name} · {m.changedFields}
              </DialogDescription>
            </DialogHeader>
            <div className="flex flex-col gap-2 text-xs text-muted-foreground">
              {c.leaving && <p>{m.leave}</p>}
              {(Object.keys(c.changes) as (keyof NetworkDraft)[]).map((key) => (
                <div key={key} className="flex justify-between gap-2 border-b border-border/50 pb-1">
                  <span className="font-medium text-foreground">{labels[key]}</span>
                  <span className="font-mono">
                    {typeof values[key] === "boolean"
                      ? values[key]
                        ? m.on
                        : m.off
                      : values[key] || "—"}
                  </span>
                </div>
              ))}
              <p className="pt-1">{f.guideSecurityNote}</p>
            </div>
            <DialogFooter>
              <Button
                variant="outline"
                disabled={c.busy}
                onClick={() => {
                  setConfirmSave(false);
                  c.setLeaving(null);
                }}
              >
                {m.stay}
              </Button>
              {c.leaving && (
                <Button variant="destructive" disabled={c.busy} onClick={c.finishChanges}>
                  {m.discard}
                </Button>
              )}
              <Button
                disabled={c.blocked || invalid || c.busy}
                onClick={() => void c.saveNetwork()}
              >
                {c.leaving ? m.save : f.saveConfigBtn}
              </Button>
            </DialogFooter>
          </DialogContent>
        </DialogRoot>
      </Card>

      <Card>
        <CollapsibleRoot open={guideOpen} onOpenChange={setGuideOpen}>
          <CollapsibleTrigger asChild>
            <button
              type="button"
              className="flex w-full cursor-pointer items-center justify-between gap-2 px-5 py-3.5 text-left transition-colors hover:bg-secondary/40"
            >
              <span className="flex items-center gap-2 text-sm font-semibold text-foreground">
                <BookOpen className="size-4 text-primary" aria-hidden="true" />
                {f.guideTitle}
              </span>
              <ChevronDown
                className={cn("size-4 text-muted-foreground transition-transform", guideOpen && "rotate-180")}
                aria-hidden="true"
              />
            </button>
          </CollapsibleTrigger>
          <CollapsibleContent className="border-t border-border/70 px-5 py-4">
            <div className="flex flex-col gap-3 text-xs">
              <p className="text-muted-foreground">{f.guideSubtitle}</p>
              <Tabs
                value={guideMode}
                onValueChange={(value) => setGuideMode(value as "iroh" | "lan" | "tunnel")}
              >
                <TabsList>
                  <TabsTrigger value="iroh">{f.guideModeIrohTab}</TabsTrigger>
                  <TabsTrigger value="lan">{f.guideModeLanTab}</TabsTrigger>
                  <TabsTrigger value="tunnel">{f.guideModeTunnelTab}</TabsTrigger>
                </TabsList>
              </Tabs>
              <p className="text-muted-foreground">
                {guideMode === "iroh"
                  ? f.guideModeIrohSummary
                  : guideMode === "lan"
                    ? f.guideModeLanSummary
                    : f.guideModeTunnelSummary}
              </p>
              <ol className="list-decimal space-y-2 pl-5 text-foreground">
                {guideSteps.map((step) => (
                  <li key={step.title}>
                    <span className="font-medium">{step.title}</span>
                    <p className="text-muted-foreground">{step.detail}</p>
                  </li>
                ))}
              </ol>
              <p className="rounded-lg bg-secondary/50 px-3 py-2 text-muted-foreground">
                {f.guideSecurityNote}
              </p>
            </div>
          </CollapsibleContent>
        </CollapsibleRoot>
      </Card>
    </>
  );
}

function CredentialsSection({ c }: { c: Controller }) {
  const { f, m, status, locale } = c;
  const zh = locale.toLowerCase().startsWith("zh");
  const { config, hubs } = status;
  const [open, setOpen] = useState(false);
  const [label, setLabel] = useState("");
  const [remote, setRemote] = useState("");
  const [cloud, setCloud] = useState(false);
  const [workspace, setWorkspace] = useState(false);
  const [query, setQuery] = useState("");
  const [created, setCreated] = useState<CreateFederationTokenResponse | null>(null);
  const [revokeTarget, setRevokeTarget] = useState<FederationInboundTokenSummary | null>(null);
  const id = useId();
  const baseUrl =
    config.external_url ||
    (status.iroh_online && status.iroh_url) ||
    status.lan_urls[0] ||
    (/^(0\.0\.0\.0|\[::\]):/.test(status.bind_addr)
      ? "http://127.0.0.1:47200"
      : `http://${status.bind_addr}`);
  const scopes = [
    ...(cloud ? [...toolScopes, ...bridgeScopes] : ["federation"]),
    ...(workspace
      ? ["federation:workspace:seed", "federation:workspace:fetch", "federation:workspace:submit"]
      : []),
  ];

  const visibleTokens = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return config.inbound_tokens;
    return config.inbound_tokens.filter((item) =>
      [item.label, item.id, item.remote_node_id, item.token_preview, ...item.scopes]
        .filter(Boolean)
        .join(" ")
        .toLowerCase()
        .includes(q)
    );
  }, [config.inbound_tokens, query]);

  function issue() {
    if (created || !open) return;
    void c.run(
      () =>
        api.createFederationToken({
          label: label.trim() || "remote-node",
          remote_node_id: remote.trim() || undefined,
          preset: cloud && workspace ? undefined : cloud ? "cloud_peer" : "full",
          scopes,
        }),
      (result) => {
        setCreated(result);
        setOpen(false);
      }
    );
  }

  return (
    <Card aria-label={f.tokensTitle}>
      <CardHeader className="flex-row flex-wrap items-center justify-between gap-2 border-b border-border/70 py-3.5">
        <CardTitle className="flex items-center gap-2 text-sm">
          <KeyRound className="size-4 text-primary" aria-hidden="true" />
          <span>{f.tokensTitle}</span>
          <Badge variant="secondary" className="tabular-nums">
            {config.inbound_tokens.length}
          </Badge>
        </CardTitle>
        <CardAction>
          <Button
            size="sm"
            disabled={c.blocked || Boolean(created)}
            onClick={() => {
              setLabel("");
              setRemote("");
              setCloud(false);
              setWorkspace(false);
              setOpen(true);
            }}
          >
            <Plus className="size-3.5" aria-hidden="true" />
            {f.createTokenBtn}
          </Button>
        </CardAction>
      </CardHeader>

      <CardContent className="flex flex-col gap-3 pt-4">
        {created && (
          <div className="flex flex-col gap-2 rounded-lg border border-primary/30 bg-primary/8 px-4 py-3 text-xs">
            <strong className="text-foreground">
              {f.tokenCreatedTitle} · {created.summary.label}
            </strong>
            <p className="text-muted-foreground">{f.tokenCreatedHint}</p>
            <code className="break-all rounded bg-background/80 px-2.5 py-1.5 font-mono text-foreground">
              {created.token}
            </code>
            <div className="flex flex-wrap gap-2">
              <Button variant="outline" size="sm" onClick={() => void c.copy(created.token)}>
                {f.copyTokenBtn}
              </Button>
              <Button
                variant="outline"
                size="sm"
                onClick={() =>
                  void c.copy(
                    `flock federation add --name "${config.display_name || "Remote"}" --hub-url "${baseUrl}" --token "${created.token}"`
                  )
                }
              >
                {f.copyConnectSnippetBtn}
              </Button>
              <Button
                variant="outline"
                size="sm"
                onClick={() => void c.copy(fmt(f.cloudGuidePromptTemplate, { url: baseUrl }))}
              >
                {f.copyCloudGuideBtn}
              </Button>
              <Button variant="ghost" size="sm" onClick={() => setCreated(null)}>
                {m.hide}
              </Button>
            </div>
          </div>
        )}

        {config.inbound_tokens.length > 0 && (
          <SearchInput
            value={query}
            onChange={setQuery}
            placeholder={zh ? "搜索凭证名称、节点 ID 或作用域…" : "Search token label, node ID, or scope…"}
            clearLabel={zh ? "清空搜索" : "Clear search"}
          />
        )}

        {config.inbound_tokens.length === 0 ? (
          <p className="py-6 text-center text-xs text-muted-foreground">{f.noTokensHint}</p>
        ) : visibleTokens.length === 0 ? (
          <p className="py-6 text-center text-xs text-muted-foreground">
            {zh ? "没有匹配的凭证" : "No matching credentials"}
          </p>
        ) : (
          <ul className="divide-y divide-border overflow-hidden rounded-lg border border-border/80 bg-background/40">
            {visibleTokens.map((token) => (
              <li
                key={token.id}
                className="flex flex-wrap items-center justify-between gap-3 px-4 py-3"
              >
                <div className="flex min-w-0 flex-col gap-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-sm font-medium text-foreground">
                      {token.label || token.id}
                    </span>
                    <code className="rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground">
                      {token.token_preview}
                    </code>
                    {token.remote_node_id && (
                      <Badge variant="outline">
                        {fmt(f.tokenRemoteNodeBadgePrefix, { id: token.remote_node_id })}
                      </Badge>
                    )}
                  </div>
                  <span className="text-[11px] text-muted-foreground">
                    {formatDateTime(token.created_at, locale)} · {token.scopes.join(", ")}
                  </span>
                </div>
                <Button
                  variant="ghost"
                  size="sm"
                  className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                  disabled={c.blocked}
                  onClick={() => setRevokeTarget(token)}
                >
                  {f.revokeTokenBtn}
                </Button>
              </li>
            ))}
          </ul>
        )}
      </CardContent>

      {/* Create Inbound Credential Dialog */}
      <DialogRoot
        open={open}
        onOpenChange={(next) => {
          if (!next && !c.busy) setOpen(false);
        }}
      >
        <DialogContent className="sm:max-w-lg">
          <DialogHeader>
            <DialogTitle>{f.tokenModalTitle}</DialogTitle>
            <DialogDescription>{f.tokensTitle}</DialogDescription>
          </DialogHeader>
          <form
            id={id}
            onSubmit={(e) => {
              e.preventDefault();
              issue();
            }}
            className="flex flex-col gap-3.5"
          >
            <div className="flex flex-col gap-1.5">
              <label htmlFor={`${id}-label`} className="text-xs font-medium text-foreground">
                {f.tokenLabelLabel}
              </label>
              <Input
                id={`${id}-label`}
                disabled={c.busy}
                value={label}
                placeholder={f.tokenLabelPlaceholder}
                onChange={(e) => setLabel(e.target.value)}
              />
            </div>
            <div className="flex flex-col gap-1.5">
              <label htmlFor={`${id}-remote`} className="text-xs font-medium text-foreground">
                {f.tokenRemoteNodeLabel}
              </label>
              <Input
                id={`${id}-remote`}
                disabled={c.busy}
                className="font-mono"
                value={remote}
                placeholder={f.tokenRemoteNodePlaceholder}
                onChange={(e) => setRemote(e.target.value)}
              />
            </div>

            {hubs.some((h) => h.remote_node_id) && (
              <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                <span>{f.tokenQuickFillNodeHint}</span>
                {hubs.map(
                  (h) =>
                    h.remote_node_id && (
                      <Button
                        key={h.id}
                        variant="secondary"
                        size="sm"
                        onClick={() => {
                          setRemote(h.remote_node_id!);
                          if (!label.trim()) setLabel(h.display_name);
                        }}
                      >
                        {h.display_name}
                      </Button>
                    )
                )}
              </div>
            )}

            <div className="flex flex-col gap-1.5">
              <label htmlFor={`${id}-scope`} className="text-xs font-medium text-foreground">
                {f.tokenScopePresetLabel}
              </label>
              <Select
                value={cloud ? "cloud_peer" : "full"}
                onValueChange={(value) => setCloud(value === "cloud_peer")}
              >
                <SelectTrigger id={`${id}-scope`} className="w-full">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="full">{f.tokenScopePresetFull}</SelectItem>
                  <SelectItem value="cloud_peer">{f.tokenScopePresetCloudPeer}</SelectItem>
                </SelectContent>
              </Select>
              <span className="text-[11px] text-muted-foreground">
                {cloud ? f.tokenScopePresetCloudPeerDesc : f.tokenScopePresetFullDesc}
              </span>
            </div>

            <div className="flex items-center justify-between gap-3 rounded-lg border border-border/70 px-3.5 py-2.5">
              <label htmlFor={`${id}-workspace`} className="flex-1 cursor-pointer text-xs">
                <div className="font-medium text-foreground">{f.workspaceTokenGrantScopesLabel}</div>
                <div className="mt-0.5 text-muted-foreground">{f.workspaceTokenGrantScopesDesc}</div>
              </label>
              <Switch
                id={`${id}-workspace`}
                checked={workspace}
                onCheckedChange={setWorkspace}
              />
            </div>

            <code className="rounded bg-secondary/70 px-2.5 py-1.5 font-mono text-[11px] text-muted-foreground">
              {scopes.join(", ")}
            </code>
          </form>
          <DialogFooter>
            <Button variant="outline" disabled={c.busy} onClick={() => setOpen(false)}>
              {f.cancelBtn}
            </Button>
            <Button type="submit" form={id} disabled={!c.online || c.busy}>
              {f.createTokenBtn}
            </Button>
          </DialogFooter>
        </DialogContent>
      </DialogRoot>

      <AlertDialog
        open={revokeTarget !== null}
        onOpenChange={(open) => {
          if (!open && !c.busy) setRevokeTarget(null);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{f.confirmRevokeTokenTitle}</AlertDialogTitle>
            <AlertDialogDescription>
              {revokeTarget
                ? fmt(f.confirmRevokeTokenDesc, {
                    label: revokeTarget.label || revokeTarget.id,
                    preview: revokeTarget.token_preview,
                  })
                : ""}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={c.busy}>{f.cancelBtn}</AlertDialogCancel>
            <AlertDialogAction
              disabled={c.busy}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
              onClick={async (e) => {
                e.preventDefault();
                if (!revokeTarget) return;
                await c.run(
                  () => api.deleteFederationToken(revokeTarget.id),
                  () => {
                    if (created?.summary.id === revokeTarget.id) setCreated(null);
                    setRevokeTarget(null);
                  }
                );
              }}
            >
              {f.revokeTokenBtn}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  );
}

const POLICY_UNITS = {
  projection_max_bytes: 1024 * 1024,
  projection_max_total_bytes: 1024 * 1024,
  projection_sandbox_ttl_secs: 3600,
};

function ProjectionPolicyCard({
  config,
  online,
  onRefresh,
}: {
  config: FederationConfigView;
  online: boolean;
  onRefresh: () => Promise<void>;
}) {
  const { scopeId } = useDesktop();
  const { t: { federation: t }, resolvedLocale } = usePreferences();
  const m = storageMessages[resolvedLocale];
  const id = useId();
  const nodeId = config.node_id;
  const [changes, setChanges] = useViewState<ProjectionDraft["changes"]>(
    "federation",
    ["projection-policy", nodeId],
    {}
  );
  const [saving, setSaving] = useState(false);
  const [open, setOpen] = useState(false);
  const [confirmOpen, setConfirmOpen] = useState(false);
  const context = {
    scopeId,
    online,
    busy: saving,
    config: { status: "ready" as const, data: config, refreshing: false, error: null },
  };
  const baseline = selectPolicy(context)?.values;
  const policy = selectPolicy({ ...context, draft: { scopeId, nodeId, changes } });
  const patch = policy?.savePatch;

  if (!policy || !baseline) return null;

  function edit(key: keyof ProjectionDraft["changes"], value: number | boolean) {
    setChanges((prev) => {
      const next = { ...prev, [key]: value };
      if (value === baseline?.[key]) delete next[key];
      return next;
    });
  }

  async function save() {
    if (!patch) return;
    setSaving(true);
    try {
      const saved = await api.updateFederationConfig(patch);
      const keys = Object.keys(patch) as (keyof ProjectionDraft["changes"])[];
      if (saved?.node_id !== nodeId || keys.some((k) => saved[k] !== patch[k])) {
        throw new Error(m.unavailable);
      }
      await onRefresh();
      setChanges({});
      setConfirmOpen(false);
      toast.success(m.saved);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  }

  return (
    <Card>
      <CollapsibleRoot open={open} onOpenChange={setOpen}>
        <CollapsibleTrigger asChild>
          <button
            type="button"
            className="flex w-full cursor-pointer items-center justify-between gap-2 px-5 py-3.5 text-left transition-colors hover:bg-secondary/40"
          >
            <span className="flex items-center gap-2 text-sm font-semibold text-foreground">
              <HardDrive className="size-4 text-primary" aria-hidden="true" />
              {m.policy}
              <Badge variant={policy.values.workspace_projection_enabled ? "success" : "secondary"}>
                {policy.values.workspace_projection_enabled ? m.enabled : m.disabled}
              </Badge>
              {policy.dirty && <Badge variant="warning">{m.unsaved}</Badge>}
            </span>
            <ChevronDown
              className={cn("size-4 text-muted-foreground transition-transform", open && "rotate-180")}
              aria-hidden="true"
            />
          </button>
        </CollapsibleTrigger>
        <CollapsibleContent className="border-t border-border/70 px-5 py-4">
          <div className="flex flex-col gap-4">
            <div className="divide-y divide-border/70 rounded-xl border border-border/70">
              {(
                [
                  ["workspace_projection_enabled", t.workspaceProjectionLabel, t.workspaceProjectionDesc],
                  ["projection_auto_apply", t.workspaceAutoApplyLabel, t.workspaceAutoApplyDesc],
                ] as const
              ).map(([key, label, hint]) => (
                <div key={key} className="flex items-center justify-between gap-4 px-4 py-3">
                  <label htmlFor={`${id}-${key}`} className="flex-1 cursor-pointer">
                    <div className="text-sm font-medium text-foreground">{label}</div>
                    <div className="mt-0.5 text-xs text-muted-foreground">{hint}</div>
                  </label>
                  <Switch
                    id={`${id}-${key}`}
                    checked={policy.values[key]}
                    disabled={saving}
                    onCheckedChange={(value) => edit(key, value)}
                  />
                </div>
              ))}
            </div>
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
              {(
                [
                  ["projection_max_bytes", t.workspaceMaxMbLabel],
                  ["projection_max_total_bytes", t.workspaceTotalMaxMbLabel],
                  ["projection_sandbox_ttl_secs", t.workspaceTtlHoursLabel],
                ] as const
              ).map(([key, label]) => (
                <div key={key} className="flex flex-col gap-1.5">
                  <label htmlFor={`${id}-${key}`} className="text-xs font-medium text-foreground">
                    {label}
                  </label>
                  <Input
                    id={`${id}-${key}`}
                    type="number"
                    min={1}
                    step={1}
                    className="font-mono"
                    disabled={saving}
                    value={policy.values[key] === 0 ? "" : policy.values[key] / POLICY_UNITS[key]}
                    onChange={(e) => edit(key, Number(e.target.value) * POLICY_UNITS[key])}
                  />
                </div>
              ))}
            </div>
            <p className="text-xs text-amber-700 dark:text-amber-300">{t.workspaceProjectionWarning}</p>
            <div className="flex items-center gap-2">
              <Button size="sm" disabled={!patch || saving} onClick={() => setConfirmOpen(true)}>
                {m.save}
              </Button>
              <Button
                variant="outline"
                size="sm"
                disabled={saving || !Object.keys(changes).length}
                onClick={() => setChanges({})}
              >
                {m.discard}
              </Button>
            </div>
          </div>
        </CollapsibleContent>
      </CollapsibleRoot>

      <AlertDialog
        open={confirmOpen}
        onOpenChange={(next) => {
          if (!next && !saving) setConfirmOpen(false);
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{m.saveTitle}</AlertDialogTitle>
            <AlertDialogDescription>
              {fmt(m.saveImpact, { node: nodeId })}
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={saving}>{t.cancelBtn}</AlertDialogCancel>
            <AlertDialogAction
              disabled={saving}
              onClick={(e) => {
                e.preventDefault();
                void save();
              }}
            >
              {m.save}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Card>
  );
}

function FederationBoundaryShell({
  props,
  children,
}: {
  props: FederationViewProps;
  children: (ready: ReadyProps) => ReactNode;
}) {
  const { scopeId, online } = useDesktop();
  const { resolvedLocale, t: { federation: f } } = usePreferences();
  const m = pairMessages[resolvedLocale];
  const previous = useRef<{ scope: number; status: FederationStatusResponse } | null>(null);
  const [waiting, setWaiting] = useState(false);

  let valid: FederationStatusResponse | null = null;
  try {
    if (props.status) valid = checkStatus(props.status, m.invalid);
  } catch {
    // Keep last valid snapshot read-only.
  }

  useLayoutEffect(() => {
    if (valid) previous.current = { scope: scopeId, status: valid };
  }, [scopeId, valid]);

  const last = previous.current;
  const status =
    valid ??
    (last?.scope === scopeId &&
    (!props.status?.config?.node_id ||
      props.status.config.node_id === last.status.config.node_id)
      ? last.status
      : null);
  const connected = props.online && online;

  async function retry() {
    setWaiting(true);
    try {
      await props.onRefresh();
    } finally {
      setWaiting(false);
    }
  }

  return (
    <ScrollArea className="h-full min-h-0 flex-1 bg-background">
      <div className="mx-auto flex w-full max-w-4xl flex-col gap-5 px-5 py-6 sm:px-7">
        {!valid && (
          <div
            role="alert"
            className="flex items-center justify-between gap-3 rounded-xl border border-amber-500/30 bg-amber-500/10 px-4 py-3 text-xs text-amber-800 dark:text-amber-200"
          >
            <div className="flex items-center gap-2">
              <AlertTriangle className="size-4 shrink-0" aria-hidden="true" />
              <span>{waiting ? m.loading : props.status ? m.invalid : m.unavailable}</span>
            </div>
            <Button variant="outline" size="sm" disabled={!connected || waiting} onClick={() => void retry()}>
              {f.refreshBtn}
            </Button>
          </div>
        )}
        {status && (
          <div key={`${scopeId}/${status.config.node_id}`} className="flex flex-col gap-5">
            {!connected && (
              <Badge variant="warning" role="status">
                {m.offline}
              </Badge>
            )}
            {status.bind_error && (
              <div
                role="alert"
                className="rounded-xl border border-destructive/30 bg-destructive/10 px-4 py-3 text-xs text-destructive"
              >
                {status.bind_error}
              </div>
            )}
            {children({ ...props, online: connected && Boolean(valid), status })}
          </div>
        )}
      </div>
    </ScrollArea>
  );
}

function FederationContent(props: ReadyProps) {
  const c = useFederation(props, true);
  const { resolvedLocale } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  const { f, section, status: s } = c;
  const pending = c.queue.filter((row) => row.needsDecision).length;

  return (
    <>
      {/* Header strip: Tabs + compact gateway summary */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <Tabs
          value={section}
          onValueChange={(value) => {
            if (value === "computers" || value === "cloud" || value === "advanced") {
              c.switchSection(value);
            }
          }}
        >
          <TabsList className="fed-subtabs border-0 bg-secondary p-1" aria-label={f.tabComputers}>
            <TabsTrigger value="computers" disabled={c.busy && section !== "computers"}>
              <Laptop className="size-3.5" aria-hidden="true" />
              <span>{f.tabComputers}</span>
              {pending > 0 && (
                <Badge variant="warning" className="ml-0.5 px-1.5 py-0 text-[10px]">
                  {pending}
                </Badge>
              )}
            </TabsTrigger>
            <TabsTrigger value="cloud" disabled={c.busy && section !== "cloud"}>
              <Cloud className="size-3.5" aria-hidden="true" />
              <span>{f.tabCloudAi}</span>
            </TabsTrigger>
            <TabsTrigger value="advanced" disabled={c.busy && section !== "advanced"}>
              <Settings2 className="size-3.5" aria-hidden="true" />
              <span>{f.tabAdvanced}</span>
            </TabsTrigger>
          </TabsList>
        </Tabs>

        <div className="flex flex-wrap items-center gap-2">
          <span className="text-xs font-semibold text-foreground">{s.config.display_name}</span>
          <Badge variant={s.config.enabled ? "success" : "secondary"}>
            {s.config.enabled ? f.statusEnabledBadge : f.statusDisabledBadge}
          </Badge>
          <Badge variant={s.iroh_online ? "success" : "secondary"}>
            {s.iroh_online
              ? f.irohOnlineBadge
              : s.iroh_module_installed
                ? f.irohOfflineBadge
                : f.irohNotInstalledBadge}
          </Badge>
          <Button variant="ghost" size="sm" asChild>
            <a
              href={
                zh
                  ? "https://cc19990113.github.io/flock/docs/federation/iroh-and-relay/"
                  : "https://cc19990113.github.io/flock/docs/en/federation/iroh-and-relay/"
              }
              target="_blank"
              rel="noopener noreferrer"
              onClick={handleExternalLinkClick}
            >
              <ExternalLink className="size-3.5" aria-hidden="true" />
              <span>{zh ? "Iroh 文档" : "Iroh Docs"}</span>
            </a>
          </Button>
          <Button
            variant="outline"
            size="sm"
            disabled={c.blocked || c.refreshing}
            onClick={() => void c.refresh()}
          >
            <RefreshCw
              className={cn("size-3.5", c.refreshing && "animate-spin")}
              aria-hidden="true"
            />
            {f.refreshBtn}
          </Button>
        </div>
      </div>

      {section === "computers" && (
        <div className="flex flex-col gap-4">
          <PairQueueSection c={c} />
          <InvitesSection c={c} />
          <HubDirectorySection c={c} />
          <PairDiscoverySection c={c} />
          <IrohModuleSection c={c} />
        </div>
      )}

      {section === "cloud" && (
        <CloudSetupSection props={props} onBusyChange={c.setCloudBusy} />
      )}

      {section === "advanced" && (
        <div className="flex flex-col gap-4">
          <NetworkSection c={c} />
          <CredentialsSection c={c} />
          <ProjectionPolicyCard
            key={s.config.node_id}
            config={s.config}
            online={c.online}
            onRefresh={props.onRefresh}
          />
          <WorkspaceStorageCard online={c.online} />
        </div>
      )}
    </>
  );
}

/** Pure shadcn/ui federation management view preserving all pairing, invite, hub, Iroh, cloud and storage capabilities. */
export const FederationView: FC<FederationViewProps> = (props) => (
  <FederationBoundaryShell props={props}>
    {(ready) => <FederationContent {...ready} />}
  </FederationBoundaryShell>
);
