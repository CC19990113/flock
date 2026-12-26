import { useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { LayoutGrid, List, Search } from "lucide-react";
import { Button, Segmented, SplitPane, Toolbar, type Pane } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useViewState } from "../../../../runtime";
import { selectAssetRows, type AssetFilter, type AssetRow, type AssetSnapshot } from "../model";
import { AssetDetail, AssetIdentity, AssetStatus } from "./AssetDetail";
import { catalogMessages } from "./messages";
import styles from "./catalog.module.css";

export type AssetLayout = "list" | "cards";
type Status = NonNullable<AssetFilter["status"]>;
const statuses: Record<AssetSnapshot["kind"], readonly Status[]> = {
  harness: ["all", "installed", "running", "applied"],
  mcp: ["all", "managed", "unmanaged", "running", "conflict"],
  skill: ["all", "managed", "unmanaged", "conflict"],
};
const tabs = { harness: "harnesses", mcp: "mcp", skill: "skills" } as const;

export interface AssetFilterBarProps {
  snapshot: AssetSnapshot;
  filter: AssetFilter;
  layout: AssetLayout;
  onFilterChange: (filter: AssetFilter) => void;
  onLayoutChange: (layout: AssetLayout) => void;
  busy?: boolean;
  children?: ReactNode;
}

export function AssetFilterBar({
  snapshot, filter, layout, onFilterChange, onLayoutChange, busy, children,
}: AssetFilterBarProps) {
  const { resolvedLocale } = usePreferences();
  const m = catalogMessages[resolvedLocale];
  const counts = useMemo(() => statuses[snapshot.kind].map(status => ({
    value: status,
    label: `${m[status]} (${selectAssetRows(snapshot, { status, detectedOnly: filter.detectedOnly }).length})`,
    disabled: busy,
  })), [snapshot, filter.detectedOnly, m, busy]);

  return (
    <Toolbar aria-label={m.filter} className={styles.toolbar}>
      <label className={styles.search}>
        <Search size={16} aria-hidden="true" />
        <input
          type="search" aria-label={m.search} placeholder={m.search}
          value={filter.query ?? ""} disabled={busy}
          onChange={event => onFilterChange({ ...filter, query: event.target.value })}
        />
      </label>
      <Segmented
        aria-label={m.status} items={counts} value={filter.status ?? "all"}
        onValueChange={status => onFilterChange({ ...filter, status })}
      />
      {snapshot.kind === "harness" && (
        <label className={styles.check}>
          <input
            type="checkbox" checked={filter.detectedOnly ?? false} disabled={busy}
            onChange={event => onFilterChange({ ...filter, detectedOnly: event.target.checked })}
          />
          {m.detected}
        </label>
      )}
      <Segmented<AssetLayout>
        aria-label={m.layout} value={layout} onValueChange={onLayoutChange}
        items={[
          { value: "list", label: <><List size={16} aria-hidden />{m.list}</>, disabled: busy },
          { value: "cards", label: <><LayoutGrid size={16} aria-hidden />{m.cards}</>, disabled: busy },
        ]}
      />
      {children}
    </Toolbar>
  );
}

export interface AssetListProps {
  snapshot: AssetSnapshot;
  /** Primary actions live in the selected overview. Keep editors and guards in the owning page. */
  renderActions?: (row: AssetRow) => ReactNode;
  /** Optional inspector opens in the shared responsive detail pane. */
  renderDetail?: (row: AssetRow) => ReactNode;
  toolbar?: ReactNode;
  empty?: ReactNode;
  busy?: boolean;
  peerAvatars?: Record<string, string>;
}

interface CatalogState {
  filter: AssetFilter;
  layout: AssetLayout;
  selectedKey: string | null;
}

