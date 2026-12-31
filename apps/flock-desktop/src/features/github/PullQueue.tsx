import { useState } from "react";
import { ArrowDown, ArrowUp, ListOrdered, X } from "lucide-react";
import { blocksRepair, explain, type Board, type Observation, type QueueAction } from "./intake";
import type { Locale } from "../projects/messages";

const button = "inline-flex min-h-7 items-center justify-center gap-1 rounded-md border border-border bg-card px-2 hover:bg-secondary disabled:opacity-40";
interface Props {
  root: string; board: Board; locale: Locale; row?: Observation; disabled: boolean;
  command(action: QueueAction): void;
  refresh(number: number): void;
}

export function PullQueue({root, board, locale, row, disabled, command, refresh}: Props) {
  const zh = locale === "zh-CN";
  const {items, paused, pending, history} = board.queue ?? {items: [], history: [], paused: false, pending: null};
  const add = row?.snapshot?.state === "OPEN" && !row.fault && !row.pending && !items.some(i => i.number === row.number);
  const repairing = board.queue?.repairs?.some(blocksRepair);
  if (!add && !items.length && !history.length && !paused && !repairing) return null;
  return <fieldset disabled={disabled} className="min-w-0 space-y-2 rounded-lg border border-border bg-muted/20 p-3 text-xs">
    <div className="flex flex-wrap items-center gap-2">
      <ListOrdered size={16} aria-hidden /><strong className="mr-auto">{zh ? "合并队列" : "Merge queue"} · {items.length}</strong>
      {add && <button className={button} type="button" disabled={!!pending || items.length >= 50}
        onClick={() => command({kind:"add", numbers:[row.number]})}>
        {zh ? "将 #" + row.number + " 加入队列" : "Add #" + row.number + " to queue"}</button>}
      {(!!items.length || paused || repairing) && <button type="button" className={button} disabled={!!pending}
        onClick={() => command({kind:"pause", paused:!paused})}>
        {paused ? (zh ? "恢复队列" : "Resume queue") : (zh ? "暂停队列" : "Pause queue")}</button>}
    </div>
    {!!items.length && <ol className="divide-y divide-border">
      {items.map(({number, after}, index) => {
        const item = board.rows.find(r => r.number === number);
        const fact = item?.snapshot;
        const reason = item?.pending ? "pending" : item?.fault || (!item || !fact || Date.now() - item.checked_at > 300_000 ? "stale" : fact.blockers[0]);
        const dependent = items.some(i => i.after === number);
        return <li key={number} className="flex flex-wrap items-center gap-1.5 py-2">
          <span className="text-muted-foreground">{index + 1}.</span>
          <button type="button" className="min-h-7 font-medium text-primary hover:underline" onClick={() => refresh(number)}>
            {zh ? "核验" : "Check"} #{number}</button>
          <span className="min-w-24 flex-1">{after && <strong>{zh ? "等待" : "Waiting for"} #{after} {reason && "· "}</strong>}
            {reason ? explain(reason,locale) : after ? null : fact?.state !== "OPEN" ? fact?.state : (zh ? "无已知阻塞" : "No known blockers")}</span>
          <select aria-label={(zh ? "依赖项" : "Dependency for") + " #" + number} className={button}
            disabled={!!pending || !index} value={after ?? ""} onChange={e => command({kind:"depend",number,after:Number(e.target.value) || null})}>
            <option value="">{zh ? "独立" : "Independent"}</option>
            {items.slice(0,index).map(i => <option key={i.number} value={i.number}>{zh ? "等待" : "After"} #{i.number}</option>)}
          </select>
          {[true,false].map(up => <button key={String(up)} type="button" className={button}
            aria-label={(up ? (zh ? "上移" : "Move up") : (zh ? "下移" : "Move down")) + " #" + number}
            disabled={!!pending || (up ? !index || items[index-1].number === after : index === items.length-1 || items[index+1].after === number)}
            onClick={() => command({kind:"move", number, up})}>{up ? <ArrowUp size={13}/> : <ArrowDown size={13}/>}</button>)}
          <button type="button" className={button} aria-label={(zh ? "移除" : "Remove") + " #" + number} disabled={!!pending || dependent}
            onClick={() => command({kind:"remove", number})}><X size={13}/></button>
        </li>;
      })}
    </ol>}
    {pending && <div className="space-y-2 break-all" role="alert">
      <p>#{pending.approval.number} · {explain("manual", locale)} · {pending.id}</p>
      <p>@{pending.approval.account} · {pending.approval.head} → {pending.approval.target} · {pending.approval.base}</p>
      <button type="button" className={button} onClick={() => command({kind:"recheck"})}>{zh ? "核对回执" : "Recheck receipt"}</button>
      {root === pending.root && Date.now() - pending.at >= 60_000 && <details>
        <summary className="cursor-pointer">{zh ? "人工接手" : "Manual handoff"}</summary>
        <p className="my-2">{zh ? "请先在 GitHub 核对操作。归档会保留依赖关系，后续合并必须重新授权。" : "Check GitHub first. Archiving keeps dependencies blocked. Any later merge requires new approval."}</p>
        <button type="button" className={button} onClick={() => command({kind:"handoff",id:pending.id})}>
          {zh ? "标记未核验并暂停" : "Archive as unverified and pause"}</button>
      </details>}
    </div>}
    {!disabled && !pending && !paused && row && !blocksRepair(board.queue?.repairs?.find(r => r.number === row.number)) && items[0]?.number === row.number &&
      <Confirm key={[board.queue?.version,row.number,row.revision].join("/")} board={board} row={row} locale={locale} command={command}/>}
    {!!history.length && <details className="space-y-2">
      <summary className="cursor-pointer">{zh ? "合并记录" : "Merge history"} · {history.length}</summary>
      {history.slice().reverse().map(op => <div className="space-y-1 break-all" key={op.id}>
        <strong>#{op.approval.number} · {op.verified_at ? explain("merged",locale) : (zh ? "未核验" : "Unverified") + " · " + op.observed}</strong> · @{op.approval.account} · {new Date(op.at).toLocaleString(locale)}
        <p>{op.root} · {op.id}</p>
        <code>{op.approval.head} → {op.approval.target} · {op.approval.base}</code>
        {op.merge && <p>{zh ? "合并提交" : "Merge commit"} · <code>{op.merge}</code></p>}
        {op.response && !op.merge && <p>{zh ? "远端响应" : "Reported commit"} · <code>{op.response}</code></p>}
      </div>)}
    </details>}
  </fieldset>;
}

function Confirm({board, row, locale, command}: Pick<Props, "board" | "locale" | "command"> & {row: Observation}) {
  const [confirm, setConfirm] = useState(false);
  const zh = locale === "zh-CN";
  const fact = row.snapshot;
  if (!fact || row.pending || row.fault || Date.now() - row.checked_at > 300_000 || fact.blockers.length ||
    fact.state !== "OPEN" || fact.rollup !== "SUCCESS" || fact.draft || !fact.source || fact.outcome || fact.mergeable !== "MERGEABLE" || fact.merge_state !== "CLEAN" ||
    (fact.review !== null && fact.review !== "APPROVED") || !["ADMIN","WRITE","MAINTAIN"].includes(fact.permission) ||
    !fact.checks.some(c => c.state === "passed") || fact.checks.some(c => c.state !== "passed" && !(c.state === "skipped" && c.required === false))) return null;
  if (!confirm) return <button type="button" className={button} onClick={() => setConfirm(true)}>{zh ? "核对合并信息" : "Review merge"}</button>;
  const approval = {number:row.number, revision:row.revision, head:fact.head, base:fact.base, account:fact.account, target:fact.base_ref};
  return <div className="space-y-2 rounded-lg border border-border bg-card p-3 [overflow-wrap:anywhere]">
    <strong>@{fact.account} · {board.repo} #{row.number} · {fact.files} {zh ? "个文件" : "files"}</strong>
    <p>{fact.source} · {fact.head_ref} · <code>{fact.head}</code></p>
    <p>→ {board.repo} · {fact.base_ref} · <code>{fact.base}</code></p>
    <p>{zh ? "将向 GitHub 提交一次普通合并。仅锁定来源提交，目标分支在复核后仍可能变化。" : "Requests one merge commit on GitHub. Only the head is locked. The target can advance after verification."}</p>
    <div className="flex flex-wrap gap-2">
      <button type="button" className="min-h-8 rounded-lg bg-primary px-3 font-medium text-primary-foreground" onClick={() => {
        setConfirm(false); command({kind:"approve", approval});
      }}>{zh ? "确认合并" : "Confirm merge"} #{row.number}</button>
      <button type="button" className={button} onClick={() => setConfirm(false)}>{zh ? "取消" : "Cancel"}</button>
    </div>
  </div>;
}
