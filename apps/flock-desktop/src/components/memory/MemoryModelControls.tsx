import { useCallback, useEffect, useId, useImperativeHandle, useRef, useState, type ComponentProps, type KeyboardEvent, type Ref } from "react";
import { guardActivation, guardButtonActivation, ignoreKey } from "@/components/ui/keyboard";
import { ApiError } from "../../api";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import type { KeyUpdate, SavedKey } from "./memoryModelApi";

export type ModelLocale = "zh" | "en";
export const modelText = (locale: ModelLocale) => (zh: string, en: string) => locale === "en" ? en : zh;
export const selectClass = "h-8 w-full min-w-0 rounded-md border border-input bg-background px-2 text-xs text-foreground focus-visible:ring-2 focus-visible:ring-ring";
export const fieldClass = "flex min-w-0 flex-col gap-1 text-xs font-medium text-foreground";

type Action = "load" | "save" | "toggle" | "test" | "download" | "delete" | "backfill" | "peers" | "summarize";

export function guardModelKeys(event: KeyboardEvent) {
  guardButtonActivation(event);
  if (event.key === "Enter" && (event.target as Element).closest("input")) guardActivation(event);
}

// Only one foreground operation per panel. React's effect replay and closing
// the panel both cancel outstanding reads and writes.
export function useModelTask() {
  const active = useRef<AbortController | null>(null);
  const [pending, setPending] = useState<Action>();
  const [error, setError] = useState<{ action: Action; status?: number }>();
  const clearError = useCallback(() => setError(undefined), []);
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
  return { pending, error, run, clearError };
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
    toggle: t("无法确认向量检索状态，请刷新查看。", "Could not confirm embedding status. Refresh to check."),
    test: t("测试连接失败", "Connection test failed"),
    download: t("无法开始下载", "Unable to start download"),
    delete: t("无法删除模型", "Unable to delete model"),
    backfill: t("无法开始回填", "Unable to start backfill"),
    peers: t("无法刷新 Flock 节点", "Unable to refresh Flock peers"),
    summarize: t("无法生成摘要，请检查输入和精炼设置。", "Could not summarize. Check the input and refiner settings."),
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
    <div role="group" aria-label={label} className="flex flex-wrap gap-1 rounded-lg bg-secondary/65 p-1"
      onKeyDown={event => {
        if (ignoreKey(event) || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
        const buttons = Array.from(event.currentTarget.querySelectorAll("button"));
        const index = buttons.indexOf(event.target as HTMLButtonElement);
        if (index < 0) return;
        const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1
          : event.key === "ArrowLeft" ? (index + buttons.length - 1) % buttons.length
          : event.key === "ArrowRight" ? (index + 1) % buttons.length : undefined;
        if (next === undefined) return;
        event.preventDefault();
        buttons[next].focus();
        onChange(choices[next][0]);
      }}>
      {choices.map(([id, text]) => (
        <Button key={id} size="sm" variant={id === value ? "default" : "ghost"} className="h-7 grow px-2"
          tabIndex={id === value ? 0 : -1} aria-pressed={id === value}
          onClick={() => { if (id !== value) onChange(id); }}>{text}</Button>
      ))}
    </div>
  );
}

export function ModelField({ label, error, hint, ...props }: ComponentProps<"input"> & {
  label: string; error?: string; hint?: string;
}) {
  const id = useId();
  return (
    <div className={fieldClass}>
      <label htmlFor={id}>{label}</label>
      <Input id={id} className="h-8 text-xs" aria-invalid={!!error}
        aria-describedby={error || hint ? id + "-hint" : undefined} {...props} />
      {(error || hint) && <span id={id + "-hint"} className={error
        ? "text-[11px] text-destructive" : "text-[11px] font-normal text-muted-foreground"}>{error || hint}</span>}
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

export interface KeyEditor {
  read: () => KeyUpdate;
  reset: () => void;
}

export function ModelKeyField({ saved, ref, locale, endpointChanged, onValidityChange }: {
  saved?: SavedKey; ref: Ref<KeyEditor>; locale: ModelLocale; endpointChanged: boolean;
  onValidityChange: (valid: boolean) => void;
}) {
  const t = modelText(locale);
  const [clear, setClear] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const [invalid, setInvalid] = useState(false);
  // Keep replacements only in the uncontrolled field until a successful PUT.
  useImperativeHandle(ref, () => ({
    read() {
      if (clear) return { clear_api_key: true };
      const value = input.current?.value;
      return value && !input.current?.hasAttribute("disabled") ? { api_key: value } : {};
    },
    reset() {
      if (input.current) input.current.value = "";
      setClear(false);
    },
  }), [clear]);
  return (
    <div className="flex flex-col gap-1.5">
      <ModelField label="API key" ref={input} type="password" autoComplete="new-password"
        disabled={clear} placeholder={saved?.has_api_key ? t("留空则保留原设置", "Leave blank to keep unchanged")
          : t("可选，仅在服务要求时填写", "Optional, if the service requires a key")}
        error={invalid ? t("密钥仅支持最多 4096 个可见 ASCII 字符。", "Use up to 4096 printable ASCII characters without spaces.") : undefined}
        hint={endpointChanged && saved?.has_api_key
          ? t("已保存的密钥仅用于原服务地址。", "The saved key applies only to the previous endpoint.") : undefined}
        onChange={event => {
          const valid = /^[!-~]{0,4096}$/.test(event.target.value.trim());
          setInvalid(!valid);
          onValidityChange(valid);
        }} />
      <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted-foreground">
        {saved?.has_api_key ? (
          <>
            <span>{t("已保存", "Saved")} {saved.api_key_hint}</span>
            <Toggle label={t("清除已保存的密钥", "Clear saved key")} checked={clear}
              onChange={next => {
                if (input.current) input.current.value = "";
                setInvalid(false);
                onValidityChange(true);
                setClear(next);
              }} />
          </>
        ) : t("未设置密钥", "No key saved")}
      </div>
    </div>
  );
}
