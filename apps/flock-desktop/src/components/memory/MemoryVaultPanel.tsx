import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { BookOpen, Plus, RefreshCw, Sparkles } from "lucide-react";
import { api, ApiError, createVaultApi } from "../../api";
import { LearningReview } from "./LearningReview";
import { ConflictReview } from "./ConflictReview";
import { MemoryVaultSearch } from "./MemoryVaultSearch";
import { noteId, noteKey } from "./vaultIdentity";
import { RetrievalBadge, ScoreBreakdownPill } from "./MemoryRetrievalBadges";
import type { MemoryRetrieval, MemoryScoreBreakdown } from "./memoryModelApi";
import { Badge } from "@/components/ui/badge";
import { ConsolidationAdvice } from "./MemoryAdvice";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { cn } from "@/lib/utils";
import { composing, guardButtonActivation, ignoreKey, listIndex } from "../ui/keyboard";
import type {
  MemoryVaultScope,
  MemoryVaultKind,
  MemoryVaultNote,
  MemoryVaultSearchHit,
  MemoryVaultSnapshot,
  MemoryVaultSaveRequest,
  MemoryVaultUpsertResponse,
  MemoryVaultConsolidateRequest,
  MemoryVaultConsolidateResponse,
} from "../../types";
export type {
  MemoryVaultScope,
  MemoryVaultKind,
  MemoryVaultNote,
  MemoryVaultSnapshot,
  MemoryVaultSaveResponse,
  MemoryVaultConsolidateRequest,
  MemoryVaultConsolidateResponse as MemoryVaultConsolidateReport,
} from "../../types";

const scopes = ["global", "workspace", "agent", "shared"] as const;
const kinds = ["user", "feedback", "project", "reference"] as const;
type RecallCard = {
  title?: string; digest: string; source?: string; sessionId?: string; score_breakdown?: MemoryScoreBreakdown;
};
type Client = (url: string, init: RequestInit) => Promise<Response>;
type Lang = "en" | "zh";
export interface MemoryVaultPanelProps {
  embeddingRevision?: number;
  localWorkspaces?: readonly string[];
  client?: Client;
  online?: boolean;
  lang?: Lang;
  fallbackCards?: readonly RecallCard[];
  fallbackRetrieval?: MemoryRetrieval;
  recallCards?: readonly RecallCard[];
}

// memory_v2 uses decimal KB for the UTF-8 index, independent of the UI locale.
const maxLines = 200;
const maxBytes = 25_000;
const labels = {
  en: {
    all: "All",
    global: "Global",
    workspace: "Workspace",
    agent: "Agent",
    shared: "Shared",
    user: "User",
    feedback: "Feedback",
    project: "Project",
    reference: "Reference",
  },
  zh: {
    all: "全部",
    global: "全局",
    workspace: "工作区",
    agent: "智能体",
    shared: "共享",
    user: "用户",
    feedback: "反馈",
    project: "项目",
    reference: "参考",
  },
};
const rowKey = (n: MemoryVaultNote, index: number) => noteKey(n) ?? index;
const noteKind = (n: MemoryVaultNote) => n.kind ?? n.type;
const noteBody = (n: MemoryVaultNote) => n.body ?? n.content;

const count = (value: unknown) =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : undefined;

function validNote(note: MemoryVaultNote) {
  if (!note || !scopes.includes(note.scope)) return false;
  const kind = noteKind(note);
  return (
    (kind == null || kinds.includes(kind)) &&
    [
      note.id,
      note.key,
      note.slug,
      note.path,
      note.title,
      note.body,
      note.content,
      note.summary,
      note.workspace,
      note.agent,
    ].every(value => value == null || typeof value === "string") &&
    (note.tags == null || (Array.isArray(note.tags) && note.tags.every(tag => typeof tag === "string")))
  );
}

class VaultError extends Error {
  constructor(readonly status: number, message: string) {
    super(message);
  }
}

async function request<T>(client: Client, path: string, init: RequestInit): Promise<T> {
  const headers = new Headers(init.headers);
  if (init.body) headers.set("Content-Type", "application/json");
  const response = await client(path, { ...init, headers });
  const text = await response.text();
  let data;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    if (response.ok) throw new VaultError(502, "");
  }
  if (!response.ok) {
    const reason = data?.message ?? data?.error?.message ?? data?.reason ?? data?.error ?? data?.detail ?? data ?? text;
    throw new VaultError(response.status, typeof reason === "string" ? reason : "");
  }
  return data;
}

function versionCondition(value: unknown) {
  if (typeof value !== "string" || !value.trim()) throw new VaultError(412, "");
  return value.startsWith('"') || value.startsWith('W/"') ? value : `"${value}"`;
}

function Warnings({ items }: { items?: string[] }) {
  const warnings = Array.isArray(items) ? items.filter(item => typeof item === "string") : [];
  return warnings.length ? (
    <ul
      className="m-0 list-disc rounded-lg bg-amber-500/12 py-2 ps-6 pe-3 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
      role="status"
    >
      {warnings.map((warning, i) => (
        <li key={i}>{warning}</li>
      ))}
    </ul>
  ) : null;
}

function Age({ item, zh }: { item: Pick<MemoryVaultNote, "stale" | "staleness_days">; zh: boolean }) {
  const days = count(item.staleness_days);
  const stale = item.stale === true;
  if (!stale && !days) return null;
  return (
    <span
      className={cn(
        "text-[11px]",
        stale
          ? "rounded-md bg-amber-500/14 px-1.5 py-0.5 font-medium text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
          : "text-muted-foreground"
      )}
    >
      {stale && (zh ? "已过期" : "Stale")}
      {stale && days != null && " · "}
      {days != null && (zh ? `过期阈值 ${days} 天` : `Review after ${days} ${days === 1 ? "day" : "days"}`)}
    </span>
  );
}