export function AssetList({
  snapshot, renderActions, renderDetail, toolbar, empty, busy, peerAvatars,
}: AssetListProps) {
  const { resolvedLocale, t } = usePreferences();
  const m = catalogMessages[resolvedLocale];
  const tab = tabs[snapshot.kind];
  const [{ filter, layout, selectedKey }, update] = useViewState<CatalogState>(
    tab, "assetCatalog", { filter: {}, layout: "list", selectedKey: null },
  );
  const [pane, setPane] = useState<Pane>("primary");
  const trigger = useRef<HTMLButtonElement | null>(null);
  const overview = useRef<HTMLDivElement>(null);

  const rows = useMemo(() => selectAssetRows(snapshot.kind === "mcp" ? {
    ...snapshot,
    gatewayTerms: [t.mcp.builtinGatewayBadge, t.mcp.builtinGatewayDesc, ...(snapshot.gatewayTerms ?? [])],
  } : snapshot, filter), [snapshot, filter, t]);
  const selected = rows.find(row => row.key === selectedKey) ?? (busy && selectedKey ? null : rows[0]);
  const filtered = !!(filter.query?.trim() || filter.detectedOnly || (filter.status && filter.status !== "all"));

  // Pin the initial selection as well as explicit clicks, so a refreshed list
  // cannot put a different asset under the same action while a write is pending.
  useLayoutEffect(() => {
    const key = selected?.key;
    if (!busy && key && key !== selectedKey) {
      update(previous => ({ ...previous, selectedKey: key }));
    }
  }, [busy, selected?.key, selectedKey, update]);

  useLayoutEffect(() => {
    // On narrow screens the activating row unmounts when the overview opens.
    if (trigger.current && !trigger.current.isConnected) overview.current?.focus();
    trigger.current = null;
  }, [selected?.key, pane]);

  function changeFilter(next: AssetFilter) {
    if (busy) return;
    setPane("primary");
    update(previous => ({ ...previous, filter: next }));
  }

  const list = (
    <ul className={styles.rows} data-layout={layout} aria-label={t.app.tabs[tab].title}>
      {rows.map(row => (
        <li key={row.key}>
          <button
            type="button" className={styles.row} data-asset-key={row.key}
            aria-current={selected?.key === row.key ? "true" : undefined}
            disabled={busy}
            onClick={event => {
              trigger.current = event.currentTarget;
              update(previous => ({ ...previous, selectedKey: row.key }));
              setPane("secondary");
            }}
          >
            <AssetIdentity row={row} peerAvatars={peerAvatars} />
            <AssetStatus row={row} />
          </button>
        </li>
      ))}
    </ul>
  );

  return (
    <section className={styles.catalog} data-catalog={snapshot.kind} aria-label={t.app.tabs[tab].title}>
      <AssetFilterBar
        snapshot={snapshot} filter={filter} layout={layout} busy={busy}
        onFilterChange={changeFilter} onLayoutChange={value => update(prev => ({ ...prev, layout: value }))}
      >
        {toolbar}
      </AssetFilterBar>
      <div className={styles.count} role="status">{fmt(m.results, { count: rows.length })}</div>
      {selected ? (
        <SplitPane
          primary={list}
          secondary={
            <div ref={overview} key={selected.key} tabIndex={-1} aria-label={m.overview} role="group">
              <AssetDetail row={selected} peerAvatars={peerAvatars}>
                {renderActions?.(selected)}
              </AssetDetail>
            </div>
          }
          detail={renderDetail && (
            <div key={selected.key} className={styles.detail}>{renderDetail(selected)}</div>
          )}
          activePane={pane} onPaneChange={setPane} busy={busy}
          labels={{ primary: m[layout], secondary: m.overview, detail: m.details }}
        />
      ) : busy && selectedKey ? (
        <div className={styles.empty} role="status">{m.pending}</div>
      ) : (
        <div className={styles.empty}>
          {filtered ? m.noMatch : empty ?? m.empty}
          {filtered && <Button disabled={busy} onClick={() => changeFilter({})}>{m.clear}</Button>}
        </div>
      )}
    </section>
  );
}
