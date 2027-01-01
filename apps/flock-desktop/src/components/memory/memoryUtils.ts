import type {
  SessionGraphRawEvent,
  SessionGraphRecallCard,
  SessionGraphSessionResponse,
  SessionGraphSource,
  SessionGraphTraceNode,
} from "../../types";

export type SearchMode = "recall" | "search" | "touched";
export type TimeRangeKey = "all" | "24h" | "7d" | "30d";
export type InspectorTab = "context" | "files" | "lineage";

export const RECENT_SEARCHES_KEY = "flock.globalMemory.recentSearches";
export const MAX_RECENT_SEARCHES = 6;
export const TIMELINE_PAGE_SIZE = 24;
export const TOUCHED_PAGE_SIZE = 30;
export const RECALL_PAGE_SIZE = 20;
export const SEARCH_PAGE_SIZE = 40;
export const WINDOW_TURN_OPTIONS = [2, 4, 8] as const;
export const BUDGET_OPTIONS = [
  { value: 8000, label: "8K" },
  { value: 12000, label: "12K" },
  { value: 24000, label: "24K" },
  { value: 0, label: "0" },
] as const;
export const ROLE_KINDS = ["user", "assistant", "tool", "tool_result"] as const;

export const TIME_RANGE_MS: Record<TimeRangeKey, number | null> = {
  all: null,
  "24h": 24 * 60 * 60 * 1000,
  "7d": 7 * 24 * 60 * 60 * 1000,
  "30d": 30 * 24 * 60 * 60 * 1000,
};

export interface ExpandedEventState {
  open: boolean;
  loading: boolean;
  error: string | null;
  event: SessionGraphRawEvent | null;
}

export interface SelectedTarget {
  rowKey: string;
  sessionId: string;
  source: string;
  title: string;
  workspace: string;
  aroundSeq: number | null;
  anchorStartSeq: number;
  anchorEndSeq: number;
  node?: string;
}

export interface DigestSegment {
  kind: "intent" | "answer" | "error" | "files" | "plain";
  text: string;
}

export interface ShareMemoryPayload {
  title: string;
  source: string;
  sessionId: string;
  workspace?: string;
  digestText: string;
  markdownText?: string;
  seqRange?: string;
}

export const ENTRY_KIND_TONE: Record<string, string> = {
  user: "blue",
  assistant: "green",
  tool: "amber",
  tool_result: "purple",
  title: "slate",
  session_link: "teal",
};

/**
 * Accessible dual-theme Tailwind badge styles (contrast >= 4.5:1 on both
 * Cloud White light and Midnight Indigo dark surfaces).
 */
export const TONE_BADGE_CLASS: Record<string, string> = {
  accent: "bg-indigo-500/12 text-indigo-700 dark:bg-indigo-400/18 dark:text-indigo-200 border-transparent",
  blue: "bg-blue-500/12 text-blue-700 dark:bg-blue-400/18 dark:text-blue-200 border-transparent",
  green: "bg-emerald-500/12 text-emerald-800 dark:bg-emerald-400/18 dark:text-emerald-200 border-transparent",
  amber: "bg-amber-500/14 text-amber-800 dark:bg-amber-400/18 dark:text-amber-200 border-transparent",
  purple: "bg-violet-500/12 text-violet-700 dark:bg-violet-400/18 dark:text-violet-200 border-transparent",
  teal: "bg-teal-500/12 text-teal-800 dark:bg-teal-400/18 dark:text-teal-200 border-transparent",
  red: "bg-red-500/12 text-red-700 dark:bg-red-400/18 dark:text-red-200 border-transparent",
  slate: "bg-secondary text-secondary-foreground border-transparent",
};

export const TONE_DOT_CLASS: Record<string, string> = {
  accent: "bg-indigo-500 dark:bg-indigo-400",
  blue: "bg-blue-500 dark:bg-blue-400",
  green: "bg-emerald-500 dark:bg-emerald-400",
  amber: "bg-amber-500 dark:bg-amber-400",
  purple: "bg-violet-500 dark:bg-violet-400",
  teal: "bg-teal-500 dark:bg-teal-400",
  red: "bg-red-500 dark:bg-red-400",
  slate: "bg-muted-foreground",
};

export function toneBadgeClass(tone?: string): string {
  return (tone && TONE_BADGE_CLASS[tone]) || TONE_BADGE_CLASS.slate;
}

