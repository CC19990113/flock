import { useEffect, useRef, useState } from "react";
import { FileDiff, MessagesSquare } from "lucide-react";
import type { Locale } from "../projects/messages";
import { explain, type Discussion, type FilePage, type Inspection, type Observation, type PullApi } from "./intake";

function Files({data, zh}: {data: FilePage; zh: boolean}) {
  return <div className="space-y-2">
    {!data.files.length && <p>{zh ? "没有文件改动" : "No changed files"}</p>}
    {data.files.map((file, i) => <details key={file.path} open={i === 0} className="rounded-lg border border-border">
      <summary className="cursor-pointer bg-muted/40 px-2.5 py-2 font-mono [overflow-wrap:anywhere]">
        <span className="text-muted-foreground">{file.status} </span>{file.previous && file.previous + " → "}{file.path}
        <span className="ml-2 whitespace-nowrap"><span className="text-emerald-700 dark:text-emerald-400">+{file.additions}</span> <span className="text-destructive">−{file.deletions}</span></span>
      </summary>
      {file.patch ? <pre className="max-h-80 overflow-auto border-t border-border py-1 text-[11px] leading-5" tabIndex={0}>
        {file.patch.split("\n").map((line, n) => <span key={n} className={"block min-h-5 w-max min-w-full px-2.5 " +
          (line.startsWith("+") ? "bg-emerald-500/15" : line.startsWith("-") ? "bg-destructive/10" : line.startsWith("@@") ? "bg-primary/10 text-primary" : "")}>{line}</span>)}
      </pre> : <p className="p-2 text-muted-foreground">{zh ? "无可预览补丁，请在 GitHub 核对完整改动。" : "Patch unavailable. Check the full change on GitHub."}</p>}
    </details>)}
  </div>;
}

function Reviews({data, head, zh}: {data: Discussion; head: string; zh: boolean}) {
  const entries = (items: Discussion["reviews"]) => items.map((item, i) => <div key={i} className="space-y-1 border-l-2 border-border px-2.5 py-1">
    <div className="flex flex-wrap items-center gap-2">
      <strong>@{item.author ?? (zh ? "已注销" : "deleted")}</strong>{item.state}
      {item.commit && item.commit !== head && <span className="rounded bg-muted px-2">{zh ? "早期提交" : "Earlier commit"} · {item.commit.slice(0, 7)}</span>}
      {item.at && <time dateTime={item.at} className="text-muted-foreground">{new Date(item.at).toLocaleString(zh ? "zh-CN" : "en")}</time>}
    </div>
    {item.body && <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{item.body}</p>}
  </div>);
  return <div className="max-h-96 space-y-3 overflow-y-auto">
    <h5 className="font-medium">{zh ? "提交的评审" : "Submitted reviews"} · {data.reviews.length}</h5>
    {entries(data.reviews)}
    <h5 className="font-medium">{zh ? "行内讨论" : "Review threads"} · {data.threads.length}</h5>
    {data.threads.map((thread, i) => <div className="space-y-1.5" key={i}>
      <div><code>{thread.path}{thread.line != null && ":" + thread.line}</code> · {thread.resolved ? (zh ? "已解决" : "Resolved") : (zh ? "未解决" : "Unresolved")}
        {thread.outdated && (zh ? " · 已过期" : " · Outdated")}</div>
      {entries(thread.comments)}
    </div>)}
    <h5 className="font-medium">{zh ? "普通评论" : "Conversation"} · {data.comments.length}</h5>
    {entries(data.comments)}
  </div>;
}

export function PullContent({root, repo, row, inspect, locale, invalidate}: {
  root: string; repo: string; row: Observation; inspect: NonNullable<PullApi["githubInspect"]>;
  locale: Locale; invalidate(reason: string): void;
}) {
  const zh = locale === "zh-CN";
  const {head, base} = row.snapshot!;
  const [view, setView] = useState<Inspection["view"]>();
  const [content, setContent] = useState<FilePage | Discussion>();
  const [page, setPage] = useState(1);
  const [error, setError] = useState("");
  const active = useRef<AbortController | null>(null);
  useEffect(() => () => active.current?.abort(), []);
  async function show(next?: Inspection["view"], index = 1) {
    active.current?.abort();
    setView(next); setPage(index); setContent(undefined); setError("");
    if (!next) return;
    const request = new AbortController();
    active.current = request;
    try {
      const result = await inspect({root, repo, number: row.number, revision: row.revision, head, base, view: next, page: index}, request.signal);
      if (request.signal.aborted) return;
      if ("error" in result) {
        if (["changed", "remapped", "denied", "missing"].includes(result.error)) invalidate(result.error);
        else setError(result.error);
      } else setContent(result);
    } catch {
      if (!request.signal.aborted) setError("offline");
    }
  }
  const button = "inline-flex min-h-8 items-center gap-1.5 rounded-lg border border-border px-2.5 font-medium hover:bg-muted aria-pressed:bg-muted";
  return <section className="min-w-0 space-y-2">
    <div className="flex flex-wrap gap-2">
      <button type="button" className={button} aria-pressed={view === "files"} onClick={() => void show(view === "files" ? undefined : "files")}>
        <FileDiff size={14} aria-hidden />{zh ? "文件改动" : "Files changed"}</button>
      <button type="button" className={button} aria-pressed={view === "reviews"} onClick={() => void show(view === "reviews" ? undefined : "reviews")}>
        <MessagesSquare size={14} aria-hidden />{zh ? "评审与讨论" : "Reviews"}</button>
    </div>
    {error ? <p role="alert">{explain(error, locale)} <button type="button" className="underline" onClick={() => void show(view, page)}>{zh ? "重试" : "Retry"}</button></p>
      : view && !content && <p role="status">{zh ? "读取中…" : "Loading…"}</p>}
    {content && ("files" in content ? <>
      <Files key={page} data={content} zh={zh} />
      {(page > 1 || content.more) && <div className="flex items-center gap-3">
        <button type="button" disabled={page === 1} className={button} onClick={() => void show("files", page - 1)}>{zh ? "上一页" : "Previous"}</button>
        {page}<button type="button" disabled={!content.more} className={button} onClick={() => void show("files", page + 1)}>{zh ? "下一页" : "Next"}</button>
      </div>}
    </> : <Reviews data={content} zh={zh} head={head} />)}
    {content?.partial && <p role="status" className="text-muted-foreground">{zh ? "仅展示部分内容，请到 GitHub 查看完整记录。" : "Partial preview. Open GitHub for the full record."}</p>}
  </section>;
}
