import { useId, useState, type SyntheticEvent } from "react";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { modelText, TaskError, type ModelLocale, type useModelTask } from "./MemoryModelControls";
import { memoryModelApi, type RefinerConfig, type RefinerSummary } from "./memoryModelApi";
import { byteLength, maxSummaryBytes } from "./memoryModelValidation";
import { refinerMessage } from "./refinerMessages";

interface Props extends ReturnType<typeof useModelTask> {
  locale: ModelLocale;
  config: RefinerConfig;
  dirty: boolean;
}

export function MemorySummaryPreview({ config, locale, dirty, pending, run, error, clearError }: Props) {
  const t = modelText(locale);
  const id = useId();
  const [text, setText] = useState("");
  const [selection, setSelection] = useState("");
  const [result, setResult] = useState<RefinerSummary>();
  const input = selection || text;
  const invalid = byteLength(input) > maxSummaryBytes || input.includes("\0");
  const disabled = !input.trim() || invalid || dirty || !!pending;
  const local = config.mode === "off" || !config.features.summarize;
  const recipient = config.mode === "local_model" ? config.local_model?.endpoint : config.flock_agent?.peer_id;
  const sources = {
    deterministic: t("本地提取", "Local extract"),
    flock_agent: t("Flock 智能体", "Flock agent"),
    local_model: t("本地模型", "Local model"),
  };

  function rememberSelection(event: SyntheticEvent<HTMLTextAreaElement>) {
    const { selectionStart, selectionEnd, value } = event.currentTarget;
    setSelection(selectionEnd > selectionStart ? value.slice(selectionStart, selectionEnd) : "");
  }

  function summarize() {
    if (disabled) return;
    setResult(undefined);
    void run("summarize", async signal => {
      const response = await memoryModelApi.summarize(input, signal);
      if (!signal.aborted) setResult(response);
    });
  }

  return (
    <div className="flex min-w-0 flex-col gap-2 border-t border-border/60 pt-3">
      <label htmlFor={id} className="font-semibold">{t("待摘要文本", "Text to summarize")}</label>
      <Textarea id={id} className="min-h-20 text-xs" rows={3} value={text}
        readOnly={pending === "summarize"} aria-describedby={id + "-help"} aria-invalid={invalid}
        placeholder={t("粘贴文本，可选中其中一段生成摘要。", "Paste text, then optionally select a passage.")}
        onSelect={rememberSelection} onBlur={rememberSelection}
        onChange={event => {
          setText(event.target.value);
          setSelection("");
          setResult(undefined);
          if (error) clearError();
        }} />
      <p id={id + "-help"} className="wrap-anywhere text-[11px] text-muted-foreground">
        {dirty ? t("请先保存精炼设置。", "Save the refiner settings first.")
          : local ? t("模型摘要已关闭，将在本地提取摘要。", "Model summaries are off. This uses local extraction.")
          : <>{t("点击后将文本发送至", "On request, send text to")} <strong>{recipient}</strong></>}
        {" "}{t("仅供预览，不写入记忆库。", "Preview only. Nothing is saved to the vault.")}
      </p>
      {invalid && <span role="alert" className="text-destructive">
        {t("文本不能包含空字符，且不能超过 128 KiB。", "Use up to 128 KiB of text without null characters.")}
      </span>}
      <Button size="sm" variant="outline" className="self-start" disabled={disabled} onClick={summarize}>
        {pending === "summarize" ? t("正在生成摘要…", "Summarizing…")
          : selection ? t("为选中文本生成摘要", "Summarize selection") : t("生成摘要", "Summarize text")}
      </Button>
      <TaskError error={error} locale={locale} />
      {result && <div role="status" className="space-y-2 rounded-lg bg-background/70 p-3 wrap-anywhere">
        <strong>{t("摘要预览", "Summary preview")} · {sources[result.source]}</strong>
        {result.fallback_reason && <p className="text-amber-800 dark:text-amber-200">
          {refinerMessage(result.fallback_reason, locale)}
        </p>}
        <p className="whitespace-pre-wrap">{result.value.summary}</p>
        {!!result.value.key_points.length && <ul className="list-disc space-y-1 pl-4">
          {result.value.key_points.map((point, index) => <li key={index}>{point}</li>)}
        </ul>}
      </div>}
    </div>
  );
}
