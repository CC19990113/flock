import { useId, useMemo, useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  ListChecks,
  Loader2,
  MessageSquareText,
} from "lucide-react";
import { Chip } from "@heroui/react";
import { Reasoning, Tool, type ToolStatus } from "@/components/ai-elements";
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
 * Expands to show AI Elements `Reasoning` & `Tool` trace rows.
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
    <div ref={root} data-live={streaming} className="my-1.5 min-w-0 max-w-full">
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
          <Chip size="sm" variant="soft" color="default" className="h-5 px-1.5">
            <Chip.Label className="text-[10px] font-medium tabular-nums">
              {stepSummary}
            </Chip.Label>
          </Chip>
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
    <ol className="flex min-w-0 flex-col gap-1.5 border-l border-border/60 pl-2.5">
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

function resolveToolStatus(
  step: NormalizedStep,
  hasOutput: boolean,
  streaming: boolean,
): ToolStatus {
  if (step.is_error) return "error";
  if (hasOutput) return "completed";
  if (streaming) return "running";
  return "pending";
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

  if (step.kind === "thinking") {
    const title = step.defaultOpen ? wr.streamingThinking : wr.thinking;
    return (
      <li className="min-w-0">
        <Reasoning
          title={title}
          isStreaming={step.defaultOpen && streaming}
          expanded={open}
          onExpandedChange={() => onToggle()}
        >
          {step.text ? (
            <p className="min-w-0 max-w-full whitespace-pre-wrap break-words [overflow-wrap:anywhere]">
              {step.text}
            </p>
          ) : (
            <span className="text-muted-foreground/70">{wr.emptyValue}</span>
          )}
        </Reasoning>
      </li>
    );
  }

  const hasOutput = step.tool_output != null || step.kind === "tool_result";
  const status = resolveToolStatus(step, hasOutput, streaming);
  const name =
    step.tool_name || (step.kind === "tool_result" ? wr.toolResult : wr.toolCall);
  const errorText = step.is_error ? step.tool_output || wr.failed : undefined;
  const outputValue =
    !step.is_error && hasOutput ? step.tool_output || wr.emptyValue : undefined;

  return (
    <li className="min-w-0">
      <Tool
        name={name}
        status={status}
        input={step.tool_input != null ? step.tool_input || wr.emptyValue : undefined}
        output={outputValue}
        error={errorText}
        expanded={open}
        onExpandedChange={() => onToggle()}
      />
    </li>
  );
}
