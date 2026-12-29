import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Cloud, ExternalLink, HardDrive, Laptop, RefreshCw, Settings2 } from "lucide-react";
import { Badge, Button, Tabs, Toolbar } from "../../../../components/ui";
import { handleExternalLinkClick } from "../../../../lib/externalUrl";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop } from "../../../../runtime";
import type { FederationStatusResponse } from "../../../../types";
import { CloudSetup } from "../../cloud/view";
import { WorkspaceStorage } from "../../storage/view";
import { Credentials } from "./Credentials";
import { HubDirectory, HubEditor } from "./Hubs";
import { Invites, IrohModule } from "./Invites";
import { Network } from "./Network";
import { PairDiscovery, PairQueue } from "./PairQueue";
import { pairMessages } from "./messages";
import { checkStatus } from "./state";
import { useFederation, type Controller, type FederationPageProps, type ReadyProps } from "./useFederation";
import styles from "./pair.module.css";

export function FederationBoundary({ props, children }: {
  props: FederationPageProps;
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
  } catch { /* Keep the last successful snapshot for this node, read-only. */ }
  useLayoutEffect(() => {
    if (valid) previous.current = { scope: scopeId, status: valid };
  }, [scopeId, valid]);
  const last = previous.current;
  const status = valid ?? (last?.scope === scopeId && (!props.status?.config?.node_id ||
    props.status.config.node_id === last.status.config.node_id) ? last.status : null);
  const connected = props.online && online;
  async function retry() {
    setWaiting(true);
    try { await props.onRefresh(); } catch { /* The unavailable state remains visible. */ }
    finally { setWaiting(false); }
  }
  return (
    <div className={`page-scroll ${styles.page}`}>
      {!valid && <div role="alert" className={styles.line}>
        <Badge tone="warning">{waiting ? m.loading : props.status ? m.invalid : m.unavailable}</Badge>
        <Button disabled={!connected} busy={waiting} onClick={() => void retry()}>{f.refreshBtn}</Button>
      </div>}
      {status && <div key={scopeId + "/" + status.config.node_id} className={styles.stack}>
        {!connected && <Badge tone="warning" role="status">{m.offline}</Badge>}
        {status.bind_error && <div role="alert" className={styles.error}>{status.bind_error}</div>}
        {children({ ...props, online: connected && !!valid, status })}
      </div>}
    </div>
  );
}

export function ConnectionSummary({ c }: { c: Controller }) {
  const { status: s, f } = c;
  const { resolvedLocale } = usePreferences();
  const zh = resolvedLocale === "zh-CN";
  return <Toolbar aria-label={c.m.local} className={styles.line}>
    <strong className={styles.grow}>{s.config.display_name}</strong>
    <Badge tone={s.config.enabled ? "success" : "neutral"}>{s.config.enabled ? f.statusEnabledBadge : f.statusDisabledBadge}</Badge>
    <Badge tone={s.iroh_online ? "success" : "neutral"}>
      {s.iroh_online ? f.irohOnlineBadge : s.iroh_module_installed ? f.irohOfflineBadge : f.irohNotInstalledBadge}
    </Badge>
    <a
      className={styles.docsLink}
      href={zh
        ? "https://cc19990113.github.io/flock/docs/federation/iroh-and-relay/"
        : "https://cc19990113.github.io/flock/docs/en/federation/iroh-and-relay/"}
      target="_blank"
      rel="noopener noreferrer"
      onClick={handleExternalLinkClick}
    >
      <ExternalLink size={12} aria-hidden />
      <span>{zh ? "Iroh 与盲中继文档" : "Iroh & Relay Docs"}</span>
    </a>
    <Button disabled={c.blocked} busy={c.refreshing} onClick={() => void c.refresh()}>
      <RefreshCw size={15} aria-hidden />{f.refreshBtn}
    </Button>
  </Toolbar>;
}

export function Advanced({ c }: { c: Controller }) {
  return <div className={styles.stack}>
    <div className={styles.line}><HubEditor c={c} /></div>
    <Network c={c} />
    <Credentials c={c} />
  </div>;
}

function Connections(props: ReadyProps) {
  const c = useFederation(props);
  const count = c.queue.filter(row => row.needsDecision).length;
  const { f, m } = c;
  const root = useRef<HTMLDivElement>(null);
  const previous = useRef(c.section);
  useEffect(() => {
    if (c.section === previous.current) return;
    previous.current = c.section;
    const pane = root.current?.closest(".page-scroll");
    if (pane) pane.scrollTop = 0;
  }, [c.section]);
  return <>
    <ConnectionSummary c={c} />
    <div ref={root} data-federation="connections">
      <Tabs value={c.section} onValueChange={c.switchSection} aria-label={m.nodes} items={[
        {
          value: "computers", label: <><Laptop size={15} aria-hidden />{f.tabComputers}{count > 0 && " · " + count}</>,
          disabled: c.busy && c.section !== "computers",
          panel: <div className={styles.stack}>
            <PairQueue c={c} />
            <HubDirectory c={c} />
            <Invites c={c} />
            <PairDiscovery c={c} />
            <IrohModule c={c} />
          </div>,
        },
        {
          value: "cloud", label: <><Cloud size={15} aria-hidden />{f.tabCloudAi}</>,
          disabled: c.busy && c.section !== "cloud",
          panel: <CloudSetup {...props} onBusyChange={c.setCloudBusy} />,
        },
        {
          value: "workspace", label: <><HardDrive size={15} aria-hidden />{m.workspace}</>,
          disabled: c.busy, panel: <WorkspaceStorage online={c.online} status={props.status} onRefresh={props.onRefresh} />,
        },
        {
          value: "advanced", label: <><Settings2 size={15} aria-hidden />{f.tabAdvanced}</>,
          disabled: c.busy && c.section !== "advanced", panel: <Advanced c={c} />,
        },
      ]} />
    </div>
  </>;
}

export function FederationPage(props: FederationPageProps) {
  return <FederationBoundary props={props}>{ready => <Connections {...ready} />}</FederationBoundary>;
}
