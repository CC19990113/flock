import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { composing, guardButtonActivation, ignoreKey, listIndex } from "../ui/keyboard";
import { BookOpen, Plus, RefreshCw, Sparkles } from "lucide-react";
import { api, ApiError, createVaultApi } from "../../api";
import type {
  MemoryVaultScope, MemoryVaultKind, MemoryVaultNote, MemoryVaultSnapshot,
  MemoryVaultSaveRequest, MemoryVaultUpsertResponse, MemoryVaultConsolidateRequest,
  MemoryVaultConsolidateResponse,
} from "../../types";
export type {
  MemoryVaultScope, MemoryVaultKind, MemoryVaultNote, MemoryVaultSnapshot,
  MemoryVaultSaveResponse, MemoryVaultConsolidateRequest,
  MemoryVaultConsolidateResponse as MemoryVaultConsolidateReport,
} from "../../types";

const scopes = ["global", "workspace", "agent", "shared"] as const;
const kinds = ["user", "feedback", "project", "reference"] as const;
type RecallCard = { title?: string; digest: string; source?: string; sessionId?: string };
type Client = (url: string, init: RequestInit) => Promise<Response>;
type Lang = "en" | "zh";
export interface MemoryVaultPanelProps {
  client?: Client;
  online?: boolean;
  lang?: Lang;
  fallbackCards?: readonly RecallCard[];
  recallCards?: readonly RecallCard[];
}

// memory_v2 uses decimal KB for the UTF-8 index, independent of the UI locale.
const maxLines = 200;
const maxBytes = 25_000;
const labels = {
  en: { all: "All", global: "Global", workspace: "Workspace", agent: "Agent", shared: "Shared",
    user: "User", feedback: "Feedback", project: "Project", reference: "Reference" },
  zh: { all: "全部", global: "全局", workspace: "工作区", agent: "智能体", shared: "共享",
    user: "用户", feedback: "反馈", project: "项目", reference: "参考" },
};
const noteId = (n: MemoryVaultNote) => n.id || n.key || n.slug || n.path;
const rowKey = (n: MemoryVaultNote, index: number) => noteId(n) ?? index;
const noteKind = (n: MemoryVaultNote) => n.kind ?? n.type;
const noteBody = (n: MemoryVaultNote) => n.body ?? n.content;

const count = (value: unknown) =>
  typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : undefined;

// A malformed row must not become a selectable write target or reach JSX as an object.
function validNote(note: MemoryVaultNote) {
  if (!note || !scopes.includes(note.scope)) return false;
  const kind = noteKind(note);
  return (kind == null || kinds.includes(kind))
    && [note.id, note.key, note.slug, note.path, note.title, note.body, note.content, note.summary,
      note.workspace, note.agent].every(value => value == null || typeof value === "string")
    && (note.tags == null || (Array.isArray(note.tags) && note.tags.every(tag => typeof tag === "string")));
}

class VaultError extends Error {
  constructor(readonly status: number, message: string) { super(message); }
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
    <ul className="gm-remote-warn" role="status" style={{ margin: 0, paddingInlineStart: 26 }}>
      {warnings.map((warning, i) => <li key={i}>{warning}</li>)}
    </ul>
  ) : null;
}

function Age({ item, zh }: { item: Pick<MemoryVaultNote, "stale" | "staleness_days">; zh: boolean }) {
  const days = count(item.staleness_days);
  const stale = item.stale === true;
  if (!stale && !days) return null;
  // A positive threshold alone does not mean the note has expired.
  return (
    <span className={stale ? "gm-remote-warn" : "gm-dash-sub"}>
      {stale && (zh ? "已过期" : "Stale")}
      {stale && days != null && " · "}
      {days != null && (zh ? `过期阈值 ${days} 天` : `Review after ${days} ${days === 1 ? "day" : "days"}`)}
    </span>
  );
}

