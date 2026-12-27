import { useId, useLayoutEffect, useRef, useState } from "react";
import { BookOpen } from "lucide-react";
import { Badge, Button, Dialog, Field, Segmented, UiSwitch } from "../../../../components/ui";
import type { FederationListenMode, IrohRelayMode } from "../../../../types";
import { networkFields, type NetworkDraft } from "./state";
import type { Controller } from "./useFederation";
import styles from "./pair.module.css";

const guidePref = "flock.desktop.federationGuideOpen.v1";

function Guide({ c: { f, status } }: { c: Controller }) {
  const [mode, setMode] = useState<"iroh" | "lan" | "tunnel">("iroh");
  const [open, setOpen] = useState(() => {
    try {
      const saved = window.localStorage.getItem(guidePref);
      if (saved != null) return saved === "1";
    } catch { /* Optional preference. */ }
    return !status.hubs.length;
  });
  const steps = mode === "iroh" ? f.guideModeIrohSteps : mode === "lan" ? f.guideModeLanSteps : f.guideModeTunnelSteps;
  return <section className={styles.panel}>
    <div className={styles.between}>
      <h2><BookOpen size={16} aria-hidden />{f.guideTitle}</h2>
      <Button aria-expanded={open} onClick={() => {
        setOpen(!open);
        try { window.localStorage.setItem(guidePref, open ? "0" : "1"); } catch { /* Optional preference. */ }
      }}>{open ? f.guideBtnHide : f.guideBtnShow}</Button>
    </div>
    {open && <>
      <p>{f.guideSubtitle}</p>
      <Segmented<"iroh" | "lan" | "tunnel"> aria-label={f.guideTitle} value={mode} onValueChange={setMode} items={[
        { value: "iroh", label: f.guideModeIrohTab },
        { value: "lan", label: f.guideModeLanTab },
        { value: "tunnel", label: f.guideModeTunnelTab },
      ]} />
      <p>{mode === "iroh" ? f.guideModeIrohSummary : mode === "lan" ? f.guideModeLanSummary : f.guideModeTunnelSummary}</p>
      <ol className={styles.stack}>
        {steps.map(step => <li key={step.title}><strong>{step.title}</strong><p>{step.detail}</p></li>)}
      </ol>
      <strong>{f.guideUsageTitle}</strong>
      {f.guideUsageItems.map(item => <p key={item.label}>{item.label} · {item.detail}</p>)}
      <p>{f.guideSecurityNote}</p>
    </>}
  </section>;
}

