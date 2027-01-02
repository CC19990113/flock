import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  AlertCircle,
  Check,
  Copy,
  KeyRound,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Send,
  ShieldCheck,
  Trash2,
  Webhook,
  X,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogRoot,
  DialogTitle,
} from "@/components/ui/Dialog";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/Switch";
import {
  Tabs,
  TabsContent,
  TabsList,
  TabsTrigger,
} from "@/components/ui/tabs";
import { Textarea } from "@/components/ui/textarea";
import { cn } from "@/lib/utils";
import { api, formatDateTime, getHttpUrl } from "../api";
import { usePreferences } from "../PreferencesContext";
import type {
  InboundWebhookAction,
  InboundWebhookView,
  OutboundWebhookView,
  PeerStatusSummary,
  Room,
  WebhookDeliveryLog,
  WebhookEventKind,
} from "../types";

const ALL_EVENTS: WebhookEventKind[] = [
  "room.message.created",
  "goal.status.changed",
  "goal.attention_required",
  "peer.status.changed",
  "delivery.failed",
];

interface WebhooksViewProps {
  online: boolean;
  peers: PeerStatusSummary[];
  rooms: Room[];
}

type ActiveTab = "outbound" | "inbound";
type SigningSecretAction = "keep" | "replace" | "clear";

interface OutboundFormState {
  id?: string;
  name: string;
  url: string;
  enabled: boolean;
  events: WebhookEventKind[];
  signing_secret: string;
  signing_secret_action: SigningSecretAction;
  headersText: string;
  max_retries: number;
  initial_backoff_ms: number;
  timeout_ms: number;
}

interface InboundFormState {
  id?: string;
  name: string;
  enabled: boolean;
  action: InboundWebhookAction;
  signing_secret: string;
  signing_secret_action: SigningSecretAction;
  default_peer_id: string;
  default_room_id: string;
  default_cwd: string;
  default_model: string;
  allow_model_override: boolean;
}

const EMPTY_OUTBOUND: OutboundFormState = {
  name: "",
  url: "",
  enabled: true,
  events: ["room.message.created", "goal.attention_required", "delivery.failed"],
  signing_secret: "",
  signing_secret_action: "replace",
  headersText: "",
  max_retries: 3,
  initial_backoff_ms: 500,
  timeout_ms: 5000,
};

const EMPTY_INBOUND: InboundFormState = {
  name: "",
  enabled: true,
  action: "send_message",
  signing_secret: "",
  signing_secret_action: "replace",
  default_peer_id: "",
  default_room_id: "",
  default_cwd: "",
  default_model: "",
  allow_model_override: false,
};

