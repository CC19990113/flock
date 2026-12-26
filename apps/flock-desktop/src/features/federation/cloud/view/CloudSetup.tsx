import { useId, useLayoutEffect, useRef, useState } from "react";
import { Cloud, KeyRound, RefreshCw } from "lucide-react";
import { api } from "../../../../api";
import { bridgeCommand, cloudDefaults, cloudTarget, cloudTokenRequest, type CloudKit } from "../../../../cloudKits";
import { Badge, Button, ConfirmDialog, Field } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop, useViewState, type LegacyPageProps } from "../../../../runtime";
import type { FederationStatusResponse } from "../../../../types";
import { reduceProvision, type ProvisionState } from "../model";
import { CopyButton, CredentialList, KitDelivery, type Delivery } from "./Delivery";
import { cloudMessages } from "./messages";
import { addressPlan, isCloudPeer, registrationFor, registrationIntent, runProvision } from "./provision";
import styles from "./CloudSetup.module.css";

export type CloudSetupProps = LegacyPageProps["federation"] & {
  onBusyChange?: (busy: boolean) => void;
};

type PanelProps = CloudSetupProps & { scopeId: number; status: FederationStatusResponse };
type Confirmation =
  | { kind: "issue"; url: string | null; registration: ReturnType<typeof registrationIntent> }
  | { kind: "save"; previous: string }
  | { kind: "revoke"; id: string; label: string; preview: string };

export function CloudSetup(props: CloudSetupProps) {
  const { scopeId } = useDesktop();
  const { t, resolvedLocale } = usePreferences();
  const m = cloudMessages[resolvedLocale];
  const { status } = props;
  const config = status?.config;
  const [failed, setFailed] = useState(false);
  if (!status || !config?.node_id || (config.external_url != null && typeof config.external_url !== "string") ||
      !Array.isArray(config.allowed_hosts) || config.allowed_hosts.some(host => typeof host !== "string") ||
      !Array.isArray(config.inbound_tokens) || config.inbound_tokens.some(item => !item?.id || !Array.isArray(item.scopes)) ||
      !Array.isArray(status.lan_urls) || status.lan_urls.some(url => typeof url !== "string")) {
    return (
      <div className={styles.actions}>
        <Badge tone="warning" role="status">{failed ? m.refreshFailed : m.noStatus}</Badge>
        <Button disabled={!props.online} onClick={() => {
          setFailed(false);
          void props.onRefresh().catch(() => setFailed(true));
        }}>{t.federation.refreshBtn}</Button>
      </div>
    );
  }
  return <CloudPanel key={scopeId + "/" + config.node_id} {...props} scopeId={scopeId} status={status} />;
}