function Capacity({ value, limit, unit, zh }: { value: number; limit: number; unit: string; zh: boolean }) {
  const reading = count(value);
  const used = reading ?? 0;
  const percent = used / limit * 100;
  const full = percent >= 100;
  const tone = full ? "danger" : percent >= 80 ? "warn" : "ok";
  const usage = `${reading ?? (zh ? "未知" : "Unknown")} / ${limit} ${unit}`;
  return (
    <div className="gm-kpi-card" style={{ minWidth: 0, gap: 6 }}>
      <div className="gm-card-foot">
        <span className="gm-budget-text mono">{usage}</span>
        <strong>{reading == null ? "—" : `${Math.floor(percent)}%`}</strong>
      </div>
      <div className="gm-budget-track" style={{ width: "100%" }} role="progressbar"
        aria-label={`MEMORY.md · ${unit}`} aria-valuemin={0} aria-valuemax={limit}
        aria-valuenow={Math.min(used, limit)} aria-valuetext={usage}>
        <div className={`gm-budget-fill ${tone}`} style={{ width: Math.min(percent, 100) + "%" }} />
      </div>
      {tone !== "ok" && (
        <div role={full ? "alert" : "status"} className={full ? "gm-notice-bar error" : "gm-remote-warn"}>
          {full ? (zh ? "已达到或超过上限" : "Limit reached or exceeded")
            : (zh ? "已使用至少 80% 容量" : "At least 80% of capacity used")}
        </div>
      )}
    </div>
  );
}