export function sourceBadgeClass(source: string): string {
  const tone = SOURCE_TONE[source] ?? SOURCE_TONE[normalizeSessionGraphSource(source)] ?? "slate";
  return toneBadgeClass(tone);
}

export function sourceDotClass(source: string): string {
  const tone = SOURCE_TONE[source] ?? SOURCE_TONE[normalizeSessionGraphSource(source)] ?? "slate";
  return TONE_DOT_CLASS[tone] ?? TONE_DOT_CLASS.slate;
}

export function entryKindBadgeClass(kind: string): string {
  return toneBadgeClass(ENTRY_KIND_TONE[kind] ?? "slate");
}

/** Canonical SessionGraph source aliases. Backend source identity remains `pi`. */
export const PI_SOURCE_ALIASES = [
  "pi",
  "pi-code",
  "pi_code",
  "pi-agent",
  "pi_agent",
  "pi-coding-agent",
  "pi_coding_agent",
] as const;

const PI_SOURCE_KEYS = new Set(PI_SOURCE_ALIASES.map((source) => source.replace(/-/g, "_")));

export function normalizeSessionGraphSource(raw: string): string {
  const normalized = raw.trim().toLowerCase().replace(/-/g, "_");
  return PI_SOURCE_KEYS.has(normalized) ? "pi" : normalized;
}

function withPiSourceAliases<T>(value: T): Record<string, T> {
  return Object.fromEntries(PI_SOURCE_ALIASES.map((source) => [source, value]));
}

export const SOURCE_TONE: Record<string, string> = {
  dsh: "accent",
  antigravity: "green",
  chatgpt: "blue",
  codex: "blue",
  claude: "amber",
  claude_code: "amber",
  grok: "teal",
  grok_build: "teal",
  cursor: "teal",
  codebuddy: "teal",
  codebuddy_cn: "teal",
  zcode: "purple",
  qoder: "green",
  qodercli: "green",
  kimi: "blue",
  kimi_code: "blue",
  ...withPiSourceAliases("purple"),
  flock_rooms: "slate",
};

export const SOURCE_COLOR_VAR: Record<string, string> = {
  dsh: "var(--accent)",
  antigravity: "var(--green)",
  chatgpt: "var(--blue)",
  codex: "var(--blue)",
  claude: "var(--amber)",
  claude_code: "var(--amber)",
  grok: "var(--teal)",
  grok_build: "var(--teal)",
  cursor: "var(--teal)",
  codebuddy: "var(--teal)",
  codebuddy_cn: "var(--teal)",
  zcode: "var(--purple)",
  qoder: "var(--green)",
  qodercli: "var(--green)",
  kimi: "var(--blue)",
  kimi_code: "var(--blue)",
  ...withPiSourceAliases("var(--purple)"),
  flock_rooms: "var(--text-muted)",
};

export const SOURCES: SessionGraphSource[] = [
  "dsh",
  "antigravity",
  "chatgpt",
  "claude",
  "grok",
  "codebuddy",
  "zcode",
  "qoder",
  "kimi",
  "pi",
  "flock_rooms",
];

const VIRTUAL_DEVICE_PATHS = new Set([
  "",
  "null",
  "undefined",
  "nul",
  "con",
  "prn",
  "aux",
  "/dev/null",
  "/dev/zero",
  "/dev/full",
  "/dev/stdin",
  "/dev/stdout",
  "/dev/stderr",
  "/dev/random",
  "/dev/urandom",
  "//./nul",
  "/./nul",
  "//./con",
  "/./con",
  "com1",
  "com2",
  "com3",
  "com4",
  "com5",
  "com6",
  "com7",
  "com8",
  "com9",
  "lpt1",
  "lpt2",
  "lpt3",
  "lpt4",
  "lpt5",
  "lpt6",
  "lpt7",
  "lpt8",
  "lpt9",
]);

/**
 * Checks the normalized full path (not only basename) to filter out virtual
 * devices and bogus placeholder entries such as `/dev/null`, `nul`, `null`,
 * `undefined`, or empty strings.
 */