function CloudPanel(props: PanelProps) {
  const { scopeId, status, peers, online, onSavePeer, onBusyChange } = props;
  const { config } = status;
  const { t, resolvedLocale } = usePreferences();
  const m = cloudMessages[resolvedLocale];
  const f = t.federation;
  const id = useId();
  const [state, publish] = useViewState<ProvisionState>("federation", ["cloud.provision", config.node_id],
    { phase: "idle", requestId: 0, scopeId });
  // Only the public summary ID used for DELETE must survive hiding the token.
  const [receiptId, setReceiptId] = useViewState<string | null>("federation", ["cloud.receipt", config.node_id], null);
  const [kit, setKit] = useState<CloudKit>(state.phase === "idle" ? "generic" : state.target.provider);
  const [name, setName] = useState(state.phase === "idle" ? "" : state.target.displayName);
  const [draft, setDraft] = useState<string | null>(null);
  const [delivery, setDelivery] = useState<Delivery | null>(null);
  const [confirm, setConfirm] = useState<Confirmation | null>(null);
  const [notice, setNotice] = useState<"saved" | "revoked" | "refreshFailed" | "changed" | null>(null);
  const [pending, setPending] = useState(false);
  const locked = useRef(false);
  const latest = useRef<PanelProps | null>(null);
  const focus = useRef<HTMLHeadingElement>(null);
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
  const obstacle = registration.kind === "conflict" ? fmt(m.conflict, { id: nodeId })
    : registration.kind === "unavailable" || (registration.kind === "save" && !onSavePeer) ? m.unavailable : null;
  const blocked = !online || busy;
  const canIssue = editable && !blocked && !obstacle && address.ready;
  const providers: Record<CloudKit, string> = {
    generic: f.genericCloudKit, "gptbots-tool": f.gptBotsTool,
    "gptbots-bridge": f.gptBotsBridge, "grok-bridge": f.grokBridge,
  };

  useLayoutEffect(() => {
    latest.current = props;
    return () => { latest.current = null; };
  }, [props]);

  useLayoutEffect(() => {
    if (!busy || !onBusyChange) return;
    onBusyChange(true);
    return () => onBusyChange(false);
  }, [busy, onBusyChange]);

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
    focus.current?.focus();
  }

  async function perform(action: Confirmation | { kind: "retry" }) {
    if (locked.current || busy) return;
    if (!latest.current?.online) throw new Error(m.offline);
    locked.current = true;
    setPending(true);
    setNotice(null);
    try {
      if (action.kind === "save") {
        if (!address.patch || (config.external_url ?? "") !== action.previous) throw new Error(m.changed);
        try {
          const result = await api.updateFederationConfig(address.patch);
          if ((result.external_url ?? null) !== address.patch.external_url) throw new Error();
        } catch {
          throw new Error(m.saveFailed);
        }
        // Keep the acknowledged draft until the status snapshot catches up.
        setDraft(address.patch.external_url ?? "");
        setNotice("saved");
      } else if (action.kind === "revoke") {
        if (!config.inbound_tokens.some(item => item.id === action.id)) throw new Error(m.changed);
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
        if (action.kind === "issue" && (!canIssue || !address.saved.ok ||
            address.saved.baseUrl !== action.url || intent !== action.registration)) {
          throw new Error(m.changed);
        }
        const event = action.kind === "retry"
          ? { ...key, type: "retryRegistration" as const }
          : { ...key, type: "start" as const, ...target, savedUrl: address.savedUrl, draftUrl: address.draftUrl };
        await runProvision(state, event, {
          publish,
          issue: api.createFederationToken,
          deliver: (id, token) => {
            setReceiptId(id);
            if (latest.current && action.kind === "issue") setDelivery({ token, baseUrl: action.url });
          },
          register: async original => {
            // A refresh, disconnect or scope change may have happened during issuance.
            const live = latest.current;
            if (!live?.online) throw new Error(m.offline);
            const plan = registrationFor(original, live.peers);
            if (plan.kind === "existing") return;
            if (plan.kind !== "save" || !live.onSavePeer) throw new Error(m.unavailable);
            if (action.kind === "issue" && plan.mode !== action.registration) throw new Error(m.changed);
            await live.onSavePeer(plan.profile);
          },
        });
      }
      setConfirm(null);
      if (action.kind === "retry") focus.current?.focus();
      await refresh();
    } finally {
      locked.current = false;
      setPending(false);
    }
  }

  useLayoutEffect(() => {
    if (draft !== null && draft === (config.external_url ?? "")) setDraft(null);
  }, [draft, config.external_url]);

  const showingResult = !editable && state.phase !== "issuing";
  const retry = state.phase === "registrationFailed";
  const message = state.phase === "registering" ? m.registering : retry ? m.partial : m.complete;
  const saveLabel = address.patch?.external_url === null ? m.clear : f.cloudUrlSaveBtn;
  const base = address.ready && address.saved.ok ? address.saved.baseUrl : null;
  const guide = command ?? (address.ready && address.saved.ok ? address.saved.schema : null)
    ?? (base && !tool ? fmt(f.cloudGuidePromptTemplate, { url: base }) : null);
  const invalid = !address.address.ok && address.address.reason === "invalid";
  const knownPeers = peers?.filter(isCloudPeer) ?? [];
  const guideLabel = command ? f.copyBridge : tool ? f.copyOpenApi : f.copyCloudGuideBtn;

  return (
    <section className={styles.setup} aria-label={m.setup}>
      <div className={styles.panel}>
        <div className={styles.row}>
          <h3 ref={focus} tabIndex={-1}><Cloud size={17} aria-hidden />{m.setup}</h3>
          <Button variant="ghost" disabled={blocked} onClick={() => {
            setNotice(null);
            void refresh();
          }}><RefreshCw size={14} aria-hidden />{f.refreshBtn}</Button>
        </div>
        {!online && <Badge tone="warning" role="status">{m.offline}</Badge>}
        {notice && <Badge tone={notice === "saved" || notice === "revoked" ? "success" : "warning"}
          role="status">{m[notice]}</Badge>}

        {showingResult ? (
          <>
            <div className={styles.identity}>
              <strong>{providers[provider]}</strong>
              <code dir="auto">{target.displayName}</code>
            </div>
            <div role={retry ? "alert" : "status"}>
              <Badge tone={retry ? "warning" : state.phase === "complete" ? "success" : "info"}>
                {fmt(message, { id: nodeId })}
              </Badge>
            </div>
            <KitDelivery state={state} delivery={delivery} />
            {retry && obstacle && <Badge tone="danger">{obstacle}</Badge>}
            {retry && intent === "normalize" && <p>{m.normalize}</p>}
            <div className={styles.actions}>
              {retry && <Button variant="primary" disabled={blocked || !!obstacle} onClick={() => {
                void perform({ kind: "retry" }).catch(() => setNotice("changed"));
              }}>{m.retry}</Button>}
              {retry && delivery ? (
                <Button disabled={busy} onClick={() => { setDelivery(null); focus.current?.focus(); }}>{m.hide}</Button>
              ) : (
                <Button disabled={busy} onClick={finish}>{retry ? m.abandon : delivery ? m.finish : m.done}</Button>
              )}
            </div>
          </>
        ) : (
          <>
            <div className={styles.fields}>
              <Field htmlFor={id + "-provider"} label={m.provider}>
                <select value={provider} disabled={busy} onChange={event => {
                  setKit(event.target.value as CloudKit);
                  setName("");
                }}>
                  {Object.entries(providers).map(([value, label]) => <option value={value} key={value}>{label}</option>)}
                </select>
              </Field>
              <Field htmlFor={id + "-name"} label={m.name} hint={fmt(f.tokenRemoteNodeBadgePrefix, { id: nodeId })}
                error={obstacle}>
                <input value={name} disabled={busy} placeholder={cloudDefaults[provider]}
                  autoComplete="off" onChange={event => setName(event.target.value)} />
              </Field>
            </div>
            {knownPeers.length > 0 && (
              <details className={styles.quick}>
                <summary>{f.cloudQuickFillPeerHint} {knownPeers.length}</summary>
                <div className={styles.actions}>
                  {knownPeers.map(peer => {
                    const value = peer.endpoint.kind === "cloud_pull" ? peer.endpoint.node_id?.trim() || peer.id : peer.id;
                    return <Button key={peer.id} disabled={busy} onClick={() => setName(value)}>{value}</Button>;
                  })}
                </div>
              </details>
            )}
            <p className={styles.hint}>{command ? f.bridgeIntro : tool ? f.gptBotsToolDesc : f.cloudKitCardDesc}</p>
            {command ? (
              <div className={styles.delivery}>
                <code>{command}</code>
                <p>{provider === "grok-bridge" ? f.grokHint : f.gptBotsHint}</p>
              </div>
            ) : (
              <div className={styles.address}>
                <Field htmlFor={id + "-address"} label={m.address}
                  hint={invalid ? undefined : tool ? f.gptBotsHttps : m.genericHint}
                  error={invalid ? (tool ? f.gptBotsHttps : m.genericHint) : undefined}>
                  <input value={address.input} onChange={event => { setDraft(event.target.value); setNotice(null); }}
                    disabled={busy} inputMode="url" autoComplete="off" spellCheck={false} placeholder={f.cloudUrlPlaceholder} />
                </Field>
                <Button disabled={blocked || !address.patch} onClick={() => {
                  setConfirm({ kind: "save", previous: config.external_url ?? "" });
                }}>{saveLabel}</Button>
              </div>
            )}
            {!command && !config.external_url && base && <p className={styles.hint}>{fmt(m.local, { url: base })}</p>}
            {!address.ready && !invalid && <p className={styles.hint}>{m.unsaved}</p>}
            {state.phase === "issueFailed" && <Badge tone="danger" role="alert">{m.issueFailed}</Badge>}
            <div className={styles.actions}>
              <Button variant="primary" disabled={!canIssue} busy={state.phase === "issuing"}
                onClick={() => setConfirm({ kind: "issue", url: base, registration: intent })}>
                <KeyRound size={14} aria-hidden />{state.phase === "issuing" ? f.cloudGeneratingKitBtn : f.cloudGenerateKitBtn}
              </Button>
              {guide && <CopyButton label={guideLabel} text={() => guide} />}
            </div>
          </>
        )}
      </div>
      <CredentialList tokens={config.inbound_tokens} disabled={blocked} onRevoke={item => {
        setConfirm({ kind: "revoke", id: item.id, label: item.label || item.id, preview: item.token_preview });
      }} />
      {confirm && (
        <ConfirmDialog open onOpenChange={open => { if (!open) setConfirm(null); }}
          busy={pending} destructive={confirm.kind === "revoke" || (confirm.kind === "save" && !address.input.trim())}
          returnFocusRef={pending ? focus : undefined}
          cancelLabel={f.cancelBtn}
          title={confirm.kind === "issue" ? m.issueTitle : confirm.kind === "save" ? saveLabel : f.confirmRevokeTokenTitle}
          confirmLabel={confirm.kind === "issue" ? f.cloudGenerateKitBtn : confirm.kind === "save" ? saveLabel : f.revokeTokenBtn}
          description={confirm.kind === "revoke" ? fmt(f.confirmRevokeTokenDesc, confirm)
            : confirm.kind === "save" ? (address.address.ok && address.address.host
              ? fmt(m.saveImpact, { url: address.address.baseUrl, host: address.address.host })
              : fmt(m.clearImpact, { url: confirm.previous }))
            : <div className={styles.summary}>
                <strong>{providers[provider]}</strong>
                <p>{fmt(m.issueImpact, { id: nodeId })}</p>
                {confirm.url && <code>{confirm.url}</code>}
                {confirm.registration === "existing" && <p>{m.existing}</p>}
                {confirm.registration === "normalize" && <p>{m.normalize}</p>}
                <span>{m.access}</span>
                <code>{cloudTokenRequest(target).scopes?.join(" · ")}</code>
              </div>}
          onConfirm={() => perform(confirm)}
        />
      )}
    </section>
  );
}
