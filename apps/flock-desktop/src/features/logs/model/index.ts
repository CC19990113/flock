import type { CommandLogEntry } from "../../../types";

export type LogRequestId = number | string;
export type LogPageMode = "replace" | "append";
export type LogSourceFilter = "all" | "cli" | "daemon" | "mcp" | "hook" | "worker" | (string & {});
export type LogResultFilter = "all" | "ok" | "failed" | boolean;

export interface LogFilter {
  source?: LogSourceFilter;
  result?: LogResultFilter;
  /** Alias accepted by callers that use the API field name. */
  status?: LogResultFilter;
  /** Alias for result when a caller already has the boolean API value. */
  ok?: boolean;
  query?: string;
  /** Alias for query used by generic text filter controls. */
  text?: string;
}

export interface LogPageSnapshot {
  entries: readonly CommandLogEntry[];
  totalCount?: number;
  filteredCount?: number;
  hasMore?: boolean;
  /** Wire DTO spellings are accepted so the model can consume api responses directly. */
  total_count?: number;
  filtered_count?: number;
  has_more?: boolean;
  requestId?: LogRequestId;
  generation?: number;
  mode?: LogPageMode;
}

export interface LogPageState {
  entries: CommandLogEntry[];
  totalCount: number;
  filteredCount: number;
  hasMore: boolean;
  selectedId: string | null;
  filter: LogFilter;
  /** Incremented when a clear or filter change invalidates in-flight pages. */
  generation: number;
  activeRequestId: LogRequestId | null;
  activeRequestMode: LogPageMode | null;
  retiredRequestId: LogRequestId | null;
  /** Pushes received after a read began and not yet represented by that read. */
  pendingLive: CommandLogEntry[];
}

export interface LogPageRequestAction {
  type: "request" | "page_requested";
  requestId: LogRequestId;
  generation?: number;
  mode?: LogPageMode;
}

export interface LogPageReceivedAction {
  type: "page" | "page_received";
  page: LogPageSnapshot;
  requestId?: LogRequestId;
  generation?: number;
  mode?: LogPageMode;
}

export interface LogPushAction {
  type: "push" | "live" | "live_entry";
  entry: CommandLogEntry;
}

export interface LogCommandLoggedAction {
  type: "command_logged";
  payload: CommandLogEntry;
}

export interface LogClearAction {
  type: "clear" | "cleared" | "command_logs_cleared";
}

export interface LogSelectAction {
  type: "select" | "selected";
  id: string | null;
}

export interface LogFilterAction {
  type: "filter" | "filter_changed";
  filter: LogFilter;
}

export type LogPageAction =
  | LogPageRequestAction
  | LogPageReceivedAction
  | LogPushAction
  | LogCommandLoggedAction
  | LogClearAction
  | LogSelectAction
  | LogFilterAction;

export const initialLogPageState: LogPageState = {
  entries: [],
  totalCount: 0,
  filteredCount: 0,
  hasMore: false,
  selectedId: null,
  filter: { source: "all", result: "all", query: "" },
  generation: 0,
  activeRequestId: null,
  activeRequestMode: null,
  retiredRequestId: null,
  pendingLive: [],
};

function requestIdsEqual(left: LogRequestId | null, right: LogRequestId | undefined): boolean {
  return right !== undefined && left !== null && Object.is(left, right);
}

function entrySort(left: CommandLogEntry, right: CommandLogEntry): number {
  if (left.seq !== right.seq) return right.seq - left.seq;
  if (left.timestamp_ms !== right.timestamp_ms) return right.timestamp_ms - left.timestamp_ms;
  return left.id.localeCompare(right.id);
}

function mergeEntries(...sources: readonly CommandLogEntry[][]): CommandLogEntry[] {
  const byId = new Map<string, CommandLogEntry>();
  for (const source of sources) {
    for (const entry of source) byId.set(entry.id, entry);
  }
  return [...byId.values()].sort(entrySort);
}

