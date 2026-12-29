import { ExternalLink, FolderSearch, Lock, Pencil, PlugZap, Plus, RefreshCw, Trash2, Wrench } from "lucide-react";
import { formatDateTime } from "../../api";
import { Badge, Button, UiSwitch } from "../../components/ui";
import { fmt } from "../../i18n";
import { handleExternalLinkClick } from "../../lib/externalUrl";
import { usePreferences } from "../../PreferencesContext";
import { useDesktop, type LegacyPageProps } from "../../runtime";
import { AssetList, PeerToggleMatrix, type AssetRow } from "../assets/catalog/view";
import { McpWorkspace, type McpControls } from "./components/McpWorkspace";
import { summarizeTransport } from "./model/overview";
import styles from "./mcp.module.css";

function Actions({ row, controls }: { row: AssetRow; controls: McpControls }) {
  const { t, resolvedLocale } = usePreferences();
  const { navigate } = useDesktop();
  const { disabled, peerAvatars } = controls;
  const m = t.mcp;
  if (row.kind === "gateway") {
    const endpoint = row.data?.instances.find(item => item.transport.type !== "stdio");
    return (
      <div className={styles.stack}>
        <Button onClick={() => navigate({ tab: "harnesses" })} disabled={controls.busy}>
          <Lock size={16} aria-hidden />{m.builtinGatewayManagedBy}
        </Button>
        {endpoint && <code className={styles.note}>{summarizeTransport(endpoint.transport)}</code>}
        {row.data?.lock_reason && <span className={styles.note}>{row.data.lock_reason}</span>}
      </div>
    );
  }
  if (row.kind !== "mcp") return null;
  if (!row.managed) {
    const group = row.data;
    return (
      <Button variant="primary" disabled={disabled || group.locked || !group.instances.length}
        onClick={() => controls.adopt(group)}>
        <PlugZap size={16} aria-hidden />{m.adoptBtn}
      </Button>
    );
  }
  const { server, tool_count, tools_updated_at, last_used_at, stashed_harnesses } = row.data;
  return (
    <div className={styles.stack}>
      <div className={styles.line}>
        <Button disabled={disabled} onClick={() => controls.edit(server)}>
          <Pencil size={16} aria-hidden />{m.edit}
        </Button>
        <Button disabled={disabled} title={m.toolsInspectorTooltip} onClick={() => controls.inspect(server.id)}>
          <Wrench size={16} aria-hidden />{fmt(tool_count === 1 ? m.toolCountSingular : m.toolCount, { count: tool_count })}
        </Button>
        <Button disabled={disabled} variant="danger" onClick={() => controls.remove(server.id)}>
          <Trash2 size={16} aria-hidden />{m.deleteBtn}
        </Button>
      </div>
      <div className={styles.line}>
        <Badge>{server.transport.type}</Badge>
        {stashed_harnesses.length > 0 && <Badge>{fmt(m.stashedBadge, { count: stashed_harnesses.length })}</Badge>}
        <code className={styles.note}>{summarizeTransport(server.transport)}</code>
      </div>
      <fieldset className={styles.section}>
        <legend>{m.peerAccessLabel}</legend>
        <PeerToggleMatrix t={t} enabledPeers={server.enabled_peers} disabled={disabled} peerAvatars={peerAvatars}
          onToggle={peer => controls.togglePeer(server, peer)} />
      </fieldset>
      <label className={styles.line} title={m.keepAliveTooltip}>
        <UiSwitch checked={server.keep_alive} disabled={disabled} ariaLabel={m.keepAliveLabel}
          onCheckedChange={enabled => controls.keepAlive(server, enabled)} />
        {m.keepAliveLabel}
      </label>
      {(tools_updated_at != null || last_used_at != null) && (
        <div className={styles.note}>
          {tools_updated_at != null && <div>{fmt(m.toolsUpdatedLabel, { time: formatDateTime(tools_updated_at, resolvedLocale) })}</div>}
          {last_used_at != null && <div>{fmt(m.lastUsedLabel, { time: formatDateTime(last_used_at, resolvedLocale) })}</div>}
        </div>
      )}
    </div>
  );
}

export function McpCatalog({ controls }: { controls: McpControls }) {
  const { t: { mcp: m }, resolvedLocale } = usePreferences();
  const { snapshot, peerAvatars, disabled, busy, refreshing } = controls;
  const zh = resolvedLocale === "zh-CN";
  return (
    <div className={styles.page}>
      <header className={styles.heading}>
        <div className={styles.line}>
          <h2>{m.headerTitle}</h2>
          <Badge tone="info">{zh ? "内置 14 个工具" : "14 built-in tools"}</Badge>
          <a
            className={styles.docsLink}
            href={zh
              ? "https://cc19990113.github.io/flock/docs/tools/mcp-gateway/"
              : "https://cc19990113.github.io/flock/docs/en/tools/mcp-gateway/"}
            target="_blank"
            rel="noopener noreferrer"
            onClick={handleExternalLinkClick}
          >
            <ExternalLink size={12} aria-hidden />
            <span>{zh ? "MCP 网关文档" : "Gateway Docs"}</span>
          </a>
        </div>
        <div className={styles.line}>
          <Button busy={refreshing} disabled={disabled} onClick={() => void controls.refresh()}>
            <RefreshCw size={16} aria-hidden />{m.refreshScan}
          </Button>
          <Button disabled={disabled} onClick={controls.sources}>
            <FolderSearch size={16} aria-hidden />{m.externalSourcesBtn}
          </Button>
          <Button disabled={disabled} variant="primary" onClick={() => controls.edit()}>
            <Plus size={16} aria-hidden />{m.addMcp}
          </Button>
        </div>
      </header>
      <AssetList snapshot={snapshot} peerAvatars={peerAvatars} busy={busy}
        empty={m.managedEmptyDesc} renderActions={row => <Actions row={row} controls={controls} />} />
    </div>
  );
}

export function McpPage(props: LegacyPageProps["mcp"]) {
  return <McpWorkspace {...props}>{controls => <McpCatalog controls={controls} />}</McpWorkspace>;
}
