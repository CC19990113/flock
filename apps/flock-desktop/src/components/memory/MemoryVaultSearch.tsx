import { useEffect, useId, useRef, useState } from "react";
import { ArrowDown, Search, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { createVaultApi } from "../../api";
import type { MemoryVaultSearchHit, MemoryVaultSearchResponse } from "../../types";
import { ignoreKey } from "../ui/keyboard";
import { RetrievalBadge, ScoreBreakdownPill } from "./MemoryRetrievalBadges";
import { validWorkspace } from "./memoryModelValidation";
import { noteKey } from "./vaultIdentity";

interface Props {
  zh: boolean;
  disabled: boolean;
  revision: number;
  workspaces: readonly string[];
  search: ReturnType<typeof createVaultApi>["vaultSearch"];
  onOpen: (hit: MemoryVaultSearchHit) => void;
}

const scopes = { global: "全局", shared: "共享", workspace: "工作区", agent: "智能体" };

function validResponse(data: MemoryVaultSearchResponse) {
  return data?.kind === "vault" && Array.isArray(data.notes)
    && data.notes.every(n => typeof n?.id === "string" && !!n.id && Object.hasOwn(scopes, n.scope)
      && [n.title, n.workspace, n.agent].every(v => v == null || typeof v === "string")
      && (n.scope !== "workspace" || !!n.workspace) && (n.scope !== "agent" || !!n.agent))
    && new Set(data.notes.map(noteKey)).size === data.notes.length
    && ["hybrid", "lexical_fallback"].includes(data.retrieval?.mode)
    && typeof data.retrieval.provider === "string" && typeof data.retrieval.model_id === "string";
}

function count(shown: number, total?: number) {
  return total != null && Number.isSafeInteger(total) && total >= shown ? shown + " / " + total : String(shown);
}

function History({ data, workspace, zh }: { data: MemoryVaultSearchResponse["history"]; workspace: string; zh: boolean }) {
  // SessionGraph may shorten long paths for display, retaining the tail.
  if (!Array.isArray(data?.cards) || data.degraded || !data.cards.every(card =>
    typeof card?.digest === "string" && typeof card.sessionId === "string"
    && (card.title == null || typeof card.title === "string") && typeof card.source === "string"
    && (card.workspace === workspace || (typeof card.workspace === "string"
      && card.workspace.startsWith("…") && card.workspace.length > 1 && workspace.endsWith(card.workspace.slice(1))))
  )) {
    return <p role="status" className="m-0 text-amber-800 dark:text-amber-200">
      {zh ? "会话历史不可用" : "History unavailable"}
      {typeof data?.reason === "string" && " · " + data.reason}
    </p>;
  }
  return (
    <div className="space-y-1.5 border-t border-border/60 pt-2">
      <strong>
        {zh ? "会话历史（只读）" : "History (read-only)"} · {count(data.cards.length, data.total)}
        {data.truncated && (zh ? " · 已截断" : " · Truncated")}
        {["hybrid", "default"].includes(data.retrieval ?? "") && " · " + data.retrieval}
      </strong>
      {data.cards.map(card => (
        <article key={JSON.stringify([card.source, card.sessionId, card.chunkIdx])}
          className="space-y-1 rounded-md bg-background/80 p-2">
          <div className="font-medium">{card.title || card.sessionId}</div>
          <div className="text-muted-foreground">{card.source} · {card.sessionId}</div>
          <div>{card.digest}</div>
          <ScoreBreakdownPill score={card.score_breakdown ?? {
            lexical_rank: card.matchSignals?.bm25Rank,
            semantic_score: card.matchSignals?.vecScore,
            rrf_score: card.score,
          }} locale={zh ? "zh" : "en"} />
        </article>
      ))}
    </div>
  );
}

export function MemoryVaultSearch({ zh, disabled, revision, workspaces, search, onOpen }: Props) {
  const id = useId();
  const active = useRef<AbortController | null>(null);
  const [query, setQuery] = useState("");
  const [workspace, setWorkspace] = useState("");
  const [agent, setAgent] = useState("");
  const [history, setHistory] = useState(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<MemoryVaultSearchResponse>();
  const [shownLimit, setShownLimit] = useState(10);
  const [error, setError] = useState("");
  const exact = validWorkspace(workspace.trim());
  const enabled = !!query.trim() && !disabled && !busy;
  const more = result && (result.truncated
    || (history && Array.isArray(result.history?.cards) && result.history.cards.length < (result.history.total ?? 0)));

  useEffect(() => {
    invalidate();
    return () => active.current?.abort();
  }, [search, revision]);

  function invalidate() {
    active.current?.abort();
    active.current = null;
    setBusy(false);
    setResult(undefined);
    setError("");
  }

  async function run(limit = 10) {
    if (!enabled || active.current) return;
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setError("");
    try {
      const data = await search({ query, workspace, agent, history: history && exact, limit }, { signal: controller.signal });
      if (controller.signal.aborted) return;
      if (!validResponse(data)) {
        setError(zh ? "无法读取检索结果，请重试。" : "Unreadable search results. Try again.");
        return;
      }
      setResult(data);
      setShownLimit(limit);
    } catch (reason) {
      if (controller.signal.aborted) return;
      const status = (reason as { status?: number } | null)?.status;
      setError(status === 400 || status === 422
        ? (zh ? "请检查工作区、智能体和关键词。" : "Check the workspace, agent and query.")
        : (zh ? "检索暂不可用，请重试。" : "Search unavailable. Try again.") + (status ? " (" + status + ")" : ""));
    } finally {
      if (!controller.signal.aborted) {
        active.current = null;
        setBusy(false);
      }
    }
  }

  const title = zh ? "检索已发布笔记" : "Search published notes";
  return (
    <section role="search" aria-label={title} className="space-y-2 rounded-xl border border-border/70 p-3 text-xs">
      <div className="flex flex-wrap items-end gap-2" onKeyDown={event => {
        if (event.key !== "Enter" || (event.target as HTMLElement).tagName !== "INPUT"
          || (event.target as HTMLInputElement).type === "checkbox" || ignoreKey(event)) return;
        event.preventDefault();
        if (!event.repeat) void run();
      }}>
        <div className="min-w-0 flex-[2_1_13rem] space-y-1">
          <label htmlFor={id} className="font-semibold">{title}</label>
          <Input id={id} type="search" placeholder={zh ? "输入问题或关键词" : "Question or keywords"}
            disabled={disabled} value={query}
            onChange={event => { invalidate(); setQuery(event.target.value); }} />
        </div>
        <div className="min-w-0 flex-[1_1_11rem] space-y-1">
          <label htmlFor={id + "workspace"}>{zh ? "检索工作区" : "Search workspace"}</label>
          <Input id={id + "workspace"} list={id + "paths"} disabled={disabled} value={workspace}
            placeholder={zh ? "名称或绝对路径" : "Name or absolute path"}
            onChange={event => { invalidate(); setWorkspace(event.target.value); setHistory(false); }} />
          <datalist id={id + "paths"}>
            {Array.from(new Set(workspaces)).map(path => <option key={path} value={path} />)}
          </datalist>
        </div>
        <div className="min-w-0 flex-[1_1_8rem] space-y-1">
          <label htmlFor={id + "agent"}>{zh ? "检索智能体" : "Search agent"}</label>
          <Input id={id + "agent"} disabled={disabled} value={agent}
            placeholder={zh ? "可选" : "Optional"}
            onChange={event => { invalidate(); setAgent(event.target.value); }} />
        </div>
        <Button type="button" disabled={!enabled} onClick={() => void run()}>
          <Search size={14} aria-hidden />{busy ? (zh ? "检索中…" : "Searching…") : (zh ? "检索" : "Search")}
        </Button>
        {(query || workspace || agent) && (
          <Button type="button" variant="outline" disabled={disabled} aria-label={zh ? "清空检索" : "Clear search"}
            onClick={() => {
              invalidate();
              setQuery("");
              setWorkspace("");
              setAgent("");
              setHistory(false);
              document.getElementById(id)?.focus();
            }}>
            <X size={14} aria-hidden />
          </Button>
        )}
      </div>
      <div className="flex flex-wrap items-center gap-2 text-[11px] text-muted-foreground">
        <input id={id + "history"} type="checkbox" className="size-3.5 accent-primary"
          aria-describedby={id + "help"} disabled={disabled || !exact} checked={history && exact}
          onChange={event => { invalidate(); setHistory(event.target.checked); }} />
        <label htmlFor={id + "history"} className="text-foreground">
          {zh ? "包含此工作区的会话历史" : "Include workspace history"}
        </label>
        <span id={id + "help"}>
          {exact ? (zh ? "历史仅按工作区匹配。" : "History is scoped by workspace only.")
            : (zh ? "历史需要完整的绝对路径，末尾不要加斜杠。" : "History requires an absolute path without a trailing slash.")}
        </span>
      </div>
      {!workspace.trim() && !agent.trim() && (
        <p className="m-0 text-[11px] text-muted-foreground">
          {zh ? "当前检索全局和共享笔记。填写工作区或智能体可包含对应笔记。"
            : "Searching global and shared notes. Enter a workspace or agent to include its notes."}
        </p>
      )}
      {error && <p role="alert" className="m-0 text-destructive">{error}</p>}
      {result && (
        <div className="space-y-2" aria-busy={busy}>
          <div role="status" className="flex flex-wrap items-center gap-2">
            <strong>{zh ? "笔记命中" : "Note matches"} · {count(result.notes.length, result.total)}
              {result.truncated && (zh ? " · 已截断" : " · Truncated")}
            </strong>
            <RetrievalBadge retrieval={result.retrieval} />
          </div>
          <div className="max-h-80 space-y-2 overflow-y-auto">
            {result.notes.map(note => (
              <button type="button" key={noteKey(note)} disabled={disabled || busy}
                onClick={() => onOpen(note)}
                className="flex w-full cursor-pointer flex-wrap items-center gap-1.5 rounded-lg bg-secondary/50 p-2 text-left hover:bg-secondary focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring disabled:opacity-60">
                <span className="font-semibold">{note.title || note.id}</span>
                <span className="text-muted-foreground">
                  {[zh ? scopes[note.scope] : note.scope, note.workspace, note.agent].filter(Boolean).join(" · ")}
                </span>
                {note.stale && <span className="text-amber-800 dark:text-amber-200">{zh ? "已过期" : "Stale"}</span>}
                <ScoreBreakdownPill score={note.score_breakdown} locale={zh ? "zh" : "en"} />
                <span className="ml-auto inline-flex items-center gap-1 font-medium">
                  {zh ? "打开笔记" : "Open note"}<ArrowDown size={12} aria-hidden />
                </span>
              </button>
            ))}
            {history && <History data={result.history} workspace={workspace.trim()} zh={zh} />}
          </div>
          {more && (shownLimit < 200 ? (
            <Button type="button" size="sm" variant="outline" disabled={!enabled}
              onClick={() => void run(Math.min(200, shownLimit * 2))}>
              {zh ? "显示更多结果" : "Show more results"}
            </Button>
          ) : <p className="m-0 text-muted-foreground">
            {zh ? "已达到检索上限，请缩小范围。" : "Result limit reached. Narrow the search."}
          </p>)}
        </div>
      )}
    </section>
  );
}
