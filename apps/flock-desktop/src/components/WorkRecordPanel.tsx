import React, { useEffect, useMemo, useState } from "react";
import {
  AlertCircle,
  Brain,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Loader2,
  Terminal,
} from "lucide-react";
import { api } from "../api";
import { fmt } from "../i18n";
import { usePreferences } from "../PreferencesContext";
import { Collapsible } from "./ui/Collapsible";
import type { MessageWorkRecordResponse, WorkRecordStep } from "../types";

interface WorkRecordPanelProps {
  roomId: string;
  messageId?: string;
  streaming: boolean;
  steps?: WorkRecordStep[];
}

function mergeToolResults(rawSteps: WorkRecordStep[]): WorkRecordStep[] {
  const merged: WorkRecordStep[] = [];
  const callIndexById = new Map<string, number>();

  for (const step of rawSteps) {
    if (step.kind === "tool_call") {
      const idx = merged.length;
      merged.push({ ...step });
      if (step.call_id) {
        callIndexById.set(step.call_id, idx);
      }
      continue;
    }

    if (step.kind === "tool_result") {
      if (step.call_id && callIndexById.has(step.call_id)) {
        const idx = callIndexById.get(step.call_id)!;
        const target = merged[idx];
        merged[idx] = {
          ...target,
          tool_output: step.tool_output ?? target.tool_output,
          is_error: step.is_error ?? target.is_error,
        };
        continue;
      }
      // Also attach to the most recent unmatched tool_call with same tool_name if call_id absent
      if (!step.call_id && step.tool_name) {
        let matchedIdx = -1;
        for (let i = merged.length - 1; i >= 0; i--) {
          if (
            merged[i].kind === "tool_call" &&
            merged[i].tool_name === step.tool_name &&
            merged[i].tool_output == null
          ) {
            matchedIdx = i;
            break;
          }
        }
        if (matchedIdx !== -1) {
          merged[matchedIdx] = {
            ...merged[matchedIdx],
            tool_output: step.tool_output ?? merged[matchedIdx].tool_output,
            is_error: step.is_error ?? merged[matchedIdx].is_error,
          };
          continue;
        }
      }
    }

    merged.push({ ...step });
  }

  return merged;
}

export const WorkRecordPanel: React.FC<WorkRecordPanelProps> = (props) => (
  <RecordDetails key={JSON.stringify([props.roomId, props.messageId])} {...props} />
);

