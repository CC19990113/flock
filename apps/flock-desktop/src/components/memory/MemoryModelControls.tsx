import { useCallback, useEffect, useId, useImperativeHandle, useRef, useState, type ComponentProps, type Ref } from "react";
import { ApiError } from "../../api";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { KeyUpdate, SavedKey } from "./memoryModelApi";

export type ModelLocale = "zh" | "en";
export const modelText = (locale: ModelLocale) => (zh: string, en: string) => locale === "en" ? en : zh;
export const selectClass = "h-8 w-full min-w-0 rounded-md border border-input bg-background px-2 text-xs text-foreground focus-visible:ring-2 focus-visible:ring-ring";
export const fieldClass = "flex min-w-0 flex-col gap-1 text-xs font-medium text-foreground";

type Action = "load" | "save" | "test" | "download" | "delete" | "backfill";

// Only one foreground operation per panel. React's effect replay and closing
// the panel both cancel outstanding reads and writes.
export function useModelTask() {
  const active = useRef<AbortController | null>(null);
  const [pending, setPending] = useState<Action>();
  const [error, setError] = useState<{ action: Action; status?: number }>();
  useEffect(() => () => {
    active.current?.abort();
    active.current = null;
  }, []);

  const run = useCallback(async (action: Action, task: (signal: AbortSignal) => Promise<void>) => {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    setPending(action);
    setError(undefined);
    try {
      await task(controller.signal);
    } catch (reason) {
      if (!controller.signal.aborted) {
        setError({ action, status: reason instanceof ApiError ? reason.status : undefined });
      }
    } finally {
      if (!controller.signal.aborted) {
        active.current = null;
        setPending(undefined);
      }
    }
  }, []);
  return { pending, error, run };
}

export function TaskError({ locale, error, onRetry, refreshing }: {
  locale: ModelLocale;
  error: ReturnType<typeof useModelTask>["error"];
  onRetry?: () => void;
  refreshing?: boolean;
}) {
  if (!error) return null;
  const t = modelText(locale);
  const messages: Record<Action, string> = {
    load: refreshing ? t("刷新设置失败", "Unable to refresh settings") : t("加载失败", "Unable to load settings"),
    save: t("保存失败", "Unable to save settings"),
    test: t("测试连接失败", "Connection test failed"),
    download: t("无法开始下载", "Unable to start download"),
    delete: t("无法删除模型", "Unable to delete model"),
    backfill: t("无法开始回填", "Unable to start backfill"),
  };
  return (
    <div role="alert" className="flex flex-wrap items-center gap-2 rounded-lg bg-destructive/10 p-2 text-xs text-destructive">
      {messages[error.action]}{error.status ? ` (HTTP ${error.status})` : ""}
      {onRetry && <Button size="sm" variant="outline" onClick={onRetry}>{t("重试", "Retry")}</Button>}
    </div>
  );
}

export function ModePicker<T extends string>({ label, choices, value, onChange }: {
  label: string;
  choices: readonly (readonly [T, string])[];
  value: T;
  onChange: (next: T) => void;
}) {
  return (
    <div role="group" aria-label={label} className="flex flex-wrap gap-1 rounded-lg bg-secondary/65 p-1">
      {choices.map(([id, text]) => (
        <Button key={id} size="sm" variant={id === value ? "default" : "ghost"} className="h-7 grow px-2"
          aria-pressed={id === value} onClick={() => onChange(id)}>{text}</Button>
      ))}
    </div>
  );
}

export function ModelField({ label, ...props }: ComponentProps<"input"> & { label: string }) {
  const id = useId();
  return (
    <div className={fieldClass}>
      <label htmlFor={id}>{label}</label>
      <Input id={id} className="h-8 text-xs" {...props} />
    </div>
  );
}

export function Toggle({ label, checked, onChange }: {
  label: string; checked: boolean; onChange: (checked: boolean) => void;
}) {
  return (
    <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-foreground">
      <input type="checkbox" className="size-3.5 accent-primary" checked={checked}
        onChange={event => onChange(event.currentTarget.checked)} />
      {label}
    </label>
  );
}

export type TakeKey = () => KeyUpdate;

export function ModelKeyField({ saved, ref, locale }: {
  saved?: SavedKey; ref: Ref<TakeKey>; locale: ModelLocale;
}) {
  const t = modelText(locale);
  const [clear, setClear] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  // Only an explicit checkbox action can clear a saved key. A replacement
  // stays in the password field until submission, never in component state.
  useImperativeHandle(ref, () => () => {
    if (clear) return { clear_api_key: true };
    const value = input.current?.value;
    if (input.current) input.current.value = "";
    return value ? { api_key: value } : {};
  }, [clear]);
  return (
    <div className="flex flex-col gap-1.5">
      <ModelField label="API key" ref={input} type="password" autoComplete="new-password"
        disabled={clear} placeholder={t("留空则保留原设置", "Leave blank to keep unchanged")} />
      <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted-foreground">
        {saved?.has_api_key ? (
          <>
            <span>{t("已保存", "Saved")} {saved.api_key_hint}</span>
            <Toggle label={t("清除已保存的密钥", "Clear saved key")} checked={clear}
              onChange={next => {
                if (input.current) input.current.value = "";
                setClear(next);
              }} />
          </>
        ) : t("未设置密钥", "No key saved")}
      </div>
    </div>
  );
}
