import type { ReactNode } from "react";
import { Blocks, FolderSearch, Server, Sparkles } from "lucide-react";
import { Badge, PeerAvatar } from "../../../../components/ui";
import { getHarnessMeta } from "../../../../harnesses";
import { usePreferences } from "../../../../PreferencesContext";
import type { AssetRow } from "../model";
import { formatSourceHarnessLabel } from "./AssetMatrix";
import { catalogMessages } from "./messages";
import styles from "./catalog.module.css";

interface IdentityProps {
  row: AssetRow;
  peerAvatars?: Record<string, string>;
}

export function AssetIdentity({ row, peerAvatars }: IdentityProps) {
  const title = row.kind === "harness" || (row.kind === "skill" && row.managed)
    ? row.data.name || row.id : row.id;
  const Icon = row.kind === "skill" ? Sparkles : row.kind === "gateway" ? Blocks : Server;
  return (
    <span className={styles.identity}>
      <span className={styles.symbol} aria-hidden="true">
        {row.kind === "harness" ? (
          <PeerAvatar
            peerId={row.id} size={28}
            avatarUrl={peerAvatars?.[row.id] ?? peerAvatars?.[getHarnessMeta(row.id).defaultPeerId]}
          />
        ) : <Icon size={18} />}
      </span>
      <span>
        <strong>{title}</strong>
        {title !== row.id && <code className={styles.path}>{row.id}</code>}
      </span>
    </span>
  );
}

export function AssetStatus({ row }: { row: AssetRow }) {
  const { t, resolvedLocale } = usePreferences();
  const m = catalogMessages[resolvedLocale];
  if (row.kind === "harness") {
    return (
      <span className={styles.line}>
        <Badge>{row.installed ? m.installed : t.harnesses.notDetectedBadge}</Badge>
        <Badge tone={row.running ? "success" : "neutral"}>{row.running ? m.running : m.notRunning}</Badge>
        <Badge tone={row.applied ? "info" : "neutral"}>{row.applied ? m.applied : t.harnesses.notAppliedBadge}</Badge>
      </span>
    );
  }
  if (row.kind === "gateway") return <Badge tone="info">{t.mcp.builtinGatewayBadge}</Badge>;
  const runtime = row.kind === "mcp" && row.managed ? row.data.runtime_status.trim().toLowerCase() : "";
  return (
    <span className={styles.line}>
      <Badge tone={row.managed ? "info" : "neutral"}>{row.managed ? m.managed : m.unmanaged}</Badge>
      {runtime && (
        <Badge tone={row.running ? "success" : ["error", "failed"].includes(runtime) ? "danger" : "neutral"}>
          {t.mcp.runtimeStatuses[runtime] ?? runtime}
        </Badge>
      )}
      {row.conflict && <Badge tone="warning">{m.conflict}</Badge>}
      {!row.managed && row.data.locked && <Badge>{t[row.kind === "skill" ? "skills" : "mcp"].lockedBadge}</Badge>}
    </span>
  );
}

function Overview({ row }: { row: AssetRow }) {
  const { t, resolvedLocale } = usePreferences();
  const m = catalogMessages[resolvedLocale];
  if (row.kind === "harness") {
    return (
      <>
        {(row.data.running_gui || row.data.running_cli) && (
          <div className={styles.line}>
            {row.data.running_gui && <Badge tone="success">{t.harnesses.runningGuiBadge}</Badge>}
            {row.data.running_cli && <Badge tone="success">{t.harnesses.runningCliBadge}</Badge>}
          </div>
        )}
        {row.data.details && <code className={styles.path}>{row.data.details}</code>}
      </>
    );
  }

  const labels = row.kind === "skill" ? t.skills : t.mcp;
  if (!row.managed) {
    return (
      <>
        <h3 className={styles.heading}>{m.sources}</h3>
        {row.data.lock_reason && <div>{row.data.lock_reason}</div>}
        <ul className={styles.entries}>
          {row.data.instances.map(instance => {
            const path = "config_path" in instance ? instance.config_path : instance.path;
            return (
              <li className={styles.entry} key={JSON.stringify([instance.harness, path])}>
                <div className={styles.line}>
                  <FolderSearch size={16} aria-hidden />
                  <strong>{formatSourceHarnessLabel(t, instance.harness)}</strong>
                  {instance.locked ? <Badge>{labels.lockedBadge}</Badge>
                    : !instance.takeover_supported && <Badge>{labels.readOnlyBadge}</Badge>}
                </div>
                <code className={styles.path}>{path}</code>
                <div>{"raw_summary" in instance ? instance.raw_summary : instance.description}</div>
                {instance.lock_reason && <div>{instance.lock_reason}</div>}
              </li>
            );
          })}
        </ul>
        {row.data.diff_summary.length > 0 && (
          <div className={styles.note}>{row.data.diff_summary.join("\n")}</div>
        )}
      </>
    );
  }
  const asset = row.kind === "gateway" ? null : row.kind === "mcp" ? row.data.server : row.data;
  const peers = row.kind === "gateway" ? row.sources : asset?.enabled_peers;
  return (
    <>
      {row.kind === "gateway" && <div>{t.mcp.builtinGatewayDesc}</div>}
      {asset?.description && <div>{asset.description}</div>}
      {row.kind === "skill" && row.data.source_origin && <code className={styles.path}>{row.data.source_origin}</code>}
      {row.kind === "mcp" && row.data.last_error && <div className={styles.error}>{row.data.last_error}</div>}
      {peers && peers.length > 0 && (
        <>
          <h3 className={styles.heading}>{row.kind === "gateway" ? t.mcp.builtinGatewayPeersLabel : m.peers}</h3>
          <div className={styles.line}>
            {peers.map(peer => <Badge key={peer}>{formatSourceHarnessLabel(t, peer)}</Badge>)}
          </div>
        </>
      )}
    </>
  );
}

export interface AssetDetailProps extends IdentityProps {
  children?: ReactNode;
}

export function AssetDetail({ row, peerAvatars, children }: AssetDetailProps) {
  return (
    <article className={styles.detail} data-asset-detail={row.key}>
      <header className={styles.stack}>
        <AssetIdentity row={row} peerAvatars={peerAvatars} />
        <AssetStatus row={row} />
      </header>
      {children && <div className={styles.line}>{children}</div>}
      <Overview row={row} />
    </article>
  );
}
