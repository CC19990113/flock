import { useId, useMemo, useState } from "react";
import {
  Brain,
  ChevronDown,
  ChevronRight,
  ListChecks,
  Loader2,
  MessageSquareText,
  Terminal,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import { usePreferences } from "@/PreferencesContext";
import { useDesktop } from "@/runtime";
import type { WorkRecordStep } from "@/types";
import {
  normalizeSteps,
  toggleStep,
  type NormalizedStep,
  type StepExpansion,
} from "../../record/model";
import { useRecordHeight } from "../../record/view/height";
import { InvalidRecord, useHistory } from "../../record/view/history";
import type { WorkRecordHeightChange } from "../../record/view/WorkRecord";
import { getTimelineV2Labels, type TimelineV2Labels } from "./labels";
import { CodeBlockV2 } from "./MarkdownContent";

export interface WorkRecordPillProps {
  roomId: string;
  recordKey: string;
  messageId?: string;
  streaming: boolean;
  steps?: readonly WorkRecordStep[];
  onHeightChange?: (change: WorkRecordHeightChange) => void;
}

/**
 * Ultra-slim collapsible "Work record" capsule (~32px height).
 * Expands to show full thinking trace, tool input/output, and diffs.
 */
export function WorkRecordPill(props: WorkRecordPillProps) {
  const { scopeId } = useDesktop();
  if (props.streaming && !props.steps?.length) return null;
  return (
    <RecordPillInner
      key={JSON.stringify([scopeId, props.roomId, props.recordKey])}
      {...props}
    />
  );
}

function RecordPillInner({
  roomId,
  recordKey,
  messageId,
  streaming,
  steps,
  onHeightChange,
}: WorkRecordPillProps) {
  const { resolvedLocale } = usePreferences();
  const labels = getTimelineV2Labels(resolvedLocale);
  const wr = labels.workRecord;
  const [expanded, setExpanded] = useState(streaming);
  const [details, setDetails] = useState<StepExpansion>({});
  const panelId = useId();

  const root = useRecordHeight(
    onHeightChange &&
      ((height, previousHeight) =>
        onHeightChange({ roomId, recordKey, messageId, height, previousHeight })),
  );

  const source = !streaming && !steps?.length ? messageId : undefined;
  const history = useHistory(roomId, source, expanded);
  const raw = steps?.length ? steps : history?.data?.steps;
  const rows = useMemo(
    () => normalizeSteps(raw ?? [], streaming),
    [raw, streaming],
  );

  const stepSummary =
    rows.length === 1
      ? wr.oneStep
      : rows.length > 1
        ? wr.steps.replace("{count}", String(rows.length))
        : null;

  const emptyMessage =
    history?.data?.note ||
    (history?.data?.available === false ? wr.unavailable : wr.empty);

  const Chevron = expanded ? ChevronDown : ChevronRight;

  return (
    <div ref={root} data-live={streaming} className="min-w-0 max-w-full my-1.5">
      <button
        type="button"
        aria-expanded={expanded}
        aria-controls={panelId}
        onClick={() => setExpanded((prev) => !prev)}
        className={cn(
          "inline-flex h-8 max-w-full items-center gap-2 rounded-full border px-3 text-xs font-medium transition-colors",
          streaming
            ? "border-primary/35 bg-primary/8 text-primary hover:bg-primary/12"
            : "border-border/70 bg-muted/45 text-muted-foreground hover:bg-muted/80 hover:text-foreground",
        )}
      >
        {streaming ? (
          <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" aria-hidden="true" />
        ) : (
          <ListChecks className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
        )}
        <span className="truncate">{streaming ? wr.liveLabel : wr.pillLabel}</span>
        {stepSummary && (
          <Badge
            variant="secondary"
            className="h-5 rounded-full px-1.5 text-[10px] font-medium tabular-nums"
          >
            {stepSummary}
          </Badge>
        )}
        <Chevron className="h-3.5 w-3.5 shrink-0 opacity-70" aria-hidden="true" />
      </button>

      <div
        id={panelId}
        hidden={!expanded}
        className="mt-2 min-w-0 max-w-full rounded-xl border border-border/60 bg-muted/30 p-2.5 dark:bg-muted/20"
      >
        {expanded &&
          (history ? (
            history.status === "loading" ? (
              <div
                role="status"
                className="flex items-center gap-2 px-1 py-1 text-xs text-muted-foreground"
              >
                <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                {wr.loading}
              </div>
            ) : history.status === "error" ? (
              <div role="alert" className="px-1 py-1 text-xs text-destructive">
                {history.error instanceof InvalidRecord
                  ? wr.invalid
                  : history.error?.message || wr.unavailable}
              </div>
            ) : rows.length > 0 ? (
              <StepList
                rows={rows}
                streaming={streaming}
                details={details}
                labels={labels}
                onToggle={(step) =>
                  setDetails((current) => toggleStep(current, step))
                }
              />
            ) : (
              <div className="px-1 py-1 text-xs text-muted-foreground">
                {emptyMessage}
              </div>
            )
          ) : rows.length > 0 ? (
            <StepList
              rows={rows}
              streaming={streaming}
              details={details}
              labels={labels}
              onToggle={(step) =>
                setDetails((current) => toggleStep(current, step))
              }
            />
          ) : (
            <div role="status" className="px-1 py-1 text-xs text-muted-foreground">
              {source ? wr.loading : emptyMessage}
            </div>
          ))}
      </div>
    </div>
  );
}

function StepList({
  rows,
  streaming,
  details,
  labels,
  onToggle,
}: {
  rows: readonly NormalizedStep[];
  streaming: boolean;
  details: StepExpansion;
  labels: TimelineV2Labels;
  onToggle: (step: NormalizedStep) => void;
}) {
  return (
    <ol className="flex min-w-0 flex-col gap-1.5">
      {rows.map((step) => (
        <StepRow
          key={step.key}
          step={step}
          streaming={streaming}
          open={details[step.key] ?? step.defaultOpen}
          labels={labels}
          onToggle={() => onToggle(step)}
        />
      ))}
    </ol>
  );
}

function detectCodeLang(text: string): string {
  const trimmed = text.trimStart();
  if (
    trimmed.startsWith("diff --git") ||
    trimmed.startsWith("--- ") ||
    trimmed.startsWith("@@ ")
  ) {
    return "diff";
  }
  if (trimmed.startsWith("{") || trimmed.startsWith("[")) {
    return "json";
  }
  return "text";
}

function StepRow({
  step,
  streaming,
  open,
  labels,
  onToggle,
}: {
  step: NormalizedStep;
  streaming: boolean;
  open: boolean;
  labels: TimelineV2Labels;
  onToggle: () => void;
}) {
  const wr = labels.workRecord;
  const id = useId();

  if (step.kind === "text") {
    return (
      <li className="flex min-w-0 items-start gap-2 px-1.5 py-1 text-xs text-muted-foreground">
        <MessageSquareText
          className="mt-0.5 h-3.5 w-3.5 shrink-0 opacity-70"
          aria-hidden="true"
        />
        <span className="min-w-0 break-words whitespace-pre-wrap [overflow-wrap:anywhere]">
          {step.text}
        </span>
      </li>
    );
  }

  const thinking = step.kind === "thinking";
  const hasOutput = step.tool_output != null || step.kind === "tool_result";
  const hasDetails = thinking
    ? Boolean(step.text)
    : step.tool_input != null || hasOutput;
  const title = thinking
    ? step.defaultOpen
      ? wr.streamingThinking
      : wr.thinking
    : step.tool_name || (step.kind === "tool_result" ? wr.toolResult : wr.toolCall);
  const Icon = thinking ? Brain : Terminal;
  const Chevron = open ? ChevronDown : ChevronRight;

  const badge = !thinking && (
    step.is_error ? (
      <Badge
        variant="outline"
        className="h-4 border-rose-500/30 bg-rose-500/10 px-1.5 text-[10px] text-rose-600 dark:text-rose-400"
      >
        {wr.failed}
      </Badge>
    ) : hasOutput ? (
      <Badge
        variant="outline"
        className="h-4 border-emerald-500/30 bg-emerald-500/10 px-1.5 text-[10px] text-emerald-700 dark:text-emerald-400"
      >
        {wr.complete}
      </Badge>
    ) : streaming ? (
      <Badge
        variant="outline"
        className="h-4 border-blue-500/30 bg-blue-500/10 px-1.5 text-[10px] text-blue-600 dark:text-blue-400"
      >
        {wr.running}
      </Badge>
    ) : (
      <Badge variant="secondary" className="h-4 px-1.5 text-[10px]">
        {wr.noResult}
      </Badge>
    )
  );

  const heading = (
    <>
      <Icon className="h-3.5 w-3.5 shrink-0 opacity-75" aria-hidden="true" />
      <span
        className={cn(
          "min-w-0 truncate text-xs",
          thinking ? "font-medium" : "font-mono font-medium",
        )}
      >
        {title}
      </span>
      {thinking && !open && step.text && (
        <span
          aria-hidden="true"
          className="min-w-0 flex-1 truncate text-[11px] font-normal text-muted-foreground/80"
        >
          {step.text.slice(0, 120)}
        </span>
      )}
      {badge && <span className="ml-auto shrink-0">{badge}</span>}
      {hasDetails && (
        <Chevron
          className={cn("h-3.5 w-3.5 shrink-0 opacity-60", !badge && "ml-auto")}
          aria-hidden="true"
        />
      )}
    </>
  );

  if (!hasDetails) {
    return (
      <li className="flex h-7 min-w-0 items-center gap-2 rounded-lg px-2 text-muted-foreground">
        {heading}
      </li>
    );
  }

  return (
    <li className="min-w-0">
      <button
        type="button"
        aria-expanded={open}
        aria-controls={id}
        onClick={onToggle}
        className="flex h-7 w-full min-w-0 items-center gap-2 rounded-lg px-2 text-left text-foreground/85 transition-colors hover:bg-muted/70 hover:text-foreground"
      >
        {heading}
      </button>
      <div id={id} hidden={!open} className="mt-1 min-w-0 pl-2">
        {open &&
          (thinking ? (
            <p className="min-w-0 max-w-full rounded-lg bg-background/60 px-3 py-2 text-xs leading-relaxed text-muted-foreground whitespace-pre-wrap break-words [overflow-wrap:anywhere]">
              {step.text}
            </p>
          ) : (
            <div className="flex min-w-0 flex-col gap-2">
              {step.tool_input != null && (
                <div className="min-w-0">
                  <span className="mb-1 block text-[10px] font-semibold uppercase tracking-wide text-muted-foreground">
                    {wr.input}
                  </span>
                  <CodeBlockV2
                    className="my-0"
                    lang={detectCodeLang(step.tool_input)}
                    content={step.tool_input || wr.emptyValue}
                    copyLabel={labels.copyMessage}
                    copiedLabel={labels.copied}
                  />
                </div>
              )}
              {hasOutput && (
                <div className="min-w-0">
                  <span className="mb-1 block text-[10px] font-semibold uppercase tracking-wide text-muted-foreground">
                    {wr.output}
                  </span>
                  <CodeBlockV2
                    className="my-0"
                    lang={detectCodeLang(step.tool_output ?? "")}
                    content={step.tool_output || wr.emptyValue}
                    copyLabel={labels.copyMessage}
                    copiedLabel={labels.copied}
                  />
                </div>
              )}
            </div>
          ))}
      </div>
    </li>
  );
}
