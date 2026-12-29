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
import { normalizeSteps, toggleStep, type StepExpansion, validStep } from "../features/rooms/record/model";
import { recordMessages } from "../features/rooms/record/view/messages";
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

export const WorkRecordPanel: React.FC<WorkRecordPanelProps> = (props) => (
  <RecordDetails key={JSON.stringify([props.roomId, props.messageId])} {...props} />
);

const RecordDetails: React.FC<WorkRecordPanelProps> = ({
  roomId,
  messageId,
  streaming,
  steps: propSteps,
}) => {
  const { t, resolvedLocale } = usePreferences();
  const labels = recordMessages[resolvedLocale];
  const [expanded, setExpanded] = useState<boolean>(streaming);
  const [loading, setLoading] = useState(false);
  const [fetched, setFetched] = useState<MessageWorkRecordResponse | null>(null);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [openDetails, setOpenDetails] = useState<StepExpansion>({});

  const effectiveSteps = useMemo(() => {
    const raw =
      propSteps && propSteps.length > 0 ? propSteps : fetched?.steps ?? [];
    return normalizeSteps(raw, streaming);
  }, [propSteps, fetched, streaming]);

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
      .then(res => {
        if (signal.aborted) return;
        if (!res || typeof res.available !== "boolean" || !Array.isArray(res.steps) ||
            !res.steps.every(validStep) || (res.note != null && typeof res.note !== "string")) {
          setFetchError(labels.invalid);
          return;
        }
        setFetched(res);
      })
      .catch(err => { if (!signal.aborted) setFetchError(String(err)); })
      .finally(() => { if (!signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [roomId, messageId, needsHistory, labels.invalid]);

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
      style={{
        borderRadius: "var(--radius-card)",
        borderColor: streaming ? "var(--accent)" : "var(--border-subtle)",
        background: "var(--bg-elevated)",
        boxShadow: "var(--shadow-sm)",
      }}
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

          {effectiveSteps.map(step => {
            const detailOpen = openDetails[step.key] ?? step.defaultOpen;
            const toggle = () => setOpenDetails(prev => toggleStep(prev, step));
            if (step.kind === "text") {
              return <div key={step.key} className="work-step"
                style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>{step.text}</div>;
            }
            if (step.kind === "thinking") {
              const isLast = step.defaultOpen;
              const trimmedText = step.text?.trim() ?? "";
              const hasDetails = trimmedText.length > 0;
              const previewLine =
                !detailOpen && hasDetails
                  ? trimmedText.slice(0, 160).replace(/\s+/g, " ")
                  : "";

              return (
                <div
                  key={step.key}
                  className="work-step work-step-thinking"
                >
                  <button
                    type="button"
                    className="work-step-tool-head"
                    onClick={toggle}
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

              return (
                <div
                  key={step.key}
                  className={`work-step work-step-tool ${isErr ? "is-error" : ""}`}
                >
                  <button
                    type="button"
                    className="work-step-tool-head"
                    onClick={toggle}
                    aria-expanded={hasDetails ? detailOpen : undefined}
                    disabled={!hasDetails}
                  >
                    <Terminal size={12} />
                    <span className="mono work-step-tool-name">
                      {step.tool_name || t.rooms.workRecord.toolCall}
                    </span>
                    <span className="work-step-tool-status">
                      {!hasOutput && streaming && !isErr ? (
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
                            {step.tool_output || labels.emptyValue}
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
                  key={step.key}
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
