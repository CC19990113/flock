import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { Drawer } from "../../../../components/ui";
import { SessionGraphView } from "../../../../components/SessionGraphView";
import { useDesktop } from "../../../../runtime";
import { AnchorInspector } from "./AnchorInspector";
import { IndexPanel, useIndexInfo, type SessionGraphPageProps } from "./IndexPanel";
import { QueryBar } from "./QueryBar";
import { ResultList } from "./ResultList";
import { useQueryMessages } from "./messages";
import { useQueryWorkspace } from "./useQueryWorkspace";
import styles from "./query.module.css";

export function layoutFor(width: number) {
  return width < 760 ? "single" : width < 1100 ? "drawer" : "inline";
}

function QueryPage(props: SessionGraphPageProps) {
  const { online, syncing, remoteHubs } = props;
  const { m } = useQueryMessages();
  const info = useIndexInfo(online, syncing);
  const workspace = useQueryWorkspace(online, info.report);
  const { state: { preview, snapshot }, listRef, select } = workspace;
  const root = useRef<HTMLDivElement>(null);
  const opener = useRef<HTMLButtonElement | null>(null);
  const returning = useRef(false);
  const [layout, setLayout] = useState<ReturnType<typeof layoutFor>>("drawer");
  const single = layout === "single";
  const drawer = layout === "drawer";
  const detailOnly = single && Boolean(preview);
  useLayoutEffect(() => {
    const element = root.current!;
    const measure = () => setLayout(layoutFor(element.clientWidth));
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useLayoutEffect(() => {
    if (preview) {
      // The selected row may have been reconstructed from a saved result key.
      opener.current = listRef.current?.querySelector<HTMLButtonElement>(
        '[data-selected="true"] [data-anchor-trigger]') ?? null;
    } else if (returning.current) {
      returning.current = false;
      if (!drawer) opener.current?.focus({ preventScroll: true });
    }
  }, [preview?.row.key, layout, drawer, listRef]);

  const close = useCallback(() => {
    returning.current = true;
    select(null);
  }, [select]);
  const open = useCallback((key: string, trigger: HTMLButtonElement) => {
    if (preview?.row.key === key) return close();
    opener.current = trigger;
    select(key);
  }, [preview?.row.key, close, select]);
  const controls = <>
    <QueryBar workspace={workspace} remoteHubs={remoteHubs} paths={info.workspaces} />
    <IndexPanel {...props} info={info} />
  </>;
  const inspector = preview && <AnchorInspector key={preview.row.key}
    workspace={workspace} onClose={close} drawer={drawer} />;

  return (
    <div className={styles.page} ref={root} data-query-layout={layout}>
      {!online && <div role="status" className={styles.problem}>{m.offline}</div>}
      <div className={styles.panes} data-layout={layout} data-inline={layout === "inline" && !!preview}>
        {!single && <aside className={styles.controls} aria-label={m.filters}>{controls}</aside>}
        <div className={styles.results} hidden={detailOnly} ref={listRef}>
          {single && <details className={styles.controls} open={!snapshot}>
            <summary>{m.filters}{snapshot?.query ? " · " + snapshot.query : ""}</summary>
            {controls}
          </details>}
          <ResultList workspace={workspace} onOpen={open} />
        </div>
        {drawer ? (
          <Drawer open={Boolean(preview)} title={m.context} onOpenChange={next => { if (!next) close(); }}
            returnFocusRef={opener}>
            {inspector}
          </Drawer>
        ) : preview && (
          <section className={styles.detail} aria-label={m.context} key={preview.row.key}>
            {inspector}
          </section>
        )}
      </div>
    </div>
  );
}

export function SharedSessionGraphPage(props: SessionGraphPageProps) {
  const { scopeId } = useDesktop();
  return <QueryPage key={scopeId} {...props} />;
}

export function SessionGraphPage(props: SessionGraphPageProps) {
  const { scopeId } = useDesktop();
  return (
    <SessionGraphView
      key={scopeId}
      online={props.online}
      syncing={props.syncing}
      progress={props.progress}
      onOpenWizard={props.onOpenWizard}
      remoteHubs={props.remoteHubs}
      rooms={props.rooms}
      peers={props.peers}
      onNavigateToRoom={props.onNavigateToRoom}
    />
  );
}
