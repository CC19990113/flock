import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  Check,
  Copy,
  KeyRound,
  Pencil,
  Plus,
  RefreshCw,
  Send,
  ShieldCheck,
  Trash2,
  Webhook,
  X,
} from "lucide-react";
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

interface OutboundFormState {
  id?: string;
  name: string;
  url: string;
  enabled: boolean;
  events: WebhookEventKind[];
  signing_secret: string;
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
  default_peer_id: "",
  default_room_id: "",
  default_cwd: "",
  default_model: "",
  allow_model_override: false,
};

export function parseHeadersText(raw: string): Record<string, string> {
  const headers: Record<string, string> = {};
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const eq = trimmed.indexOf("=");
    if (eq <= 0) continue;
    const key = trimmed.slice(0, eq).trim();
    const val = trimmed.slice(eq + 1).trim();
    if (key) headers[key] = val;
  }
  return headers;
}

export function formatHeadersText(headers: Record<string, string>): string {
  return Object.entries(headers)
    .map(([k, v]) => `${k}=${v}`)
    .join("\n");
}

export function WebhooksView({ online, peers, rooms }: WebhooksViewProps) {
  const { t, resolvedLocale } = usePreferences();
  const w = t.webhooks;

  const [tab, setTab] = useState<ActiveTab>("outbound");
  const [outbound, setOutbound] = useState<OutboundWebhookView[]>([]);
  const [inbound, setInbound] = useState<InboundWebhookView[]>([]);
  const [deliveries, setDeliveries] = useState<WebhookDeliveryLog[]>([]);
  const [deliveryFilter, setDeliveryFilter] = useState<string>("all");
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [testingId, setTestingId] = useState<string | null>(null);
  const [testFeedback, setTestFeedback] = useState<string | null>(null);

  const [outboundForm, setOutboundForm] = useState<OutboundFormState | null>(null);
  const [inboundForm, setInboundForm] = useState<InboundFormState | null>(null);
  const [saving, setSaving] = useState(false);

  const [revealedToken, setRevealedToken] = useState<{
    name: string;
    endpointUrl: string;
    token: string;
  } | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const baseUrl = useMemo(() => getHttpUrl().replace(/\/+$/, ""), []);

  const loadAll = useCallback(async () => {
    if (!online) return;
    setLoading(true);
    setError(null);
    try {
      const [outList, inList, logList] = await Promise.all([
        api.listOutboundWebhooks(),
        api.listInboundWebhooks(),
        deliveryFilter === "all"
          ? api.listAllWebhookDeliveries(50)
          : api.listOutboundDeliveries(deliveryFilter, 50),
      ]);
      setOutbound(outList);
      setInbound(inList);
      setDeliveries(logList);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, [online, deliveryFilter]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const copyText = async (key: string, value: string) => {
    try {
      await navigator.clipboard?.writeText(value);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey((prev) => (prev === key ? null : prev)), 1800);
    } catch {
      // clipboard unavailable in headless contexts
    }
  };

  const handleSaveOutbound = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!outboundForm) return;
    setSaving(true);
    setError(null);
    try {
      const payload = {
        name: outboundForm.name.trim(),
        url: outboundForm.url.trim(),
        enabled: outboundForm.enabled,
        events: outboundForm.events,
        ...(outboundForm.signing_secret.trim()
          ? { signing_secret: outboundForm.signing_secret.trim() }
          : {}),
        headers: parseHeadersText(outboundForm.headersText),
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
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggleOutbound = async (hook: OutboundWebhookView) => {
    setError(null);
    try {
      const updated = await api.updateOutboundWebhook(hook.id, { enabled: !hook.enabled });
      setOutbound((prev) => prev.map((item) => (item.id === updated.id ? updated : item)));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleDeleteOutbound = async (id: string) => {
    setError(null);
    try {
      await api.deleteOutboundWebhook(id);
      if (deliveryFilter === id) setDeliveryFilter("all");
      await loadAll();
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
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setTestingId(null);
    }
  };

  const handleSaveInbound = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!inboundForm) return;
    setSaving(true);
    setError(null);
    try {
      const payload = {
        name: inboundForm.name.trim(),
        enabled: inboundForm.enabled,
        action: inboundForm.action,
        ...(inboundForm.signing_secret.trim()
          ? { signing_secret: inboundForm.signing_secret.trim() }
          : {}),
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
      await loadAll();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handleToggleInbound = async (hook: InboundWebhookView) => {
    setError(null);
    try {
      const updated = await api.updateInboundWebhook(hook.id, { enabled: !hook.enabled });
      setInbound((prev) => prev.map((item) => (item.id === updated.id ? updated : item)));
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleDeleteInbound = async (id: string) => {
    setError(null);
    try {
      await api.deleteInboundWebhook(id);
      await loadAll();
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
      await loadAll();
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

  return (
    <div className="page-scroll" style={{ padding: "24px", display: "flex", flexDirection: "column", gap: "20px" }}>
      <div
        className="card"
        style={{
          display: "flex",
          flexWrap: "wrap",
          alignItems: "center",
          justifyContent: "space-between",
          gap: "12px",
          padding: "16px 20px",
        }}
      >
        <div style={{ display: "flex", alignItems: "center", gap: "10px" }}>
          <Webhook size={18} />
          <div className="segmented-control" role="tablist" aria-label="Webhook direction">
            <button
              type="button"
              role="tab"
              aria-selected={tab === "outbound"}
              className={`btn btn-sm ${tab === "outbound" ? "btn-primary" : "btn-ghost"}`}
              onClick={() => setTab("outbound")}
            >
              {w.tabOutbound} ({outbound.length})
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={tab === "inbound"}
              className={`btn btn-sm ${tab === "inbound" ? "btn-primary" : "btn-ghost"}`}
              onClick={() => setTab("inbound")}
            >
              {w.tabInbound} ({inbound.length})
            </button>
          </div>
        </div>

        <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
          <button
            type="button"
            className="btn btn-sm btn-ghost"
            onClick={() => void loadAll()}
            disabled={loading || !online}
          >
            <RefreshCw size={14} />
            <span>{w.refresh}</span>
          </button>
          {tab === "outbound" ? (
            <button
              type="button"
              className="btn btn-sm btn-primary"
              onClick={() => setOutboundForm({ ...EMPTY_OUTBOUND })}
            >
              <Plus size={14} />
              <span>{w.addOutbound}</span>
            </button>
          ) : (
            <button
              type="button"
              className="btn btn-sm btn-primary"
              onClick={() =>
                setInboundForm({
                  ...EMPTY_INBOUND,
                  default_peer_id: peers[0]?.id ?? "",
                })
              }
            >
              <Plus size={14} />
              <span>{w.addInbound}</span>
            </button>
          )}
        </div>
      </div>

      {error && (
        <div className="card" style={{ padding: "12px 16px", borderColor: "var(--color-danger, #d9534f)", color: "var(--color-danger, #d9534f)" }}>
          {error}
        </div>
      )}

      {testFeedback && (
        <div className="card" style={{ padding: "12px 16px", display: "flex", justifyContent: "space-between", alignItems: "center" }}>
          <span className="mono" style={{ fontSize: "12px" }}>{testFeedback}</span>
          <button type="button" className="btn btn-sm btn-ghost" onClick={() => setTestFeedback(null)} aria-label={w.dismiss}>
            <X size={14} />
          </button>
        </div>
      )}

      {revealedToken && (
        <div
          className="card"
          style={{
            padding: "16px 20px",
            borderColor: "var(--color-accent, #0a84ff)",
            display: "flex",
            flexDirection: "column",
            gap: "10px",
          }}
        >
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <strong style={{ fontSize: "14px" }}>{w.tokenOnceTitle}: {revealedToken.name}</strong>
            <button type="button" className="btn btn-sm btn-ghost" onClick={() => setRevealedToken(null)}>
              {w.dismiss}
            </button>
          </div>
          <p style={{ fontSize: "12px", opacity: 0.78, margin: 0 }}>{w.tokenOnceDesc}</p>
          <div style={{ display: "flex", flexWrap: "wrap", gap: "8px", alignItems: "center" }}>
            <code className="mono" style={{ flex: 1, minWidth: "240px", padding: "6px 10px", borderRadius: "8px", background: "var(--bg-subtle, rgba(128,128,128,0.12))", wordBreak: "break-all" }}>
              {revealedToken.token}
            </code>
            <button
              type="button"
              className="btn btn-sm btn-primary"
              onClick={() => void copyText("once-token", revealedToken.token)}
            >
              {copiedKey === "once-token" ? <Check size={14} /> : <Copy size={14} />}
              <span>{copiedKey === "once-token" ? w.copied : w.copyToken}</span>
            </button>
          </div>
        </div>
      )}

      {tab === "outbound" && outboundForm && (
        <form className="card" onSubmit={(e) => void handleSaveOutbound(e)} style={{ padding: "20px", display: "flex", flexDirection: "column", gap: "14px" }}>
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <strong style={{ fontSize: "14px" }}>{outboundForm.id ? w.editTitle : w.addOutbound}</strong>
            <button type="button" className="btn btn-sm btn-ghost" onClick={() => setOutboundForm(null)}>
              <X size={14} />
            </button>
          </div>
          <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))", gap: "12px" }}>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.nameLabel}</span>
              <input
                className="input"
                required
                value={outboundForm.name}
                onChange={(e) => setOutboundForm({ ...outboundForm, name: e.target.value })}
                placeholder="CI Alerts"
              />
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.urlLabel}</span>
              <input
                className="input"
                required
                type="url"
                value={outboundForm.url}
                onChange={(e) => setOutboundForm({ ...outboundForm, url: e.target.value })}
                placeholder="https://example.com/webhooks/flock"
              />
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.secretLabel}</span>
              <input
                className="input"
                type="password"
                value={outboundForm.signing_secret}
                onChange={(e) => setOutboundForm({ ...outboundForm, signing_secret: e.target.value })}
                placeholder={outboundForm.id ? w.secretKeepHint : ""}
              />
            </label>
          </div>

          <div style={{ display: "flex", flexDirection: "column", gap: "6px", fontSize: "12px" }}>
            <span>{w.eventsLabel} <small style={{ opacity: 0.65 }}>({w.allEventsHint})</small></span>
            <div style={{ display: "flex", flexWrap: "wrap", gap: "8px" }}>
              {ALL_EVENTS.map((ev) => (
                <label key={ev} style={{ display: "inline-flex", alignItems: "center", gap: "6px", cursor: "pointer", padding: "4px 10px", borderRadius: "999px", border: "1px solid var(--border-subtle, rgba(128,128,128,0.25))" }}>
                  <input
                    type="checkbox"
                    checked={outboundForm.events.includes(ev)}
                    onChange={() => toggleEventInForm(ev)}
                  />
                  <span className="mono">{ev}</span>
                </label>
              ))}
            </div>
          </div>

          <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(160px, 1fr))", gap: "12px" }}>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.maxRetries}</span>
              <input
                className="input"
                type="number"
                min={0}
                max={5}
                value={outboundForm.max_retries}
                onChange={(e) => setOutboundForm({ ...outboundForm, max_retries: Number(e.target.value) })}
              />
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.backoffMs}</span>
              <input
                className="input"
                type="number"
                min={50}
                max={30000}
                value={outboundForm.initial_backoff_ms}
                onChange={(e) => setOutboundForm({ ...outboundForm, initial_backoff_ms: Number(e.target.value) })}
              />
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.timeoutMs}</span>
              <input
                className="input"
                type="number"
                min={500}
                max={30000}
                value={outboundForm.timeout_ms}
                onChange={(e) => setOutboundForm({ ...outboundForm, timeout_ms: Number(e.target.value) })}
              />
            </label>
          </div>

          <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
            <span>{w.headersLabel}</span>
            <textarea
              className="input mono"
              rows={2}
              value={outboundForm.headersText}
              onChange={(e) => setOutboundForm({ ...outboundForm, headersText: e.target.value })}
              placeholder={w.headersHint}
            />
          </label>

          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <label style={{ display: "inline-flex", alignItems: "center", gap: "6px", fontSize: "12px" }}>
              <input
                type="checkbox"
                checked={outboundForm.enabled}
                onChange={(e) => setOutboundForm({ ...outboundForm, enabled: e.target.checked })}
              />
              <span>{w.enabled}</span>
            </label>
            <div style={{ display: "flex", gap: "8px" }}>
              <button type="button" className="btn btn-sm btn-ghost" onClick={() => setOutboundForm(null)}>
                {w.cancel}
              </button>
              <button type="submit" className="btn btn-sm btn-primary" disabled={saving}>
                {w.save}
              </button>
            </div>
          </div>
        </form>
      )}

      {tab === "inbound" && inboundForm && (
        <form className="card" onSubmit={(e) => void handleSaveInbound(e)} style={{ padding: "20px", display: "flex", flexDirection: "column", gap: "14px" }}>
          <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
            <strong style={{ fontSize: "14px" }}>{inboundForm.id ? w.editTitle : w.addInbound}</strong>
            <button type="button" className="btn btn-sm btn-ghost" onClick={() => setInboundForm(null)}>
              <X size={14} />
            </button>
          </div>
          <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(220px, 1fr))", gap: "12px" }}>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.nameLabel}</span>
              <input
                className="input"
                required
                value={inboundForm.name}
                onChange={(e) => setInboundForm({ ...inboundForm, name: e.target.value })}
                placeholder="GitHub Release Trigger"
              />
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.actionLabel}</span>
              <select
                className="input"
                value={inboundForm.action}
                onChange={(e) => setInboundForm({ ...inboundForm, action: e.target.value as InboundWebhookAction })}
              >
                <option value="send_message">{w.actionSendMessage}</option>
                <option value="create_goal">{w.actionCreateGoal}</option>
              </select>
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.secretLabel}</span>
              <input
                className="input"
                type="password"
                value={inboundForm.signing_secret}
                onChange={(e) => setInboundForm({ ...inboundForm, signing_secret: e.target.value })}
                placeholder={inboundForm.id ? w.secretKeepHint : ""}
              />
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.defaultPeerLabel}</span>
              <input
                className="input"
                list="flock-webhook-peers"
                value={inboundForm.default_peer_id}
                onChange={(e) => setInboundForm({ ...inboundForm, default_peer_id: e.target.value })}
                placeholder="chatgpt"
              />
              <datalist id="flock-webhook-peers">
                {peers.map((p) => (
                  <option key={p.id} value={p.id}>{p.display_name}</option>
                ))}
              </datalist>
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.defaultRoomLabel}</span>
              <input
                className="input"
                list="flock-webhook-rooms"
                value={inboundForm.default_room_id}
                onChange={(e) => setInboundForm({ ...inboundForm, default_room_id: e.target.value })}
              />
              <datalist id="flock-webhook-rooms">
                {rooms.map((r) => (
                  <option key={r.id} value={r.id}>{r.title}</option>
                ))}
              </datalist>
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.defaultCwdLabel}</span>
              <input
                className="input mono"
                value={inboundForm.default_cwd}
                onChange={(e) => setInboundForm({ ...inboundForm, default_cwd: e.target.value })}
                placeholder="/path/to/repo"
              />
            </label>
            <label style={{ display: "flex", flexDirection: "column", gap: "4px", fontSize: "12px" }}>
              <span>{w.defaultModelLabel}</span>
              <input
                className="input mono"
                value={inboundForm.default_model}
                onChange={(e) => setInboundForm({ ...inboundForm, default_model: e.target.value })}
              />
            </label>
          </div>
          <div style={{ display: "flex", flexWrap: "wrap", justifyContent: "space-between", alignItems: "center", gap: "12px" }}>
            <div style={{ display: "flex", gap: "16px", fontSize: "12px" }}>
              <label style={{ display: "inline-flex", alignItems: "center", gap: "6px" }}>
                <input
                  type="checkbox"
                  checked={inboundForm.enabled}
                  onChange={(e) => setInboundForm({ ...inboundForm, enabled: e.target.checked })}
                />
                <span>{w.enabled}</span>
              </label>
              <label style={{ display: "inline-flex", alignItems: "center", gap: "6px" }}>
                <input
                  type="checkbox"
                  checked={inboundForm.allow_model_override}
                  onChange={(e) => setInboundForm({ ...inboundForm, allow_model_override: e.target.checked })}
                />
                <span>{w.allowModelOverrideLabel}</span>
              </label>
            </div>
            <div style={{ display: "flex", gap: "8px" }}>
              <button type="button" className="btn btn-sm btn-ghost" onClick={() => setInboundForm(null)}>
                {w.cancel}
              </button>
              <button type="submit" className="btn btn-sm btn-primary" disabled={saving}>
                {w.save}
              </button>
            </div>
          </div>
        </form>
      )}

      {tab === "outbound" ? (
        <>
          <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fill, minmax(340px, 1fr))", gap: "16px" }}>
            {outbound.length === 0 ? (
              <div className="card" style={{ padding: "24px", opacity: 0.7 }}>{w.emptyOutbound}</div>
            ) : (
              outbound.map((hook) => (
                <div key={hook.id} className="card" style={{ padding: "16px 18px", display: "flex", flexDirection: "column", gap: "10px" }}>
                  <div style={{ display: "flex", justifyContent: "space-between", alignItems: "flex-start", gap: "8px" }}>
                    <div>
                      <div style={{ fontWeight: 600, fontSize: "14px" }}>{hook.name}</div>
                      <div className="mono" style={{ fontSize: "11px", opacity: 0.7, wordBreak: "break-all" }}>{hook.url}</div>
                    </div>
                    <button
                      type="button"
                      className={`btn btn-sm ${hook.enabled ? "btn-primary" : "btn-ghost"}`}
                      onClick={() => void handleToggleOutbound(hook)}
                    >
                      {hook.enabled ? w.enabled : w.disabled}
                    </button>
                  </div>
                  <div style={{ display: "flex", flexWrap: "wrap", gap: "6px", fontSize: "11px" }}>
                    <span className="badge">
                      <ShieldCheck size={11} style={{ marginRight: "4px" }} />
                      {hook.has_signing_secret ? w.hmacBadge : w.noHmacBadge}
                    </span>
                    <span className="badge mono">retry:{hook.retry_policy.max_retries}</span>
                    {(hook.events.length === 0 ? ALL_EVENTS : hook.events).map((ev) => (
                      <span key={ev} className="badge mono">{ev}</span>
                    ))}
                  </div>
                  <div style={{ display: "flex", flexWrap: "wrap", gap: "6px", marginTop: "auto" }}>
                    <button
                      type="button"
                      className="btn btn-sm btn-ghost"
                      disabled={testingId === hook.id}
                      onClick={() => void handleTestOutbound(hook)}
                    >
                      <Send size={13} />
                      <span>{testingId === hook.id ? w.testing : w.testSend}</span>
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm btn-ghost"
                      onClick={() =>
                        setOutboundForm({
                          id: hook.id,
                          name: hook.name,
                          url: hook.url,
                          enabled: hook.enabled,
                          events: [...hook.events],
                          signing_secret: "",
                          headersText: formatHeadersText(hook.headers),
                          max_retries: hook.retry_policy.max_retries,
                          initial_backoff_ms: hook.retry_policy.initial_backoff_ms,
                          timeout_ms: hook.retry_policy.timeout_ms,
                        })
                      }
                    >
                      <Pencil size={13} />
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm btn-ghost"
                      aria-label={w.delete}
                      onClick={() => void handleDeleteOutbound(hook.id)}
                    >
                      <Trash2 size={13} />
                    </button>
                  </div>
                </div>
              ))
            )}
          </div>

          <div className="card" style={{ padding: "18px 20px", display: "flex", flexDirection: "column", gap: "12px" }}>
            <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", gap: "10px", flexWrap: "wrap" }}>
              <div style={{ display: "flex", alignItems: "center", gap: "8px", fontWeight: 600, fontSize: "14px" }}>
                <Activity size={16} />
                <span>{w.deliveriesHeading}</span>
              </div>
              <select
                className="input"
                style={{ maxWidth: "240px" }}
                value={deliveryFilter}
                onChange={(e) => setDeliveryFilter(e.target.value)}
              >
                <option value="all">{w.deliveriesFilterAll}</option>
                {outbound.map((h) => (
                  <option key={h.id} value={h.id}>{h.name}</option>
                ))}
              </select>
            </div>
            {deliveries.length === 0 ? (
              <div style={{ fontSize: "12px", opacity: 0.7 }}>{w.deliveriesEmpty}</div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: "6px" }}>
                {deliveries.map((d) => (
                  <div
                    key={d.id}
                    className="mono"
                    style={{
                      display: "grid",
                      gridTemplateColumns: "90px 1fr 70px 80px 80px 140px",
                      gap: "8px",
                      alignItems: "center",
                      fontSize: "11px",
                      padding: "6px 8px",
                      borderRadius: "6px",
                      background: "var(--bg-subtle, rgba(128,128,128,0.08))",
                    }}
                  >
                    <span style={{ fontWeight: 600, color: d.status === "delivered" ? "var(--color-success, #34c759)" : "var(--color-danger, #ff3b30)" }}>
                      {d.status}
                    </span>
                    <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }} title={d.error_summary ?? d.event}>
                      {d.event}{d.error_summary ? ` — ${d.error_summary}` : ""}
                    </span>
                    <span>{d.http_status ?? "—"}</span>
                    <span>{d.attempts}x</span>
                    <span>{d.duration_ms}ms</span>
                    <span style={{ textAlign: "right", opacity: 0.75 }}>{formatDateTime(d.created_at, resolvedLocale)}</span>
                  </div>
                ))}
              </div>
            )}
          </div>
        </>
      ) : (
        <div style={{ display: "grid", gridTemplateColumns: "repeat(auto-fill, minmax(360px, 1fr))", gap: "16px" }}>
          {inbound.length === 0 ? (
            <div className="card" style={{ padding: "24px", opacity: 0.7 }}>{w.emptyInbound}</div>
          ) : (
            inbound.map((hook) => {
              const fullUrl = `${baseUrl}${hook.endpoint_path}`;
              return (
                <div key={hook.id} className="card" style={{ padding: "16px 18px", display: "flex", flexDirection: "column", gap: "10px" }}>
                  <div style={{ display: "flex", justifyContent: "space-between", alignItems: "flex-start", gap: "8px" }}>
                    <div>
                      <div style={{ fontWeight: 600, fontSize: "14px" }}>{hook.name}</div>
                      <div className="mono" style={{ fontSize: "11px", opacity: 0.7, wordBreak: "break-all" }}>{fullUrl}</div>
                    </div>
                    <button
                      type="button"
                      className={`btn btn-sm ${hook.enabled ? "btn-primary" : "btn-ghost"}`}
                      onClick={() => void handleToggleInbound(hook)}
                    >
                      {hook.enabled ? w.enabled : w.disabled}
                    </button>
                  </div>
                  <div style={{ display: "flex", flexWrap: "wrap", gap: "6px", fontSize: "11px" }}>
                    <span className="badge mono">{hook.action}</span>
                    <span className="badge mono">{hook.token_prefix}…</span>
                    <span className="badge">
                      <ShieldCheck size={11} style={{ marginRight: "4px" }} />
                      {hook.has_signing_secret ? w.hmacBadge : w.noHmacBadge}
                    </span>
                    {hook.default_peer_id && <span className="badge mono">peer:{hook.default_peer_id}</span>}
                    {hook.default_model && <span className="badge mono">model:{hook.default_model}</span>}
                    {hook.allow_model_override && <span className="badge">{w.modelOverrideBadge}</span>}
                  </div>
                  <div style={{ fontSize: "11px", opacity: 0.65 }}>
                    {hook.last_triggered_at
                      ? `${w.lastTriggered}: ${formatDateTime(hook.last_triggered_at, resolvedLocale)}`
                      : w.neverTriggered}
                  </div>
                  <div style={{ display: "flex", flexWrap: "wrap", gap: "6px", marginTop: "auto" }}>
                    <button
                      type="button"
                      className="btn btn-sm btn-ghost"
                      onClick={() => void copyText(hook.id, fullUrl)}
                    >
                      {copiedKey === hook.id ? <Check size={13} /> : <Copy size={13} />}
                      <span>{copiedKey === hook.id ? w.copied : w.copyUrl}</span>
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm btn-ghost"
                      onClick={() => void handleRotateToken(hook)}
                    >
                      <KeyRound size={13} />
                      <span>{w.rotateToken}</span>
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm btn-ghost"
                      onClick={() =>
                        setInboundForm({
                          id: hook.id,
                          name: hook.name,
                          enabled: hook.enabled,
                          action: hook.action,
                          signing_secret: "",
                          default_peer_id: hook.default_peer_id ?? "",
                          default_room_id: hook.default_room_id ?? "",
                          default_cwd: hook.default_cwd ?? "",
                          default_model: hook.default_model ?? "",
                          allow_model_override: hook.allow_model_override,
                        })
                      }
                    >
                      <Pencil size={13} />
                    </button>
                    <button
                      type="button"
                      className="btn btn-sm btn-ghost"
                      aria-label={w.delete}
                      onClick={() => void handleDeleteInbound(hook.id)}
                    >
                      <Trash2 size={13} />
                    </button>
                  </div>
                </div>
              );
            })
          )}
        </div>
      )}
    </div>
  );
}