type Filter = "all" | MemoryVaultScope | MemoryVaultKind;
function FilterTabs<T extends Filter>({ choices, label, prefix, panel, lang, value, change, disabled }: {
  choices: readonly T[]; label: string; prefix: string; panel: string; lang: Lang;
  value: T; change: (value: T) => void; disabled: boolean;
}) {
  return (
    <div className="gm-quick-row">
      <span className="gm-section-label">{label}</span>
      <div role="tablist" aria-label={label} className="gm-time-pills" style={{ flexWrap: "wrap" }}>
        {choices.map((choice, i) => (
          <button key={choice} type="button" role="tab" id={prefix + choice} disabled={disabled}
            aria-controls={panel} aria-selected={choice === value} tabIndex={choice === value ? 0 : -1}
            className={`gm-time-pill${choice === value ? " active" : ""}`}
            onClick={() => change(choice)}
            onKeyDown={event => {
              if (ignoreKey(event) || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
              const last = choices.length - 1;
              const next = { ArrowLeft: i ? i - 1 : last, ArrowRight: i === last ? 0 : i + 1,
                Home: 0, End: last }[event.key];
              if (next == null) return;
              event.preventDefault();
              event.stopPropagation();
              document.getElementById(prefix + choices[next])?.focus();
              change(choices[next]);
            }}>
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
  // Named notes can have additional context, e.g. an agent within a workspace.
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

function Editor({ draft, update, submit, cancel, lang, busy, blocked, errorId }: {
  draft: Draft; update: (draft: Draft) => void; submit: () => void; cancel: () => void;
  lang: Lang; busy: boolean; blocked: boolean; errorId?: string;
}) {
  const id = useId();
  const zh = lang === "zh";
  const name = draft.scope === "workspace" || draft.scope === "agent" ? draft.scope : null;
  const invalidName = !!name && !!draft[name] && !draft[name].trim();
  const invalidBody = !!draft.body && !draft.body.trim();
  const valid = !!draft.body.trim() && (!name || !!draft[name].trim());
  return (
    <form className="gm-card-list" aria-describedby={errorId} onKeyDown={event => {
      if (event.key === "Enter" && (event.repeat || composing(event.nativeEvent)) &&
          (event.target as HTMLElement).tagName === "INPUT") event.preventDefault();
    }} onSubmit={event => {
      event.preventDefault();
      if (valid && !blocked && !busy) submit();
    }}>
      <label className="field-label" htmlFor={id + "title"}>{zh ? "标题" : "Title"}</label>
      <input className="input" autoFocus={!blocked} id={id + "title"} value={draft.title} disabled={busy}
        onChange={e => update({ ...draft, title: e.target.value })} />
      <div className="gm-quick-row">
        <label className="field-label" htmlFor={id + "scope"}>{zh ? "作用域" : "Scope"}</label>
        <select className="select" id={id + "scope"} disabled={busy} value={draft.scope}
          onChange={e => update({ ...draft, scope: e.target.value as MemoryVaultScope })}>
          {scopes.map(scope => <option key={scope} value={scope}>{labels[lang][scope]}</option>)}
        </select>
        <label className="field-label" htmlFor={id + "kind"}>{zh ? "类型" : "Kind"}</label>
        <select className="select" id={id + "kind"} disabled={busy} value={draft.kind}
          onChange={e => update({ ...draft, kind: e.target.value as MemoryVaultKind })}>
          {kinds.map(kind => <option key={kind} value={kind}>{labels[lang][kind]}</option>)}
        </select>
      </div>
      {name && (
        <>
          <label className="field-label" htmlFor={id + name}>
            {labels[lang][name]}{zh ? "名称" : " name"}
          </label>
          <input className="input" id={id + name} required disabled={busy} value={draft[name]}
            aria-invalid={invalidName} aria-describedby={invalidName ? id + "blank" : undefined}
            onChange={e => update({ ...draft, [name]: e.target.value })} />
        </>
      )}
      <label className="field-label" htmlFor={id + "body"}>{zh ? "Markdown 正文" : "Markdown body"}</label>
      <textarea id={id + "body"} className="input mono" rows={10} style={{ height: "auto", resize: "vertical" }}
        aria-invalid={invalidBody} aria-describedby={invalidBody ? id + "blank" : undefined}
        required value={draft.body} disabled={busy} onChange={e => update({ ...draft, body: e.target.value })} />
      <div className="gm-quick-row">
        {(invalidBody || invalidName) && (
          <span role="alert" id={id + "blank"}>{zh ? "必填项不能只包含空格" : "Required fields cannot contain only whitespace."}</span>
        )}
        <button className="btn btn-primary" type="submit" disabled={busy || blocked || !valid}>
          {busy ? (zh ? "保存中…" : "Saving…") : (zh ? "保存" : "Save")}
        </button>
        <button className="btn" type="button" disabled={busy} onClick={cancel}>
          {zh ? "放弃草稿" : "Discard draft"}
        </button>
      </div>
    </form>
  );
}

type Action = "save" | "delete" | "consolidate";
type Result = { action: Action; warnings?: string[]; report?: MemoryVaultConsolidateResponse };

function Outcome({ result, zh }: { result: Result; zh: boolean }) {
  const { report } = result;
  const counts = report && [
    [zh ? "扫描" : "Scanned", report.scanned],
    [zh ? "重复" : "Duplicates", report.duplicates],
    [zh ? "合并" : "Merged", report.merged],
    [zh ? "移除" : "Removed", report.removed],
  ].filter(([, value]) => count(value) != null).map(pair => pair.join(" ")).join(" · ");
  return (
    <>
      <div className="gm-notice-bar ok" role="status" style={{ flexWrap: "wrap" }}>
        {report ? (
          <>
            <strong>{report.dry_run ? (zh ? "预演预览，未落盘" : "Preview only · No changes written")
              : (zh ? "已执行整合" : "Consolidation applied")}</strong>
            {counts && <span>{counts}</span>}
            {typeof report.summary === "string" && <span>{report.summary}</span>}
          </>
        ) : result.action === "save" ? (zh ? "笔记已保存" : "Note saved") : (zh ? "笔记已删除" : "Note deleted")}
      </div>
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
    } catch { /* The hub can also return a plain-text error. */ }
    return new VaultError(error.status, typeof reason === "string" ? reason : "");
  }
  if (error instanceof SyntaxError) return new VaultError(502, "");
  return error instanceof VaultError ? error : new VaultError(0, "");
}

export function MemoryVaultPanel({ client, online = true, lang = "en", fallbackCards, recallCards }: MemoryVaultPanelProps) {
  const id = useId();
  const zh = lang === "zh";
  const vault = useMemo(() => client
    ? createVaultApi((path, init) => request(client, path, init))
    : api, [client]);
  const [filteredOnly, setFilteredOnly] = useState(false);
  const [filterVerified, setFilterVerified] = useState(false);
  const [filterWarning, setFilterWarning] = useState<string | null>(null);
  const [scope, setScope] = useState<MemoryVaultScope | "all">("all");
  const [kind, setKind] = useState<MemoryVaultKind | "all">("all");
  const [snapshot, setSnapshot] = useState<MemoryVaultSnapshot | null>(null);
  const [selection, setSelection] = useState<string | number>();
  const [revision, setRevision] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<VaultError | null>(null);
  const [result, setResult] = useState<Result | null>(null);
  const [draft, setDraft] = useState<Draft>();
  const [compare, setCompare] = useState(false);
  const [deleteTarget, setDeleteTarget] = useState<MemoryVaultNote>();
  const [dryRun, setDryRun] = useState(true);
  const [pending, setPending] = useState<Action>();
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
    vault.vaultList({
      scope: scope === "all" ? undefined : scope,
      kind: kind === "all" ? undefined : kind,
    }, { signal: read.signal })
      .then(data => {
        if (read.signal.aborted) return;
        if (!Array.isArray(data?.notes) || !data.notes.every(validNote)) throw new VaultError(502, "");
        setSnapshot({
          ...data,
          total: Math.max(count(data.total) ?? 0, data.notes.length),
          memory_md: typeof data.memory_md === "string" ? data.memory_md : "",
        });
        setError(null);
      })
      .catch(reason => { if (!read.signal.aborted) setError(asError(reason)); })
      .finally(() => { if (!read.signal.aborted) setLoading(false); });
    return () => {
      read.abort();
      writing.current?.abort();
      writing.current = null;
    };
  }, [vault, online, scope, kind, revision]);

  const notes = snapshot?.notes.filter(n => (scope === "all" || n.scope === scope)
    && (kind === "all" || noteKind(n) === kind)) ?? [];
  const selected = notes.find((note, i) => rowKey(note, i) === selection) ?? notes[0];
  const confirm = !!deleteTarget && deleteTarget === selected;
  const originalId = draft?.original && noteId(draft.original);
  const latest = originalId && notes.find(note => noteId(note) === originalId);
  const busy = !online || loading || !!pending;
  const scoped = filteredOnly && (scope !== "all" || kind !== "all");
  const conflict = error?.status === 409 || error?.status === 412;
  const offline = error && [0, 404, 503, 504].includes(error.status);
  const cards = fallbackCards ?? recallCards ?? [];

  useLayoutEffect(() => {
    if (!restoreAction.current || draft || confirm || pending || loading) return;
    const action = restoreAction.current;
    restoreAction.current = null;
    // A refreshed list may now show a different note. Never focus its edit/delete action.
    const missing = action === "edit" && selection != null && selected && noteId(selected) !== selection;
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

  function edit(original?: MemoryVaultNote) {
    setError(null);
    setResult(null);
    setDeleteTarget(undefined);
    setDraft({
      original, etag: original?.etag || snapshot?.etag,
      scope: original?.scope ?? (scope === "all" ? "global" : scope),
      kind: (original && noteKind(original)) ?? (kind === "all" ? "user" : kind),
      title: original?.title ?? "", body: original ? noteBody(original) ?? "" : "",
      workspace: original?.workspace ?? "", agent: original?.agent ?? "",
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
        const report = await vault.vaultConsolidate(body, {
          signal, ifMatch: dryRun ? undefined : versionCondition(snapshot.etag),
        });
        if (signal.aborted) return;
        if (report?.dry_run !== dryRun) throw new VaultError(502, "");
        const preview = report.dry_run;
        if (scoped && dryRun) {
          // Older hubs ignore scope and kind. Only allow a scoped write if the
          // preview actually excluded rows and matches the filtered snapshot.
          const all = await vault.vaultList(undefined, { signal });
          if (signal.aborted) return;
          if (report.dry_run !== true || report.scanned !== snapshot.total
            || count(all?.total) == null || all.total <= report.scanned) {
            setFilterWarning(zh
              ? "无法确认服务端支持筛选整合。未执行写入，请检查全库范围。"
              : "Could not verify the filtered preview. No changes applied. Review the whole vault before continuing.");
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
          const result = await vault.vaultDelete(targetId, {
            scope: target.scope, workspace: target.workspace ?? undefined, agent: target.agent ?? undefined,
          }, { ifMatch, signal });
          if (signal.aborted) return;
          if (result?.deleted !== true || result.id !== targetId) {
            throw new VaultError(502, zh ? "未能确认笔记已删除，请刷新核对。" : "Deletion unconfirmed. Refresh to verify.");
          }
          restoreAction.current = "list";
          setSelection(undefined);
          setDeleteTarget(undefined);
          setResult({ action });
        } else if (draft) {
          // The hub generates the ID for new notes. If-Match requires an existing note.
          const body = upsertBody(draft);
          // Some older hubs still return a bare note.
          const saved = await vault.vaultSave(body, { ifMatch, signal }) as MemoryVaultUpsertResponse;
          if (signal.aborted) return;
          if (!saved || typeof saved !== "object") throw new VaultError(502, "");
          const note = "note" in saved ? saved.note : saved;
          const savedId = validNote(note) && noteId(note);
          if (!savedId || (targetId && savedId !== targetId)) throw new VaultError(502, "");
          restoreAction.current = draft.original ? "edit" : "new";
          setSelection(savedId);
          setResult({ action, warnings: "note" in saved ? saved.warnings : undefined });
          if (scope !== "all") setScope(draft.scope);
          if (kind !== "all") setKind(draft.kind);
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
  const locked = !!draft || !!pending;
  return (
    <section className="gm-dashboard gm-vault" id={id + "vault"} tabIndex={-1}
      onKeyDownCapture={guardButtonActivation} aria-label={heading} lang={lang} style={{ overflowWrap: "anywhere" }}>
      <header className="gm-card-foot">
        <div className="gm-dash-hero">
          <BookOpen size={20} aria-hidden="true" />
          <h2 className="gm-dash-title" style={{ margin: 0 }}>{heading}</h2>
          <span className="gm-version-pill mono">{zh ? "记忆库 v2" : "Memory v2"}</span>
        </div>
        {snapshot && !offline && (
          <button type="button" className="btn btn-primary btn-sm" disabled={busy || !!draft || conflict}
            id={id + "new"} onClick={() => edit()}>
            <Plus size={14} aria-hidden="true" />{zh ? "新建笔记" : "New note"}
          </button>
        )}
      </header>
      {filterWarning && <div className="gm-remote-warn" role="alert">{filterWarning}</div>}
      {result && <Outcome result={result} zh={zh} />}
      {offline ? (
        <>
          <div role="alert" className="gm-remote-warn">
            {error.status ? `${zh ? "Vault 端点不可用" : "Vault endpoint unavailable"} (${error.status})`
              : (zh ? "离线或无法连接 Vault" : "Offline or unable to reach the vault")}
            {draft && (zh ? " · 草稿已保留" : " · Draft preserved")}
          </div>
          <div className="gm-card-foot">
            <strong>{zh ? "Recall 召回卡片（只读）" : "Recall cards (read-only)"}</strong>
            <button type="button" className="btn btn-sm" disabled={busy} onClick={reload}>
              <RefreshCw size={14} className={loading ? "spin" : ""} aria-hidden="true" />
              {zh ? "重试连接" : "Retry connection"}
            </button>
          </div>
          {!cards.length && <p className="gm-dash-sub">{zh ? "暂无召回卡片" : "No recall cards available"}</p>}
          {cards.map((card, i) => (
            <article key={i} className="gm-kpi-card">
              <strong>{card.title || card.source || card.sessionId}</strong>
              <div className="gm-digest-plain">{card.digest}</div>
            </article>
          ))}
        </>
      ) : (
        <>
          <FilterTabs choices={["all", ...scopes]} value={scope} label={zh ? "作用域" : "Scope"}
            prefix={id + "scope"} panel={id} lang={lang} disabled={locked}
            change={value => { setResult(null); setScope(value); setSelection(undefined); setDeleteTarget(undefined); }} />
          <FilterTabs choices={["all", ...kinds]} value={kind} label={zh ? "类型" : "Kind"}
            prefix={id + "kind"} panel={id} lang={lang} disabled={locked}
            change={value => { setResult(null); setKind(value); setSelection(undefined); setDeleteTarget(undefined); }} />
          {error && (
            <div id={id + "error"} role="alert" className="gm-notice-bar error" style={{ flexWrap: "wrap" }}>
              <span>
                {conflict ? (zh ? "版本冲突，请重新加载最新版本" : "Version conflict. Reload before retrying.")
                  : error.status === 400 || error.status === 422 ? (zh ? "拒绝写入" : "Write rejected")
                  : (zh ? "请求失败" : "Request failed")}
                {` (${error.status}) `}{error.message}
                {draft && (zh ? " · 草稿已保留" : " · Draft preserved")}
              </span>
              {(conflict || !snapshot) && (
                <button className="btn btn-sm" type="button" disabled={busy} onClick={reload}>
                  {zh ? "重新加载最新版本" : "Reload latest version"}
                </button>
              )}
            </div>
          )}
          {loading && <div role="status">{zh ? "正在加载记忆库…" : "Loading vault…"}</div>}
          <div role="tabpanel" tabIndex={0} id={id} aria-labelledby={id + "scope" + scope + " " + id + "kind" + kind}
            aria-busy={busy} className="gm-recent-section">
            {snapshot && (
              <>
                <div className="gm-card-foot">
                  <strong>MEMORY.md</strong>
                  <Age item={snapshot} zh={zh} />
                </div>
                <div className="gm-kpi-grid">
                  <Capacity value={snapshot.indexLines} limit={maxLines} unit={zh ? "行" : "lines"} zh={zh} />
                  <Capacity value={snapshot.indexBytes} limit={maxBytes}
                    unit={zh ? "字节 (25 KB)" : "bytes (25 KB)"} zh={zh} />
                </div>
                <details className="gm-kpi-card">
                  <summary style={{ cursor: "pointer" }}>{zh ? "查看 MEMORY.md 索引" : "View MEMORY.md index"}</summary>
                  <pre className="gm-digest-plain mono" style={{ maxHeight: 240, overflow: "auto" }}>
                    {snapshot.memory_md || (zh ? "索引为空" : "Empty index")}
                  </pre>
                </details>
                <Warnings items={snapshot.warnings} />

                <div className="gm-card-foot">
                  <span className="gm-section-label" aria-live="polite">
                    {zh ? "笔记" : "Notes"} · {notes.length} / {snapshot.total}
                  </span>
                  <button type="button" className="btn btn-sm" disabled={busy || !!draft} onClick={reload}>
                    <RefreshCw size={13} aria-hidden="true" />{zh ? "刷新" : "Refresh"}
                  </button>
                </div>
                {notes.length < snapshot.total && (
                  <div role="status" className="gm-remote-warn">
                    {zh ? "当前只显示部分笔记，请缩小筛选范围。" : "Showing a partial list. Narrow the filters to see more notes."}
                  </div>
                )}
                <div style={{ display: "flex", gap: 12, flexWrap: "wrap", alignItems: "flex-start" }}>
                  <div className="gm-card-list" style={{ flex: "1 1 210px", maxHeight: 400, overflowY: "auto" }}>
                    {!notes.length && <p role="status" className="gm-dash-sub">
                      {zh ? "没有符合筛选条件的笔记" : "No notes match these filters"}
                    </p>}
                    {notes.map((note, i) => {
                      const type = noteKind(note);
                      return (
                        <button type="button" key={rowKey(note, i)} id={id + "note" + i}
                          tabIndex={note === selected ? 0 : -1}
                          onKeyDown={event => {
                            if (ignoreKey(event) || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
                            const next = listIndex(event.key, i, notes.length);
                            if (next === undefined) return;
                            event.preventDefault();
                            event.stopPropagation();
                            document.getElementById(id + "note" + next)?.focus();
                            setSelection(rowKey(notes[next], next));
                            setDeleteTarget(undefined);
                          }}
                          aria-pressed={note === selected && !draft}
                          className={`gm-card${note === selected && !draft ? " selected" : ""}`}
                          style={{ textAlign: "start", flexShrink: 0 }} disabled={locked}
                          onClick={() => { setSelection(rowKey(note, i)); setDeleteTarget(undefined); }}>
                          <span className="gm-card-title">{note.title || noteId(note) || (zh ? "无标题" : "Untitled")}</span>
                          <span className="gm-quick-pills">
                            <span className="gm-meta-chip">{labels[lang][note.scope]}</span>
                            {type && <span className="gm-meta-chip">{labels[lang][type]}</span>}
                            <Age item={note} zh={zh} />
                          </span>
                        </button>
                      );
                    })}
                  </div>
                  <div className="gm-kpi-card" style={{ flex: "2 1 300px", minWidth: 0, gap: 10 }}>
                    {draft ? (
                      <>
                        {compare && (
                          <div className="gm-remote-warn">
                            <strong>{zh ? "服务器最新版本" : "Latest server version"}</strong>
                            {latest ? (
                              <>
                                <p>{latest.title}</p>
                                <pre className="gm-digest-plain">{noteBody(latest) ?? latest.summary}</pre>
                                <button type="button" className="btn btn-sm" onClick={() => {
                                  setDraft({ ...draft, original: latest, etag: latest.etag || snapshot.etag });
                                  setCompare(false);
                                }}>{zh ? "保留草稿并继续编辑" : "Keep draft and continue editing"}</button>
                              </>
                            ) : (
                              <>
                                <p>{zh ? "当前结果中未找到原笔记" : "Original note is missing from these results."}</p>
                                <button type="button" className="btn btn-sm" onClick={() => {
                                  setDraft({ ...draft, original: undefined });
                                  setCompare(false);
                                }}>{zh ? "转为新笔记" : "Use draft as new note"}</button>
                              </>
                            )}
                          </div>
                        )}
                        <Editor draft={draft} update={setDraft} submit={() => write("save")}
                          errorId={error ? id + "error" : undefined}
                          lang={lang} busy={busy} blocked={compare || conflict} cancel={() => {
                            restoreAction.current = draft.original ? "edit" : "new";
                            setDraft(undefined); setCompare(false); setError(null);
                          }} />
                      </>
                    ) : selected ? (
                      <>
                        <strong>{selected.title || noteId(selected)}</strong>
                        <div className="gm-dash-sub">{[selected.path, selected.workspace, selected.agent,
                          ...(selected.tags ?? [])].filter(Boolean).join(" · ")}</div>
                        <pre className="gm-digest-plain mono" style={{ margin: 0, maxHeight: 360, overflow: "auto" }}>
                          {noteBody(selected) ?? selected.summary}
                        </pre>
                        {confirm ? (
                          <div role="group" className="gm-quick-row" aria-label={zh ? "确认删除" : "Confirm deletion"}
                            onKeyDown={event => {
                              if (event.key !== "Escape" || ignoreKey(event) || event.repeat || busy) return;
                              event.preventDefault();
                              event.stopPropagation();
                              cancelDelete();
                            }}>
                            <span>{zh ? "仅删除这条笔记，其他笔记和会话不受影响。"
                              : "Delete only this note? Other notes and sessions will be kept."}</span>
                            <button type="button" className="btn btn-sm btn-danger" disabled={busy || conflict}
                              onClick={() => write("delete")}>{zh ? "确认删除" : "Confirm delete"}</button>
                            <button type="button" className="btn btn-sm" autoFocus disabled={busy} onClick={cancelDelete}>
                              {zh ? "取消" : "Cancel"}
                            </button>
                          </div>
                        ) : (
                          <div className="gm-quick-row">
                            <button type="button" className="btn btn-sm"
                              disabled={busy || conflict || !noteId(selected) || !noteKind(selected)
                                || noteBody(selected) == null}
                              id={id + "edit"} onClick={() => edit(selected)}>{zh ? "编辑" : "Edit"}</button>
                            <button type="button" className="btn btn-sm btn-danger"
                              disabled={busy || conflict || !noteId(selected)}
                              id={id + "delete"} onClick={() => setDeleteTarget(selected)}>{zh ? "删除" : "Delete"}</button>
                          </div>
                        )}
                      </>
                    ) : <span className="gm-dash-sub">{zh ? "新建笔记以开始记录" : "Create a note to get started"}</span>}
                  </div>
                </div>
                <div className="gm-card-foot">
                  <div className="gm-dash-hero-copy">
                    <strong>Auto-Dream</strong>
                    <span className="gm-dash-sub">
                      {scoped
                        ? (zh ? "仅整合当前筛选范围。" : "Consolidates only the current selection.")
                        : (zh ? "整合整个记忆库，不受筛选条件限制。"
                          : "Consolidates the entire vault, including filtered-out notes.")}
                    </span>
                  </div>
                  <div className="gm-quick-row">
                    {(scope !== "all" || kind !== "all") && (
                      <>
                        <input type="checkbox" id={id + "filtered"} checked={filteredOnly} disabled={locked || confirm}
                          onChange={e => {
                            setFilteredOnly(e.target.checked);
                            setFilterVerified(false);
                            setDryRun(true);
                            setResult(null);
                            setFilterWarning(null);
                          }} />
                        <label htmlFor={id + "filtered"}>
                          {zh ? "仅当前筛选" : "Use current filters"}
                        </label>
                      </>
                    )}
                    <input type="checkbox" id={id + "preview"} checked={dryRun}
                      disabled={locked || confirm || (scoped && !filterVerified)}
                      onChange={e => setDryRun(e.target.checked)} />
                    <label htmlFor={id + "preview"}>{zh ? "仅预演" : "Dry run"}</label>
                    <button type="button" className="btn btn-sm" disabled={busy || locked || confirm || conflict}
                      onClick={() => write("consolidate")}>
                      <Sparkles size={14} aria-hidden="true" />
                      {pending === "consolidate" ? (zh ? "整合中…" : "Consolidating…")
                        : dryRun ? (zh ? "预演整合" : "Preview consolidation") : (zh ? "执行整合" : "Apply consolidation")}
                    </button>
                  </div>
                </div>
              </>
            )}
          </div>
        </>
      )}
    </section>
  );
}
