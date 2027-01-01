import { useEffect, useRef, useState } from "react";
import { ArrowUpRight, Loader2, Search, X } from "lucide-react";
import { api, formatTimestamp } from "@/api";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { cn } from "@/lib/utils";
import { usePreferences } from "@/PreferencesContext";
import type { MessageSearchHit, PeerStatusSummary, Room } from "@/types";
import { messageChannelId } from "../../channels/model";
import { getTimelineV2Labels } from "./labels";
import { resolveStrictSender } from "./sender";

export interface SearchOverlayProps {
  rooms: Room[];
  roomId: string;
  channelId?: string;
  peers: PeerStatusSummary[];
  /** Controlled open state (optional). Default is collapsed (`false`). */
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  onHit: (hit: MessageSearchHit) => void;
  className?: string;
}

/**
 * Default-collapsed lightweight floating search bar with
 * "All rooms / Current room" scope toggle and click-to-jump hits.
 */
export function SearchOverlay({
  rooms,
  roomId,
  channelId,
  peers,
  open: controlledOpen,
  onOpenChange,
  onHit,
  className,
}: SearchOverlayProps) {
  const { t, resolvedLocale } = usePreferences();
  const labels = getTimelineV2Labels(resolvedLocale);
  const [internalOpen, setInternalOpen] = useState(false);
  const isOpen = controlledOpen ?? internalOpen;
  const setOpen = (next: boolean) => {
    onOpenChange?.(next);
    if (controlledOpen === undefined) setInternalOpen(next);
  };

  const [query, setQuery] = useState("");
  const [scope, setScope] = useState<"all" | "current">("current");
  const [hits, setHits] = useState<MessageSearchHit[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const generation = useRef(0);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (isOpen) {
      inputRef.current?.focus();
    }
  }, [isOpen]);

  useEffect(
    () => () => {
      generation.current++;
    },
    [],
  );

  function reset(nextQuery = "") {
    generation.current++;
    setQuery(nextQuery);
    setHits(null);
    setBusy(false);
    setError("");
  }

  function close() {
    reset("");
    setOpen(false);
  }

  async function runSearch(targetScope: "all" | "current" = scope) {
    const q = query.trim();
    if (!q || busy) return;
    const req = ++generation.current;
    setBusy(true);
    setError("");
    const filterRoomId = targetScope === "current" && roomId ? roomId : undefined;
    try {
      const filterChannel = filterRoomId && channelId ? channelId : undefined;
      const result = filterChannel
        ? await api.searchMessages(q, filterRoomId, 50, { channel_id: filterChannel })
        : await api.searchMessages(q, filterRoomId, 50);
      if (req !== generation.current) return;
      if (
        filterRoomId &&
        result.some((hit) => hit.message.room_id !== filterRoomId)
      ) {
        throw new Error(labels.searchRemovedRoom);
      }
      setHits(filterChannel ? result.filter(hit => messageChannelId(hit.message) === filterChannel) : result);
    } catch (cause) {
      if (req === generation.current) {
        setError(
          cause instanceof Error && cause.message
            ? cause.message
            : labels.actionFailed,
        );
      }
    } finally {
      if (req === generation.current) setBusy(false);
    }
  }

  if (!isOpen) {
    return (
      <Button
        type="button"
        variant="ghost"
        size="sm"
        aria-label={labels.searchToggle}
        aria-expanded={false}
        onClick={() => setOpen(true)}
        className={cn(
          "h-8 gap-1.5 rounded-full border border-border/60 bg-background/80 px-3 text-xs text-muted-foreground shadow-sm backdrop-blur-md hover:bg-muted hover:text-foreground",
          className,
        )}
      >
        <Search className="h-3.5 w-3.5" aria-hidden="true" />
        <span>{labels.searchToggle}</span>
      </Button>
    );
  }

  return (
    <div
      role="region"
      aria-label={labels.searchToggle}
      data-search-overlay=""
      className={cn(
        "w-full max-w-[800px] rounded-2xl border border-border/80 bg-popover/95 p-2 shadow-lg backdrop-blur-md",
        className,
      )}
    >
      <form
        role="search"
        onSubmit={(event) => {
          event.preventDefault();
          void runSearch();
        }}
        className="flex flex-wrap items-center gap-1.5 sm:flex-nowrap"
      >
        <div className="relative flex min-w-0 flex-1 items-center">
          <Search
            className="pointer-events-none absolute left-2.5 h-3.5 w-3.5 text-muted-foreground"
            aria-hidden="true"
          />
          <Input
            ref={inputRef}
            type="search"
            value={query}
            placeholder={labels.searchPlaceholder}
            aria-label={labels.searchPlaceholder}
            onChange={(event) => reset(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape") close();
            }}
            className="h-8 border-0 bg-muted/50 pl-8 pr-7 text-xs shadow-none focus-visible:ring-1 focus-visible:ring-primary/40"
          />
          {query && (
            <button
              type="button"
              aria-label={labels.searchClear}
              onClick={() => {
                reset("");
                inputRef.current?.focus();
              }}
              className="absolute right-2 rounded-sm text-muted-foreground hover:text-foreground"
            >
              <X className="h-3.5 w-3.5" aria-hidden="true" />
            </button>
          )}
        </div>

        {/* Scope segmented toggle: All rooms / Current room */}
        <div
          role="group"
          aria-label={labels.searchScope}
          className="inline-flex h-8 shrink-0 items-center rounded-lg bg-muted/60 p-0.5 text-[11px]"
        >
          <button
            type="button"
            disabled={!roomId}
            aria-pressed={scope === "current"}
            onClick={() => {
              setScope("current");
              reset(query);
            }}
            className={cn(
              "h-7 rounded-md px-2.5 font-medium transition-colors",
              scope === "current"
                ? "bg-background text-foreground shadow-sm"
                : "text-muted-foreground hover:text-foreground",
            )}
          >
            {channelId ? labels.searchCurrentChannel : labels.searchCurrentRoom}
          </button>
          <button
            type="button"
            aria-pressed={scope === "all"}
            onClick={() => {
              setScope("all");
              reset(query);
            }}
            className={cn(
              "h-7 rounded-md px-2.5 font-medium transition-colors",
              scope === "all"
                ? "bg-background text-foreground shadow-sm"
                : "text-muted-foreground hover:text-foreground",
            )}
          >
            {labels.searchAllRooms}
          </button>
        </div>

        <Button
          type="submit"
          size="sm"
          disabled={busy || !query.trim()}
          className="h-8 shrink-0 px-3 text-xs"
        >
          {busy ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
          ) : (
            labels.searchSubmit
          )}
        </Button>

        <Button
          type="button"
          variant="ghost"
          size="sm"
          aria-label={labels.closeHit}
          onClick={close}
          className="h-8 w-8 shrink-0 p-0 text-muted-foreground hover:text-foreground"
        >
          <X className="h-4 w-4" aria-hidden="true" />
        </Button>
      </form>

      {error && (
        <div
          role="alert"
          className="mt-2 rounded-lg bg-destructive/10 px-3 py-1.5 text-xs text-destructive"
        >
          {error} {hits && labels.stale}
        </div>
      )}

      {hits && (
        <div className="mt-2 max-h-72 overflow-y-auto border-t border-border/60 pt-2">
          <div
            role="status"
            className="px-2 pb-1.5 text-[11px] font-medium text-muted-foreground"
          >
            {hits.length
              ? labels.searchResults.replace("{count}", String(hits.length))
              : labels.searchEmpty.replace("{query}", query.trim())}
          </div>
          <div className="flex flex-col gap-1">
            {hits.map((hit) => {
              const { message } = hit;
              const targetRoom = rooms.find((r) => r.id === message.room_id);
              const sender = resolveStrictSender(
                message.from_peer,
                peers,
                labels,
                t.rooms.humanSender,
              );
              return (
                <button
                  key={JSON.stringify([message.room_id, message.id])}
                  type="button"
                  disabled={!targetRoom}
                  onClick={() => {
                    close();
                    onHit(hit);
                  }}
                  className="flex w-full min-w-0 items-start justify-between gap-2 rounded-xl px-2.5 py-2 text-left transition-colors hover:bg-muted/70 disabled:opacity-50"
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
                      <Badge
                        variant="secondary"
                        className="h-4 rounded px-1.5 text-[10px] font-medium"
                      >
                        {targetRoom?.title || message.room_id} · {messageChannelId(message)}
                      </Badge>
                      <span className="font-semibold text-foreground/85">
                        {sender.label}
                      </span>
                      <span className="tabular-nums text-muted-foreground">
                        {formatTimestamp(message.created_at, resolvedLocale)}
                      </span>
                    </div>
                    <p className="mt-0.5 line-clamp-2 min-w-0 break-words text-xs text-muted-foreground [overflow-wrap:anywhere]">
                      {hit.snippet || message.content}
                    </p>
                  </div>
                  {targetRoom ? (
                    <ArrowUpRight
                      className="mt-0.5 h-3.5 w-3.5 shrink-0 text-muted-foreground"
                      aria-hidden="true"
                    />
                  ) : (
                    <span className="shrink-0 text-[10px] text-muted-foreground">
                      {labels.searchRemovedRoom}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
