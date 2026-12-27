import { useId } from "react";
import { Copy, KeyRound, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { formatDateTime } from "../../../../api";
import { bridgeCommand } from "../../../../cloudKits";
import { Badge, Button } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import type { FederationInboundTokenSummary } from "../../../../types";
import { validateProviderUrl, type ProvisionState } from "../model";
import { cloudMessages } from "./messages";
import styles from "./CloudSetup.module.css";

async function copyText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const previous = document.activeElement;
    const field = document.createElement("textarea");
    field.className = styles.clipboard;
    field.value = text;
    document.body.appendChild(field);
    try {
      field.select();
      return document.execCommand("copy");
    } catch {
      return false;
    } finally {
      field.value = "";
      field.remove();
      if (previous instanceof HTMLElement) previous.focus({ preventScroll: true });
    }
  }
}

export function CopyButton({ label, text }: { label: string; text: () => string }) {
  const { t, resolvedLocale } = usePreferences();
  return (
    <Button onClick={async () => {
      if (await copyText(text())) toast.success(t.federation.copiedToast);
      else toast.error(cloudMessages[resolvedLocale].copyFailed);
    }}>
      <Copy size={14} aria-hidden />{label}
    </Button>
  );
}

// Only the mounted panel owns this one-time response. Never pass it to view
// state, notifications, the peer API or the provider's guide/schema.
export type Delivery = { token: string; baseUrl: string | null };

export function KitDelivery({ state, delivery }: {
  state: Exclude<ProvisionState, { phase: "idle" }>;
  delivery: Delivery | null;
}) {
  const { t, resolvedLocale } = usePreferences();
  const f = t.federation;
  const m = cloudMessages[resolvedLocale];
  if (!delivery) return <p className={styles.hint}>{m.hidden}</p>;
  const { provider, nodeId } = state.target;
  const { baseUrl, token } = delivery;
  const command = bridgeCommand(provider, nodeId);
  const address = validateProviderUrl(provider, baseUrl, nodeId);
  const schema = address.ok ? address.schema : null;
  const skill = provider === "generic" && baseUrl ? baseUrl + "/api/v1/federation/skill" : null;
  return (
    <div className={styles.delivery}>
      <p>{command ? f.bridgeTokenHint : f.cloudKitCreatedHint}</p>
      {baseUrl && <code>{baseUrl}</code>}
      {command && <code>{command}</code>}
      {skill && <code>{m.skill} · {skill}</code>}
      <strong>{m.token}</strong>
      <code className={styles.secret} dir="ltr">{token}</code>
      <div className={styles.actions}>
        <CopyButton label={f.copyTokenBtn} text={() => token} />
        {skill && <CopyButton label={f.cloudCopyFullKitBtn} text={() => [
          "Base URL: " + baseUrl, "Node ID: " + nodeId, "Bearer Token: " + token, "Skill URL: " + skill,
        ].join("\n")} />}
        {skill && baseUrl && <CopyButton label={f.copyCloudGuideBtn}
          text={() => fmt(f.cloudGuidePromptTemplate, { url: baseUrl })} />}
        {schema && <CopyButton label={f.copyOpenApi} text={() => schema} />}
        {command && <CopyButton label={f.copyBridge} text={() => command} />}
      </div>
    </div>
  );
}

export function CredentialList({ tokens, disabled, onRevoke }: {
  tokens: FederationInboundTokenSummary[];
  disabled: boolean;
  onRevoke: (item: FederationInboundTokenSummary) => void;
}) {
  const { t, resolvedLocale } = usePreferences();
  const f = t.federation;
  const titleId = useId();
  const cloud = tokens.filter(item => item.scopes?.length && !item.scopes.includes("federation"));
  return (
    <section className={styles.panel} aria-labelledby={titleId}>
      <h3 id={titleId}><KeyRound size={16} aria-hidden />{f.cloudTokensTitle} · {cloud.length}</h3>
      {!cloud.length ? <p className={styles.hint}>{f.cloudNoTokensHint}</p> : (
        <ul className={styles.list}>
          {cloud.map(item => (
            <li key={item.id} className={styles.credential}>
              <div className={styles.identity}>
                <strong dir="auto">{item.label || item.id}</strong>
                <code>{item.token_preview}</code>
                <span className={styles.hint}>{formatDateTime(item.created_at, resolvedLocale)}</span>
                {item.remote_node_id && <Badge>{fmt(f.tokenRemoteNodeBadgePrefix, { id: item.remote_node_id })}</Badge>}
                <details className={styles.scopes}>
                  <summary>{f.tokenScopesLabel} · {item.scopes.length}</summary>
                  <code>{item.scopes.join(" · ")}</code>
                </details>
              </div>
              <Button variant="danger" disabled={disabled} onClick={() => onRevoke(item)}
                aria-label={f.revokeTokenBtn + " " + (item.label || item.id)}>
                <Trash2 size={14} aria-hidden />{f.revokeTokenBtn}
              </Button>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
