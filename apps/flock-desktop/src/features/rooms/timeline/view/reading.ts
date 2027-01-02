import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { useViewState } from "../../../../runtime";
import { restoreAnchor, type ReadingAnchor } from "../model";

type Bookmark = ReadingAnchor & { expanded?: boolean };

function rowAtTop(list: HTMLElement, viewportTop: number) {
  let low = 0;
  let high = list.children.length;
  while (low < high) {
    const middle = Math.floor((low + high) / 2);
    if (list.children[middle].getBoundingClientRect().bottom <= viewportTop) low = middle + 1;
    else high = middle;
  }
  return list.children.item(low) as HTMLElement | null;
}

/** The timeline is keyed by room. Save the last observed position, never measure on unmount. */
export function useReadingPosition(roomId: string, expanded: boolean) {
  const [saved, save] = useViewState<Bookmark | null>("rooms", ["reading", roomId], null);
  const anchor = useRef(saved);
  const activeId = useRef(roomId);
  const panel = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const applied = useRef(0);
  const visibleRow = useRef<HTMLElement | null>(null);
  const smoothFollowRef = useRef(false);
  const userScrollingRef = useRef(false);
  const scrollIdleTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const scrollRafRef = useRef<number | null>(null);
  const [reading, setReading] = useState(!!saved);

  const restore = useCallback(() => {
    const viewport = panel.current;
    const rows = list.current;
    if (!viewport?.clientHeight || !rows) return;
    if (smoothFollowRef.current || userScrollingRef.current) return;
    const topById = new Map<string, number>();
    const id = anchor.current?.row?.id;
    if (id) {
      // A stream delta should not scan a 500-row DOM for the same visible row.
      let row = visibleRow.current;
      if (row?.parentElement !== rows || row.dataset.rowKey !== id) {
        row = rows.querySelector<HTMLElement>('[data-row-key="' + CSS.escape(id) + '"]');
        visibleRow.current = row;
      }
      if (row) topById.set(id, viewport.scrollTop + row.getBoundingClientRect().top -
        viewport.getBoundingClientRect().top);
    }
    const { scrollTop } = restoreAnchor(anchor.current, {
      roomId, topById, scrollHeight: viewport.scrollHeight, clientHeight: viewport.clientHeight,
    });
    if (typeof viewport.scrollTo === "function") {
      viewport.scrollTo({ top: scrollTop, behavior: "instant" as ScrollBehavior });
    } else {
      viewport.scrollTop = scrollTop;
    }
    applied.current = viewport.scrollTop;
  }, [roomId]);

  function remember() {
    const viewport = panel.current;
    if (!viewport || !list.current) return;
    if (!anchor.current && viewport.scrollHeight <= viewport.clientHeight + 1) return;
    const top = viewport.getBoundingClientRect().top;
    const row = rowAtTop(list.current, top);
    visibleRow.current = row;
    const id = row?.dataset.rowKey;
    anchor.current = {
      roomId, scrollTop: viewport.scrollTop, expanded,
      row: row && id ? { id, offset: row.getBoundingClientRect().top - top } : undefined,
    };
    setReading(true);
  }

  function follow(smooth = false) {
    anchor.current = null;
    visibleRow.current = null;
    setReading(false);
    const viewport = panel.current;
    if (smooth && viewport && typeof viewport.scrollTo === "function") {
      smoothFollowRef.current = true;
      viewport.scrollTo({
        top: Math.max(0, viewport.scrollHeight - viewport.clientHeight),
        behavior: "smooth",
      });
      return;
    }
    smoothFollowRef.current = false;
    restore();
  }

  function onScroll() {
    const viewport = panel.current;
    if (!viewport?.clientHeight || viewport.scrollTop === applied.current) return;
    const movingUp = viewport.scrollTop < applied.current;
    applied.current = viewport.scrollTop;
    userScrollingRef.current = true;
    if (scrollIdleTimerRef.current) clearTimeout(scrollIdleTimerRef.current);
    scrollIdleTimerRef.current = setTimeout(() => {
      userScrollingRef.current = false;
      scrollIdleTimerRef.current = null;
    }, 180);

    if (smoothFollowRef.current) {
      if (movingUp) {
        smoothFollowRef.current = false;
        remember();
      } else if (viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop <= 2) {
        smoothFollowRef.current = false;
      }
      return;
    }

    const settle = () => {
      scrollRafRef.current = null;
      const cur = panel.current;
      if (!cur?.clientHeight) return;
      if (!movingUp && cur.scrollHeight - cur.clientHeight - cur.scrollTop <= 1) {
        anchor.current = null;
        visibleRow.current = null;
        setReading(false);
      } else {
        remember();
      }
    };

    if (typeof requestAnimationFrame === "function") {
      if (scrollRafRef.current === null) {
        scrollRafRef.current = requestAnimationFrame(settle);
      }
    } else {
      settle();
    }
  }

  const jump = useCallback((key: string, full: boolean) => {
    if (!list.current || !panel.current) return;
    const row = list.current.querySelector<HTMLElement>('[data-row-key="' + CSS.escape(key) + '"]');
    if (!row) return;
    visibleRow.current = row;
    anchor.current = {
      roomId, expanded: full, scrollTop: panel.current.scrollTop, row: { id: key, offset: 0 },
    };
    restore();
    // The last few messages cannot always be aligned to the viewport top.
    // Preserve the actual offset so that a later append does not shift the hit.
    anchor.current.scrollTop = panel.current.scrollTop;
    anchor.current.row = {
      id: key, offset: row.getBoundingClientRect().top - panel.current.getBoundingClientRect().top,
    };
    setReading(true);
    row.focus({ preventScroll: true });
  }, [restore, roomId]);

  useLayoutEffect(() => {
    if (activeId.current !== roomId) {
      activeId.current = roomId;
      anchor.current = saved;
      visibleRow.current = null;
      smoothFollowRef.current = false;
      setReading(!!saved);
    }
    restore();
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(restore);
    if (panel.current) observer?.observe(panel.current);
    if (list.current) observer?.observe(list.current);
    return () => {
      observer?.disconnect();
      if (scrollRafRef.current !== null && typeof cancelAnimationFrame === "function") {
        cancelAnimationFrame(scrollRafRef.current);
        scrollRafRef.current = null;
      }
      if (scrollIdleTimerRef.current) {
        clearTimeout(scrollIdleTimerRef.current);
        scrollIdleTimerRef.current = null;
      }
      userScrollingRef.current = false;
      save(anchor.current);
    };
  }, [restore, save]);

  return { panel, list, reading, onScroll, remember, follow, restore, jump, saved };
}
