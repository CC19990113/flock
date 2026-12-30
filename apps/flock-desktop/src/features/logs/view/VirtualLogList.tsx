import {
  useCallback, useLayoutEffect, useMemo, useRef, useState,
  type KeyboardEvent, type ReactNode, type RefObject,
} from "react";
import type { CommandLogEntry } from "../../../types";
import styles from "./logs.module.css";

const ROW_HEIGHT = 76;
const TOP_INSET = 6;
const LOAD_MORE_HEIGHT = 48;
const OVERSCAN = 6;

export interface LogReadingAnchor {
  id: string;
  offset: number;
}

function rowTop(index: number) {
  return TOP_INSET + index * ROW_HEIGHT;
}

function anchorAt(rows: readonly { id: string }[], top: number): LogReadingAnchor | null {
  const first = Math.max(0, Math.floor((top - TOP_INSET) / ROW_HEIGHT));
  const index = Math.min(rows.length - 1, first);
  const row = rows[index];
  return row ? { id: row.id, offset: top - rowTop(index) } : null;
}

export interface VirtualLogListProps<Row extends { id: string } = CommandLogEntry> {
  rows: readonly Row[];
  /** Page-owned when the viewport can unmount between tab changes. */
  readingAnchorRef?: RefObject<LogReadingAnchor | null>;
  selectedId: string | null;
  onSelect: (id: string) => void;
  renderRow: (entry: Row, selected: boolean) => ReactNode;
  empty: ReactNode;
  hasMore: boolean;
  loadingMore: boolean;
  loadMoreLabel: ReactNode;
  onLoadMore: () => void;
  ariaLabel: string;
}

export function VirtualLogList<Row extends { id: string }>({
  rows,
  readingAnchorRef,
  selectedId,
  onSelect,
  renderRow,
  empty,
  hasMore,
  loadingMore,
  loadMoreLabel,
  onLoadMore,
  ariaLabel,
}: VirtualLogListProps<Row>) {
  const viewportRef = useRef<HTMLDivElement | null>(null);
  const previousRowsRef = useRef<readonly Row[] | null>(null);
  const localAnchorRef = useRef<LogReadingAnchor | null>(null);
  const anchorRef = readingAnchorRef ?? localAnchorRef;
  const [scrollTop, setScrollTop] = useState(0);
  const [viewportHeight, setViewportHeight] = useState(420);

  useLayoutEffect(() => {
    const viewport = viewportRef.current;
    if (!viewport) return;
    const updateHeight = () => setViewportHeight(Math.max(1, viewport.clientHeight));
    updateHeight();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(updateHeight);
    observer.observe(viewport);
    return () => observer.disconnect();
  }, []);

  // The reader can scroll independently of the selected detail. Keep the row
  // at the top edge and the partial-row offset, even across a tab round trip.
  const rememberScroll = useCallback((top: number) => {
    anchorRef.current = anchorAt(rows, top);
    setScrollTop(top);
  }, [anchorRef, rows]);

  useLayoutEffect(() => {
    const viewport = viewportRef.current;
    if (!viewport) return;
    // The scroll event may still be queued when a push commits. For a growing
    // list the previous rows at the actual DOM offset are still authoritative.
    const previous = previousRowsRef.current;
    previousRowsRef.current = rows;
    const anchor = previous && rows.length >= previous.length
      ? anchorAt(previous, viewport.scrollTop)
      : anchorRef.current;
    if (anchor) {
      const index = rows.findIndex(row => row.id === anchor.id);
      const top = index < 0 ? 0 : rowTop(index) + anchor.offset;
      if (viewport.scrollTop !== top) viewport.scrollTop = top;
    }
    // The browser clamps at the end of a short list. Render its actual window
    // before paint instead of waiting for an asynchronous scroll event.
    rememberScroll(viewport.scrollTop);
  }, [anchorRef, rememberScroll, rows]);

  const selectedIndex = rows.findIndex((entry) => entry.id === selectedId);
  const startIndex = Math.max(0, Math.floor((scrollTop - TOP_INSET) / ROW_HEIGHT) - OVERSCAN);
  const endIndex = Math.min(
    rows.length,
    Math.ceil((scrollTop + viewportHeight - TOP_INSET) / ROW_HEIGHT) + OVERSCAN,
  );
  const visibleRows = useMemo(
    () => rows.slice(startIndex, endIndex),
    [endIndex, rows, startIndex],
  );
  const contentHeight = rowTop(rows.length) + (hasMore ? LOAD_MORE_HEIGHT : 0);

  function handleKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (!rows.length) return;
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp" && event.key !== "Home" && event.key !== "End") {
      return;
    }
    event.preventDefault();
    const current = selectedIndex < 0 ? 0 : selectedIndex;
    const next = event.key === "Home"
      ? 0
      : event.key === "End"
        ? rows.length - 1
        : Math.min(rows.length - 1, Math.max(0, current + (event.key === "ArrowDown" ? 1 : -1)));
    onSelect(rows[next].id);
    const viewport = viewportRef.current;
    if (viewport) {
      viewport.scrollTo({ top: Math.max(0, rowTop(next) - viewportHeight / 2) });
      rememberScroll(viewport.scrollTop);
    }
  }

  return (
    <div
      ref={viewportRef}
      className={styles.listViewport}
      role="listbox"
      aria-label={ariaLabel}
      aria-activedescendant={selectedId ? `log-row-${selectedId}` : undefined}
      tabIndex={0}
      onKeyDown={handleKeyDown}
      onScroll={(event) => rememberScroll(event.currentTarget.scrollTop)}
    >
      {rows.length === 0 ? (
        <div className={styles.empty}>{empty}</div>
      ) : (
        <div className={styles.virtualCanvas} style={{ height: contentHeight }}>
          <div
            className={styles.virtualWindow}
            style={{
              top: rowTop(startIndex),
              height: Math.max(0, endIndex - startIndex) * ROW_HEIGHT,
            }}
          >
            {visibleRows.map((entry) => (
              <div
                id={`log-row-${entry.id}`}
                key={entry.id}
                role="option"
                aria-selected={entry.id === selectedId}
                className={styles.virtualRow}
                style={{ height: ROW_HEIGHT }}
                onClick={() => onSelect(entry.id)}
              >
                {renderRow(entry, entry.id === selectedId)}
              </div>
            ))}
          </div>
          {hasMore && (
            <div className={styles.loadMore} style={{ top: rowTop(rows.length) }}>
              <button type="button" disabled={loadingMore} onClick={onLoadMore}>
                {loadMoreLabel}
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
