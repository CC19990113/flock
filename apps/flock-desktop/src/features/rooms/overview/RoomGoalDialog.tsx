import { useRef, useState, type FormEvent } from "react";
import { Plus, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { DialogRoot, DialogContent, DialogHeader, DialogTitle, DialogDescription, DialogFooter } from "@/components/ui/Dialog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { ChatMessage, CreateGoalRequest, Room } from "@/types";
import { requestStage } from "../timeline/v2/roomCoord";

interface Props {
  room: Room;
  messages: readonly ChatMessage[];
  zh: boolean;
  disabled: boolean;
  onClose: () => void;
  onCreate: (roomId: string, body: CreateGoalRequest) => Promise<void>;
}

function task(id: number, assignee: string) {
  return { key: "task-" + id, instruction: "", assignee, dependencies: [] as string[] };
}

export function RoomGoalDialog({ room, messages, zh, disabled, onClose, onCreate }: Props) {
  const members = (room.members ?? []).filter(id => id.toLowerCase() !== "human");
  const requests = messages.filter(m => m.room_id === room.id && m.from_peer === "human"
    && m.request_id === m.id && requestStage(m) !== "stopped").sort((a, b) => b.created_at - a.created_at);
  const [requestId, setRequestId] = useState("");
  const missingRequest = requestId !== "" && !requests.some(m => m.id === requestId);
  const nextId = useRef(2);
  const [title, setTitle] = useState("");
  const [workspace, setWorkspace] = useState(room.default_cwd ?? "");
  const [tasks, setTasks] = useState(() => [task(1, members[0] ?? "")]);
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const ready = !disabled && !saving && !missingRequest && title.trim() && workspace.trim() &&
    tasks.every(t => t.instruction.trim() && members.includes(t.assignee));
  const action = zh ? "新建 Goal DAG" : "Create Goal DAG";
  const taskLabel = (index: number) => (zh ? "任务 " : "Task ") + (index + 1);

  function edit(key: string, patch: Partial<ReturnType<typeof task>>) {
    setTasks(rows => rows.map(row => row.key === key ? { ...row, ...patch } : row));
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!ready) return;
    setSaving(true);
    setError("");
    try {
      await onCreate(room.id, {
        ...(requestId ? { request_id: requestId } : {}),
        title: title.trim(), description: title.trim(), workspace_path: workspace.trim(),
        tasks: tasks.map(row => ({
          key: row.key, instruction: row.instruction.trim(), title: row.instruction.trim().split("\n")[0],
          assignee_peer: row.assignee, blocked_by: row.dependencies,
          model: room.peer_models?.[row.assignee] || undefined,
        })),
      });
      toast.success(zh ? "已在房间内创建 Goal DAG" : "Goal DAG created in this room");
      onClose();
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : zh ? "创建失败" : "Could not create goal");
      setSaving(false);
    }
  }

  return (
    <DialogRoot open onOpenChange={open => { if (!open && !saving) onClose(); }}>
      <DialogContent showCloseButton={!saving} className="max-h-[88vh] gap-0 overflow-hidden p-0 sm:max-w-xl">
        <DialogHeader className="border-b px-5 py-4 pr-12">
          <DialogTitle>{action}</DialogTitle>
          <DialogDescription className="break-words">
            {room.title} · {zh ? "创建后，无前置依赖的任务可立即执行。" : "Tasks without dependencies can start immediately."}
          </DialogDescription>
        </DialogHeader>
        <form className="flex min-h-0 flex-col" onSubmit={submit}>
          <div className="min-h-0 space-y-3 overflow-y-auto p-5 text-xs">
            <label className="grid gap-1.5">{zh ? "关联房间请求" : "Link room request"}
              <select className="h-8 w-full min-w-0 rounded-md border bg-card px-2 text-foreground"
                disabled={saving} value={requestId} onChange={event => setRequestId(event.target.value)}>
                <option value="">{zh ? "独立创建，不关联请求" : "Create a standalone goal"}</option>
                {missingRequest && <option value={requestId} disabled>
                  {zh ? "原请求已停止或不可用，请重新选择" : "Request unavailable. Select again."}
                </option>}
                {requests.map(m => <option key={m.id} value={m.id}>
                  {m.channel_id || "main"} · {m.content.slice(0, 80)} · {m.id}
                </option>)}
              </select>
            </label>
            <label className="grid gap-1.5">{zh ? "目标标题" : "Goal title"}
              <Input required value={title} disabled={saving} onChange={e => setTitle(e.target.value)} />
            </label>
            <label className="grid gap-1.5">{zh ? "工作区路径" : "Workspace"}
              <Input required value={workspace} disabled={saving} onChange={e => setWorkspace(e.target.value)} />
            </label>
            {tasks.map((row, index) => (
              <fieldset key={row.key} disabled={saving} className="min-w-0 space-y-2 rounded-xl border bg-secondary/30 p-3">
                <div className="flex items-center gap-2">
                  <span className="mr-auto font-medium">{taskLabel(index)}</span>
                  <select className="h-8 max-w-[55%] rounded-md border bg-card px-2 text-foreground"
                    aria-label={(zh ? "负责人 " : "Assignee ") + (index + 1)}
                    value={members.includes(row.assignee) ? row.assignee : ""}
                    onChange={e => edit(row.key, { assignee: e.target.value })}>
                    <option disabled value="">{zh ? "选择负责人" : "Select assignee"}</option>
                    {members.map(id => <option key={id} value={id}>@{id}</option>)}
                  </select>
                  <Button variant="ghost" size="icon-sm" disabled={tasks.length === 1}
                    aria-label={(zh ? "删除任务 " : "Remove task ") + (index + 1)}
                    onClick={() => setTasks(rows => rows.filter(t => t.key !== row.key).map(t => ({
                      ...t, dependencies: t.dependencies.filter(key => key !== row.key),
                    })))}><Trash2 /></Button>
                </div>
                <textarea required rows={2} aria-label={taskLabel(index)} value={row.instruction}
                  placeholder={zh ? "填写任务指令" : "Task instructions"}
                  className="w-full resize-y rounded-lg border bg-background p-2 text-sm"
                  onChange={e => edit(row.key, { instruction: e.target.value })} />
                {index > 0 && <div className="flex flex-wrap items-center gap-2">
                  <span className="text-muted-foreground">{zh ? "前置任务（可多选）" : "Depends on (optional)"}</span>
                  {tasks.slice(0, index).map((prior, n) => (
                    <label key={prior.key} className="flex min-w-0 items-center gap-1.5">
                      <input type="checkbox" checked={row.dependencies.includes(prior.key)}
                        onChange={e => edit(row.key, { dependencies: e.target.checked
                          ? [...row.dependencies, prior.key] : row.dependencies.filter(key => key !== prior.key) })} />
                      <span className="max-w-48 truncate">{taskLabel(n)} · {prior.instruction}</span>
                    </label>
                  ))}
                </div>}
              </fieldset>
            ))}
            <Button variant="outline" size="sm" disabled={saving || !members.length || tasks.length >= 64}
              onClick={() => setTasks([...tasks, task(nextId.current++, members[0])])}>
              <Plus />{zh ? "添加任务" : "Add task"}
            </Button>
          </div>
          <DialogFooter className="flex-wrap border-t p-4">
            {error && <p className="w-full break-words text-xs text-destructive" role="alert">{error}</p>}
            <Button variant="ghost" disabled={saving} onClick={onClose}>{zh ? "取消" : "Cancel"}</Button>
            <Button type="submit" disabled={!ready}>{action}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </DialogRoot>
  );
}