function Capacity({ value, limit, unit, zh }: { value: number; limit: number; unit: string; zh: boolean }) {
  const reading = count(value);
  const used = reading ?? 0;
  const percent = (used / limit) * 100;
  const full = percent >= 100;
  const tone = full ? "danger" : percent >= 80 ? "warn" : "ok";
  const usage = `${reading ?? (zh ? "未知" : "Unknown")} / ${limit} ${unit}`;
  return (
    <div className="flex min-w-0 flex-col gap-1.5 rounded-xl bg-secondary/45 p-3">
      <div className="flex items-center justify-between gap-2 text-xs">
        <span className="font-mono text-muted-foreground tabular-nums">{usage}</span>
        <strong className="font-mono text-foreground tabular-nums">
          {reading == null ? "—" : `${Math.floor(percent)}%`}
        </strong>
      </div>
      <div
        className={cn(
          "h-2 w-full overflow-hidden rounded-full bg-secondary",
          "[&_.gm-budget-fill]:h-full [&_.gm-budget-fill]:rounded-full [&_.gm-budget-fill]:transition-all",
          "[&_.gm-budget-fill.ok]:bg-emerald-500 [&_.gm-budget-fill.warn]:bg-amber-500 [&_.gm-budget-fill.danger]:bg-destructive"
        )}
        role="progressbar"
        aria-label={`MEMORY.md · ${unit}`}
        aria-valuemin={0}
        aria-valuemax={limit}
        aria-valuenow={Math.min(used, limit)}
        aria-valuetext={usage}
      >
        <div
          className={`gm-budget-fill ${tone}`}
          style={{ width: Math.min(percent, 100) + "%" }}
        />
      </div>
      {tone !== "ok" && (
        <div
          role={full ? "alert" : "status"}
          className={cn(
            "rounded-md px-2 py-1 text-[11px] font-medium",
            full
              ? "bg-destructive/12 text-destructive dark:bg-destructive/18 dark:text-red-200"
              : "bg-amber-500/12 text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
          )}
        >
          {full
            ? zh
              ? "已达到或超过上限"
              : "Limit reached or exceeded"
            : zh
              ? "已使用至少 80% 容量"
              : "At least 80% of capacity used"}
        </div>
      )}
    </div>
  );
}

type Filter = "all" | MemoryVaultScope | MemoryVaultKind;
function FilterTabs<T extends Filter>({
  choices,
  label,
  prefix,
  panel,
  lang,
  value,
  change,
  disabled,
}: {
  choices: readonly T[];
  label: string;
  prefix: string;
  panel: string;
  lang: Lang;
  value: T;
  change: (value: T) => void;
  disabled: boolean;
}) {
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span className="w-16 shrink-0 text-[11px] font-semibold text-muted-foreground">{label}</span>
      <div
        role="tablist"
        aria-label={label}
        className="inline-flex flex-wrap items-center gap-0.5 rounded-full bg-secondary/70 p-0.5"
      >
        {choices.map((choice, i) => (
          <button
            key={choice}
            type="button"
            role="tab"
            id={prefix + choice}
            disabled={disabled}
            aria-controls={panel}
            aria-selected={choice === value}
            tabIndex={choice === value ? 0 : -1}
            className={cn(
              "inline-flex h-6 cursor-pointer items-center rounded-full px-2.5 text-[11px] font-medium transition-all outline-none",
              "focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50",
              choice === value
                ? "bg-card text-foreground shadow-xs"
                : "text-muted-foreground hover:text-foreground"
            )}
            onClick={() => change(choice)}
            onKeyDown={event => {
              if (ignoreKey(event) || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
              const last = choices.length - 1;
              const next = {
                ArrowLeft: i ? i - 1 : last,
                ArrowRight: i === last ? 0 : i + 1,
                Home: 0,
                End: last,
              }[event.key];
              if (next == null) return;
              event.preventDefault();
              event.stopPropagation();
              document.getElementById(prefix + choices[next])?.focus();
              change(choices[next]);
            }}
          >
            {labels[lang][choice]}
          </button>
        ))}
      </div>
    </div>
  );
}

interface Draft {
  original?: MemoryVaultNote;
  etag?: string;
  scope: MemoryVaultScope;
  kind: MemoryVaultKind;
  title: string;
  body: string;
  workspace: string;
  agent: string;
}

function upsertBody(draft: Draft): MemoryVaultSaveRequest {
  const note = draft.original;
  const context = note?.scope === draft.scope ? note : undefined;
  return {
    id: note && noteId(note),
    scope: draft.scope,
    type: draft.kind,
    title: draft.title,
    content: draft.body,
    workspace: draft.scope === "workspace" ? draft.workspace.trim() : context?.workspace,
    agent: draft.scope === "agent" ? draft.agent.trim() : context?.agent,
    tags: note?.tags,
    draft: note?.draft,
    staleness_days: count(note?.staleness_days),
  };
}

