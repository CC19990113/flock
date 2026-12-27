import { useId, useState } from "react";
import { Copy, Download, Link2 } from "lucide-react";
import { toast } from "sonner";
import { api, formatDateTime } from "../../../../api";
import { AsyncState, Badge, Button, ConfirmDialog, Field, ProgressBar } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import type { CreateFederationInviteResponse, FederationInviteSummary } from "../../../../types";
import type { Controller } from "./useFederation";
import styles from "./pair.module.css";

export function IrohModule({ c }: { c: Controller }) {
  const { status: s, f, m } = c;
  const [remove, setRemove] = useState(false);
  const installed = s.iroh_module_installed;
  const blocked = c.blocked || !!s.iroh_module_downloading;
  return (
    <section className={styles.panel} aria-label={f.irohAddressLabel}>
      <div className={styles.between}>
        <div className={styles.line}>
          <h2>Iroh</h2>
          <Badge tone={s.iroh_online ? "success" : "neutral"}>
            {s.iroh_online ? f.irohOnlineBadge : installed ? f.irohOfflineBadge : f.irohNotInstalledBadge}
          </Badge>
          {s.iroh_module_version && <code>v{s.iroh_module_version}</code>}
        </div>
        <div className={styles.line}>
          {!installed ?
            <Button disabled={blocked} onClick={() => void c.run(api.installIrohModule,
              res => toast.success(res.installed ? res.message : f.irohDownloadStartedToast))}>
              <Download size={15} aria-hidden />{f.irohDownloadBtn}
            </Button> : <>
              {s.iroh_module_update_available && <Button disabled={blocked} variant="primary"
                onClick={() => void c.run(api.updateFederationIrohModule, () => toast.success(f.irohUpdateStartedToast))}>
                {f.irohUpdateBtn} {s.iroh_module_latest_version}
              </Button>}
              <Button disabled={blocked} onClick={() => setRemove(true)}>{f.irohUninstallBtn}</Button>
            </>}
        </div>
      </div>
      {s.iroh_module_downloading && <ProgressBar aria-label={f.irohAddressLabel}
        value={s.iroh_module_download_progress ?? null} />}
      {!installed && <p>{f.irohNotInstalledHint}</p>}
      {s.iroh_url && <div className={styles.line}>
        <code className={styles.grow}>{s.iroh_url}</code>
        <Button onClick={() => void c.copy(s.iroh_url!)}>{f.copyIrohUrlBtn}</Button>
      </div>}
      {s.iroh_home_relay && <p>{f.irohHomeRelayLabel} · {s.iroh_home_relay}</p>}
      {s.iroh_error && <span className={styles.error}>{s.iroh_error}</span>}
      {s.iroh_module_download_error && <span className={styles.error}>{s.iroh_module_download_error}</span>}
      <ConfirmDialog open={remove} onOpenChange={setRemove} destructive busy={c.busy}
        title={f.irohUninstallBtn} description={m.uninstall} confirmLabel={f.irohUninstallBtn} cancelLabel={f.cancelBtn}
        onConfirm={async () => {
          if (blocked || !installed) throw new Error(m.changed);
          await c.run(api.uninstallIrohModule, () => {
            setRemove(false);
            toast.success(f.irohUninstalledToast);
          });
        }} />
    </section>
  );
}

