import { useId, useRef, useState } from "react";
import { KeyRound, Plus } from "lucide-react";
import { api, formatDateTime } from "../../../../api";
import { bridgeScopes, toolScopes } from "../../../../cloudKits";
import { Badge, Button, ConfirmDialog, Dialog, Field, UiSwitch } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import type { CreateFederationTokenResponse, FederationInboundTokenSummary } from "../../../../types";
import type { Controller } from "./useFederation";
import styles from "./pair.module.css";

export function Credentials({ c }: { c: Controller }) {
  const { f, m, status, locale } = c;
  const { config, hubs } = status;
  const [open, setOpen] = useState(false);
  const [label, setLabel] = useState("");
  const [remote, setRemote] = useState("");
  const [cloud, setCloud] = useState(false);
  const [workspace, setWorkspace] = useState(false);
  const [created, setCreated] = useState<CreateFederationTokenResponse | null>(null);
  const [revoke, setRevoke] = useState<FederationInboundTokenSummary | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const url = config.external_url || (status.iroh_online && status.iroh_url) || status.lan_urls[0] ||
    (/^(0\.0\.0\.0|\[::\]):/.test(status.bind_addr) ? "http://127.0.0.1:47200" : "http://" + status.bind_addr);
  const scopes = [
    ...(cloud ? [...toolScopes, ...bridgeScopes] : ["federation"]),
    ...(workspace ? ["federation:workspace:seed", "federation:workspace:fetch", "federation:workspace:submit"] : []),
  ];

  function issue() {
    if (created || !open) return;
    void c.run(() => api.createFederationToken({
      label: label.trim() || "remote-node",
      remote_node_id: remote.trim() || undefined,
      preset: cloud && workspace ? undefined : cloud ? "cloud_peer" : "full",
      scopes,
    }), result => {
      setCreated(result);
      setOpen(false);
    });
  }

  function fill(node: string, name: string) {
    setRemote(node);
    if (!label.trim()) setLabel(name);
  }

  return <section className={styles.panel} aria-label={f.tokensTitle}>
    <div className={styles.between}>
      <h2><KeyRound size={16} aria-hidden />{f.tokensTitle}</h2>
      <Button ref={trigger} variant="primary" disabled={c.blocked && !created} aria-disabled={!!created} onClick={() => {
        if (created) return;
        setLabel("");
        setRemote("");
        setCloud(false);
        setWorkspace(false);
        setOpen(true);
      }}>
        <Plus size={15} aria-hidden />{f.createTokenBtn}
      </Button>
    </div>
    {created && <div className={styles.inset}>
      <strong>{f.tokenCreatedTitle} · {created.summary.label}</strong>
      <p>{f.tokenCreatedHint}</p>
      <code>{created.token}</code>
      <div className={styles.line}>
        <Button onClick={() => void c.copy(created.token)}>{f.copyTokenBtn}</Button>
        <Button onClick={() => void c.copy(`flock federation add --name "${config.display_name || "Remote"}" --hub-url "${url}" --token "${created.token}"`)}>
          {f.copyConnectSnippetBtn}
        </Button>
        <Button onClick={() => void c.copy(fmt(f.cloudGuidePromptTemplate, { url }))}>{f.copyCloudGuideBtn}</Button>
        <Button onClick={() => setCreated(null)}>{m.hide}</Button>
      </div>
    </div>}
    {!config.inbound_tokens.length && <p>{f.noTokensHint}</p>}
    {config.inbound_tokens.map(token => <div key={token.id} className={styles.row}>
      <div className={styles.flow}>
        <div className={styles.line}>
          <strong>{token.label || token.id}</strong>
          <code>{token.token_preview}</code>
          {token.remote_node_id && <Badge>{fmt(f.tokenRemoteNodeBadgePrefix, { id: token.remote_node_id })}</Badge>}
        </div>
        <span className={styles.muted}>{formatDateTime(token.created_at, locale)} · {f.tokenScopesLabel} · {token.scopes.join(", ")}</span>
      </div>
      <Button variant="danger" disabled={c.blocked} onClick={() => setRevoke(token)}>{f.revokeTokenBtn}</Button>
    </div>)}
    <Dialog open={open} onOpenChange={setOpen} title={f.tokenModalTitle} busy={c.busy} returnFocusRef={trigger}
      footer={<>
        <Button disabled={c.busy} onClick={() => setOpen(false)}>{f.cancelBtn}</Button>
        <Button type="submit" form={id} variant="primary" busy={c.busy} disabled={!c.online}>{f.createTokenBtn}</Button>
      </>}>
      <form id={id} onSubmit={e => { e.preventDefault(); issue(); }}>
        <fieldset className={styles.stack} disabled={c.busy}>
          <Field label={f.tokenLabelLabel} htmlFor={id + "-label"}>
            <input value={label} placeholder={f.tokenLabelPlaceholder} onChange={e => setLabel(e.target.value)} />
          </Field>
          <Field label={f.tokenRemoteNodeLabel} htmlFor={id + "-remote"}>
            <input value={remote} placeholder={f.tokenRemoteNodePlaceholder} onChange={e => setRemote(e.target.value)} />
          </Field>
          {hubs.some(h => h.remote_node_id) && <div className={styles.line}>
            <span>{f.tokenQuickFillNodeHint}</span>
            {hubs.map(h => h.remote_node_id && <Button key={h.id} onClick={() => fill(h.remote_node_id!, h.display_name)}>
              {h.display_name}
            </Button>)}
          </div>}
          {c.props.peers?.filter(p => p.endpoint.kind === "cloud_pull" || p.harness_kind === "cloud").map(p =>
            <Button key={p.id} onClick={() => {
              fill(p.endpoint.kind === "cloud_pull" ? p.endpoint.node_id || p.id : p.id, p.display_name);
              setCloud(true);
            }}>{f.cloudQuickFillPeerHint} {p.display_name}</Button>)}
          <Field label={f.tokenScopePresetLabel} htmlFor={id + "-scope"}
            hint={cloud ? f.tokenScopePresetCloudPeerDesc : f.tokenScopePresetFullDesc}>
            <select value={cloud ? "cloud_peer" : "full"} onChange={e => setCloud(e.target.value === "cloud_peer")}>
              <option value="full">{f.tokenScopePresetFull}</option>
              <option value="cloud_peer">{f.tokenScopePresetCloudPeer}</option>
            </select>
          </Field>
          <div className={styles.row}>
            <label htmlFor={id + "-workspace"}>{f.workspaceTokenGrantScopesLabel}</label>
            <UiSwitch id={id + "-workspace"} checked={workspace} onCheckedChange={setWorkspace} />
          </div>
          <p>{f.workspaceTokenGrantScopesDesc}</p>
          <code>{scopes.join(", ")}</code>
        </fieldset>
      </form>
    </Dialog>
    {revoke && <ConfirmDialog open busy={c.busy} destructive title={f.confirmRevokeTokenTitle}
      description={fmt(f.confirmRevokeTokenDesc, { label: revoke.label || revoke.id, preview: revoke.token_preview })}
      onOpenChange={value => { if (!value) setRevoke(null); }} confirmLabel={f.revokeTokenBtn} cancelLabel={f.cancelBtn}
      onConfirm={async () => {
        if (c.blocked || !config.inbound_tokens.some(t => t.id === revoke.id && t.token_preview === revoke.token_preview)) {
          throw new Error(m.changed);
        }
        await c.run(() => api.deleteFederationToken(revoke.id), () => {
          if (created?.summary.id === revoke.id) setCreated(null);
          setRevoke(null);
        });
      }} />}
  </section>;
}