function normalizedFilter(filter: LogFilter): LogFilter {
  return {
    ...filter,
    source: filter.source ?? "all",
    result: filter.result ?? filter.status ?? filter.ok ?? "all",
    query: filter.query ?? filter.text ?? "",
  };
}

function activeRequestMatches(
  state: LogPageState,
  requestId: LogRequestId | undefined,
  generation: number | undefined,
): boolean {
  if (generation !== undefined && generation !== state.generation) return false;
  if (state.retiredRequestId !== null && requestId !== undefined &&
    requestIdsEqual(state.retiredRequestId, requestId)) return false;
  if (state.activeRequestId !== null && requestId !== undefined &&
    !requestIdsEqual(state.activeRequestId, requestId)) return false;
  return true;
}

function selectedIdFor(entries: readonly CommandLogEntry[], previous: string | null): string | null {
  if (previous && entries.some((entry) => entry.id === previous)) return previous;
  return entries[0]?.id ?? null;
}

function reducePage(state: LogPageState, action: LogPageReceivedAction): LogPageState {
  const requestId = action.requestId ?? action.page.requestId;
  const generation = action.generation ?? action.page.generation;
  if (!activeRequestMatches(state, requestId, generation)) return state;

  const mode = action.mode ?? action.page.mode ?? state.activeRequestMode ?? "replace";
  const incoming = [...action.page.entries];
  const pending = state.pendingLive;
  const entries = mode === "append"
    ? mergeEntries(state.entries, incoming, pending)
    : mergeEntries(incoming, pending);
  const visible = filterLogs(entries, state.filter);
  const incomingIds = new Set(incoming.map((entry) => entry.id));
  const nextPendingLive = pending.filter((entry) => !incomingIds.has(entry.id));
  const responseTotal = action.page.totalCount ?? action.page.total_count ?? state.totalCount;
  const responseFiltered = action.page.filteredCount ?? action.page.filtered_count ?? state.filteredCount;

  return {
    ...state,
    entries,
    totalCount: Math.max(responseTotal, entries.length),
    filteredCount: Math.max(responseFiltered, visible.length),
    hasMore: action.page.hasMore ?? action.page.has_more ?? state.hasMore,
    selectedId: selectedIdFor(visible, state.selectedId),
    activeRequestId: state.activeRequestId !== null &&
      (requestId === undefined || requestIdsEqual(state.activeRequestId, requestId))
      ? null
      : state.activeRequestId,
    activeRequestMode: state.activeRequestId !== null &&
      (requestId === undefined || requestIdsEqual(state.activeRequestId, requestId))
      ? null
      : state.activeRequestMode,
    pendingLive: nextPendingLive,
  };
}

function reducePush(state: LogPageState, action: LogPushAction): LogPageState {
  const existing = state.entries.find((entry) => entry.id === action.entry.id);
  const matches = matchesFilter(action.entry, state.filter);
  if (!existing && !matches) {
    return { ...state, totalCount: state.totalCount + 1 };
  }
  // A replacement can enter or leave the intersection. Keep its newest value
  // ahead of any stale copy still in flight, even when it just became hidden.
  const wasVisible = existing && matchesFilter(existing, state.filter);
  const pending = state.pendingLive.filter((entry) => entry.id !== action.entry.id);
  const entries = mergeEntries(state.entries, [action.entry]);
  const keepSelection = state.selectedId && (state.selectedId !== action.entry.id || matches);
  return {
    ...state,
    entries,
    totalCount: existing ? state.totalCount : state.totalCount + 1,
    filteredCount: Math.max(0, state.filteredCount + (matches ? 1 : 0) - (wasVisible ? 1 : 0)),
    selectedId: keepSelection ? state.selectedId : entries.find(entry => matchesFilter(entry, state.filter))?.id ?? null,
    pendingLive: [...pending, action.entry],
  };
}

function reduceRequest(state: LogPageState, action: LogPageRequestAction): LogPageState {
  if (action.generation !== undefined && action.generation !== state.generation) return state;
  return {
    ...state,
    activeRequestId: action.requestId,
    activeRequestMode: action.mode ?? "replace",
    retiredRequestId: null,
  };
}

