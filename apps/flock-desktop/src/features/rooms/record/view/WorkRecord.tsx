import { useId, useMemo, useState } from "react";
import { Brain, ChevronDown, ChevronRight, ListChecks, MessageSquareText, Terminal } from "lucide-react";
import { AsyncState, Badge, Button, CodeBlock } from "../../../../components/ui";
import { fmt } from "../../../../i18n";
import { usePreferences } from "../../../../PreferencesContext";
import { useDesktop } from "../../../../runtime";
import type { WorkRecordStep } from "../../../../types";
import { normalizeSteps, toggleStep, type NormalizedStep, type StepExpansion } from "../model";
import { useRecordHeight } from "./height";
import { InvalidRecord, useHistory } from "./history";
import { recordMessages } from "./messages";
import styles from "./WorkRecord.module.css";

export interface WorkRecordHeightChange {
  roomId: string;
  recordKey: string;
  messageId?: string;
  height: number;
  previousHeight: number;
}

export interface WorkRecordProps {
  roomId: string;
  /** Keep the same timeline key when a live row becomes a final message. */
  recordKey: string;
  /** Final message ID for a lazy history read, never the live request ID. */
  messageId?: string;
  streaming: boolean;
  /** A non-empty live or captured snapshot takes precedence over a history read. */
  steps?: readonly WorkRecordStep[];
  /** Border-box changes after mount, in CSS pixels. The timeline owns scrolling. */
  onHeightChange?: (change: WorkRecordHeightChange) => void;
}

export function WorkRecord(props: WorkRecordProps) {
  const { scopeId } = useDesktop();
  if (props.streaming && !props.steps?.length) return null;
  return <RecordPanel key={JSON.stringify([scopeId, props.roomId, props.recordKey])} {...props} />;
}

function RecordPanel({
  roomId, recordKey, messageId, streaming, steps, onHeightChange,
}: WorkRecordProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = t.rooms.workRecord;
  const messages = recordMessages[resolvedLocale];
  const [expanded, setExpanded] = useState(streaming);
  const [details, setDetails] = useState<StepExpansion>({});
  const bodyId = useId();
  const root = useRecordHeight(onHeightChange && ((height, previousHeight) =>
    onHeightChange({ roomId, recordKey, messageId, height, previousHeight })));

  const source = !streaming && !steps?.length ? messageId : undefined;
  const history = useHistory(roomId, source, expanded);
  const raw = steps?.length ? steps : history?.data?.steps;
  const rows = useMemo(() => normalizeSteps(raw ?? [], streaming), [raw, streaming]);

  const list = expanded && rows.length > 0 && (
    <ol className={styles.steps}>
      {rows.map(step => (
        <Step
          key={step.key}
          step={step}
          streaming={streaming}
          open={details[step.key] ?? step.defaultOpen}
          onToggle={() => setDetails(current => toggleStep(current, step))}
        />
      ))}
    </ol>
  );

  const empty = history?.data?.note || (history?.data?.available === false
    ? messages.unavailable : labels.empty);
  const Chevron = expanded ? ChevronDown : ChevronRight;
  return (
    <div className={styles.record} ref={root} data-live={streaming}>
      <Button
        variant="ghost" className={styles.header}
        aria-expanded={expanded} aria-controls={bodyId}
        onClick={() => setExpanded(current => !current)}
      >
        <ListChecks size={16} aria-hidden="true" />
        <span>{streaming ? labels.liveLabel : labels.toggle}</span>
        {rows.length > 0 && (
          <Badge tone={streaming ? "info" : "neutral"}>
            {rows.length === 1 ? messages.oneStep : fmt(labels.summary, { steps: rows.length })}
          </Badge>
        )}
        <Chevron size={16} className={styles.chevron} aria-hidden="true" />
      </Button>
      <div id={bodyId} hidden={!expanded} className={styles.body}>
        {expanded && (history ? (
          <AsyncState
            resource={history.error instanceof InvalidRecord
              ? { ...history, error: new Error(messages.invalid) } : history}
            empty={empty}
          >
            {() => list}
          </AsyncState>
        ) : list || <div role="status">{source ? labels.loading : empty}</div>)}
      </div>
    </div>
  );
}

interface StepProps {
  step: NormalizedStep;
  streaming: boolean;
  open: boolean;
  onToggle: () => void;
}

function Step({ step, streaming, open, onToggle }: StepProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = t.rooms.workRecord;
  const messages = recordMessages[resolvedLocale];
  const id = useId();
  if (step.kind === "text") {
    return (
      <li className={styles.text}>
        <MessageSquareText size={15} aria-hidden="true" />
        <span>{step.text}</span>
      </li>
    );
  }

  const thinking = step.kind === "thinking";
  const hasOutput = step.tool_output != null || step.kind === "tool_result";
  const hasDetails = thinking ? Boolean(step.text) : step.tool_input != null || hasOutput;
  const title = thinking
    ? step.defaultOpen ? labels.streamingThinking : labels.thinking
    : step.tool_name || (step.kind === "tool_result" ? labels.toolResult : labels.toolCall);
  const Icon = thinking ? Brain : Terminal;
  const Chevron = open ? ChevronDown : ChevronRight;
  const heading = (
    <>
      <Icon size={15} aria-hidden="true" />
      <span className={thinking ? undefined : styles.toolName}>{title}</span>
      {thinking && !open && step.text && (
        <span className={styles.preview} aria-hidden="true">{step.text.slice(0, 120)}</span>
      )}
      {!thinking && (step.is_error ? <Badge tone="danger">{messages.failed}</Badge>
        : hasOutput ? <Badge tone="success">{messages.complete}</Badge>
        : streaming ? <Badge tone="info">{labels.runningTool}</Badge>
        : <Badge>{messages.noResult}</Badge>)}
      {hasDetails && <Chevron size={15} className={styles.chevron} aria-hidden="true" />}
    </>
  );

  if (!hasDetails) return <li className={styles.header}>{heading}</li>;
  return (
    <li>
      <Button
        variant="ghost" className={styles.header}
        aria-expanded={open} aria-controls={id} onClick={onToggle}
      >
        {heading}
      </Button>
      <div id={id} hidden={!open}>
        {open && (thinking ? (
          <div className={styles.thought}>{step.text}</div>
        ) : (
          <div className={styles.io}>
            {step.tool_input != null && (
              <>
                <span>{labels.input}</span>
                <CodeBlock language={labels.input} code={step.tool_input || messages.emptyValue} />
              </>
            )}
            {hasOutput && (
              <>
                <span>{labels.output}</span>
                <CodeBlock language={labels.output} code={step.tool_output || messages.emptyValue} />
              </>
            )}
          </div>
        ))}
      </div>
    </li>
  );
}
