import { useEffect, useRef, useState } from "react";
import { Database, FolderOpen, RefreshCw } from "lucide-react";
import { usePreferences } from "../../PreferencesContext";
import { isTauriEnv } from "../../api";
import { ConfirmDialog } from "../../components/ui";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { errorMessage } from "./model";

type Location = {
  path: string;
  defaultPath: string;
  pendingPath: string | null;
  source: "home" | "install" | "custom";
  fallbackReason: string | null;
  migrationError: string | null;
  unavailable: string | null;
  initialized: boolean;
};
type Move = { action: "set"; directory: string } | { action: "reset" };
type Request = Move | { action: "status" | "cancel" };

async function requestLocation(request: Request) {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<Location>("database_location", { request });
}

const messages = {
  en: {
    title: "Database location", home: "Flock home", install: "Installation folder", custom: "Custom folder",
    info: "Only flock.db moves. Settings, logs and memory stay where they are.",
    choose: "Browse", folder: "New database folder", placeholder: "Enter an existing folder’s absolute path",
    move: "Change location", reset: "Restore default location", cancel: "Cancel move", refresh: "Refresh location",
    pending: "Pending move", failed: "Move paused", close: "Back", confirm: "Schedule move",
    confirmTitle: "Move the database on the next daemon start?",
    backup: "Flock will keep the original database as a backup. The destination must be free of flock.db and its SQLite sidecar files.",
    restart: "Fully quit and reopen Flock. If you use a background service, restart that service.",
    waiting: "Start the local daemon once to set the database location.",
    recovery: "The original is still active. Fix the problem and schedule the move again, or cancel it.",
    reconnect: "Reconnect the drive or restore the database at the displayed path, then restart Flock.",
  },
  "zh-CN": {
    title: "数据库位置", home: "Flock 用户目录", install: "安装目录", custom: "自定义目录",
    info: "仅迁移 flock.db，设置、日志和记忆库留在原处。",
    choose: "选择目录", folder: "新数据库目录", placeholder: "输入已有目录的绝对路径",
    move: "更改位置", reset: "恢复默认位置", cancel: "取消迁移", refresh: "刷新位置",
    pending: "待迁移", failed: "迁移已暂停", close: "返回", confirm: "安排迁移",
    confirmTitle: "在守护进程下次启动时迁移数据库？",
    backup: "原库会保留作备份。请确保目标目录中没有 flock.db 及其 WAL、SHM 或日志文件。",
    restart: "请完全退出并重新打开 Flock。使用后台服务时，请重启该服务。",
    waiting: "请先启动一次本机守护进程，再设置数据库位置。",
    recovery: "仍在使用原库。请解决问题后重新安排迁移，或取消迁移。",
    reconnect: "请重新连接磁盘或将数据库恢复到所示路径，然后重启 Flock。",
  },
};

export function DatabaseSection({ inDesktop }: { inDesktop?: boolean }) {
  return (inDesktop ?? isTauriEnv()) ? <LocalDatabase /> : null;
}

function LocalDatabase() {
  const { resolvedLocale } = usePreferences();
  const copy = messages[resolvedLocale];
  const [location, setLocation] = useState<Location>();
  const [draft, setDraft] = useState("");
  const [review, setReview] = useState<Move>();
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const trigger = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    let active = true;
    requestLocation({ action: "status" })
      .then(result => { if (active) setLocation(result); })
      .catch(reason => { if (active) setError(errorMessage(reason)); })
      .finally(() => { if (active) setBusy(false); });
    return () => { active = false; };
  }, []);

  async function run(request: Request | { action: "browse" }) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      if (request.action === "browse") {
        const { invoke } = await import("@tauri-apps/api/core");
        const dir = await invoke<string | null>("choose_database_directory");
        if (dir) setDraft(dir);
      } else {
        setLocation(await requestLocation(request));
        if (request.action !== "status") setDraft("");
      }
    } catch (reason) {
      setError(errorMessage(reason));
    } finally {
      setBusy(false);
      setReview(undefined);
    }
  }

  const disabled = busy || !location?.initialized || !!location.unavailable;
  return (
    <section aria-labelledby="settings-database-title" aria-busy={busy}
      className="min-w-0 space-y-3 rounded-xl border border-border bg-card p-4 text-sm text-foreground">
      <div className="flex items-center gap-2">
        <Database size={16} aria-hidden />
        <h2 id="settings-database-title" className="font-semibold">{copy.title}</h2>
        {location && <span className="text-xs text-muted-foreground">{copy[location.source]}</span>}
        <Button className="ml-auto" size="icon-sm" variant="ghost" aria-label={copy.refresh}
          disabled={busy} onClick={() => void run({ action: "status" })}>
          <RefreshCw aria-hidden />
        </Button>
      </div>
      {location && (
        <div className="space-y-1.5">
          {location.initialized
            ? <bdi className="block select-text break-all rounded-md bg-muted px-3 py-2 font-mono text-xs">{location.path}</bdi>
            : <p role="status">{copy.waiting}</p>}
          {location.fallbackReason && <p className="break-words text-xs">{location.fallbackReason}</p>}
          {location.unavailable && <p role="alert" className="break-all">{copy.reconnect} {location.unavailable}</p>}
          {location.pendingPath && (
            <div role="status" className="space-y-1 rounded-md border border-border p-3">
              <strong>{location.migrationError ? copy.failed : copy.pending}</strong>
              <bdi className="block break-all font-mono text-xs">{location.pendingPath}</bdi>
              <p className="break-words text-xs">{location.migrationError
                ? <>{copy.recovery} {location.migrationError}</> : copy.restart}</p>
              <Button size="sm" variant="outline" disabled={busy}
                onClick={() => void run({ action: "cancel" })}>{copy.cancel}</Button>
            </div>
          )}
        </div>
      )}
      <p className="text-xs text-muted-foreground">{copy.info}</p>
      <div className="flex items-center gap-2">
        <Input aria-label={copy.folder} placeholder={copy.placeholder} value={draft} disabled={disabled}
          autoComplete="off" spellCheck={false} onChange={event => setDraft(event.target.value)} />
        <Button variant="outline" disabled={disabled} onClick={() => void run({ action: "browse" })}>
          <FolderOpen aria-hidden />{copy.choose}
        </Button>
      </div>
      <div className="flex flex-wrap gap-2">
        <Button size="sm" disabled={disabled || !draft.trim()}
          onClick={event => { trigger.current = event.currentTarget; setReview({ action: "set", directory: draft }); }}>
          {copy.move}
        </Button>
        {location?.source === "custom" && (
          <Button size="sm" variant="outline" disabled={disabled}
            onClick={event => { trigger.current = event.currentTarget; setReview({ action: "reset" }); }}>
            {copy.reset}
          </Button>
        )}
      </div>
      {error && <p role="alert" className="break-words text-destructive">{error}</p>}
      <ConfirmDialog open={!!review} busy={busy} title={copy.confirmTitle}
        onOpenChange={open => { if (!open) setReview(undefined); }} returnFocusRef={trigger}
        description={<>
          <bdi className="block break-all font-mono text-xs">{review?.action === "set" ? review.directory : location?.defaultPath}</bdi>
          <p>{copy.backup}</p><p>{copy.restart}</p>
        </>}
        confirmLabel={copy.confirm} cancelLabel={copy.close}
        onConfirm={() => review && run(review)} />
    </section>
  );
}
