import { useCallback, useEffect, useLayoutEffect, useReducer, useRef, type Dispatch } from "react";
import { api } from "../../../../api";
import { useDesktop, useViewState } from "../../../../runtime";
import type { SessionGraphIndexResponse } from "../../../../types";
import {
  reduceQuery, type QueryAction, type QuerySnapshot, type QueryTicket,
} from "../model";

export type QueryDraft = Omit<QuerySnapshot, "scopeId">;
type Bookmark = {
  draft: QueryDraft;
  submitted: boolean;
  offset: number;
  key: string | null;
  foldTools: boolean;
  top: number;
};

const blank: Bookmark = {
  draft: { node: "local", source: "", workspace: "", query: "", mode: "recall" },
  submitted: false, offset: 0, key: null, foldTools: true, top: 0,
};

function useRead(ticket: QueryTicket | null, dispatch: Dispatch<QueryAction>, online: boolean) {
  useEffect(() => {
    if (!ticket || !online) return;
    let live = true;
    // Only the committed effect starts a request, including in StrictMode.
    void Promise.resolve().then(async () => {
      if (!live) return;
      try {
        const response = await api.querySessionGraph(ticket.request);
        if (live) dispatch({ type: "resolve", ticket, response });
      } catch (cause) {
        if (live) dispatch({ type: "reject", ticket, message: String(cause) });
      }
    });
    return () => { live = false; };
  }, [dispatch, ticket, online]);
}

/** Only UI choices and a result identity survive unmount. Replay reads, never raw events. */
export function useQueryWorkspace(online: boolean, report: SessionGraphIndexResponse | null) {
  const { scopeId } = useDesktop();
  const [saved, save] = useViewState("sessiongraph", "query", blank);
  const [state, dispatch] = useReducer(reduceQuery, saved, start =>
    reduceQuery(undefined, start.submitted
      ? { type: "submit", snapshot: { ...start.draft, scopeId } } : { type: "reset" }));
  const { list, preview } = state;
  const restore = useRef(saved.submitted ? saved : null);
  const lastReport = useRef(report);
  const listRef = useRef<HTMLDivElement>(null);

  useRead(list.pending, dispatch, online);
  useRead(preview?.pending ?? null, dispatch, online);
  useRead(preview?.event?.pending ?? null, dispatch, online);

  useEffect(() => {
    if (report === lastReport.current) return;
    lastReport.current = report;
    if (!report || !online || !state.snapshot) return;
    // Capture the current query at completion, never the draft at write time.
    restore.current = { ...saved, top: listRef.current?.scrollTop ?? 0 };
    dispatch({ type: "submit", snapshot: state.snapshot });
  }, [report, online, state.snapshot, saved]);

  useLayoutEffect(() => {
    const el = listRef.current;
    return () => {
      if (el && !restore.current) save(prev => ({ ...prev, top: el.scrollTop }));
    };
  }, [save]);

  useLayoutEffect(() => {
    if (!list.data || list.pending || list.error) return;
    const { pageOffset, nextOffset, rows } = list.data;
    const target = restore.current;
    if (target && nextOffset != null && nextOffset <= target.offset && nextOffset > pageOffset) {
      dispatch({ type: "nextPage" });
      return;
    }
    if (target) {
      restore.current = null;
      if (listRef.current) listRef.current.scrollTop = target.top;
      if (target.key && rows.some(row => row.key === target.key)) {
        dispatch({ type: "openPreview", key: target.key, foldTools: target.foldTools });
      } else if (target.key) {
        save(prev => ({ ...prev, key: null }));
      }
    }
    save(prev => prev.offset === pageOffset ? prev : { ...prev, offset: pageOffset });
  }, [list, save]);

  function submit(draft = saved.draft) {
    if (!online) return;
    restore.current = null;
    if (listRef.current) listRef.current.scrollTop = 0;
    save({ ...blank, draft, submitted: true });
    dispatch({ type: "submit", snapshot: { ...draft, scopeId } });
  }

  function change(patch: Partial<QueryDraft> | null) {
    const draft = patch ? { ...saved.draft, ...patch } : blank.draft;
    if (patch?.mode && saved.submitted && draft.query.trim() && online) {
      submit(draft);
      return;
    }
    restore.current = null;
    save({ ...blank, draft });
    dispatch({ type: "reset" });
  }

  const select = useCallback((key: string | null, foldTools = true) => {
    restore.current = null;
    save(prev => ({ ...prev, key, foldTools }));
    dispatch(key === null ? { type: "closePreview" } : { type: "openPreview", key, foldTools });
  }, [save]);

  return { state, dispatch, draft: saved.draft, change, submit, select, online, listRef };
}

export type Workspace = ReturnType<typeof useQueryWorkspace>;
