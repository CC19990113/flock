import { useId, useRef, useState } from "react";
import { ArrowUpRight, ChevronRight, Plus } from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../../../../api";
import { Badge, Button, ConfirmDialog, Dialog, Drawer, Field, Toolbar, UiSwitch } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import type { RemoteHubSummary } from "../../../../types";
import { linkedMembers } from "./state";
import type { Controller } from "./useFederation";
import styles from "./pair.module.css";

type HubProps = { c: Controller; hub: RemoteHubSummary };

function HubStatus({ hub, c: { f } }: HubProps) {
  return <Badge tone={!hub.enabled ? "neutral" : hub.online ? "success" : "danger"}>
    {!hub.enabled ? f.hubDisabled : hub.online ? f.hubOnline : f.hubOffline}
  </Badge>;
}

export function HubEditor({ c, hub }: { c: Controller; hub?: RemoteHubSummary }) {
  const { f, m } = c;
  const [editing, setEditing] = useState<RemoteHubSummary | "new" | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const form = useId();
  const [enabled, setEnabled] = useState(true);
  const [sync, setSync] = useState(true);
  const original = editing === "new" ? undefined : editing;
  const changed = original && (!hub || hub.url !== original.url || hub.peer_prefix !== original.peer_prefix ||
    hub.remote_node_id !== original.remote_node_id || hub.display_name !== original.display_name ||
    hub.enabled !== original.enabled || hub.auto_sync_peers !== original.auto_sync_peers ||
    hub.token_preview !== original.token_preview || JSON.stringify(hub.fallback_urls) !== JSON.stringify(original.fallback_urls));

  function submit(data: FormData) {
    if (changed || !editing) return;
    const text = (key: string) => String(data.get(key) ?? "").trim();
    const token = text("credential");
    const patch = {
      display_name: text("name") || "Remote Hub", url: text("url"),
      fallback_urls: text("fallback").split(/[\n,]+/).map(s => s.trim()).filter(Boolean),
      peer_prefix: text("prefix") || undefined, enabled, auto_sync_peers: sync,
    };
    if (!patch.url || (!original && !token)) return;
    void c.run(() => original
      ? api.updateRemoteHub(original.id, { ...patch, ...(token ? { auth_token: token } : {}) })
      : api.createRemoteHub({ ...patch, auth_token: token }), () => {
      setEditing(null);
      toast.success(f.hubSavedToast);
    });
  }

  return <>
    <Button ref={trigger} disabled={c.blocked} onClick={() => {
      setEnabled(hub?.enabled ?? true);
      setSync(hub?.auto_sync_peers ?? true);
      setEditing(hub ?? "new");
    }}>
      {!hub && <Plus size={15} aria-hidden />}{hub ? f.editHubBtn : f.addManualHubBtn}
    </Button>
    <Dialog open={editing !== null} busy={c.busy} returnFocusRef={trigger}
      onOpenChange={open => { if (!open) setEditing(null); }}
      title={original ? fmt(f.hubModalEditTitle, { name: original.display_name }) : f.hubModalAddTitle}
      footer={<>
        <Button disabled={c.busy} onClick={() => setEditing(null)}>{f.cancelBtn}</Button>
        <Button type="submit" form={form} variant="primary" busy={c.busy}
          disabled={!c.online || !!changed}>{f.saveHubBtn}</Button>
      </>}>
      <form id={form} onSubmit={e => { e.preventDefault(); submit(new FormData(e.currentTarget)); }}>
        <fieldset className={styles.stack} disabled={c.busy}>
          {changed && <span role="alert" className={styles.error}>{m.changed}</span>}
          <Field label={f.hubNameLabel} htmlFor={form + "-name"}>
            <input name="name" defaultValue={original?.display_name} />
          </Field>
          <Field label={f.hubUrlLabel} htmlFor={form + "-url"}>
            <input name="url" required pattern=".*\S.*" defaultValue={original?.url} />
          </Field>
          <Field label={f.hubFallbackUrlsLabel} htmlFor={form + "-fallback"}>
            <textarea name="fallback" rows={2} defaultValue={original?.fallback_urls.join("\n")}
              placeholder={f.hubFallbackUrlsPlaceholder} />
          </Field>
          <Field label={f.hubTokenLabel} htmlFor={form + "-credential"}>
            <input type="password" autoComplete="new-password" name="credential" required={!original}
              placeholder={original ? f.hubTokenKeepPlaceholder : "flk_fed_…"} />
          </Field>
          <Field label={f.hubPrefixLabel} htmlFor={form + "-prefix"}>
            <input name="prefix" defaultValue={original?.peer_prefix} />
          </Field>
          <div className={styles.row}>
            <label htmlFor={form + "-enabled"}>{m.enabled}</label>
            <UiSwitch id={form + "-enabled"} checked={enabled} onCheckedChange={setEnabled} />
          </div>
          <div className={styles.row}>
            <label htmlFor={form + "-sync"}>{f.hubAutoSyncLabel}</label>
            <UiSwitch id={form + "-sync"} checked={sync} onCheckedChange={setSync} />
          </div>
        </fieldset>
      </form>
    </Dialog>
  </>;
}

