import { memo, useState } from "react";
import { Check, ChevronRight, Copy, History } from "lucide-react";
import { formatDateTime } from "../../../../api";
import { Badge, Button, IconButton } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import type { SessionGraphRecallCard } from "../../../../types";
import type { ResultRow } from "../model";
import { useQueryMessages } from "./messages";
import type { Workspace } from "./useQueryWorkspace";
import styles from "./query.module.css";

export function Origin({ row }: { row: ResultRow }) {
  const { sg, m, resolvedLocale } = useQueryMessages();
  const { item, node } = row;
  const source = Object.entries(sg.sources).find(([key]) => key === item.source)?.[1] ?? item.source;
  const nodeName = !node ? m.unknownNode : node === "local" ? sg.nodeLocal : item.nodeName || node;
  const time = "time" in item ? item.time : item.lastAt || item.createdAt;
  return (
    <div className={styles.line}>
      <Badge>{source}</Badge>
      <span>{nodeName}{node && item.peerPrefix && item.peerPrefix !== nodeName && node !== "local"
        ? " · " + item.peerPrefix : ""}</span>
      <span className={styles.meta}>{formatDateTime(time, resolvedLocale)}</span>
    </div>
  );
}

function Signals({ card }: { card: SessionGraphRecallCard }) {
  const { m, sg } = useQueryMessages();
  const { bm25Rank, vecScore } = card.matchSignals;
  return (
    <details className={styles.disclosure}>
      <summary>{m.signals}</summary>
      <div className={styles.stack}>
        <div className={styles.line}>
          <span>{fmt(sg.scoreLabel, { score: card.score.toFixed(4) })}</span>
          <span>{m.bm25} {bm25Rank == null ? m.missing : "#" + bm25Rank}</span>
          <span>{m.vector} {vecScore == null ? m.missing : vecScore.toFixed(3)}</span>
        </div>
        <div className={styles.line}>
          <span>{fmt(m.chunk, { index: card.chunkIdx })}</span>
          {card.startTurn != null && card.endTurn != null &&
            <span>{fmt(sg.anchorTurnRange, { start: card.startTurn, end: card.endTurn })}</span>}
        </div>
        {card.files.length > 0 && <div>{sg.filesLabel}
          {card.files.map((file, index) => <div className={styles.mono} key={index}>{file}</div>)}
        </div>}
      </div>
    </details>
  );
}

export function SessionId({ id }: { id: string }) {
  const { sg, m } = useQueryMessages();
  const [feedback, setFeedback] = useState<"copied" | "failed" | null>(null);
  async function copy() {
    try {
      await navigator.clipboard.writeText(id);
      setFeedback("copied");
    } catch {
      setFeedback("failed");
    }
  }
  return (
    <div className={styles.line}>
      <span className={styles.mono}>{id}</span>
      <IconButton variant="ghost" aria-label={sg.copySessionTooltip} title={sg.copySessionTooltip}
        onClick={() => void copy()}>
        {feedback === "copied" ? <Check size={15} aria-hidden /> : <Copy size={15} aria-hidden />}
      </IconButton>
      <span role="status">{feedback === "failed" ? m.copyFailed : feedback ? sg.copiedBadge : null}</span>
    </div>
  );
}

const Result = memo(function Result({ row, selected, disabled, onOpen }: {
  row: ResultRow;
  selected: boolean;
  disabled: boolean;
  onOpen: (key: string, button: HTMLButtonElement) => void;
}) {
  const { sg } = useQueryMessages();
  const { item } = row;
  return (
    <article className={styles.result} data-selected={selected} data-query-row>
      <Origin row={row} />
      <h3>{item.title || sg.untitledSession}</h3>
      {"digest" in item ? <p>{item.digest}</p> : "snippet" in item && (
        <p>{item.snippet.split(/(\[[^\[\]]+\])/g).map((part, index) =>
          index % 2 ? <mark key={index}>{part.slice(1, -1)}</mark> : part)}</p>
      )}
      {item.workspace && <div className={styles.mono}>{item.workspace}</div>}
      <div className={styles.between}>
        {"seq" in item || "chunkIdx" in item ? (
          <span className={styles.meta}>{fmt(sg.anchorSeqRange, { start: row.startSeq, end: row.endSeq })}</span>
        ) : <span className={styles.mono}>{item.sessionId}</span>}
        <Button aria-expanded={selected} disabled={disabled} data-anchor-trigger
          onClick={event => onOpen(row.key, event.currentTarget)}>
          {selected ? sg.closeWindowBtn : sg.expandWindowBtn}<ChevronRight size={15} aria-hidden />
        </Button>
      </div>
      {"digest" in item && <Signals card={item} />}
    </article>
  );
});