export function isRealFilePath(fp: string | null | undefined): boolean {
  if (typeof fp !== "string") return false;
  const norm = fp.trim().replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  if (!norm) return false;
  if (VIRTUAL_DEVICE_PATHS.has(norm)) return false;
  if (
    norm.endsWith("/dev/null") ||
    norm.endsWith("/dev/zero") ||
    norm.endsWith("/dev/full") ||
    norm.endsWith("/dev/stdout") ||
    norm.endsWith("/dev/stderr") ||
    norm.endsWith("/dev/stdin") ||
    norm.startsWith("/dev/fd/")
  ) {
    return false;
  }
  if (/^\/\/\.\//.test(norm)) return false;
  return true;
}

export function shortBaseName(path: string): string {
  if (typeof path !== "string") return "";
  const cleaned = path.trim().replace(/\\/g, "/").replace(/\/+$/, "");
  if (!cleaned) return path;
  const parts = cleaned.split("/");
  return parts[parts.length - 1] || cleaned;
}

export function loadRecentSearches(): string[] {
  try {
    const raw = window.localStorage.getItem(RECENT_SEARCHES_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((x): x is string => typeof x === "string" && x.trim().length > 0)
      .slice(0, MAX_RECENT_SEARCHES);
  } catch {
    return [];
  }
}

export function saveRecentSearches(items: string[]): void {
  try {
    window.localStorage.setItem(RECENT_SEARCHES_KEY, JSON.stringify(items));
  } catch {
    // ignore storage errors
  }
}

export function resolveTargetNode(
  item: { nodeId?: string; peerPrefix?: string },
  nodeFilter: string
): string | undefined {
  for (const tag of [item.nodeId, item.peerPrefix]) {
    const value = tag?.trim();
    if (value && value.toLowerCase() !== "all") return value;
  }
  const fallback = nodeFilter.trim();
  return fallback && !/^(all|local)$/i.test(fallback) ? fallback : undefined;
}

export function memoryShortcut(event: KeyboardEvent, hostDialog?: Element | null): "focus" | "escape" | "previous" | "next" | null {
  if (event.defaultPrevented || event.repeat || event.isComposing || event.keyCode === 229 ||
      event.altKey || event.shiftKey) return null;
  const target = typeof Element !== "undefined" && event.target instanceof Element ? event.target : null;
  const boundary = target?.closest("dialog,[role=dialog],[role=alertdialog],[role=listbox],[role=menu],[role=option]");
  if (boundary && boundary !== hostDialog) return null;
  if (event.key === "Escape" && !event.ctrlKey && !event.metaKey) {
    return target?.closest('[aria-expanded=true][role=combobox]') ? null : "escape";
  }
  if (target?.closest([
    "input", "textarea", "select", "option", "[contenteditable]:not([contenteditable=false])",
    "[role=textbox]", "[role=searchbox]", "[role=combobox]", "[role=spinbutton]",
  ].join(","))) return null;
  if (event.ctrlKey || event.metaKey) {
    return event.ctrlKey !== event.metaKey && event.key.toLowerCase() === "k" ? "focus" : null;
  }
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return null;
  if (target && target.closest("[data-memory-row]") !== target && target.closest([
    "button", "summary", "[aria-expanded]", "[aria-haspopup]", "[role=button]",
    "[role^=menuitem]", "[role=tablist]", "[role=slider]", "[role=tabpanel]",
  ].join(","))) return null;
  return event.key === "ArrowDown" ? "next" : "previous";
}

export function formatRawEventPayload(ev: SessionGraphRawEvent): string {
  const payload =
    ev.data !== undefined ? ev.data : ev.record !== undefined ? ev.record : ev;
  if (typeof payload === "string") return payload;
  try {
    return JSON.stringify(payload, null, 2);
  } catch {
    return String(payload);
  }
}

export function parseDigestSegments(digest: string): DigestSegment[] {
  const raw = typeof digest === "string" ? digest.trim() : "";
  if (!raw) return [];
  const parts = raw
    .split(/\s+\|\s+/)
    .map((p) => p.trim())
    .filter(Boolean);
  const segments: DigestSegment[] = [];
  for (const part of parts) {
    if (/^Q:\s*/i.test(part)) {
      segments.push({ kind: "intent", text: part.replace(/^Q:\s*/i, "") });
    } else if (/^A:\s*/i.test(part)) {
      segments.push({ kind: "answer", text: part.replace(/^A:\s*/i, "") });
    } else if (/^E:\s*/i.test(part)) {
      segments.push({ kind: "error", text: part.replace(/^E:\s*/i, "") });
    } else if (/^F:\s*/i.test(part)) {
      segments.push({ kind: "files", text: part.replace(/^F:\s*/i, "") });
    } else {
      segments.push({ kind: "plain", text: part });
    }
  }
  return segments;
}

export function computeSince(range: TimeRangeKey): number | undefined {
  const delta = TIME_RANGE_MS[range];
  return delta === null ? undefined : Date.now() - delta;
}

export function countTraceDescendants(
  nodes: SessionGraphTraceNode[] | undefined
): number {
  if (!nodes || nodes.length === 0) return 0;
  let total = 0;
  for (const n of nodes) {
    total += 1 + countTraceDescendants(n.descendants);
  }
  return total;
}

/**
 * Only send `end_seq` during downward L3 pagination when the window came from
 * an explicit `around_seq` request AND reports a bounded upper seq that is
 * >= `nextSeq`. Never send `end_seq < nextSeq` (prevents the v5 pagination deadlock).
 */
export function computeLoadMoreEndSeq(
  selected: SelectedTarget,
  data: SessionGraphSessionResponse,
  nextSeq: number
): number | undefined {
  const bounded = data.window?.boundedEndSeq;
  if (selected.aroundSeq !== null && bounded != null && bounded >= nextSeq) {
    return bounded;
  }
  return undefined;
}

export function buildSessionCacheKey(sessionId: string, node?: string): string {
  return `${node?.trim() || "local"}::${sessionId}`;
}

export function buildContextMarkdown(
  target: SelectedTarget,
  data: SessionGraphSessionResponse
): string {
  const lines: string[] = [
    `# ${target.title}`,
    `- source: \`${target.source}\``,
    `- session_id: \`${target.sessionId}\``,
  ];
  if (target.workspace) lines.push(`- workspace: \`${target.workspace}\``);
  lines.push(
    `- window: \`seq ${data.window.startSeq ?? 0}..${data.window.endSeq ?? 0}\` (${data.usedChars} chars)`
  );
  lines.push("");
  for (const entry of data.entries) {
    const turnTag = typeof entry.turn === "number" ? ` T${entry.turn}` : "";
    lines.push(`### ${entry.kind} (#${entry.seq}${turnTag})`);
    if (entry.folded) {
      lines.push(`> ${entry.text}`);
    } else {
      lines.push(entry.text);
    }
    lines.push("");
  }
  return lines.join("\n").trim();
}

export function buildCardDigestMarkdown(card: SessionGraphRecallCard): string {
  const lines: string[] = [
    `**${card.title || "Untitled session"}**`,
    `- source: \`${card.source}\` · seq \`${card.startSeq}..${card.endSeq}\` · session \`${card.sessionId}\``,
  ];
  if (card.workspace) lines.push(`- workspace: \`${card.workspace}\``);
  const segs = parseDigestSegments(card.digest);
  if (segs.length > 0) {
    lines.push("");
    for (const seg of segs) {
      if (seg.kind === "intent") lines.push(`- **Intent:** ${seg.text}`);
      else if (seg.kind === "answer") lines.push(`- **Conclusion:** ${seg.text}`);
      else if (seg.kind === "error") lines.push(`- **Error:** ${seg.text}`);
      else if (seg.kind === "files") {
        const real = seg.text
          .split(/,\s*/)
          .filter((f) => isRealFilePath(f));
        if (real.length > 0) lines.push(`- **Files:** ${real.join(", ")}`);
      } else {
        lines.push(seg.text);
      }
    }
  } else if (typeof card.digest === "string" && card.digest.trim()) {
    lines.push("", card.digest.trim());
  }
  return lines.join("\n").trim();
}

export function extractHighlightTerms(rawQuery: string): string[] {
  const clean = rawQuery.trim();
  if (!clean) return [];
  const terms = clean
    .split(/[\s,;|/]+/)
    .map((t) => t.trim())
    .filter((t) => t.length >= 2)
    .slice(0, 8);
  return Array.from(new Set(terms));
}

export function dedupeByKey<T>(items: T[], getKey: (item: T) => string): T[] {
  const seen = new Set<string>();
  const out: T[] = [];
  for (const item of items) {
    const key = getKey(item);
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(item);
  }
  return out;
}