export function HubInspector({ c, hub }: HubProps) {
  const { m, f } = c;
  const [deleting, setDeleting] = useState<RemoteHubSummary | null>(null);
  const members = linkedMembers(c.props.peers ?? [], hub.id);
  const transport = hub.transport_kind === "iroh_direct" ? f.transportIrohDirect
    : hub.transport_kind === "iroh_relay" ? f.transportIrohRelay
    : hub.transport_kind === "wss-relay" ? f.transportWssRelay
    : hub.transport_kind === "ws" ? f.transportWs : hub.transport_kind;

  function probe(sync: boolean) {
    void c.run(() => sync ? api.syncRemoteHub(hub.id) : api.testRemoteHub(hub.id), result => {
      if (!result.ok) toast.error(fmt(f.testFailedToast, { err: result.error || f.hubOffline }));
      else toast.success(fmt(f.testSuccessToast, {
        url: result.connected_url ?? hub.url, ms: result.latency_ms ?? "–", count: result.remote_peers.length,
      }));
    });
  }

  return <div className={styles.stack}>
    <div className={styles.line}>
      <HubStatus hub={hub} c={c} />
      <Badge>{hub.mode === "paired" ? f.hubModePaired : f.hubModeManual}</Badge>
      {hub.os && <Badge>{hub.os}</Badge>}
      {transport && <Badge>{transport}</Badge>}
      {hub.latency_ms != null && <Badge>{fmt(f.hubLatency, { ms: hub.latency_ms })}</Badge>}
    </div>
    <div className={styles.flow}>
      <code>{hub.remote_node_id || hub.id}</code>
      <span>{f.hubPrefixLabel} · {hub.peer_prefix}:*</span>
      {hub.last_seen_at != null && <time>{formatDateTime(hub.last_seen_at, c.locale)}</time>}
      {hub.last_error && <div className={styles.error}>{hub.last_error}</div>}
    </div>
    <Toolbar aria-label={m.inspect}>
      <Button disabled={c.blocked} onClick={() => probe(false)}>{f.testBtn}</Button>
      <Button disabled={c.blocked} onClick={() => probe(true)}>{f.syncBtn}</Button>
      <HubEditor c={c} hub={hub} />
      <Button variant="danger" disabled={c.blocked} onClick={() => setDeleting(hub)}>{f.deleteBtn}</Button>
    </Toolbar>
    <div className={styles.flow}>
      <strong>{m.routes}</strong>
      {Array.from(new Set([hub.connected_url, hub.url, ...hub.fallback_urls])).map(url =>
        url && <code key={url}>{url}</code>)}
      {hub.token_preview && <code>{hub.token_preview}</code>}
    </div>
    <strong>{m.members} · {members.length}</strong>
    {members.map(peer => <div className={styles.row} key={peer.id}>
      <span>{peer.display_name} · @{peer.id}</span>
      <Button disabled={c.busy} onClick={() => c.navigate({ tab: "roster", peerId: peer.id })}>
        {m.members}<ArrowUpRight size={14} aria-hidden />
      </Button>
    </div>)}
    {hub.remote_peers.map(peer => <div className={styles.line} key={peer.id}>
      <code>{hub.peer_prefix}:{peer.id}</code>
      <Badge tone={peer.online ? "success" : "neutral"}>{peer.online ? f.hubOnline : f.hubOffline}</Badge>
    </div>)}
    <ConfirmDialog open={!!deleting} title={f.confirmDeleteHubTitle} busy={c.busy} destructive
      description={fmt(f.confirmDeleteHubDesc, { name: deleting?.display_name ?? "" })}
      confirmLabel={f.deleteBtn} cancelLabel={f.cancelBtn} onOpenChange={open => { if (!open) setDeleting(null); }}
      onConfirm={async () => {
        if (!deleting || c.blocked || deleting.id !== hub.id || deleting.remote_node_id !== hub.remote_node_id ||
            deleting.url !== hub.url || deleting.display_name !== hub.display_name) throw new Error(m.changed);
        await c.run(() => api.deleteRemoteHub(hub.id), () => {
          c.setHubId(null);
          toast.success(f.hubDeletedToast);
        });
      }} />
  </div>;
}

export function HubDirectory({ c, classic = false }: { c: Controller; classic?: boolean }) {
  const { status: { hubs }, f, m } = c;
  const selected = hubs.find(h => h.id === c.hubId);
  return <section className={styles.panel} aria-label={m.nodes}>
    <div className={styles.between}>
      <h2>{fmt(f.remoteHubsTitle, { count: hubs.length })}</h2>
      <HubEditor c={c} />
    </div>
    {!hubs.length && <p>{f.remoteHubsEmpty}</p>}
    {hubs.map(hub => classic
      ? <div key={hub.id} className={styles.inset}>
        <strong>{hub.display_name}</strong>
        <HubInspector c={c} hub={hub} />
      </div>
      : <button key={hub.id} className={styles.hub} type="button" onClick={() => c.setHubId(hub.id)}>
        <span className={styles.grow}>
          <strong>{hub.display_name}</strong>
          <span className={styles.muted}>{hub.peer_prefix}:* · {hub.connected_url || hub.url}</span>
          {hub.last_error && <span className={styles.error}>{hub.last_error}</span>}
        </span>
        <HubStatus c={c} hub={hub} />
        <ChevronRight size={16} aria-hidden />
      </button>)}
    <Drawer open={!!c.hubId} busy={c.busy} title={selected?.display_name ?? m.inspect}
      onOpenChange={open => { if (!open) c.setHubId(null); }}>
      {selected ? <HubInspector c={c} key={selected.id} hub={selected} /> : <p role="status">{m.missing}</p>}
    </Drawer>
  </section>;
}