export function ResultList({ workspace, onOpen }: {
  workspace: Workspace;
  onOpen: (key: string, button: HTMLButtonElement) => void;
}) {
  const { state: { snapshot, list, preview }, dispatch, online, submit } = workspace;
  const { sg, m, errorText } = useQueryMessages();
  const { data, pending, error } = list;
  const heading = snapshot && !snapshot.query ? m.recent : m.results;
  const count = data?.rows.length ?? 0;
  const more = () => dispatch({ type: "nextPage" });
  return (
    <div className={styles.stack}>
      <div className={styles.between}>
        <h2>{heading}</h2>
        <span role="status" className={styles.meta}>
          {pending ? sg.searching : data && (data.total == null
            ? fmt(m.count, { count }) : fmt(sg.resultsHeading, { count, total: data.total }))}
        </span>
      </div>
      {error && <div role="alert" className={styles.problem}>
        {errorText(error)} {data && m.stale}
        <Button disabled={!online} onClick={error.continuation ? more : () => submit()}>{m.retry}</Button>
      </div>}
      {!snapshot && <div className={styles.empty}>
        <History size={26} aria-hidden />
        <h3>{sg.emptyPromptTitle}</h3>
        <p>{m.empty}</p>
      </div>}
      {data && <>
        {(data.degraded || data.degradedReason) && (
          <div role="status"><Badge tone="warning">{data.degradedReason || sg.degradedBadge}</Badge></div>
        )}
        {list.status === "cursor-stalled" && !error && (
          <div role="alert" className={styles.problem}>
            {m.stalled} <Button disabled={!online || !!pending} onClick={more}>{m.retry}</Button>
          </div>
        )}
        {data.unavailableNodes.map(node => (
          <div role="status" key={node.hubId}>{node.displayName || node.hubId} · {node.reason}</div>
        ))}
        {data.remoteErrors.length > 0 && <details className={styles.disclosure} open>
          <summary><Badge tone="warning">{fmt(m.partial, { count: data.remoteErrors.length })}</Badge></summary>
          {data.remoteErrors.map(err => <p key={err.hubId}>{err.displayName || err.hubId} · {err.error}</p>)}
        </details>}
        {count === 0 && data.status !== "cursor-stalled" && <div className={styles.empty}>
          {data.remoteErrors.length || data.unavailableNodes.length ? m.partialEmpty :
            snapshot?.query ? fmt(sg.noResults, { query: snapshot.query }) : m.noSessions}
        </div>}
        <div className={styles.rows} aria-busy={Boolean(pending)}>
          {data.rows.map(row => <Result key={row.key} row={row}
            disabled={!online || pending?.request.offset === 0} selected={preview?.row.key === row.key}
            onOpen={onOpen} />)}
        </div>
        {data.pageBudget && <div className={styles.meta}>{m.pageBudget} · {fmt(sg.recallMeta, {
          cards: data.pageCount, chars: data.pageBudget.totalChars, tokens: data.pageBudget.estimatedTokens,
        })}</div>}
        {data.truncated && data.status !== "cursor-stalled" && <span className={styles.meta}>
          {data.nextOffset == null ? m.clipped : sg.truncatedNote}
        </span>}
        {data.nextOffset != null && !error?.continuation &&
          <Button disabled={!online || Boolean(pending)} onClick={more}>{m.more}</Button>}
      </>}
    </div>
  );
}