export function Network({ c }: { c: Controller }) {
  const { f, m, status } = c;
  const original = networkFields(status.config);
  const values = { ...original, ...c.changes };
  const id = useId();
  const [confirm, setConfirm] = useState(false);
  const form = useRef<HTMLFormElement>(null);
  useLayoutEffect(() => {
    if (!c.dirty) setConfirm(false);
    // Radix restores focus after close. Keep the selected tab through that render:
    // focusing the attempted tab would trigger its automatic activation again.
    if (c.leaving) {
      c.activeTab.current = form.current?.closest(".page-scroll")
        ?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]') ?? null;
    } else if (confirm) {
      // A direct save should return to its own opener, even after a cancelled switch.
      c.activeTab.current = null;
    }
  }, [c.dirty, c.leaving, c.activeTab, confirm]);
  const invalid = !values.display_name.trim();
  const toggles = [
    ["enabled", f.enabledLabel, f.enabledDesc],
    ["discoverable", f.discoverableLabel, f.discoverableDesc],
    ["allow_lan_pairing", f.allowLanPairingLabel, f.allowLanPairingDesc],
    ["allow_any_tunnel_host", f.allowAnyTunnelHostLabel, f.allowAnyTunnelHostDesc],
    ["allow_remote_verify_cmd", f.allowRemoteVerifyLabel, f.allowRemoteVerifyDesc],
    ["iroh_enabled", f.irohEnabledLabel, f.irohEnabledDesc],
  ] as const;
  const labels: Record<keyof NetworkDraft, string> = {
    display_name: f.displayNameLabel, allowed_hosts: f.allowedHostsLabel, external_url: f.externalUrlLabel,
    listen_mode: f.listenModeLabel, enabled: f.enabledLabel, discoverable: f.discoverableLabel,
    allow_lan_pairing: f.allowLanPairingLabel, allow_any_tunnel_host: f.allowAnyTunnelHostLabel,
    allow_remote_verify_cmd: f.allowRemoteVerifyLabel, iroh_enabled: f.irohEnabledLabel,
    iroh_relay_mode: f.irohRelayModeLabel, iroh_custom_relay_url: f.irohCustomRelayUrlLabel,
  };

  function edit<K extends keyof NetworkDraft>(key: K, value: NetworkDraft[K]) {
    c.setChanges(prev => {
      const next = { ...prev, [key]: value };
      if (original[key] === value) delete next[key];
      return next;
    });
  }

  function close() {
    setConfirm(false);
    c.setLeaving(null);
    c.setHubId(null);
  }

  return <>
    <form ref={form} className={styles.panel} onSubmit={e => { e.preventDefault(); if (!c.blocked && c.dirty) setConfirm(true); }}>
      <div className={styles.between}>
        <h2>{f.localCardTitle}</h2>
        <Button type="submit" variant="primary" disabled={c.blocked || invalid || !c.dirty}>{f.saveConfigBtn}</Button>
      </div>
      <p>{f.localCardDesc}</p>
      <div className={styles.line}>
        <code>{f.nodeIdLabel} · {status.config.node_id}</code>
        <code>{f.bindAddrLabel} · {status.bind_addr}</code>
        {status.lan_urls.map(url => <Button key={url} onClick={() => void c.copy(url)}>{m.copyAddress} · {url}</Button>)}
      </div>
      <div className={styles.grid}>
        <Field htmlFor={id + "-name"} label={f.displayNameLabel}>
          <input value={values.display_name} required onChange={e => edit("display_name", e.target.value)} />
        </Field>
        <Field htmlFor={id + "-mode"} label={f.listenModeLabel}>
          <select value={values.listen_mode} onChange={e => edit("listen_mode", e.target.value as FederationListenMode)}>
            <option value="loopback_only">{f.listenLoopback}</option>
            <option value="lan_all_interfaces">{f.listenLan}</option>
          </select>
        </Field>
      </div>
      {(original.listen_mode !== values.listen_mode || (original.enabled && original.listen_mode === "lan_all_interfaces" &&
        /^(127\.0\.0\.1|\[::1\]):/.test(status.bind_addr))) && <Badge tone="warning">{f.restartRequiredHint}</Badge>}
      {toggles.map(([key, title, desc]) => <div className={styles.row} key={key}>
        <div className={styles.grow}>
          <label htmlFor={id + key}>{title}</label>
          <p>{desc}</p>
        </div>
        <UiSwitch id={id + key} checked={values[key]} onCheckedChange={value => edit(key, value)} />
      </div>)}
      <div className={styles.grid}>
        <Field htmlFor={id + "-url"} label={f.externalUrlLabel}>
          <input value={values.external_url} placeholder={f.externalUrlPlaceholder} onChange={e => edit("external_url", e.target.value)} />
        </Field>
        <Field htmlFor={id + "-hosts"} label={f.allowedHostsLabel}>
          <input value={values.allowed_hosts} placeholder={f.allowedHostsPlaceholder} onChange={e => edit("allowed_hosts", e.target.value)} />
        </Field>
        <Field htmlFor={id + "-relay"} label={f.irohRelayModeLabel}>
          <select value={values.iroh_relay_mode} onChange={e => edit("iroh_relay_mode", e.target.value as IrohRelayMode)}>
            <option value="default">{f.irohRelayDefault}</option>
            <option value="custom">{f.irohRelayCustom}</option>
            <option value="disabled">{f.irohRelayDisabled}</option>
          </select>
        </Field>
        {values.iroh_relay_mode === "custom" && <Field htmlFor={id + "-custom"} label={f.irohCustomRelayUrlLabel}>
          <input value={values.iroh_custom_relay_url} placeholder={f.irohCustomRelayUrlPlaceholder}
            onChange={e => edit("iroh_custom_relay_url", e.target.value)} />
        </Field>}
      </div>
      {c.dirty && <div className={styles.between}>
        <Badge tone="warning">{m.dirty}</Badge>
        <Button disabled={c.busy} onClick={() => c.setChanges({})}>{m.discard}</Button>
      </div>}
      <Dialog open={c.dirty && (confirm || !!c.leaving)} title={m.dirty} busy={c.busy}
        returnFocusRef={c.activeTab}
        onOpenChange={open => { if (!open) close(); }}
        footer={<>
          <Button disabled={c.busy} onClick={close}>{m.stay}</Button>
          {c.leaving && <Button variant="danger" disabled={c.busy} onClick={c.finishChanges}>{m.discard}</Button>}
          <Button variant="primary" disabled={c.blocked || invalid} busy={c.busy} onClick={() => void c.saveNetwork()}>
            {c.leaving ? m.save : f.saveConfigBtn}
          </Button>
        </>}>
        <div className={styles.stack}>
          <strong>{status.config.display_name} · {m.changedFields}</strong>
          {c.leaving && <p>{m.leave}</p>}
          {(Object.keys(c.changes) as (keyof NetworkDraft)[]).map(key =>
            <div key={key}>{labels[key]} · {typeof values[key] === "boolean"
              ? (values[key] ? m.on : m.off) : values[key] || "—"}</div>)}
          <p>{f.guideSecurityNote}</p>
        </div>
      </Dialog>
    </form>
    <Guide c={c} />
  </>;
}