export function Invites({ c }: { c: Controller }) {
  const { f, m, status, invites, locale } = c;
  const [label, setLabel] = useState("");
  const [code, setCode] = useState("");
  const [prefix, setPrefix] = useState("");
  const [generated, setGenerated] = useState<CreateFederationInviteResponse | null>(null);
  const [revoke, setRevoke] = useState<FederationInviteSummary | null>(null);
  const id = useId();
  const loopback = /^(127\.0\.0\.1|\[::1\]):/.test(status.bind_addr);
  const canCreate = status.iroh_module_installed || status.config.external_url || status.config.relay_url ||
    (status.config.enabled && !loopback && !!status.lan_urls.length);
  const active = (invites.resource.data ?? []).filter(i => !i.consumed && i.expires_at > Date.now());

  function generate() {
    if (!canCreate) return;
    void c.run(() => api.createFederationInvite({ label: label.trim() || undefined }), result => {
      setGenerated(result);
      setLabel("");
      void c.copy(result.invite_code);
    }, invites.readBack);
  }

  function connect() {
    if (!code.trim()) return;
    void c.run(() => api.connectFederationInvite({
      invite_code: code.trim(), peer_prefix: prefix.trim() || undefined,
    }), result => {
      setCode("");
      setPrefix("");
      toast.success(fmt(result.bidirectional ? f.inviteConnectedToast : f.inviteConnectedOneWayToast, {
        name: result.hub.display_name, count: result.synced_peers,
      }));
    }, invites.readBack);
  }

  return <section className={styles.panel} aria-label={m.connect}>
    <div className={styles.grid}>
      <form className={styles.stack} onSubmit={e => { e.preventDefault(); generate(); }}>
        <h2>{f.inviteCreateTitle}</h2>
        <p>{canCreate ? f.inviteCreateDesc : f.inviteNeedP2pHint}</p>
        <Field label={m.label} htmlFor={id + "-label"}>
          <input disabled={c.busy} value={label} onChange={e => setLabel(e.target.value)} placeholder={f.inviteLabelPlaceholder} />
        </Field>
        <Button type="submit" variant="primary" disabled={c.blocked || !canCreate}>
          <Link2 size={15} aria-hidden />{f.inviteGenerateBtn}
        </Button>
      </form>
      <form className={styles.stack} onSubmit={e => { e.preventDefault(); connect(); }}>
        <h2>{f.inviteRedeemTitle}</h2>
        <p>{f.inviteRedeemDesc}</p>
        <Field htmlFor={id + "-invite"} label={m.code}>
          <input disabled={c.busy} autoComplete="off" value={code} onChange={e => setCode(e.target.value)}
            placeholder={f.inviteCodePlaceholder} />
        </Field>
        <Field htmlFor={id + "-prefix"} label={m.prefix}>
          <input disabled={c.busy} value={prefix} onChange={e => setPrefix(e.target.value)}
            placeholder={f.invitePrefixPlaceholder} />
        </Field>
        <Button type="submit" disabled={c.blocked || !code.trim()}>{f.inviteConnectBtn}</Button>
      </form>
    </div>
    {generated && generated.summary.expires_at > Date.now() &&
      (c.busy || active.some(i => i.invite_id === generated.summary.invite_id)) &&
      <div className={styles.inset}>
        <strong>{f.inviteCreatedTitle}</strong>
        <p>{f.inviteCreatedHint}</p>
        <code>{generated.invite_code}</code>
        <Button onClick={() => void c.copy(generated.invite_code)}><Copy size={15} aria-hidden />{f.inviteCopyCodeBtn}</Button>
      </div>}
    {c.online && <AsyncState resource={invites.resource}>{() =>
      <div className={styles.flow}>
        <strong>{fmt(f.inviteActiveListTitle, { count: active.length })}</strong>
        {active.map(i => <div className={styles.row} key={i.invite_id}>
          <span>{i.label || f.inviteDefaultLabel} · {fmt(f.inviteExpiresAt, { time: formatDateTime(i.expires_at, locale) })}</span>
          <Button disabled={c.blocked || invites.resource.status !== "ready"} onClick={() => setRevoke(i)}>
            {f.inviteRevokeBtn}
          </Button>
        </div>)}
      </div>}
    </AsyncState>}
    {revoke && <ConfirmDialog open busy={c.busy} onOpenChange={open => { if (!open) setRevoke(null); }} destructive
      title={f.inviteRevokeBtn} description={<>{revoke.label || revoke.invite_id} · {m.revoke}</>}
      confirmLabel={f.inviteRevokeBtn} cancelLabel={f.cancelBtn}
      onConfirm={async () => {
        if (c.blocked || invites.resource.status !== "ready" || revoke.expires_at <= Date.now() ||
            !active.some(i => i.invite_id === revoke.invite_id)) throw new Error(m.changed);
        await c.run(() => api.revokeFederationInvite(revoke.invite_id), () => {
          if (generated?.summary.invite_id === revoke.invite_id) setGenerated(null);
          setRevoke(null);
          toast.info(f.inviteRevokedToast);
        }, invites.readBack);
      }} />}
  </section>;
}
