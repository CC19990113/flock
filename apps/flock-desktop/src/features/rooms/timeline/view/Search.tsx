import { useEffect, useRef, useState } from "react";
import { ArrowUpRight, Search as SearchIcon, X } from "lucide-react";
import { api, formatTimestamp } from "../../../../api";
import { Button, IconButton } from "../../../../components/ui";
import { usePreferences } from "../../../../PreferencesContext";
import { fmt } from "../../../../i18n";
import type { MessageSearchHit, Room } from "../../../../types";
import { roomMessages } from "./messages";
import styles from "./Timeline.module.css";

interface SearchProps {
  rooms: Room[];
  roomId: string;
  onHit: (hit: MessageSearchHit) => void;
}

export function Search({ rooms, roomId, onHit }: SearchProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = roomMessages[resolvedLocale];
  const [query, setQuery] = useState("");
  const [current, setCurrent] = useState(false);
  const [hits, setHits] = useState<MessageSearchHit[] | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const generation = useRef(0);
  useEffect(() => () => { generation.current++; }, []);

  function reset(value: string) {
    generation.current++;
    setQuery(value);
    setHits(null);
    setBusy(false);
    setError("");
  }

  async function search() {
    const q = query.trim();
    if (!q || busy) return;
    const request = ++generation.current;
    setBusy(true);
    setError("");
    try {
      const result = await api.searchMessages(q, current ? roomId : undefined, 50);
      if (request !== generation.current) return;
      if (current && result.some(hit => hit.message.room_id !== roomId)) throw new Error(labels.removed);
      setHits(result);
    } catch (cause) {
      if (request === generation.current) {
        setError(cause instanceof Error && cause.message ? cause.message : labels.actionFailed);
      }
    } finally {
      if (request === generation.current) setBusy(false);
    }
  }

  return (
    <section aria-label={t.rooms.searchBtn} className={styles.search}>
      <form role="search" className={styles.line} onSubmit={event => {
        event.preventDefault();
        void search();
      }}>
        <input type="search" value={query} placeholder={t.rooms.searchPlaceholder}
          aria-label={t.rooms.searchPlaceholder} onChange={event => reset(event.target.value)}
          onKeyDown={event => { if (event.key === "Escape") reset(""); }} />
        <select value={current ? "current" : "all"} aria-label={labels.scope}
          onChange={event => { reset(query); setCurrent(event.target.value === "current"); }}>
          <option value="all">{t.rooms.searchAllRooms}</option>
          <option value="current" disabled={!roomId}>{t.rooms.searchCurrentRoom}</option>
        </select>
        <IconButton type="submit" aria-label={error ? labels.retry : t.rooms.searchBtn}
          title={error ? labels.retry : t.rooms.searchBtn} busy={busy} disabled={!query.trim()}>
          <SearchIcon size={17} aria-hidden />
        </IconButton>
        {query && <IconButton variant="ghost" aria-label={t.rooms.clearSearch} onClick={() => reset("")}>
          <X size={16} aria-hidden />
        </IconButton>}
      </form>
      {busy && <div role="status">{labels.loading}</div>}
      {error && <div role="alert" className={styles.error}>{error} {hits && labels.stale}</div>}
      {hits && <div className={styles.results}>
        <strong role="status">{hits.length
          ? fmt(t.rooms.searchResultsHeading, { count: hits.length })
          : fmt(t.rooms.searchEmpty, { query: query.trim() })}</strong>
        {hits.map(hit => {
          const { message } = hit;
          const room = rooms.find(r => r.id === message.room_id);
          return <Button variant="ghost" className={styles.hit} disabled={!room}
            key={JSON.stringify([message.room_id, message.id])}
            onClick={() => { reset(""); onHit(hit); }}>
            <span><strong>{room?.title || message.room_id}</strong> · @{message.from_peer}
              {" · "}{formatTimestamp(message.created_at, resolvedLocale)}
              <span className={styles.snippet}>{hit.snippet || message.content}</span>
            </span>
            {room ? <><span className="ui-sr-only">{labels.locate}</span><ArrowUpRight size={16} aria-hidden /></>
              : labels.removed}
          </Button>;
        })}
      </div>}
    </section>
  );
}
