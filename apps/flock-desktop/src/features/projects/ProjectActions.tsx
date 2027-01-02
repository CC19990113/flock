import { useState } from "react";
import { Check, Copy, ExternalLink, MessageSquare } from "lucide-react";
import { copyToClipboard, openSession } from "../rooms/timeline/view/session";
import { usePreferences } from "../../PreferencesContext";
import type { PeerStatusSummary, SessionRef } from "../../types";
import { messages, type Locale } from "./messages";
import type { Project } from "./model";

// Use a stronger foreground on gray surfaces in both themes.
export const action = "inline-flex min-h-7 max-w-full items-center gap-1.5 rounded-md px-2 text-xs font-medium text-[color:color-mix(in_srgb,var(--primary)_76%,var(--foreground))] hover:bg-primary/10 focus-visible:outline-2 focus-visible:outline-ring disabled:opacity-50";
export const primaryAction = "inline-flex min-h-9 items-center justify-center gap-1.5 rounded-lg bg-[color:color-mix(in_srgb,var(--primary)_84%,black)] px-3 text-xs font-medium text-primary-foreground hover:brightness-95 focus-visible:outline-2 focus-visible:outline-ring disabled:opacity-50";

export function SessionButton({ peerId, sessionId, peers, sessions }: {
  peerId: string; sessionId: string; peers: PeerStatusSummary[]; sessions: SessionRef[];
}) {
  const { resolvedLocale, t } = usePreferences();
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const labels = messages[resolvedLocale];
  return <>
    <button type="button" className={action} disabled={busy} onClick={async () => {
      setBusy(true);
      try {
        setNotice(await openSession(peerId, sessionId, peers, sessions, t.rooms, labels.copyFailed));
      } finally {
        setBusy(false);
      }
    }}><ExternalLink size={13} aria-hidden />{labels.openSession}</button>
    {notice && <span role="status" className="text-xs">{notice}</span>}
  </>;
}

export function CopyButton({ value, label, locale }: { value: string; label: string; locale: Locale }) {
  const t = messages[locale];
  const [result, setResult] = useState<boolean | null>(null);
  return (
    <span className="inline-flex max-w-full items-center gap-1">
      <button type="button" aria-label={label} title={label} className={action}
        onBlur={() => setResult(null)} onClick={async () => setResult(await copyToClipboard(value))}>
        {result ? <Check size={14} aria-hidden /> : <Copy size={14} aria-hidden />}
      </button>
      {result !== null && <span role="status" className="text-xs">{result ? t.copied : t.copyFailed}</span>}
    </span>
  );
}

export function RoomLinks({ rooms, locale, onOpen }: {
  rooms: Project["rooms"]; locale: Locale; onOpen: (id: string) => void;
}) {
  const t = messages[locale];
  return <div className="flex flex-wrap items-center gap-1 text-xs">
    <span className="text-muted-foreground">{t.linkedRooms}</span>
    {rooms.map(({ room }) => (
      <button key={room.id} type="button" className={action} onClick={() => onOpen(room.id)}
        aria-label={t.openRoom + " · " + (room.title || room.id)}>
        <MessageSquare size={13} className="shrink-0" aria-hidden />{room.title || room.id}
      </button>
    ))}
  </div>;
}