const RecordDetails: React.FC<WorkRecordPanelProps> = ({
  roomId,
  messageId,
  streaming,
  steps: propSteps,
}) => {
  const { t } = usePreferences();
  const [expanded, setExpanded] = useState<boolean>(streaming);
  const [loading, setLoading] = useState(false);
  const [fetched, setFetched] = useState<MessageWorkRecordResponse | null>(null);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [openDetails, setOpenDetails] = useState<Record<number, boolean>>({});

  const effectiveSteps = useMemo(() => {
    const raw =
      propSteps && propSteps.length > 0 ? propSteps : fetched?.steps ?? [];
    return mergeToolResults(raw);
  }, [propSteps, fetched]);

  const needsHistory = expanded && !streaming && !propSteps?.length && !fetched;
  useEffect(() => {
    if (!needsHistory || !messageId) {
      setLoading(false);
      setFetchError(null);
      return;
    }
    const controller = new AbortController();
    const { signal } = controller;
    setLoading(true);
    setFetchError(null);
    void api.getMessageWorkRecord(roomId, messageId, { signal })
      .then(res => { if (!signal.aborted) setFetched(res); })
      .catch(err => { if (!signal.aborted) setFetchError(String(err)); })
      .finally(() => { if (!signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [roomId, messageId, needsHistory]);

  const toggleDetail = (idx: number) => {
    setOpenDetails((prev) => ({ ...prev, [idx]: !prev[idx] }));
  };

  if (streaming && effectiveSteps.length === 0) {
    return null;
  }

  const label = streaming ? t.rooms.workRecord.liveLabel : t.rooms.workRecord.toggle;
  const countBadge =
    effectiveSteps.length > 0
      ? fmt(t.rooms.workRecord.summary, { steps: effectiveSteps.length })
      : null;

  return (
    <Collapsible.Root
      open={expanded}
      onOpenChange={setExpanded}
      className={`work-record ${streaming ? "is-live" : ""}`}
    >
      <Collapsible.Trigger asChild>
        <button type="button" className="work-record-toggle">
          {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
          <Brain size={13} className="work-record-icon" />
          <span>{label}</span>
          {countBadge && <span className="pill slate">{countBadge}</span>}
          {streaming && (
            <span className="work-record-live-dot" aria-hidden="true" />
          )}
        </button>
      </Collapsible.Trigger>

      <Collapsible.Content className="ui-collapsible-content">
        <div className="work-record-body">
          {loading && (
            <div className="work-record-empty">
              <Loader2 size={13} className="spin" />
              <span>{t.rooms.workRecord.loading}</span>
            </div>
          )}

          {!loading && fetchError && (
            <div className="work-record-empty error">
              <AlertCircle size={13} />
              <span>{fetchError}</span>
            </div>
          )}

          {!loading && !fetchError && effectiveSteps.length === 0 && (
            <div className="work-record-empty">
              <span>{fetched?.note || t.rooms.workRecord.empty}</span>
            </div>
          )}

          {effectiveSteps.map((step, idx) => {
            if (step.kind === "thinking") {
              const isLast = streaming && idx === effectiveSteps.length - 1;
              const trimmedText = step.text?.trim() ?? "";
              const hasDetails = trimmedText.length > 0;
              const detailOpen =
                openDetails[idx] ?? (streaming && isLast);
              const previewLine =
                !detailOpen && hasDetails
                  ? trimmedText.replace(/\s+/g, " ")
                  : "";

              return (
                <div
                  key={`think-${step.seq}-${idx}`}
                  className="work-step work-step-thinking"
                >
                  <button
                    type="button"
                    className="work-step-tool-head"
                    onClick={() => hasDetails && toggleDetail(idx)}
                    disabled={!hasDetails}
                    aria-expanded={hasDetails ? detailOpen : undefined}
                  >
                    <Brain size={12} className="work-step-thinking-icon" />
                    <span className="work-step-thinking-label">
                      {isLast
                        ? t.rooms.workRecord.streamingThinking
                        : t.rooms.workRecord.thinking}
                    </span>
                    <span className="work-step-thinking-preview">
                      {previewLine}
                    </span>
                    {hasDetails && (
                      <span className="work-step-chevron">
                        {detailOpen ? (
                          <ChevronDown size={12} />
                        ) : (
                          <ChevronRight size={12} />
                        )}
                      </span>
                    )}
                  </button>
                  {detailOpen && step.text && (
                    <pre className="work-step-thinking-text">{step.text}</pre>
                  )}
                </div>
              );
            }

            if (step.kind === "tool_call") {
              const hasOutput = step.tool_output !== undefined && step.tool_output !== null;
              const isErr = step.is_error === true;
              const hasDetails = Boolean(step.tool_input || hasOutput);
              const detailOpen =
                openDetails[idx] ?? (streaming && idx === effectiveSteps.length - 1);

              return (
                <div
                  key={`tool-${step.call_id ?? step.seq}-${idx}`}
                  className={`work-step work-step-tool ${isErr ? "is-error" : ""}`}
                >
                  <button
                    type="button"
                    className="work-step-tool-head"
                    onClick={() => hasDetails && toggleDetail(idx)}
                    disabled={!hasDetails}
                  >
                    <Terminal size={12} />
                    <span className="mono work-step-tool-name">
                      {step.tool_name || t.rooms.workRecord.toolCall}
                    </span>
                    <span className="work-step-tool-status">
                      {!hasOutput && streaming ? (
                        <Loader2 size={12} className="spin" />
                      ) : isErr ? (
                        <AlertCircle size={12} className="status-err" />
                      ) : hasOutput ? (
                        <CheckCircle2 size={12} className="status-ok" />
                      ) : null}
                    </span>
                    {hasDetails && (
                      <span className="work-step-chevron">
                        {detailOpen ? (
                          <ChevronDown size={12} />
                        ) : (
                          <ChevronRight size={12} />
                        )}
                      </span>
                    )}
                  </button>

                  {detailOpen && hasDetails && (
                    <div className="work-step-tool-details">
                      {step.tool_input && (
                        <div className="work-step-io">
                          <div className="work-step-io-label">
                            {t.rooms.workRecord.input}
                          </div>
                          <pre className="work-step-code">{step.tool_input}</pre>
                        </div>
                      )}
                      {hasOutput && (
                        <div className="work-step-io">
                          <div className="work-step-io-label">
                            {t.rooms.workRecord.output}
                          </div>
                          <pre className="work-step-code">
                            {step.tool_output || "(empty)"}
                          </pre>
                        </div>
                      )}
                    </div>
                  )}
                </div>
              );
            }

            if (step.kind === "tool_result") {
              const isErr = step.is_error === true;
              return (
                <div
                  key={`res-${step.seq}-${idx}`}
                  className={`work-step work-step-tool ${isErr ? "is-error" : ""}`}
                >
                  <div className="work-step-head">
                    {isErr ? (
                      <AlertCircle size={12} className="status-err" />
                    ) : (
                      <CheckCircle2 size={12} className="status-ok" />
                    )}
                    <span>
                      {step.tool_name || t.rooms.workRecord.toolResult}
                    </span>
                  </div>
                  {step.tool_output && (
                    <pre className="work-step-code">{step.tool_output}</pre>
                  )}
                </div>
              );
            }

            return null;
          })}
        </div>
      </Collapsible.Content>
    </Collapsible.Root>
  );
};
