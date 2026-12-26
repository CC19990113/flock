import { useEffect, useState } from "react";
import { api } from "../../../../api";
import { createResourceStore, type Resource } from "../../../../runtime";
import type { MessageWorkRecordResponse, WorkRecordStep } from "../../../../types";

export class InvalidRecord extends Error {}

function validStep(step: WorkRecordStep) {
  return step != null && Number.isFinite(step.seq) && Number.isFinite(step.time) &&
    ["thinking", "text", "tool_call", "tool_result"].includes(step.kind) &&
    [step.text, step.call_id, step.tool_name, step.tool_input, step.tool_output]
      .every(value => value == null || typeof value === "string") &&
    (step.is_error == null || typeof step.is_error === "boolean");
}

export function createHistoryStore(roomId: string) {
  return createResourceStore(async messageId => {
    const data = await api.getMessageWorkRecord(roomId, messageId);
    if (!data || typeof data.available !== "boolean" ||
        (data.note != null && typeof data.note !== "string") ||
        !Array.isArray(data.steps) || !data.steps.every(validStep)) {
      throw new InvalidRecord();
    }
    return data;
  }, data => !data.steps.length);
}

interface HistoryRead {
  id: string;
  resource: Resource<MessageWorkRecordResponse>;
}

// The enclosing record is keyed by desktop scope, room and stable timeline identity.
// Only an expanded historical record without supplied steps starts a read.
export function useHistory(roomId: string, messageId: string | undefined, expanded: boolean) {
  const [read, setRead] = useState<HistoryRead | null>(null);
  const resource = read && read.id === messageId ? read.resource : null;
  // Keep an in-flight or settled read when the user collapses this same record.
  const requested = expanded || resource !== null;

  useEffect(() => {
    if (!messageId || !requested) {
      setRead(null);
      return;
    }
    const store = createHistoryStore(roomId);
    const unsubscribe = store.subscribe(messageId, () => {
      setRead({ id: messageId, resource: store.getSnapshot(messageId) });
    });
    void store.refresh(messageId);
    return () => {
      unsubscribe();
      store.dispose();
    };
  }, [roomId, messageId, requested]);

  return resource;
}
