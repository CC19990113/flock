import { useLayoutEffect, useRef, useState } from "react";
import type { ChatMessage, DeliveryRecord, Room, StopRequestResponse } from "@/types";
import { getTimelineV2Labels } from "./timeline/v2/labels";
import { affectedTargets, memberKey, type RoomControl } from "./timeline/v2/roomCoord";

interface Props {
  action: RoomControl;
  room: Room;
  locale: string;
  messages: readonly ChatMessage[];
  deliveries: readonly DeliveryRecord[];
  onStop: (roomId: string, requestId: string) => Promise<StopRequestResponse>;
  onPause: (roomId: string, paused: boolean) => Promise<void>;
  onClose: () => void;
}

export function RoomControlDialog({ action, room, locale, messages, deliveries, onStop, onPause, onClose }: Props) {
  const labels = getTimelineV2Labels(locale);
  const t = labels.control;
  const dialog = useRef<HTMLDialogElement>(null);
  const lock = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [confirmed, setConfirmed] = useState(false);
  const [receipts, setReceipts] = useState<DeliveryRecord[]>([]);
  const [stopResults, setStopResults] = useState<StopRequestResponse["targets"]>();
  const stopText = locale.startsWith("zh") ? {
    unconfirmed: "停止待确认", stopped: "已停止", already_failed: "此前已失败", already_received: "此前已签收",
  } : {
    unconfirmed: "Stop unconfirmed", stopped: "Stopped", already_failed: "Already failed", already_received: "Already received",
  };
  const targets = affectedTargets(room, action, messages, deliveries, receipts);
  const scope = JSON.stringify([
    room.id, action.kind, action.kind === "stop" ? action.requestId : memberKey(room),
    targets.map(t => [t.key, t.peer, t.delivery?.target_session]).sort(),
  ]);
  const reviewed = useRef(scope);

  // Keep the latest WS receipts while this dialog is open, even if a later
  // snapshot drops the corresponding delivery from the global queue window.
  useLayoutEffect(() => {
    if (!busy && !confirmed) return;
    const latest = targets.flatMap(target => target.delivery ? [target.delivery] : []);
    if (latest.length !== receipts.length || latest.some((d, index) => d !== receipts[index])) {
      setReceipts(latest);
    }
  }, [busy, confirmed, receipts, targets]);

  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    return () => el.close();
  }, []);

  async function confirm() {
    if (lock.current || confirmed) return;
    if (reviewed.current !== scope) {
      reviewed.current = scope;
      setError(t.changed);
      return;
    }
    lock.current = true;
    setBusy(true);
    setError("");
    try {
      if (action.kind === "stop") {
        const result = await onStop(room.id, action.requestId);
        if (result.request_id !== action.requestId || result.deliveries.some(row => row.room_id !== room.id)) {
          throw new Error(t.changed);
        }
        setStopResults(result.targets);
        setReceipts(known => [...known, ...result.deliveries]);
      } else {
        await onPause(room.id, action.kind === "pause");
      }
      setConfirmed(true);
    } catch (cause) {
      setReceipts([]);
      setError(cause instanceof Error ? cause.message : labels.actionFailed);
    } finally {
      setBusy(false);
      lock.current = false;
    }
  }

  return (
    <dialog ref={dialog} aria-label={t.title[action.kind]} aria-busy={busy}
      onCancel={event => { event.preventDefault(); if (!busy) onClose(); }}
      className="m-auto w-[min(92vw,30rem)] space-y-3 rounded-xl border border-border bg-card p-5 text-sm text-foreground shadow-xl backdrop:bg-black/50">
      <h2 className="text-base font-semibold">{t.title[action.kind]}</h2>
      <p className="break-words">{room.title} · {room.id}
        {action.kind === "stop" && <> · {labels.direction.request} {action.requestId}</>}
      </p>
      <p className="text-xs text-muted-foreground">{t.known}</p>
      {confirmed && <p role="status" className="font-medium">{t.done[action.kind]}</p>}
      <ul aria-live="polite" className="max-h-[45vh] space-y-2 overflow-y-auto">
        {!targets.length && <li>{labels.direction.unknown}</li>}
        {targets.map(({ key, peer, delivery: d }) => (
          <li key={key} data-peer={peer} data-status={d?.status ?? "unknown"}
            className="flex flex-wrap justify-between gap-1 break-all rounded-md bg-muted p-2">
            <span>{peer}{d?.target_session && <> · {d.target_session}</>}</span>
            <span>{d ? t.status[d.status] ?? labels.direction.unknown : labels.direction.noReceipt}</span>
            {d && <span className="w-full text-xs text-muted-foreground">{d.id}</span>}
            {stopResults?.filter(result => result.delivery_id === d?.id).map(result =>
              <span className="w-full text-xs" data-stop-status={result.stop_status} key={result.delivery_id}>
                {stopText[result.stop_status]}
              </span>)}
            {d && action.kind === "stop" && !stopResults?.some(result => result.delivery_id === d.id) && (busy || confirmed) &&
              !["failed", "delivered", "cancelled"].includes(d.status) &&
              <span className="w-full text-xs">{t.waiting}</span>}
          </li>
        ))}
      </ul>
      {error && <p role="alert" className="break-words text-destructive">{error}</p>}
      <div className="flex justify-end gap-2">
        <button type="button" className="rounded-md border border-border px-3 py-2"
          disabled={busy} onClick={onClose}>{confirmed ? t.close : t.cancel}</button>
        {!confirmed && <button type="button" className="rounded-md bg-primary px-3 py-2 text-primary-foreground"
          disabled={busy} onClick={() => void confirm()}>{busy ? t.pending : t.confirm[action.kind]}</button>}
      </div>
    </dialog>
  );
}
