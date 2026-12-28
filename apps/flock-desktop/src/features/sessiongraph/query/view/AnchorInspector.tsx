import { useLayoutEffect, useRef, type RefObject } from "react";
import { ArrowLeft, LocateFixed, Terminal } from "lucide-react";
import { formatDateTime } from "../../../../api";
import { Badge, Button, CodeBlock } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import type { SessionGraphRawEvent, SessionGraphSessionEntry } from "../../../../types";
import { useQueryMessages } from "./messages";
import { Origin, SessionId } from "./ResultList";
import type { Workspace } from "./useQueryWorkspace";
import styles from "./query.module.css";

export function eventText(event: SessionGraphRawEvent): string {
  const value = event.data !== undefined ? event.data : event.record !== undefined ? event.record : event;
  return typeof value === "string" ? value : JSON.stringify(value, null, 2);
}

function Tool({ entry, workspace }: { entry: SessionGraphSessionEntry; workspace: Workspace }) {
  const { sg, m, errorText } = useQueryMessages();
  const { state: { preview }, online, dispatch } = workspace;
  const seq = entry.eventSeq ?? entry.seq;
  const summary = entry.toolSummary;
  const event = preview?.event?.seq === seq ? preview.event : null;
  const expand = () => dispatch({ type: "openEvent", seq });
  const raw = event?.data?.event;
  return (
    <div className={styles.stack}>
      <div className={styles.line}>
        <Terminal size={15} aria-hidden />
        {summary?.toolName && <strong>{summary.toolName}</strong>}
        {summary?.status && <Badge tone={summary.status === "error" ? "danger" : "neutral"}>
          {summary.status}
        </Badge>}
        {summary?.exitCode != null && <span>{fmt(sg.toolExitCodeLabel, { code: summary.exitCode })}</span>}
        <span className={styles.meta}>{fmt(sg.foldedBadge, { chars: entry.originalChars ?? entry.text.length })}</span>
      </div>
      {summary?.path && <span className={styles.mono}>{summary.path}</span>}
      {summary?.errorHint && <div className={styles.problem}>{summary.errorHint}</div>}
      {!summary?.toolName && !summary?.path && entry.text && <p>{entry.text}</p>}
      <Button aria-expanded={Boolean(event)} disabled={!event && (!online || Boolean(preview?.pending))}
        onClick={event ? () => dispatch({ type: "closeEvent" }) : expand}>
        {event ? sg.collapseToolBtn : sg.expandToolBtn}
      </Button>
      {event?.pending && <span role="status">{sg.loadingEvent}</span>}
      {event?.error && <div role="alert" className={styles.problem}>
        {errorText(event.error)} {raw && m.stale}
        <Button disabled={!online} onClick={expand}>{m.retry}</Button>
      </div>}
      {raw && <>
        <strong>{m.raw} · {raw.type} #{raw.seq}</strong>
        <CodeBlock code={eventText(raw)} language={m.raw} />
      </>}
    </div>
  );
}

function Entries({ workspace, first }: { workspace: Workspace; first: RefObject<HTMLDivElement | null> }) {
  const { sg, m, resolvedLocale } = useQueryMessages();
  const preview = workspace.state.preview!;
  const { row } = preview;
  const entries = preview.data!.entries;
  const matches = (entry: SessionGraphSessionEntry) =>
    !("lastAt" in row.item) && entry.seq >= row.startSeq && entry.seq <= row.endSeq;
  const index = entries.findIndex(matches);
  const roles: Record<string, string> = sg.entryKinds;

  return entries.map((entry, i) => (
    <div key={entry.seq + "-" + i} ref={index === i ? first : null}
      className={styles.entry} data-match={matches(entry)} tabIndex={index === i ? -1 : undefined}>
      <div className={styles.line}>
        <strong>{Object.hasOwn(roles, entry.kind) ? roles[entry.kind] : entry.kind}</strong>
        {entry.turn != null && <span className={styles.meta}>T{entry.turn}</span>}
        <span className={styles.meta}>#{entry.seq} · {formatDateTime(entry.time, resolvedLocale)}</span>
        {matches(entry) && <Badge tone="info">{sg.anchorLabel}</Badge>}
        {entry.clipped && <Badge tone="warning">{m.clipped}</Badge>}
      </div>
      {entry.folded ? <Tool entry={entry} workspace={workspace} />
        : entry.kind === "tool" || entry.kind === "tool_result"
          ? <CodeBlock code={entry.text} language={roles[entry.kind] ?? entry.kind} />
          : <p>{entry.text}</p>}
    </div>
  ));
}