function reduceClear(state: LogPageState): LogPageState {
  return {
    ...state,
    entries: [],
    totalCount: 0,
    filteredCount: 0,
    hasMore: false,
    selectedId: null,
    generation: state.generation + 1,
    activeRequestId: null,
    activeRequestMode: null,
    retiredRequestId: state.activeRequestId ?? state.retiredRequestId,
    pendingLive: [],
  };
}

function reduceFilter(state: LogPageState, action: LogFilterAction): LogPageState {
  const filter = normalizedFilter(action.filter);
  return {
    ...state,
    filter,
    selectedId: selectedIdFor(filterLogs(state.entries, filter), state.selectedId),
    generation: state.generation + 1,
    activeRequestId: null,
    activeRequestMode: null,
    retiredRequestId: state.activeRequestId ?? state.retiredRequestId,
  };
}

function applyLogPageAction(state: LogPageState, action: LogPageAction): LogPageState {
  switch (action.type) {
    case "request":
    case "page_requested":
      return reduceRequest(state, action);
    case "page":
    case "page_received":
      return reducePage(state, action);
    case "push":
    case "live":
    case "live_entry":
      return reducePush(state, action);
    case "command_logged":
      return reducePush(state, { type: "push", entry: action.payload });
    case "clear":
    case "cleared":
    case "command_logs_cleared":
      return reduceClear(state);
    case "select":
    case "selected":
      return {
        ...state,
        selectedId: action.id && state.entries.some((entry) => entry.id === action.id && matchesFilter(entry, state.filter))
          ? action.id
          : null,
      };
    case "filter":
    case "filter_changed":
      return reduceFilter(state, action);
  }
}

export function reduceLogPage(action: LogPageAction): LogPageState;
export function reduceLogPage(state: LogPageState, action: LogPageAction): LogPageState;
export function reduceLogPage(
  stateOrAction: LogPageState | LogPageAction,
  maybeAction?: LogPageAction,
): LogPageState {
  const state = maybeAction === undefined ? initialLogPageState : stateOrAction as LogPageState;
  const action = maybeAction === undefined ? stateOrAction as LogPageAction : maybeAction;
  return applyLogPageAction(state, action);
}

function sourceMatches(source: string, filter: LogSourceFilter | undefined): boolean {
  switch (filter ?? "all") {
    case "all":
      return true;
    case "cli":
      return source === "cli" || source === "daemon";
    case "daemon":
      return source === "daemon";
    case "mcp":
      return source === "mcp" || source.startsWith("mcp:");
    case "hook":
      return source === "hook";
    case "worker":
      return source.startsWith("worker:");
    default:
      return source === filter;
  }
}

function resultMatches(entry: CommandLogEntry, filter: LogFilter): boolean {
  const result = filter.result ?? filter.status;
  if (result === "ok" || result === true) return entry.ok;
  if (result === "failed" || result === false) return !entry.ok;
  if (filter.ok !== undefined) return entry.ok === filter.ok;
  return true;
}

function queryMatches(entry: CommandLogEntry, query: string | undefined): boolean {
  const needle = query?.trim().toLowerCase() ?? "";
  if (!needle) return true;
  return [
    entry.id,
    String(entry.seq),
    entry.command,
    entry.command_line,
    entry.source,
    entry.cwd ?? "",
    entry.output,
    entry.error ?? "",
    entry.argv.join(" "),
  ].some((value) => value.toLowerCase().includes(needle));
}

function matchesFilter(entry: CommandLogEntry, filter: LogFilter): boolean {
  return sourceMatches(entry.source, filter.source) &&
    resultMatches(entry, filter) &&
    queryMatches(entry, filter.query);
}

export function filterLogs(
  entries: readonly CommandLogEntry[],
  filter: LogFilter = { source: "all", result: "all", query: "" },
): CommandLogEntry[] {
  const normalized = normalizedFilter(filter);
  return entries.filter((entry) => matchesFilter(entry, normalized));
}