export function parseHeadersText(raw: string): Record<string, string> {
  const headers: Record<string, string> = {};
  const normalizedNames = new Set<string>();
  const reservedNames = new Set([
    "host",
    "content-length",
    "content-type",
    "user-agent",
    "x-flock-signature-256",
    "x-flock-event",
    "x-flock-delivery",
  ]);
  const maxHeaders = 32;
  for (const line of raw.split(/\r?\n/)) {
    if (!line.trim()) continue;
    const eq = line.indexOf("=");
    if (eq < 0) throw new Error("custom header line must contain an equals sign");
    const key = line.slice(0, eq);
    const val = line.slice(eq + 1).trim();
    if (!key) throw new Error("custom header name cannot be empty");
    if (key.trim() !== key) {
      throw new Error("custom header name cannot have surrounding whitespace");
    }
    if (!/^[A-Za-z0-9!#$%&'*+\-.^_`|~]+$/.test(key)) {
      throw new Error(`invalid custom header name '${key}'`);
    }
    if (/[\r\n\0]/.test(val)) {
      throw new Error(`custom header '${key}' value contains forbidden control characters`);
    }
    const normalized = key.toLowerCase();
    if (normalizedNames.has(normalized)) {
      throw new Error(`duplicate custom header name '${key}'`);
    }
    if (reservedNames.has(normalized)) {
      throw new Error(`custom header '${key}' cannot override reserved header`);
    }
    normalizedNames.add(normalized);
    headers[key] = val;
    if (normalizedNames.size > maxHeaders) {
      throw new Error("too many custom headers (max 32)");
    }
  }
  return headers;
}

export function formatHeadersText(headers: Record<string, string>): string {
  return Object.entries(headers)
    .map(([k, v]) => `${k}=${v}`)
    .join("\n");
}

export function buildSigningSecretPatch(
  id: string | undefined,
  action: SigningSecretAction,
  rawValue: string
): { signing_secret?: string } {
  if (!id) {
    const value = rawValue.trim();
    return value ? { signing_secret: value } : {};
  }
  if (action === "keep") return {};
  if (action === "clear") return { signing_secret: "" };
  const value = rawValue.trim();
  if (!value) {
    throw new Error("signing material replacement cannot be empty");
  }
  return { signing_secret: value };
}

export async function copyTextToClipboard(
  value: string,
  clipboard: { writeText: (text: string) => Promise<void> } | null | undefined
): Promise<void> {
  if (!clipboard?.writeText) throw new Error("Clipboard API is unavailable");
  await clipboard.writeText(value);
}

interface WebhookSection<T> {
  items: T[];
  loading: boolean;
  error: string | null;
}

function emptySection<T>(): WebhookSection<T> {
  return { items: [], loading: false, error: null };
}

export const initialWebhookState = {
  deliveryFilter: "all",
  outbound: emptySection<OutboundWebhookView>(),
  inbound: emptySection<InboundWebhookView>(),
  deliveries: emptySection<WebhookDeliveryLog>(),
};

type WebhookState = typeof initialWebhookState;
type WebhookClient = Pick<
  typeof api,
  "listOutboundWebhooks" | "listInboundWebhooks" | "listAllWebhookDeliveries" | "listOutboundDeliveries"
> & { deleteOutboundWebhook(id: string): Promise<unknown> };

export function createWebhookLoader(
  update: (change: (state: WebhookState) => WebhookState) => void,
  client: WebhookClient,
  filter: { current: string },
) {
  let online = true;
  const versions = { outbound: 0, inbound: 0, deliveries: 0 };

  async function load<K extends keyof typeof versions>(
    key: K,
    query: () => Promise<WebhookState[K]["items"]>,
  ) {
    const version = ++versions[key];
    const selected = filter.current;
    const isCurrent = () =>
      versions[key] === version && (key !== "deliveries" || filter.current === selected);
    update((prev) => ({ ...prev, [key]: { ...prev[key], loading: true, error: null } }));
    try {
      const items = await query();
      if (!isCurrent()) return;
      update((prev) => ({ ...prev, [key]: { items, loading: false, error: null } }));
      if (
        key === "outbound" &&
        filter.current !== "all" &&
        !items.some((h) => h.id === filter.current)
      ) {
        selectFilter("all");
      }
    } catch (err) {
      if (!isCurrent()) return;
      const error = err instanceof Error ? err.message : String(err);
      update((prev) => ({ ...prev, [key]: { ...prev[key], loading: false, error } }));
    }
  }

  function selectFilter(next: string) {
    if (next === filter.current) return;
    filter.current = next;
    versions.deliveries++;
    update((prev) => ({
      ...prev,
      deliveryFilter: next,
      deliveries: emptySection<WebhookDeliveryLog>(),
    }));
  }

  function loadLists() {
    if (!online) return;
    return Promise.all([
      load("outbound", () => client.listOutboundWebhooks()),
      load("inbound", () => client.listInboundWebhooks()),
    ]);
  }

  function loadDeliveries(selected: string) {
    if (!online || selected !== filter.current) return;
    return load("deliveries", () =>
      selected === "all"
        ? client.listAllWebhookDeliveries(50)
        : client.listOutboundDeliveries(selected, 50)
    );
  }

  function loadAll() {
    return Promise.all([loadLists(), loadDeliveries(filter.current)]);
  }

  function setOnline(value: boolean) {
    online = value;
    if (!online) {
      versions.outbound++;
      versions.inbound++;
      versions.deliveries++;
    }
  }

  async function deleteOutbound(id: string) {
    await client.deleteOutboundWebhook(id);
    update((prev) => ({
      ...prev,
      outbound: {
        ...prev.outbound,
        items: prev.outbound.items.filter((item) => item.id !== id),
      },
    }));
    // A changed filter starts its own request in the layout effect.
    if (filter.current === id) selectFilter("all");
    else if (filter.current === "all") void loadDeliveries("all");
    void loadLists();
  }

  return { loadAll, loadLists, loadDeliveries, selectFilter, setOnline, deleteOutbound };
}

export function SectionStatus({ section, label, children }: {
  section: WebhookSection<unknown>;
  label: string;
  children: React.ReactNode;
}) {
  if (section.error !== null) {
    return (
      <div role="alert" className="flex items-center gap-2 px-5 py-3 text-sm text-destructive">
        <AlertCircle className="size-4 shrink-0" aria-hidden="true" />
        <span className="min-w-0 break-words">{label} — {section.error}</span>
      </div>
    );
  }
  return !section.loading && section.items.length === 0 ? children : null;
}

export function DeliveryRows({ outbound, deliveries, showSource }: {
  outbound: Pick<OutboundWebhookView, "id" | "name">[];
  deliveries: WebhookDeliveryLog[];
  showSource: boolean;
}) {
  const { resolvedLocale } = usePreferences();
  const names = useMemo(() => new Map(outbound.map((h) => [h.id, h.name])), [outbound]);

  return (
    <div className="divide-y divide-border/70">
      {deliveries.map((d) => {
        const source = names.get(d.webhook_id) ?? d.webhook_id;
        return (
          <div
            key={d.id}
            className="grid grid-cols-1 gap-1.5 px-5 py-2.5 font-mono text-[11px] sm:grid-cols-[88px_minmax(0,1fr)_56px_52px_68px_136px] sm:items-center sm:gap-3"
          >
            <div>
              <Badge
                variant={
                  d.status === "delivered"
                    ? "success"
                    : d.status === "failed"
                      ? "destructive"
                      : "secondary"
                }
              >
                {d.status}
              </Badge>
            </div>
            <div className="min-w-0">
              {showSource && (
                <div className="truncate font-semibold" title={source}>{source}</div>
              )}
              <div className="break-all text-muted-foreground">{d.id}</div>
              <div className="truncate text-foreground" title={d.error_summary ?? d.event}>
                {d.event}
                {d.error_summary && (
                  <span className="text-muted-foreground"> — {d.error_summary}</span>
                )}
              </div>
            </div>
            <span className="text-muted-foreground">{d.http_status ?? "—"}</span>
            <span className="text-muted-foreground">{d.attempts}x</span>
            <span className="text-muted-foreground">{d.duration_ms}ms</span>
            <span className="text-muted-foreground sm:text-right">
              {formatDateTime(d.created_at, resolvedLocale)}
            </span>
          </div>
        );
      })}
    </div>
  );
}

export function WebhooksView({ online, peers, rooms }: WebhooksViewProps) {
  const { t, resolvedLocale } = usePreferences();
  const w = t.webhooks;

  const [tab, setTab] = useState<ActiveTab>("outbound");
  const [state, setState] = useState(initialWebhookState);
  const filter = useRef(initialWebhookState.deliveryFilter);
  const [loader] = useState(() => createWebhookLoader(setState, api, filter));
  const { loadAll } = loader;
  const { items: outbound } = state.outbound;
  const { items: inbound } = state.inbound;
  const { items: deliveries } = state.deliveries;
  const { deliveryFilter } = state;
  const loading =
    online && (state.outbound.loading || state.inbound.loading || state.deliveries.loading);
  const [error, setError] = useState<string | null>(null);
  const [testingId, setTestingId] = useState<string | null>(null);
  const [testFeedback, setTestFeedback] = useState<string | null>(null);

  const [outboundForm, setOutboundForm] = useState<OutboundFormState | null>(null);
  const [inboundForm, setInboundForm] = useState<InboundFormState | null>(null);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);

  useEffect(() => {
    if (!outboundForm && !inboundForm) setFormError(null);
  }, [outboundForm, inboundForm]);

  const [revealedToken, setRevealedToken] = useState<{
    name: string;
    endpointUrl: string;
    token: string;
  } | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [copyError, setCopyError] = useState<string | null>(null);

  const baseUrl = useMemo(() => getHttpUrl().replace(/\/+$/, ""), []);

  useLayoutEffect(() => {
    loader.setOnline(online);
    void loader.loadLists();
    return () => loader.setOnline(false);
  }, [loader, online]);

  useLayoutEffect(() => {
    if (online) void loader.loadDeliveries(deliveryFilter);
  }, [loader, online, deliveryFilter]);

  const copyText = async (key: string, value: string) => {
    setCopyError(null);
    setCopiedKey(null);
    try {
      const clipboard = typeof navigator === "undefined" ? undefined : navigator.clipboard;
      await copyTextToClipboard(value, clipboard);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey((prev) => (prev === key ? null : prev)), 1800);
    } catch (err) {
      const reason = err instanceof Error ? `: ${err.message}` : "";
      setCopyError(`Copying to clipboard failed${reason}`);
    }
  };

  const handleSaveOutbound = async (e: React.FormEvent) => {
    e.preventDefault();
    if (saving || !outboundForm) return;
    setSaving(true);
    setFormError(null);
    try {
      const headers = parseHeadersText(outboundForm.headersText);
      const signingSecretPatch = buildSigningSecretPatch(
        outboundForm.id,
        outboundForm.signing_secret_action,
        outboundForm.signing_secret
      );
      const payload = {
        name: outboundForm.name.trim(),
        url: outboundForm.url.trim(),
        enabled: outboundForm.enabled,
        events: outboundForm.events,
        ...signingSecretPatch,
        headers,
        retry_policy: {
          max_retries: Number(outboundForm.max_retries) || 0,
          initial_backoff_ms: Number(outboundForm.initial_backoff_ms) || 500,
          timeout_ms: Number(outboundForm.timeout_ms) || 5000,
        },
      };
      if (outboundForm.id) {
        await api.updateOutboundWebhook(outboundForm.id, payload);
      } else {
        await api.createOutboundWebhook(payload);
      }
      setOutboundForm(null);
      void loadAll();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggleOutbound = async (hook: OutboundWebhookView, nextEnabled: boolean) => {
    setError(null);
    try {
      const updated = await api.updateOutboundWebhook(hook.id, { enabled: nextEnabled });
      setState((prev) => ({
        ...prev,
        outbound: {
          ...prev.outbound,
          items: prev.outbound.items.map((item) => (item.id === updated.id ? updated : item)),
        },
      }));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleDeleteOutbound = async (id: string) => {
    setError(null);
    try {
      await loader.deleteOutbound(id);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleTestOutbound = async (hook: OutboundWebhookView) => {
    setTestingId(hook.id);
    setTestFeedback(null);
    setError(null);
    try {
      const res = await api.testOutboundWebhook(hook.id);
      const d = res.delivery;
      setTestFeedback(
        `${hook.name}: ${d.status.toUpperCase()} (${d.http_status ?? "ERR"}, ${d.attempts} ${w.attempts}, ${d.duration_ms}ms)`
      );
      void loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setTestingId(null);
    }
  };

  const handleSaveInbound = async (e: React.FormEvent) => {
    e.preventDefault();
    if (saving || !inboundForm) return;
    setSaving(true);
    setFormError(null);
    try {
      const signingSecretPatch = buildSigningSecretPatch(
        inboundForm.id,
        inboundForm.signing_secret_action,
        inboundForm.signing_secret
      );
      const payload = {
        name: inboundForm.name.trim(),
        enabled: inboundForm.enabled,
        action: inboundForm.action,
        ...signingSecretPatch,
        default_peer_id: inboundForm.default_peer_id.trim(),
        default_room_id: inboundForm.default_room_id.trim(),
        default_cwd: inboundForm.default_cwd.trim(),
        default_model: inboundForm.default_model.trim(),
        allow_model_override: inboundForm.allow_model_override,
      };
      if (inboundForm.id) {
        await api.updateInboundWebhook(inboundForm.id, payload);
      } else {
        const res = await api.createInboundWebhook(payload);
        setRevealedToken({
          name: res.webhook.name,
          endpointUrl: `${baseUrl}${res.webhook.endpoint_path}`,
          token: res.token,
        });
      }
      setInboundForm(null);
      void loadAll();
    } catch (err) {
      setFormError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggleInbound = async (hook: InboundWebhookView, nextEnabled: boolean) => {
    setError(null);
    try {
      const updated = await api.updateInboundWebhook(hook.id, { enabled: nextEnabled });
      setState((prev) => ({
        ...prev,
        inbound: {
          ...prev.inbound,
          items: prev.inbound.items.map((item) => (item.id === updated.id ? updated : item)),
        },
      }));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleDeleteInbound = async (id: string) => {
    setError(null);
    try {
      await api.deleteInboundWebhook(id);
      void loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleRotateToken = async (hook: InboundWebhookView) => {
    setError(null);
    try {
      const res = await api.rotateInboundWebhookToken(hook.id);
      setRevealedToken({
        name: res.webhook.name,
        endpointUrl: `${baseUrl}${res.webhook.endpoint_path}`,
        token: res.token,
      });
      void loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const toggleEventInForm = (ev: WebhookEventKind) => {
    setOutboundForm((prev) => {
      if (!prev) return prev;
      const exists = prev.events.includes(ev);
      return {
        ...prev,
        events: exists ? prev.events.filter((x) => x !== ev) : [...prev.events, ev],
      };
    });
  };

  const openNewOutbound = () => setOutboundForm({ ...EMPTY_OUTBOUND });
  const openNewInbound = () =>
    setInboundForm({
      ...EMPTY_INBOUND,
      default_peer_id: peers[0]?.id ?? "",
    });

  return (
    <div className="h-full overflow-y-auto">
      <div className="mx-auto flex w-full max-w-5xl flex-col gap-5 px-6 py-6 pb-12 text-foreground">
        {/* Page Header */}
        <header className="flex flex-wrap items-start justify-between gap-4">
          <div className="flex min-w-0 items-start gap-3">
            <div className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
              <Webhook className="size-4" aria-hidden="true" />
            </div>
            <div className="flex min-w-0 flex-col gap-0.5">
              <h1 className="text-xl font-semibold tracking-tight text-foreground">
                {t.app.tabs.webhooks.title}
              </h1>
              <p className="text-sm text-muted-foreground">
                {t.app.tabs.webhooks.subtitle}
              </p>
            </div>
          </div>

          <div className="flex items-center gap-2">
            <Button
              variant="outline"
              size="sm"
              onClick={() => void loadAll()}
              disabled={loading || !online}
            >
              <RefreshCw
                className={cn("size-3.5", loading && "animate-spin")}
                aria-hidden="true"
              />
              {w.refresh}
            </Button>
            {tab === "outbound" ? (
              <Button variant="default" size="sm" onClick={openNewOutbound}>
                <Plus className="size-3.5" aria-hidden="true" />
                {w.addOutbound}
              </Button>
            ) : (
              <Button variant="default" size="sm" onClick={openNewInbound}>
                <Plus className="size-3.5" aria-hidden="true" />
                {w.addInbound}
              </Button>
            )}
          </div>
        </header>

        {/* Error Banner */}
        {error && (
          <div
            role="alert"
            className="flex items-center justify-between gap-3 rounded-xl border border-destructive/30 bg-destructive/8 px-4 py-3 text-sm text-destructive"
          >
            <span className="flex min-w-0 items-center gap-2">
              <AlertCircle className="size-4 shrink-0" aria-hidden="true" />
              <span className="min-w-0 break-words">{error}</span>
            </span>
            <Button
              variant="ghost"
              size="icon-xs"
              aria-label={w.dismiss}
              onClick={() => setError(null)}
            >
              <X className="size-3.5" aria-hidden="true" />
            </Button>
          </div>
        )}

        {copyError && (
          <div
            role="alert"
            className="flex items-center gap-2 rounded-xl border border-destructive/30 bg-destructive/8 px-4 py-3 text-sm text-destructive"
          >
            <AlertCircle className="size-4 shrink-0" aria-hidden="true" />
            <span className="min-w-0 break-words">{copyError}</span>
          </div>
        )}

        {/* Test Feedback Banner */}
        {testFeedback && (
          <div
            role="status"
            className="flex items-center justify-between gap-3 rounded-xl border border-border bg-card px-4 py-2.5 shadow-xs"
          >
            <span className="min-w-0 truncate font-mono text-xs text-foreground" title={testFeedback}>
              {testFeedback}
            </span>
            <Button
              variant="ghost"
              size="icon-xs"
              aria-label={w.dismiss}
              onClick={() => setTestFeedback(null)}
            >
              <X className="size-3.5" aria-hidden="true" />
            </Button>
          </div>
        )}

        {/* One-Time Plaintext Token Banner */}
        {revealedToken && (
          <section
            role="status"
            className="flex flex-col gap-3 rounded-xl border border-primary/35 bg-primary/8 px-5 py-4"
          >
            <div className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <div className="text-sm font-semibold text-foreground">
                  {w.tokenOnceTitle}: {revealedToken.name}
                </div>
                <p className="mt-0.5 text-xs text-muted-foreground">
                  {w.tokenOnceDesc}
                </p>
              </div>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => setRevealedToken(null)}
              >
                {w.dismiss}
              </Button>
            </div>

            <div className="flex flex-wrap items-center gap-2">
              <code className="min-w-[240px] flex-1 select-all break-all rounded-lg bg-background/80 px-3 py-2 font-mono text-xs text-foreground">
                {revealedToken.token}
              </code>
              <Button
                variant="default"
                size="sm"
                onClick={() => void copyText("once-token", revealedToken.token)}
              >
                {copiedKey === "once-token" ? (
                  <Check className="size-3.5" aria-hidden="true" />
                ) : (
                  <Copy className="size-3.5" aria-hidden="true" />
                )}
                {copiedKey === "once-token" ? w.copied : w.copyToken}
              </Button>
            </div>

            <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
              <code className="min-w-0 flex-1 truncate font-mono" title={revealedToken.endpointUrl}>
                {revealedToken.endpointUrl}
              </code>
              <Button
                variant="outline"
                size="sm"
                onClick={() => void copyText("once-url", revealedToken.endpointUrl)}
              >
                {copiedKey === "once-url" ? (
                  <Check className="size-3.5" aria-hidden="true" />
                ) : (
                  <Copy className="size-3.5" aria-hidden="true" />
                )}
                {copiedKey === "once-url" ? w.copied : w.copyUrl}
              </Button>
            </div>
          </section>
        )}

        {/* Outbound / Inbound Dual Tabs */}
        <Tabs
          value={tab}
          onValueChange={(value) => setTab(value as ActiveTab)}
          className="gap-5"
        >
          <TabsList aria-label="Webhook direction">
            <TabsTrigger value="outbound">
              {w.tabOutbound}
              <span className="ml-1 rounded-full bg-background/70 px-1.5 py-0.2 text-[10px] font-medium text-muted-foreground">
                {outbound.length}
              </span>
            </TabsTrigger>
            <TabsTrigger value="inbound">
              {w.tabInbound}
              <span className="ml-1 rounded-full bg-background/70 px-1.5 py-0.2 text-[10px] font-medium text-muted-foreground">
                {inbound.length}
              </span>
            </TabsTrigger>
          </TabsList>

          {/* Outbound Tab */}
          <TabsContent value="outbound" className="flex flex-col gap-5">
            <SectionStatus section={state.outbound} label={w.tabOutbound}>
              <Card>
                <CardContent className="flex flex-col items-center gap-3 py-10 text-center">
                  <Webhook className="size-6 text-muted-foreground/60" aria-hidden="true" />
                  <p className="text-sm text-muted-foreground">{w.emptyOutbound}</p>
                  <Button variant="outline" size="sm" onClick={openNewOutbound}>
                    <Plus className="size-3.5" aria-hidden="true" />
                    {w.addOutbound}
                  </Button>
                </CardContent>
              </Card>
            </SectionStatus>
            {outbound.length > 0 && (
              <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                {outbound.map((hook) => (
                  <Card key={hook.id} className="gap-3 p-4">
                    <div className="flex items-start justify-between gap-3">
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-sm font-semibold tracking-tight text-foreground">
                          {hook.name}
                        </div>
                        <div
                          className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground"
                          title={hook.url}
                        >
                          {hook.url}
                        </div>
                      </div>
                      <div className="flex shrink-0 items-center gap-2">
                        <span className="text-[11px] text-muted-foreground">
                          {hook.enabled ? w.enabled : w.disabled}
                        </span>
                        <Switch
                          checked={hook.enabled}
                          aria-label={`${hook.name} ${hook.enabled ? w.enabled : w.disabled}`}
                          onCheckedChange={(checked) =>
                            void handleToggleOutbound(hook, checked)
                          }
                        />
                      </div>
                    </div>

                    <div className="flex flex-wrap gap-1.5">
                      <Badge variant={hook.has_signing_secret ? "success" : "secondary"}>
                        <ShieldCheck aria-hidden="true" />
                        {hook.has_signing_secret ? w.hmacBadge : w.noHmacBadge}
                      </Badge>
                      <Badge variant="outline" className="font-mono">
                        retry:{hook.retry_policy.max_retries}
                      </Badge>
                      {(hook.events.length === 0 ? ALL_EVENTS : hook.events).map((ev) => (
                        <Badge key={ev} variant="secondary" className="font-mono text-[10px]">
                          {ev}
                        </Badge>
                      ))}
                    </div>

                    <div className="mt-auto flex flex-wrap items-center gap-1.5 border-t border-border/60 pt-3">
                      <Button
                        variant="outline"
                        size="sm"
                        disabled={testingId === hook.id}
                        onClick={() => void handleTestOutbound(hook)}
                      >
                        {testingId === hook.id ? (
                          <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
                        ) : (
                          <Send className="size-3.5" aria-hidden="true" />
                        )}
                        {testingId === hook.id ? w.testing : w.testSend}
                      </Button>
                      <div className="ml-auto flex items-center gap-1">
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          aria-label={w.editTitle}
                          onClick={() =>
                            setOutboundForm({
                              id: hook.id,
                              name: hook.name,
                              url: hook.url,
                              enabled: hook.enabled,
                              events: [...hook.events],
                              signing_secret: "",
                              signing_secret_action: "keep",
                              headersText: formatHeadersText(hook.headers),
                              max_retries: hook.retry_policy.max_retries,
                              initial_backoff_ms: hook.retry_policy.initial_backoff_ms,
                              timeout_ms: hook.retry_policy.timeout_ms,
                            })
                          }
                        >
                          <Pencil className="size-3.5" aria-hidden="true" />
                        </Button>
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          className="text-muted-foreground hover:bg-destructive/10 hover:text-destructive"
                          aria-label={w.delete}
                          onClick={() => void handleDeleteOutbound(hook.id)}
                        >
                          <Trash2 className="size-3.5" aria-hidden="true" />
                        </Button>
                      </div>
                    </div>
                  </Card>
                ))}
              </div>
            )}

            {/* Recent Deliveries Section */}
            <Card className="overflow-hidden">
              <CardHeader className="flex flex-row flex-wrap items-center justify-between gap-3 border-b border-border/60 px-5 py-3.5">
                <CardTitle className="flex items-center gap-2 text-sm font-semibold">
                  <Activity className="size-4 text-primary" aria-hidden="true" />
                  <span>{w.deliveriesHeading}</span>
                </CardTitle>
                <Select value={deliveryFilter} onValueChange={loader.selectFilter}>
                  <SelectTrigger size="sm" className="w-[220px]" aria-label={w.deliveriesHeading}>
                    <SelectValue placeholder={w.deliveriesFilterAll} />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="all">{w.deliveriesFilterAll}</SelectItem>
                    {outbound.map((h) => (
                      <SelectItem key={h.id} value={h.id}>
                        {h.name}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </CardHeader>

              <CardContent className="p-0">
                <SectionStatus section={state.deliveries} label={w.deliveriesHeading}>
                  <div className="px-5 py-8 text-center text-xs text-muted-foreground">
                    {w.deliveriesEmpty}
                  </div>
                </SectionStatus>
                {deliveries.length > 0 && (
                  <DeliveryRows
                    outbound={outbound}
                    deliveries={deliveries}
                    showSource={deliveryFilter === "all"}
                  />
                )}
              </CardContent>
            </Card>
          </TabsContent>

          {/* Inbound Tab */}
          <TabsContent value="inbound" className="flex flex-col gap-5">
            <SectionStatus section={state.inbound} label={w.tabInbound}>
              <Card>
                <CardContent className="flex flex-col items-center gap-3 py-10 text-center">
                  <Webhook className="size-6 text-muted-foreground/60" aria-hidden="true" />
                  <p className="text-sm text-muted-foreground">{w.emptyInbound}</p>
                  <Button variant="outline" size="sm" onClick={openNewInbound}>
                    <Plus className="size-3.5" aria-hidden="true" />
                    {w.addInbound}
                  </Button>
                </CardContent>
              </Card>
            </SectionStatus>
            {inbound.length > 0 && (
              <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                {inbound.map((hook) => {
                  const fullUrl = `${baseUrl}${hook.endpoint_path}`;
                  return (
                    <Card key={hook.id} className="gap-3 p-4">
                      <div className="flex items-start justify-between gap-3">
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-sm font-semibold tracking-tight text-foreground">
                            {hook.name}
                          </div>
                          <div
                            className="mt-0.5 truncate font-mono text-[11px] text-muted-foreground"
                            title={fullUrl}
                          >
                            {fullUrl}
                          </div>
                        </div>
                        <div className="flex shrink-0 items-center gap-2">
                          <span className="text-[11px] text-muted-foreground">
                            {hook.enabled ? w.enabled : w.disabled}
                          </span>
                          <Switch
                            checked={hook.enabled}
                            aria-label={`${hook.name} ${hook.enabled ? w.enabled : w.disabled}`}
                            onCheckedChange={(checked) =>
                              void handleToggleInbound(hook, checked)
                            }
                          />
                        </div>
                      </div>

                      <div className="flex flex-wrap gap-1.5">
                        <Badge variant="outline" className="font-mono">
                          {hook.action}
                        </Badge>
                        <Badge variant="secondary" className="font-mono">
                          {hook.token_prefix}…
                        </Badge>
                        <Badge variant={hook.has_signing_secret ? "success" : "secondary"}>
                          <ShieldCheck aria-hidden="true" />
                          {hook.has_signing_secret ? w.hmacBadge : w.noHmacBadge}
                        </Badge>
                        {hook.default_peer_id && (
                          <Badge variant="secondary" className="font-mono">
                            peer:{hook.default_peer_id}
                          </Badge>
                        )}
                        {hook.default_model && (
                          <Badge variant="secondary" className="font-mono">
                            model:{hook.default_model}
                          </Badge>
                        )}
                        {hook.allow_model_override && (
                          <Badge variant="default">{w.modelOverrideBadge}</Badge>
                        )}
                      </div>

                      <div className="text-[11px] text-muted-foreground">
                        {hook.last_triggered_at
                          ? `${w.lastTriggered}: ${formatDateTime(hook.last_triggered_at, resolvedLocale)}`
                          : w.neverTriggered}
                      </div>

                      <div className="mt-auto flex flex-wrap items-center gap-1.5 border-t border-border/60 pt-3">
                        <Button
                          variant="outline"
                          size="sm"
                          onClick={() => void copyText(hook.id, fullUrl)}
                        >
                          {copiedKey === hook.id ? (
                            <Check className="size-3.5 text-emerald-600 dark:text-emerald-400" aria-hidden="true" />
                          ) : (
                            <Copy className="size-3.5" aria-hidden="true" />
                          )}
                          {copiedKey === hook.id ? w.copied : w.copyUrl}
                        </Button>
                        <Button
                          variant="ghost"
                          size="sm"
                          onClick={() => void handleRotateToken(hook)}
                        >
                          <KeyRound className="size-3.5" aria-hidden="true" />
                          {w.rotateToken}
                        </Button>
                        <div className="ml-auto flex items-center gap-1">
                          <Button
                            variant="ghost"
                            size="icon-sm"
                            aria-label={w.editTitle}
                            onClick={() =>
                              setInboundForm({
                                id: hook.id,
                                name: hook.name,
                                enabled: hook.enabled,
                                action: hook.action,
                                signing_secret: "",
                                signing_secret_action: "keep",
                                default_peer_id: hook.default_peer_id ?? "",
                                default_room_id: hook.default_room_id ?? "",
                                default_cwd: hook.default_cwd ?? "",
                                default_model: hook.default_model ?? "",
                                allow_model_override: hook.allow_model_override,
                              })
                            }
                          >
                            <Pencil className="size-3.5" aria-hidden="true" />
                          </Button>
                          <Button
                            variant="ghost"
                            size="icon-sm"
                            className="text-muted-foreground hover:bg-destructive/10 hover:text-destructive"
                            aria-label={w.delete}
                            onClick={() => void handleDeleteInbound(hook.id)}
                          >
                            <Trash2 className="size-3.5" aria-hidden="true" />
                          </Button>
                        </div>
                      </div>
                    </Card>
                  );
                })}
              </div>
            )}
          </TabsContent>
        </Tabs>

        {/* Outbound Create / Edit Dialog */}
        <DialogRoot
          open={outboundForm !== null}
          onOpenChange={(open) => {
            if (!open && !saving) setOutboundForm(null);
          }}
        >
          <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-xl">
            <DialogHeader>
              <DialogTitle>
                {outboundForm?.id ? w.editTitle : w.addOutbound}
              </DialogTitle>
            </DialogHeader>
            {outboundForm && (
              <form
                onSubmit={(e) => void handleSaveOutbound(e)}
                className="flex flex-col gap-4"
              >
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.nameLabel}</span>
                    <Input
                      required
                      value={outboundForm.name}
                      onChange={(e) =>
                        setOutboundForm({ ...outboundForm, name: e.target.value })
                      }
                      placeholder="CI Alerts"
                    />
                  </label>
                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.urlLabel}</span>
                    <Input
                      required
                      type="url"
                      value={outboundForm.url}
                      onChange={(e) =>
                        setOutboundForm({ ...outboundForm, url: e.target.value })
                      }
                      placeholder="https://example.com/webhooks/flock"
                    />
                  </label>
                </div>

                <div className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                  <span>{w.secretLabel}</span>
                  {outboundForm.id && (
                    <div
                      role="group"
                      aria-label={w.secretLabel}
                      className="flex flex-wrap gap-1.5"
                    >
                      {(["keep", "replace", "clear"] as const).map((action) => (
                        <button
                          key={action}
                          type="button"
                          aria-pressed={outboundForm.signing_secret_action === action}
                          onClick={() =>
                            setOutboundForm({
                              ...outboundForm,
                              signing_secret_action: action,
                            })
                          }
                          className={cn(
                            "cursor-pointer rounded-full border px-2.5 py-1 text-[11px] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/40",
                            outboundForm.signing_secret_action === action
                              ? "border-primary bg-primary text-primary-foreground"
                              : "border-border bg-background text-muted-foreground hover:text-foreground"
                          )}
                        >
                          {action === "keep" ? "Keep" : action === "replace" ? "Replace" : "Clear"}
                        </button>
                      ))}
                    </div>
                  )}
                  {(!outboundForm.id || outboundForm.signing_secret_action === "replace") && (
                    <Input
                      type="password"
                      value={outboundForm.signing_secret}
                      onChange={(e) =>
                        setOutboundForm({ ...outboundForm, signing_secret: e.target.value })
                      }
                      placeholder={outboundForm.id ? w.secretKeepHint : ""}
                    />
                  )}
                </div>

                <div className="flex flex-col gap-2 text-xs">
                  <span className="font-medium text-foreground">
                    {w.eventsLabel}{" "}
                    <span className="font-normal text-muted-foreground">
                      ({w.allEventsHint})
                    </span>
                  </span>
                  <div className="flex flex-wrap gap-1.5">
                    {ALL_EVENTS.map((ev) => {
                      const selected = outboundForm.events.includes(ev);
                      return (
                        <button
                          key={ev}
                          type="button"
                          aria-pressed={selected}
                          onClick={() => toggleEventInForm(ev)}
                          className={cn(
                            "cursor-pointer rounded-full border px-2.5 py-1 font-mono text-[11px] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/40",
                            selected
                              ? "border-primary bg-primary text-primary-foreground"
                              : "border-border bg-background text-muted-foreground hover:text-foreground"
                          )}
                        >
                          {ev}
                        </button>
                      );
                    })}
                  </div>
                </div>

                <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.maxRetries}</span>
                    <Input
                      type="number"
                      min={0}
                      max={5}
                      value={outboundForm.max_retries}
                      onChange={(e) =>
                        setOutboundForm({
                          ...outboundForm,
                          max_retries: Number(e.target.value),
                        })
                      }
                    />
                  </label>
                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.backoffMs}</span>
                    <Input
                      type="number"
                      min={50}
                      max={30000}
                      value={outboundForm.initial_backoff_ms}
                      onChange={(e) =>
                        setOutboundForm({
                          ...outboundForm,
                          initial_backoff_ms: Number(e.target.value),
                        })
                      }
                    />
                  </label>
                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.timeoutMs}</span>
                    <Input
                      type="number"
                      min={500}
                      max={30000}
                      value={outboundForm.timeout_ms}
                      onChange={(e) =>
                        setOutboundForm({
                          ...outboundForm,
                          timeout_ms: Number(e.target.value),
                        })
                      }
                    />
                  </label>
                </div>

                <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                  <span>{w.headersLabel}</span>
                  <Textarea
                    className="font-mono text-xs"
                    rows={2}
                    value={outboundForm.headersText}
                    onChange={(e) =>
                      setOutboundForm({ ...outboundForm, headersText: e.target.value })
                    }
                    placeholder={w.headersHint}
                  />
                </label>

                {formError && <p role="alert" className="text-sm text-destructive">{formError}</p>}
                <DialogFooter className="flex-row items-center justify-between gap-3 border-t border-border/60 pt-4 sm:justify-between">
                  <div className="flex items-center gap-2 text-xs">
                    <Switch
                      id="outbound-enabled-switch"
                      checked={outboundForm.enabled}
                      onCheckedChange={(enabled) =>
                        setOutboundForm({ ...outboundForm, enabled })
                      }
                    />
                    <label htmlFor="outbound-enabled-switch" className="cursor-pointer font-medium">
                      {w.enabled}
                    </label>
                  </div>
                  <div className="flex items-center gap-2">
                    <Button
                      variant="ghost"
                      size="sm"
                      type="button"
                      disabled={saving}
                      onClick={() => setOutboundForm(null)}
                    >
                      {w.cancel}
                    </Button>
                    <Button
                      type="submit"
                      variant="default"
                      size="sm"
                      disabled={saving}
                    >
                      {saving && <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />}
                      {w.save}
                    </Button>
                  </div>
                </DialogFooter>
              </form>
            )}
          </DialogContent>
        </DialogRoot>

        {/* Inbound Create / Edit Dialog */}
        <DialogRoot
          open={inboundForm !== null}
          onOpenChange={(open) => {
            if (!open && !saving) setInboundForm(null);
          }}
        >
          <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-xl">
            <DialogHeader>
              <DialogTitle>
                {inboundForm?.id ? w.editTitle : w.addInbound}
              </DialogTitle>
            </DialogHeader>
            {inboundForm && (
              <form
                onSubmit={(e) => void handleSaveInbound(e)}
                className="flex flex-col gap-4"
              >
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.nameLabel}</span>
                    <Input
                      required
                      value={inboundForm.name}
                      onChange={(e) =>
                        setInboundForm({ ...inboundForm, name: e.target.value })
                      }
                      placeholder="GitHub Release Trigger"
                    />
                  </label>

                  <div className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <label htmlFor="inbound-action-select">{w.actionLabel}</label>
                    <Select
                      value={inboundForm.action}
                      onValueChange={(value) =>
                        setInboundForm({
                          ...inboundForm,
                          action: value as InboundWebhookAction,
                        })
                      }
                    >
                      <SelectTrigger id="inbound-action-select" className="w-full">
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        <SelectItem value="send_message">{w.actionSendMessage}</SelectItem>
                        <SelectItem value="create_goal">{w.actionCreateGoal}</SelectItem>
                      </SelectContent>
                    </Select>
                  </div>

                  <div className="flex flex-col gap-1.5 text-xs font-medium text-foreground sm:col-span-2">
                    <span>{w.secretLabel}</span>
                    {inboundForm.id && (
                      <div
                        role="group"
                        aria-label={w.secretLabel}
                        className="flex flex-wrap gap-1.5"
                      >
                        {(["keep", "replace", "clear"] as const).map((action) => (
                          <button
                            key={action}
                            type="button"
                            aria-pressed={inboundForm.signing_secret_action === action}
                            onClick={() =>
                              setInboundForm({
                                ...inboundForm,
                                signing_secret_action: action,
                              })
                            }
                            className={cn(
                              "cursor-pointer rounded-full border px-2.5 py-1 text-[11px] transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/40",
                              inboundForm.signing_secret_action === action
                                ? "border-primary bg-primary text-primary-foreground"
                                : "border-border bg-background text-muted-foreground hover:text-foreground"
                            )}
                          >
                            {action === "keep" ? "Keep" : action === "replace" ? "Replace" : "Clear"}
                          </button>
                        ))}
                      </div>
                    )}
                    {(!inboundForm.id || inboundForm.signing_secret_action === "replace") && (
                      <Input
                        type="password"
                        value={inboundForm.signing_secret}
                        onChange={(e) =>
                          setInboundForm({ ...inboundForm, signing_secret: e.target.value })
                        }
                        placeholder={inboundForm.id ? w.secretKeepHint : ""}
                      />
                    )}
                  </div>

                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.defaultPeerLabel}</span>
                    <Input
                      list="flock-webhook-peers"
                      value={inboundForm.default_peer_id}
                      onChange={(e) =>
                        setInboundForm({ ...inboundForm, default_peer_id: e.target.value })
                      }
                      placeholder="chatgpt"
                    />
                    <datalist id="flock-webhook-peers">
                      {peers.map((p) => (
                        <option key={p.id} value={p.id}>
                          {p.display_name}
                        </option>
                      ))}
                    </datalist>
                  </label>

                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.defaultRoomLabel}</span>
                    <Input
                      list="flock-webhook-rooms"
                      value={inboundForm.default_room_id}
                      onChange={(e) =>
                        setInboundForm({ ...inboundForm, default_room_id: e.target.value })
                      }
                    />
                    <datalist id="flock-webhook-rooms">
                      {rooms.map((r) => (
                        <option key={r.id} value={r.id}>
                          {r.title}
                        </option>
                      ))}
                    </datalist>
                  </label>

                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.defaultCwdLabel}</span>
                    <Input
                      className="font-mono text-xs"
                      value={inboundForm.default_cwd}
                      onChange={(e) =>
                        setInboundForm({ ...inboundForm, default_cwd: e.target.value })
                      }
                      placeholder="/path/to/repo"
                    />
                  </label>

                  <label className="flex flex-col gap-1.5 text-xs font-medium text-foreground">
                    <span>{w.defaultModelLabel}</span>
                    <Input
                      className="font-mono text-xs"
                      value={inboundForm.default_model}
                      onChange={(e) =>
                        setInboundForm({ ...inboundForm, default_model: e.target.value })
                      }
                    />
                  </label>
                </div>

                <div className="flex flex-wrap items-center gap-6 rounded-lg bg-muted/50 px-3.5 py-2.5 text-xs">
                  <div className="flex items-center gap-2">
                    <Switch
                      id="inbound-enabled-switch"
                      checked={inboundForm.enabled}
                      onCheckedChange={(enabled) =>
                        setInboundForm({ ...inboundForm, enabled })
                      }
                    />
                    <label htmlFor="inbound-enabled-switch" className="cursor-pointer font-medium">
                      {w.enabled}
                    </label>
                  </div>
                  <div className="flex items-center gap-2">
                    <Switch
                      id="inbound-model-override-switch"
                      checked={inboundForm.allow_model_override}
                      onCheckedChange={(allow_model_override) =>
                        setInboundForm({ ...inboundForm, allow_model_override })
                      }
                    />
                    <label
                      htmlFor="inbound-model-override-switch"
                      className="cursor-pointer font-medium"
                    >
                      {w.allowModelOverrideLabel}
                    </label>
                  </div>
                </div>

                {formError && <p role="alert" className="text-sm text-destructive">{formError}</p>}
                <DialogFooter className="gap-2 border-t border-border/60 pt-4">
                  <Button
                    variant="ghost"
                    size="sm"
                    type="button"
                    disabled={saving}
                    onClick={() => setInboundForm(null)}
                  >
                    {w.cancel}
                  </Button>
                  <Button
                    type="submit"
                    variant="default"
                    size="sm"
                    disabled={saving}
                  >
                    {saving && <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />}
                    {w.save}
                  </Button>
                </DialogFooter>
              </form>
            )}
          </DialogContent>
        </DialogRoot>
      </div>
    </div>
  );
}