function Editor({
  draft,
  update,
  submit,
  cancel,
  lang,
  busy,
  blocked,
  errorId,
}: {
  draft: Draft;
  update: (draft: Draft) => void;
  submit: () => void;
  cancel: () => void;
  lang: Lang;
  busy: boolean;
  blocked: boolean;
  errorId?: string;
}) {
  const id = useId();
  const zh = lang === "zh";
  const name = draft.scope === "workspace" || draft.scope === "agent" ? draft.scope : null;
  const invalidName = !!name && !!draft[name] && !draft[name].trim();
  const invalidBody = !!draft.body && !draft.body.trim();
  const valid = !!draft.body.trim() && (!name || !!draft[name].trim());
  const nativeSelectClass =
    "h-8 rounded-md border border-input bg-background/70 px-2.5 text-xs text-foreground outline-none focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/35 disabled:opacity-50";
  return (
    <form
      className="flex flex-col gap-2.5"
      aria-describedby={errorId}
      onKeyDown={event => {
        if (
          event.key === "Enter" &&
          (event.repeat || composing(event.nativeEvent)) &&
          (event.target as HTMLElement).tagName === "INPUT"
        )
          event.preventDefault();
      }}
      onSubmit={event => {
        event.preventDefault();
        if (valid && !blocked && !busy) submit();
      }}
    >
      <div className="flex flex-col gap-1">
        <label className="text-[11px] font-medium text-muted-foreground" htmlFor={id + "title"}>
          {zh ? "标题" : "Title"}
        </label>
        <Input
          autoFocus={!blocked}
          id={id + "title"}
          value={draft.title}
          disabled={busy}
          onChange={e => update({ ...draft, title: e.target.value })}
        />
      </div>
      <div className="flex flex-wrap items-center gap-3">
        <div className="flex items-center gap-1.5">
          <label className="text-[11px] font-medium text-muted-foreground" htmlFor={id + "scope"}>
            {zh ? "作用域" : "Scope"}
          </label>
          <select
            className={nativeSelectClass}
            id={id + "scope"}
            disabled={busy}
            value={draft.scope}
            onChange={e => update({ ...draft, scope: e.target.value as MemoryVaultScope })}
          >
            {scopes.map(scope => (
              <option key={scope} value={scope}>
                {labels[lang][scope]}
              </option>
            ))}
          </select>
        </div>
        <div className="flex items-center gap-1.5">
          <label className="text-[11px] font-medium text-muted-foreground" htmlFor={id + "kind"}>
            {zh ? "类型" : "Kind"}
          </label>
          <select
            className={nativeSelectClass}
            id={id + "kind"}
            disabled={busy}
            value={draft.kind}
            onChange={e => update({ ...draft, kind: e.target.value as MemoryVaultKind })}
          >
            {kinds.map(kind => (
              <option key={kind} value={kind}>
                {labels[lang][kind]}
              </option>
            ))}
          </select>
        </div>
      </div>
      {name && (
        <div className="flex flex-col gap-1">
          <label className="text-[11px] font-medium text-muted-foreground" htmlFor={id + name}>
            {labels[lang][name]}
            {zh ? "名称" : " name"}
          </label>
          <Input
            id={id + name}
            required
            disabled={busy}
            value={draft[name]}
            aria-invalid={invalidName}
            aria-describedby={invalidName ? id + "blank" : undefined}
            onChange={e => update({ ...draft, [name]: e.target.value })}
          />
        </div>
      )}
      <div className="flex flex-col gap-1">
        <label className="text-[11px] font-medium text-muted-foreground" htmlFor={id + "body"}>
          {zh ? "Markdown 正文" : "Markdown body"}
        </label>
        <Textarea
          id={id + "body"}
          className="min-h-[180px] resize-y font-mono text-xs leading-relaxed"
          rows={10}
          aria-invalid={invalidBody}
          aria-describedby={invalidBody ? id + "blank" : undefined}
          required
          value={draft.body}
          disabled={busy}
          onChange={e => update({ ...draft, body: e.target.value })}
        />
      </div>
      <div className="flex flex-wrap items-center gap-2 pt-1">
        {(invalidBody || invalidName) && (
          <span role="alert" id={id + "blank"} className="text-xs text-destructive">
            {zh ? "必填项不能只包含空格" : "Required fields cannot contain only whitespace."}
          </span>
        )}
        <Button type="submit" size="sm" disabled={busy || blocked || !valid}>
          {busy ? (zh ? "保存中…" : "Saving…") : zh ? "保存" : "Save"}
        </Button>
        <Button type="button" variant="outline" size="sm" disabled={busy} onClick={cancel}>
          {zh ? "放弃草稿" : "Discard draft"}
        </Button>
      </div>
    </form>
  );
}

type Action = "save" | "delete" | "consolidate";
type Result = { action: Action; warnings?: string[]; report?: MemoryVaultConsolidateResponse };

function Outcome({ result, zh }: { result: Result; zh: boolean }) {
  const { report } = result;
  const counts =
    report &&
    [
      [zh ? "扫描" : "Scanned", report.scanned],
      [zh ? "重复" : "Duplicates", report.duplicates],
      [zh ? "合并" : "Merged", report.merged],
      [zh ? "移除" : "Removed", report.removed],
    ]
      .filter(([, value]) => count(value) != null)
      .map(pair => pair.join(" "))
      .join(" · ");
  return (
    <>
      <div
        className="flex flex-wrap items-center gap-2 rounded-lg bg-emerald-500/12 px-3 py-2 text-xs text-emerald-800 dark:bg-emerald-400/18 dark:text-emerald-200"
        role="status"
      >
        {report ? (
          <>
            <strong>
              {report.dry_run
                ? zh
                  ? "预演预览，未落盘"
                  : "Preview only · No changes written"
                : zh
                  ? "已执行整合"
                  : "Consolidation applied"}
            </strong>
            {counts && <span>{counts}</span>}
            {typeof report.summary === "string" && <span>{report.summary}</span>}
          </>
        ) : result.action === "save" ? (
          zh ? (
            "笔记已保存"
          ) : (
            "Note saved"
          )
        ) : zh ? (
          "笔记已删除"
        ) : (
          "Note deleted"
        )}
      </div>
      {report?.dry_run && <ConsolidationAdvice zh={zh} advice={report.refiner} />}
      <Warnings items={report?.warnings ?? result.warnings} />
    </>
  );
}