export function AnchorInspector({ workspace, onClose, drawer }: {
  workspace: Workspace; onClose: () => void; drawer: boolean;
}) {
  const { sg, m, errorText } = useQueryMessages();
  const { state: { preview }, select, dispatch, online } = workspace;
  const header = useRef<HTMLButtonElement>(null);
  const first = useRef<HTMLDivElement>(null);
  const { row, data, pending, error, foldTools } = preview!;
  const more = () => dispatch({ type: "morePreview" });
  const earlier = () => dispatch({ type: "earlierPreview" });
  const retry = () => error?.direction ? dispatch({ type: error.direction }) : select(row.key, foldTools);
  const canJump = data?.entries.some(entry => entry.seq >= row.startSeq && entry.seq <= row.endSeq)
    && !("lastAt" in row.item);

  useLayoutEffect(() => {
    if (!drawer) header.current?.focus({ preventScroll: true });
  }, [drawer, row.key]);

  return (
    <div className={styles.inspector} data-query-preview onKeyDown={event => {
      if (!drawer && !event.defaultPrevented && event.key === "Escape" && !event.repeat) {
        event.stopPropagation();
        onClose();
      }
    }}>
      {!drawer && <Button ref={header} onClick={onClose}><ArrowLeft size={15} aria-hidden />{m.back}</Button>}
      <Origin row={row} />
      <h2>{row.item.title || sg.untitledSession}</h2>
      <SessionId id={row.item.sessionId} />
      {row.item.workspace && <div className={styles.mono}>{row.item.workspace}</div>}
      {row.node && <div className={styles.between}>
        <label className={styles.toggle}>
          <input type="checkbox" checked={foldTools} disabled={!online || Boolean(pending)}
            onChange={() => select(row.key, !foldTools)} />{sg.foldToolsLabel}
        </label>
        {canJump && <Button onClick={() => first.current?.focus()}>
          <LocateFixed size={15} aria-hidden />{m.jump}
        </Button>}
      </div>}
      {pending && <span role="status">{pending.request.before_seq != null
        ? sg.loadingEarlierBtn : pending.request.start_seq == null ? sg.loadingWindow : sg.loadingMoreBtn}</span>}
      {error && <div role="alert" className={styles.problem}>
        {preview?.status === "cursor-stalled" ? m.stalled : errorText(error)} {data && m.stale}
        {error.code !== "requery" && <Button disabled={!online} onClick={retry}>
          {m.retry}
        </Button>}
      </div>}
      {data && <>
        <div className={styles.line}>
          <strong>{fmt(sg.windowHeader, {
            start: data.window.startSeq ?? row.startSeq, end: data.window.endSeq ?? row.endSeq,
          })}</strong>
          <span className={styles.meta}>{fmt(sg.budgetUsage, { used: data.usedChars, budget: data.budgetChars })}</span>
          {data.truncated && <Badge tone="warning">{sg.budgetTruncatedBadge}</Badge>}
        </div>
        {data.prevSeq != null && !error && (
          <Button onClick={earlier} disabled={!online || Boolean(pending)}>{sg.loadEarlierBtn}</Button>
        )}
        {data.entries.length === 0 && <p>{sg.windowEmpty}</p>}
        <Entries first={first} workspace={workspace} />
        {data.nextSeq != null && !error && (
          <Button onClick={more} disabled={!online || Boolean(pending)}>{sg.loadMoreBtn}</Button>
        )}
      </>}
    </div>
  );
}
