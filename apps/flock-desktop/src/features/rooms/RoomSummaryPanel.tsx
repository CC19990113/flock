import { useEffect, useRef, useState } from "react";
import type { ChatMessage, Room } from "@/types";
import { Button } from "@/components/ui/button";
import { api } from "@/api";

type SummaryPatch = { content: string; expected_revision?: string; source_message_id?: string | null };
export interface RoomSummaryPanelProps {
  room: Room;
  locale: string;
  disabled?: boolean;
  messages: readonly ChatMessage[];
  onPublish: (roomId: string, patch: SummaryPatch) => Promise<void>;
  onSource: (message: ChatMessage) => void;
}

export function RoomSummaryPanel({ room, locale, disabled, messages, onPublish, onSource }: RoomSummaryPanelProps) {
  const zh = locale.startsWith("zh");
  const summary = room.summary;
  const [open, setOpen] = useState(true);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const [baseRevision, setBaseRevision] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const changed = editing && baseRevision !== summary?.revision;
  const stale = Boolean(summary?.content && messages.some(m => m.created_at > summary.updated_at));
  const begin = () => {
    setDraft(summary?.content ?? ""); setBaseRevision(summary?.revision);
    setError(null); setEditing(true); setOpen(true);
  };
  const save = async (content: string) => {
    setBusy(true); setError(null);
    try {
      await onPublish(room.id, { content, expected_revision: editing ? baseRevision : summary?.revision,
        source_message_id: content.trim() ? summary?.source_message_id : null });
      if (alive.current) setEditing(false);
    } catch (err) { if (alive.current) setError(err instanceof Error ? err.message : String(err)); }
    finally { if (alive.current) setBusy(false); }
  };
  const source = async () => {
    if (!summary?.source_message_id) return;
    setError(null);
    try {
      const message = messages.find(m => m.id === summary.source_message_id) ?? await api.getRoomMessage(room.id, summary.source_message_id);
      if (alive.current) onSource(message);
    } catch (err) { if (alive.current) setError(err instanceof Error ? err.message : String(err)); }
  };
  return (
    <section aria-label={zh ? "房间结果汇总" : "Room result"} className="shrink-0 border-b border-border/60 bg-muted/20 px-4 py-2">
      <div className="mx-auto max-w-[800px]">
        <div className="flex flex-wrap items-center gap-2 text-xs">
          <button type="button" aria-expanded={open} onClick={() => setOpen(!open)} className="font-medium">
            {open ? "▾ " : "▸ "}{zh ? "结果汇总" : "Result"}
          </button>
          {summary?.content && <span className="text-muted-foreground">
            {summary.updated_by} · {new Date(summary.updated_at).toLocaleString(locale)}
          </span>}
          {stale && <span className="text-amber-600">{zh ? "汇总后有新讨论" : "New discussion since this result"}</span>}
          {!editing && <Button size="sm" variant="ghost" className="ml-auto h-6 text-xs" disabled={disabled || busy} onClick={begin}>
            {summary?.content ? (zh ? "编辑" : "Edit") : (zh ? "添加汇总" : "Add result")}
          </Button>}
        </div>
        {open && (editing ? <div className="space-y-2 pt-2">
          <textarea aria-label={zh ? "汇总内容" : "Result content"} value={draft} onChange={e => setDraft(e.target.value)}
            disabled={busy || disabled} rows={5} maxLength={32000}
            placeholder={zh ? "结论：\n已完成：\n未解决 / 分歧：\n下一步：" : "Conclusion:\nCompleted:\nUnresolved / disagreements:\nNext steps:"}
            className="w-full rounded border border-border bg-background p-2 text-sm" />
          {changed && <p role="status" className="text-xs text-amber-600">
            {zh ? "汇总已被更新，请重新载入后编辑。" : "The result has changed. Reload before editing."}
            <button type="button" onClick={begin} className="ml-2 underline">{zh ? "重新载入" : "Reload"}</button>
          </p>}
          <div className="flex gap-2">
            <Button size="sm" disabled={busy || disabled || changed} onClick={() => void save(draft)}>{zh ? "保存" : "Save"}</Button>
            <Button size="sm" variant="ghost" disabled={busy} onClick={() => setEditing(false)}>{zh ? "取消" : "Cancel"}</Button>
            {summary?.content && <Button size="sm" variant="ghost" disabled={busy || disabled || changed} onClick={() => void save("")}>{zh ? "清除" : "Clear"}</Button>}
          </div>
        </div> : summary?.content ? <div className="pt-2">
          <p className="max-h-48 overflow-y-auto whitespace-pre-wrap break-words text-sm">{summary.content}</p>
          {summary.source_message_id && <button type="button" className="mt-1 text-xs text-primary underline" onClick={() => void source()}>{zh ? "查看来源" : "View source"}</button>}
        </div> : <p className="pt-1 text-xs text-muted-foreground">{zh ? "尚无汇总。讨论后由成员发布结论、完成项、分歧和下一步。" : "No result yet. Members can publish conclusions, completed work, disagreements and next steps after discussion."}</p>)}
        {error && <p role="alert" className="pt-1 text-xs text-destructive">{error}</p>}
      </div>
    </section>
  );
}