function asError(error: unknown) {
  if (error instanceof ApiError) {
    let reason = error.body;
    try {
      const data = JSON.parse(reason);
      reason = data?.message ?? data?.error?.message ?? data?.error ?? data?.detail ?? reason;
    } catch {
      /* The hub can also return a plain-text error. */
    }
    return new VaultError(error.status, typeof reason === "string" ? reason : "");
  }
  if (error instanceof SyntaxError) return new VaultError(502, "");
  return error instanceof VaultError ? error : new VaultError(0, "");
}

export function MemoryVaultPanel({
  localWorkspaces = [],
  embeddingRevision = 0,
  client,
  online = true,
  lang = "en",
  fallbackCards,
  fallbackRetrieval,
  recallCards,
}: MemoryVaultPanelProps) {
  const id = useId();
  const zh = lang === "zh";
  const vault = useMemo(
    () => (client ? createVaultApi((path, init) => request(client, path, init)) : api),
    [client]
  );
  const [filteredOnly, setFilteredOnly] = useState(false);
  const [filterVerified, setFilterVerified] = useState(false);
  const [filterWarning, setFilterWarning] = useState<string | null>(null);
  const [scope, setScope] = useState<MemoryVaultScope | "all">("all");
  const [kind, setKind] = useState<MemoryVaultKind | "all">("all");
  const [snapshot, setSnapshot] = useState<MemoryVaultSnapshot | null>(null);
  const [selection, setSelection] = useState<string | number>();
  const [opened, setOpened] = useState<MemoryVaultSearchHit>();
  const [revision, setRevision] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<VaultError | null>(null);
  const [result, setResult] = useState<Result | null>(null);
  const [draft, setDraft] = useState<Draft>();
  const [compare, setCompare] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<MemoryVaultNote>();
  const [dryRun, setDryRun] = useState(true);
  const [pending, setPending] = useState<Action>();
  const [learning, setLearning] = useState(false);
  const restoreAction = useRef<"new" | "edit" | "delete" | "list" | null>(null);
  const writing = useRef<AbortController | null>(null);

  useEffect(() => {
    const read = new AbortController();
    setLoading(online);
    setFilterWarning(null);
    setFilterVerified(false);
    setSnapshot(null);
    setDeleteTarget(undefined);
    setDryRun(true);
    setPending(undefined);
    if (!online) {
      setResult(null);
      setError(new VaultError(0, ""));
      return;
    }
    vault
      .vaultList(
        opened ? {
          id: opened.id,
          scope: opened.scope,
          workspace: opened.workspace ?? undefined,
          agent: opened.agent ?? undefined,
        } : {
          scope: scope === "all" ? undefined : scope,
          kind: kind === "all" ? undefined : kind,
        },
        { signal: read.signal }
      )
      .then(data => {
        if (read.signal.aborted) return;
        if (!Array.isArray(data?.notes) || !data.notes.every(validNote)) throw new VaultError(502, "");
        // Never fall through to another note if an older Hub ignores the ID filter.
        if (opened) {
          const exact = data.notes.filter(n => n.draft !== true && noteKey(n) === noteKey(opened));
          data = { ...data, notes: exact.length === 1 ? exact : [], total: exact.length === 1 ? 1 : 0 };
        }
        setSnapshot({
          ...data,
          total: Math.max(count(data.total) ?? 0, data.notes.length),
          memory_md: typeof data.memory_md === "string" ? data.memory_md : "",
        });
        setError(null);
      })
      .catch(reason => {
        if (!read.signal.aborted) setError(asError(reason));
      })
      .finally(() => {
        if (!read.signal.aborted) setLoading(false);
      });
    return () => {
      read.abort();
      writing.current?.abort();
      writing.current = null;
    };
  }, [vault, online, scope, kind, revision, opened]);

  const notes =
    snapshot?.notes.filter(
      n => !!opened || ((scope === "all" || n.scope === scope) && (kind === "all" || noteKind(n) === kind))
    ) ?? [];
  const selected = notes.find((note, i) => rowKey(note, i) === selection) ?? notes[0];
  const confirm = !!deleteTarget && deleteTarget === selected;
  const originalKey = draft?.original && noteKey(draft.original);
  const latest = originalKey && notes.find(note => noteKey(note) === originalKey);
  const busy = !online || loading || !!pending || learning;
  const scoped = filteredOnly && (scope !== "all" || kind !== "all");
  const conflict = error?.status === 409 || error?.status === 412;
  const offline = error && [0, 404, 503, 504].includes(error.status);
  const cards = fallbackCards ?? recallCards ?? [];

  useLayoutEffect(() => {
    if (!restoreAction.current || draft || confirm || pending || loading) return;
    const action = restoreAction.current;
    restoreAction.current = null;
    const missing = action === "edit" && selection != null && selected && noteKey(selected) !== selection;
    const target = action === "list" || missing ? (selected ? "note0" : "new") : action;
    const trigger = document.getElementById(id + target);
    const fallback = document.getElementById(id) ?? document.getElementById(id + "vault");
    (trigger && !trigger.matches(":disabled") ? trigger : fallback)?.focus();
  }, [id, draft, confirm, pending, loading, selected, selection]);

  function cancelDelete() {
    restoreAction.current = "delete";
    setDeleteTarget(undefined);
  }

  function reload() {
    setResult(null);
    setCompare(!!draft?.original);
    setRevision(n => n + 1);
  }

  function openResult(hit?: MemoryVaultSearchHit) {
    restoreAction.current = "list";
    setLoading(true);
    setSnapshot(null);
    setResult(null);
    setError(null);
    setOpened(hit && { ...hit });
    if (hit) setSelection(noteKey(hit));
  }

  function edit(original?: MemoryVaultNote) {
    setError(null);
    setResult(null);
    setDeleteTarget(undefined);
    setDraft({
      original,
      etag: original?.etag || snapshot?.etag,
      scope: original?.scope ?? (scope === "all" ? "global" : scope),
      kind: (original && noteKind(original)) ?? (kind === "all" ? "user" : kind),
      title: original?.title ?? "",
      body: original ? (noteBody(original) ?? "") : "",
      workspace: original?.workspace ?? "",
      agent: original?.agent ?? "",
    });
  }

  async function write(action: Action) {
    if (writing.current || !snapshot || busy || conflict || compare) return;
    if (action === "delete" && !confirm) return;
    if (action === "consolidate" && scoped && !dryRun && !filterVerified) return;
    const controller = new AbortController();
    const { signal } = controller;
    writing.current = controller;
    setPending(action);
    setFilterWarning(null);
    setError(null);
    setResult(null);
    try {
      if (action === "consolidate") {
        setFilterVerified(false);
        const body: MemoryVaultConsolidateRequest = { dry_run: dryRun };
        if (filteredOnly && scope !== "all") body.scope = scope;
        if (filteredOnly && kind !== "all") body.kind = kind;
        const planTag = result?.report?.dry_run ? result.report.etag : undefined;
        const report = await vault.vaultConsolidate(body, {
          signal,
          ifMatch: dryRun ? undefined : versionCondition(planTag ?? snapshot.etag),
        });
        if (signal.aborted) return;
        if (report?.dry_run !== dryRun) throw new VaultError(502, "");
        const preview = report.dry_run;
        if (scoped && dryRun) {
          const all = await vault.vaultList(undefined, { signal });
          if (signal.aborted) return;
          if (
            report.dry_run !== true ||
            report.scanned !== snapshot.total ||
            count(all?.total) == null ||
            all.total <= report.scanned
          ) {
            setFilterWarning(
              zh
                ? "无法确认服务端支持筛选整合。未执行写入，请检查全库范围。"
                : "Could not verify the filtered preview. No changes applied. Review the whole vault before continuing."
            );
            return;
          }
          setFilterVerified(true);
        }
        setResult({ action, report: { ...report, dry_run: preview } });
        setDryRun(true);
        if (preview) return;
      } else {
        const target = action === "delete" ? deleteTarget : draft?.original;
        const tag = action === "delete" ? target?.etag || snapshot.etag : draft?.etag;
        let ifMatch: string | undefined;
        const targetId = target && noteId(target);
        if (target) {
          if (!targetId) throw new VaultError(412, "");
          ifMatch = versionCondition(tag);
        }
        if (action === "delete") {
          if (!targetId || !target) return;
          const result = await vault.vaultDelete(
            targetId,
            {
              scope: target.scope,
              workspace: target.workspace ?? undefined,
              agent: target.agent ?? undefined,
            },
            { ifMatch, signal }
          );
          if (signal.aborted) return;
          if (result?.deleted !== true || result.id !== targetId) {
            throw new VaultError(
              502,
              zh ? "未能确认笔记已删除，请刷新核对。" : "Deletion unconfirmed. Refresh to verify."
            );
          }
          restoreAction.current = "list";
          setSelection(undefined);
          setOpened(undefined);
          setDeleteTarget(undefined);
          setResult({ action });
        } else if (draft) {
          const body = upsertBody(draft);
          const saved = (await vault.vaultSave(body, { ifMatch, signal })) as MemoryVaultUpsertResponse;
          if (signal.aborted) return;
          if (!saved || typeof saved !== "object") throw new VaultError(502, "");
          const note = "note" in saved ? saved.note : saved;
          const savedId = validNote(note) && noteId(note);
          if (!savedId || (targetId && savedId !== targetId)) throw new VaultError(502, "");
          restoreAction.current = draft.original ? "edit" : "new";
          setSelection(noteKey(note));
          setResult({ action, warnings: "note" in saved ? saved.warnings : undefined });
          if (opened) setOpened({ ...note, id: savedId });
          else {
            if (scope !== "all") setScope(draft.scope);
            if (kind !== "all") setKind(draft.kind);
          }
          setDraft(undefined);
        }
      }
      setLoading(true);
      setRevision(n => n + 1);
    } catch (reason) {
      if (!signal.aborted) {
        if (action === "consolidate") setDryRun(true);
        setError(asError(reason));
      }
    } finally {
      if (!signal.aborted) {
        writing.current = null;
        setPending(undefined);
      }
    }
  }

  const heading = zh ? "Markdown 记忆库" : "Markdown Memory Vault";
  const locked = !!draft || !!pending || learning;
  return (
    <section
      className="flex h-full min-h-0 flex-col gap-4 overflow-y-auto rounded-xl border border-border bg-card p-4 shadow-xs sm:p-5"
      id={id + "vault"}
      tabIndex={-1}
      onKeyDownCapture={guardButtonActivation}
      aria-label={heading}
      lang={lang}
      style={{ overflowWrap: "anywhere" }}
    >
      <header className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-2.5">
          <div className="inline-flex size-9 items-center justify-center rounded-xl bg-primary/12 text-primary dark:bg-primary/20 dark:text-indigo-300">
            <BookOpen size={18} aria-hidden="true" />
          </div>
          <h2 className="m-0 text-base font-semibold tracking-tight text-foreground">{heading}</h2>
          <Badge variant="secondary" className="font-mono text-[10px]">
            {zh ? "记忆库 v2" : "Memory v2"}
          </Badge>
        </div>
        {snapshot && !offline && !opened && (
          <Button
            type="button"
            size="sm"
            disabled={busy || !!draft || conflict}
            id={id + "new"}
            onClick={() => edit()}
          >
            <Plus size={14} aria-hidden="true" />
            {zh ? "新建笔记" : "New note"}
          </Button>
        )}
      </header>

      {online && !offline && (
        <LearningReview
          zh={zh}
          disabled={!snapshot || busy || !!draft || conflict || confirm}
          workspaces={localWorkspaces}
          learn={vault.vaultLearn}
          setBusy={setLearning}
          onPublish={reload}
        />
      )}
      {online && !offline && (
        <ConflictReview
          zh={zh}
          disabled={!snapshot || busy || !!draft || conflict || confirm}
          review={vault.vaultConflicts}
          setBusy={setLearning}
          onChange={reload}
        />
      )}
      {filterWarning && (
        <div
          className="rounded-lg bg-amber-500/12 px-3 py-2 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
          role="alert"
        >
          {filterWarning}
        </div>
      )}
      {result && <Outcome result={result} zh={zh} />}

      {offline ? (
        <div className="flex flex-col gap-3">
          <div
            role="alert"
            className="rounded-lg bg-amber-500/12 px-3 py-2 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
          >
            {error.status
              ? `${zh ? "Vault 端点不可用" : "Vault endpoint unavailable"} (${error.status})`
              : zh
                ? "离线或无法连接 Vault"
                : "Offline or unable to reach the vault"}
            {draft && (zh ? " · 草稿已保留" : " · Draft preserved")}
          </div>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <strong className="text-xs font-semibold text-foreground">
              {zh ? "Recall 召回卡片（只读）" : "Recall cards (read-only)"}
            </strong>
            <Button type="button" variant="outline" size="sm" disabled={busy} onClick={reload}>
              <RefreshCw size={14} className={loading ? "animate-spin" : ""} aria-hidden="true" />
              {zh ? "重试连接" : "Retry connection"}
            </Button>
          </div>
          <RetrievalBadge retrieval={fallbackRetrieval} />
          {!cards.length && (
            <p className="text-xs text-muted-foreground">
              {zh ? "暂无召回卡片" : "No recall cards available"}
            </p>
          )}
          <div className="flex flex-col gap-2">
            {cards.map((card, i) => (
              <article key={i} className="flex flex-col gap-1 rounded-xl bg-secondary/45 p-3">
                <strong className="text-xs font-semibold text-foreground">
                  {card.title || card.source || card.sessionId}
                </strong>
                <ScoreBreakdownPill score={card.score_breakdown} locale={lang} />
                <div className="text-xs text-muted-foreground">{card.digest}</div>
              </article>
            ))}
          </div>
        </div>
      ) : (
        <>
          <MemoryVaultSearch zh={zh} disabled={busy || locked || confirm || conflict}
            workspaces={localWorkspaces} search={vault.vaultSearch} onOpen={openResult}
            revision={revision + embeddingRevision} />
          {opened ? (
            <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
              <Button type="button" size="sm" variant="outline" disabled={locked} onClick={() => openResult()}>
                {zh ? "返回筛选列表" : "Back to filtered list"}
              </Button>
              <span id={id + "opened"}>{[labels[lang][opened.scope], opened.workspace, opened.agent, opened.id].filter(Boolean).join(" · ")}</span>
            </div>
          ) : <div className="flex flex-col gap-2 rounded-xl bg-secondary/35 p-3">
            <FilterTabs
              choices={["all", ...scopes]}
              value={scope}
              label={zh ? "作用域" : "Scope"}
              prefix={id + "scope"}
              panel={id}
              lang={lang}
              disabled={locked}
              change={value => {
                setResult(null);
                setScope(value);
                setSelection(undefined);
                setDeleteTarget(undefined);
              }}
            />
            <FilterTabs
              choices={["all", ...kinds]}
              value={kind}
              label={zh ? "类型" : "Kind"}
              prefix={id + "kind"}
              panel={id}
              lang={lang}
              disabled={locked}
              change={value => {
                setResult(null);
                setKind(value);
                setSelection(undefined);
                setDeleteTarget(undefined);
              }}
            />
          </div>}

          {error && (
            <div
              id={id + "error"}
              role="alert"
              className="flex flex-wrap items-center justify-between gap-2 rounded-lg bg-destructive/12 px-3 py-2 text-xs text-destructive dark:bg-destructive/18 dark:text-red-200"
            >
              <span>
                {conflict
                  ? zh
                    ? "版本冲突，请重新加载最新版本"
                    : "Version conflict. Reload before retrying."
                  : error.status === 400 || error.status === 422
                    ? zh
                      ? "拒绝写入"
                      : "Write rejected"
                    : zh
                      ? "请求失败"
                      : "Request failed"}
                {` (${error.status}) `}
                {error.message}
                {draft && (zh ? " · 草稿已保留" : " · Draft preserved")}
              </span>
              {(conflict || !snapshot) && (
                <Button variant="outline" size="sm" type="button" disabled={busy} onClick={reload}>
                  {zh ? "重新加载最新版本" : "Reload latest version"}
                </Button>
              )}
            </div>
          )}

          {loading && (
            <div className="flex items-center gap-2 text-xs text-muted-foreground" role="status">
              <RefreshCw size={13} className="animate-spin" />
              <span>{zh ? "正在加载记忆库…" : "Loading vault…"}</span>
            </div>
          )}

          <div
            role={opened ? "region" : "tabpanel"}
            tabIndex={0}
            id={id}
            aria-labelledby={opened ? id + "opened" : id + "scope" + scope + " " + id + "kind" + kind}
            aria-busy={busy}
            className="gm-recent-section flex flex-col gap-3.5 outline-none"
          >
            {snapshot && (
              <>
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <strong className="font-mono text-xs font-semibold text-foreground">MEMORY.md</strong>
                  <RetrievalBadge retrieval={snapshot.retrieval} />
                  <Age item={snapshot} zh={zh} />
                </div>
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <Capacity value={snapshot.indexLines} limit={maxLines} unit={zh ? "行" : "lines"} zh={zh} />
                  <Capacity
                    value={snapshot.indexBytes}
                    limit={maxBytes}
                    unit={zh ? "字节 (25 KB)" : "bytes (25 KB)"}
                    zh={zh}
                  />
                </div>
                <details className="rounded-xl bg-secondary/35 px-3 py-2.5">
                  <summary className="cursor-pointer text-xs font-medium text-foreground select-none">
                    {zh ? "查看 MEMORY.md 索引" : "View MEMORY.md index"}
                  </summary>
                  <pre className="mt-2 max-h-60 overflow-auto rounded-lg bg-background/70 p-2.5 font-mono text-[11px] leading-relaxed text-foreground whitespace-pre-wrap break-words">
                    {snapshot.memory_md || (zh ? "索引为空" : "Empty index")}
                  </pre>
                </details>
                <Warnings items={snapshot.warnings} />

                <div className="gm-card-foot flex flex-wrap items-center justify-between gap-2 border-t border-border/60 pt-3">
                  <span className="text-xs font-semibold text-foreground" aria-live="polite">
                    {zh ? "笔记" : "Notes"} · {notes.length} / {snapshot.total}
                  </span>
                  <Button type="button" variant="outline" size="sm" disabled={busy || !!draft} onClick={reload}>
                    <RefreshCw size={13} aria-hidden="true" />
                    {zh ? "刷新" : "Refresh"}
                  </Button>
                </div>

                {notes.length < snapshot.total && (
                  <div
                    role="status"
                    className="rounded-lg bg-amber-500/12 px-3 py-2 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200"
                  >
                    {zh
                      ? "当前只显示部分笔记，请缩小筛选范围。"
                      : "Showing a partial list. Narrow the filters to see more notes."}
                  </div>
                )}

                <div className="grid grid-cols-1 items-start gap-3 md:grid-cols-[minmax(220px,1fr)_minmax(0,2fr)]">
                  <div className="flex max-h-[420px] flex-col gap-1.5 overflow-y-auto pr-0.5">
                    {!notes.length && (
                      <p role="status" className="rounded-xl bg-secondary/35 p-4 text-center text-xs text-muted-foreground">
                        {opened ? (zh ? "未找到该已发布笔记，请重新检索。" : "Published note not found. Search again.")
                          : (zh ? "没有符合筛选条件的笔记" : "No notes match these filters")}
                      </p>
                    )}
                    {notes.map((note, i) => {
                      const type = noteKind(note);
                      const isActive = note === selected && !draft;
                      return (
                        <button
                          type="button"
                          key={rowKey(note, i)}
                          id={id + "note" + i}
                          tabIndex={note === selected ? 0 : -1}
                          onKeyDown={event => {
                            if (ignoreKey(event) || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey)
                              return;
                            const next = listIndex(event.key, i, notes.length);
                            if (next === undefined) return;
                            event.preventDefault();
                            event.stopPropagation();
                            document.getElementById(id + "note" + next)?.focus();
                            setSelection(rowKey(notes[next], next));
                            setDeleteTarget(undefined);
                          }}
                          aria-pressed={isActive}
                          className={cn(
                            "flex shrink-0 cursor-pointer flex-col gap-1.5 rounded-xl px-3 py-2.5 text-left transition-all outline-none",
                            "focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50",
                            isActive
                              ? "bg-primary/14 text-foreground ring-1 ring-inset ring-primary/40"
                              : "bg-secondary/40 text-foreground hover:bg-secondary/75"
                          )}
                          disabled={locked}
                          onClick={() => {
                            setSelection(rowKey(note, i));
                            setDeleteTarget(undefined);
                          }}
                        >
                          <span className="truncate text-xs font-semibold">
                            {note.title || noteId(note) || (zh ? "无标题" : "Untitled")}
                          </span>
                          <span className="flex flex-wrap items-center gap-1">
                            <Badge variant="secondary" className="text-[10px]">
                              {labels[lang][note.scope]}
                            </Badge>
                            {type && (
                              <Badge variant="secondary" className="text-[10px]">
                                {labels[lang][type]}
                              </Badge>
                            )}
                            <Age item={note} zh={zh} />
                          </span>
                          <ScoreBreakdownPill score={note.score_breakdown} locale={lang} />
                        </button>
                      );
                    })}
                  </div>

                  <div className="flex min-w-0 flex-col gap-3 rounded-xl bg-secondary/35 p-4">
                    {draft ? (
                      <>
                        {compare && (
                          <div className="flex flex-col gap-2 rounded-lg bg-amber-500/12 p-3 text-xs text-amber-800 dark:bg-amber-400/18 dark:text-amber-200">
                            <strong>{zh ? "服务器最新版本" : "Latest server version"}</strong>
                            {latest ? (
                              <>
                                <p className="m-0 font-medium">{latest.title}</p>
                                <pre className="m-0 max-h-40 overflow-auto rounded-md bg-background/70 p-2 font-mono text-[11px] text-foreground whitespace-pre-wrap">
                                  {noteBody(latest) ?? latest.summary}
                                </pre>
                                <Button
                                  type="button"
                                  variant="outline"
                                  size="sm"
                                  className="w-fit"
                                  onClick={() => {
                                    setDraft({ ...draft, original: latest, etag: latest.etag || snapshot.etag });
                                    setCompare(false);
                                  }}
                                >
                                  {zh ? "保留草稿并继续编辑" : "Keep draft and continue editing"}
                                </Button>
                              </>
                            ) : (
                              <>
                                <p className="m-0">
                                  {zh
                                    ? "当前结果中未找到原笔记"
                                    : "Original note is missing from these results."}
                                </p>
                                <Button
                                  type="button"
                                  variant="outline"
                                  size="sm"
                                  className="w-fit"
                                  onClick={() => {
                                    setDraft({ ...draft, original: undefined });
                                    setCompare(false);
                                  }}
                                >
                                  {zh ? "转为新笔记" : "Use draft as new note"}
                                </Button>
                              </>
                            )}
                          </div>
                        )}
                        <Editor
                          draft={draft}
                          update={setDraft}
                          submit={() => write("save")}
                          errorId={error ? id + "error" : undefined}
                          lang={lang}
                          busy={busy}
                          blocked={compare || conflict}
                          cancel={() => {
                            restoreAction.current = draft.original ? "edit" : "new";
                            setDraft(undefined);
                            setCompare(false);
                            setError(null);
                          }}
                        />
                      </>
                    ) : selected ? (
                      <>
                        <div className="space-y-1">
                          <strong className="text-sm font-semibold text-foreground">
                            {selected.title || noteId(selected)}
                          </strong>
                          <div className="font-mono text-[11px] text-muted-foreground">
                            {[selected.path, selected.workspace, selected.agent, ...(selected.tags ?? [])]
                              .filter(Boolean)
                              .join(" · ")}
                          </div>
                        </div>
                        <pre className="m-0 max-h-[360px] overflow-auto rounded-lg bg-background/70 p-3 font-mono text-xs leading-relaxed text-foreground whitespace-pre-wrap break-words">
                          {noteBody(selected) ?? selected.summary}
                        </pre>
                        {confirm ? (
                          <div
                            role="group"
                            className="flex flex-wrap items-center gap-2 rounded-lg bg-destructive/10 p-2.5 text-xs text-foreground"
                            aria-label={zh ? "确认删除" : "Confirm deletion"}
                            onKeyDown={event => {
                              if (event.key !== "Escape" || ignoreKey(event) || event.repeat || busy) return;
                              event.preventDefault();
                              event.stopPropagation();
                              cancelDelete();
                            }}
                          >
                            <span className="flex-1 text-destructive dark:text-red-200">
                              {zh
                                ? "仅删除这条笔记，其他笔记和会话不受影响。"
                                : "Delete only this note? Other notes and sessions will be kept."}
                            </span>
                            <Button
                              type="button"
                              variant="destructive"
                              size="sm"
                              className="btn-danger"
                              disabled={busy || conflict}
                              onClick={() => write("delete")}
                            >
                              {zh ? "确认删除" : "Confirm delete"}
                            </Button>
                            <Button type="button" variant="outline" size="sm" autoFocus disabled={busy} onClick={cancelDelete}>
                              {zh ? "取消" : "Cancel"}
                            </Button>
                          </div>
                        ) : (
                          <div className="flex flex-wrap items-center gap-2">
                            <Button
                              type="button"
                              variant="outline"
                              size="sm"
                              disabled={
                                busy ||
                                conflict ||
                                !noteId(selected) ||
                                !noteKind(selected) ||
                                noteBody(selected) == null
                              }
                              id={id + "edit"}
                              onClick={() => edit(selected)}
                            >
                              {zh ? "编辑" : "Edit"}
                            </Button>
                            <Button
                              type="button"
                              variant="destructive"
                              size="sm"
                              className="btn-danger"
                              disabled={busy || conflict || !noteId(selected)}
                              id={id + "delete"}
                              onClick={() => setDeleteTarget(selected)}
                            >
                              {zh ? "删除" : "Delete"}
                            </Button>
                          </div>
                        )}
                      </>
                    ) : (
                      <span className="text-xs text-muted-foreground">
                        {!opened && (zh ? "新建笔记以开始记录" : "Create a note to get started")}
                      </span>
                    )}
                  </div>
                </div>

                {!opened && <div className="gm-card-foot flex flex-wrap items-center justify-between gap-3 border-t border-border/60 pt-3">
                  <div className="flex flex-col gap-0.5">
                    <strong className="text-xs font-semibold text-foreground">Auto-Dream</strong>
                    <span className="text-[11px] text-muted-foreground">
                      {scoped
                        ? zh
                          ? "仅整合当前筛选范围。"
                          : "Consolidates only the current selection."
                        : zh
                          ? "整合整个记忆库，不受筛选条件限制。"
                          : "Consolidates the entire vault, including filtered-out notes."}
                    </span>
                  </div>
                  <div className="gm-quick-row flex flex-wrap items-center gap-3 text-xs">
                    {(scope !== "all" || kind !== "all") && (
                      <span className="inline-flex items-center gap-1.5 text-foreground">
                        <input
                          type="checkbox"
                          className="size-3.5 rounded accent-primary"
                          id={id + "filtered"}
                          checked={filteredOnly}
                          disabled={locked || confirm}
                          onChange={e => {
                            setFilteredOnly(e.target.checked);
                            setFilterVerified(false);
                            setDryRun(true);
                            setResult(null);
                            setFilterWarning(null);
                          }}
                        />
                        <label htmlFor={id + "filtered"} className="cursor-pointer select-none">
                          {zh ? "仅当前筛选" : "Use current filters"}
                        </label>
                      </span>
                    )}
                    <span className="inline-flex items-center gap-1.5 text-foreground">
                      <input
                        type="checkbox"
                        className="size-3.5 rounded accent-primary"
                        id={id + "preview"}
                        checked={dryRun}
                        disabled={locked || confirm || (scoped && !filterVerified)}
                        onChange={e => setDryRun(e.target.checked)}
                      />
                      <label htmlFor={id + "preview"} className="cursor-pointer select-none">
                        {zh ? "仅预演" : "Dry run"}
                      </label>
                    </span>
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      disabled={busy || locked || confirm || conflict}
                      onClick={() => write("consolidate")}
                    >
                      <Sparkles size={14} aria-hidden="true" />
                      {pending === "consolidate"
                        ? zh
                          ? "整合中…"
                          : "Consolidating…"
                        : dryRun
                          ? zh
                            ? "预演整合"
                            : "Preview consolidation"
                          : zh
                            ? "执行整合"
                            : "Apply consolidation"}
                    </Button>
                  </div>
                </div>}
              </>
            )}
          </div>
        </>
      )}
    </section>
  );
}
