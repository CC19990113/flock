import { useCallback, useState } from "react";

type Send = (id: string, message: {
  room_id: string;
  from_peer: string;
  content: string;
  targets: [];
}) => Promise<unknown>;

// Room creation has already committed. A delivery error must never reject creation.
export function useFirstMessage(roomId: string, send?: Send) {
  const [failures, setFailures] = useState(() => new Map<string, string>());
  const sendFirst = useCallback(async (id: string, text?: string) => {
    if (!text?.trim() || !send) return;
    setFailures(current => {
      if (!current.has(id)) return current;
      const next = new Map(current);
      next.delete(id);
      return next;
    });
    try {
      await send(id, { from_peer: "human", room_id: id, targets: [], content: text.trim() });
    } catch {
      setFailures(current => new Map(current).set(id, text));
    }
  }, [send]);
  const failedText = failures.get(roomId);
  return { sendFirst, failedText };
}

export function FirstMessageError({ text, zh, disabled, retry }: {
  text?: string;
  zh: boolean;
  disabled: boolean;
  retry: () => void;
}) {
  if (!text) return null;
  return (
    <div role="alert" className="rounded-md border border-destructive/40 p-2 text-sm">
      {zh ? "房间已创建，首条消息发送失败。" : "Room created. The first message failed to send."}
      <pre className="max-h-28 select-text overflow-auto whitespace-pre-wrap">{text}</pre>
      <button type="button" disabled={disabled} onClick={retry} className="underline">
        {zh ? "重新发送" : "Retry message"}
      </button>
    </div>
  );
}
