import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { Plus } from "lucide-react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import type { ChatMessage, PeerStatusSummary, Room, RoomChannel } from "@/types";
import { getChannelMessages } from "./messages";
import {
  MAIN_CHANNEL_ID, buildChannelTabs, channelMembers, membersForKey, selectedChannelKey,
  type ChannelMember, type ChannelTab,
} from "./model";
import styles from "./ChannelTabsBar.module.css";

export type ListRoomChannels = (roomId: string, opts?: { signal?: AbortSignal }) => Promise<RoomChannel[]>;

function initialChannels(roomId: string) {
  return {
    roomId,
    selected: { id: MAIN_CHANNEL_ID, peerIds: [] as string[] },
    channels: [] as RoomChannel[],
    confirmed: new Map<string, readonly string[]>(),
  };
}

export function useRoomChannels(
  room: Room | null,
  peers: readonly PeerStatusSummary[],
  messages: readonly ChatMessage[],
  load?: ListRoomChannels,
  localNodeId?: string,
) {
  const roomId = room?.id ?? "";
  const [state, setState] = useState(() => initialChannels(roomId));
  // Reset before rendering children, not in a passive effect after the new timeline mounts.
  if (state.roomId !== roomId) setState(initialChannels(roomId));
  const members = useMemo(() => room ? channelMembers(room, peers, localNodeId) : [], [room, peers, localNodeId]);
  const select = useCallback((id: string, peerIds: string[] = []) => {
    // Keep the picker's roster IDs: a draft can predate the first status response.
    const selected = { id, peerIds };
    setState(prev => prev.roomId === roomId ? { ...prev, selected } : prev);
  }, [roomId]);

  const latest = messages.at(-1)?.id;
  useEffect(() => {
    if (!load || !roomId) return;
    const controller = new AbortController();
    void load(roomId, { signal: controller.signal }).then(channels => {
      if (!controller.signal.aborted) {
        setState(prev => {
          if (prev.roomId !== roomId) return prev;
          const confirmed = new Map(prev.confirmed);
          for (const channel of channels) {
            if (channel.room_id === roomId) confirmed.delete(channel.channel_id);
          }
          return { ...prev, channels, confirmed };
        });
      }
    }).catch(() => {
      // Older daemons may not have the endpoint. Keep the room-local history and last good totals.
    });
    return () => controller.abort();
  }, [roomId, load, messages.length, latest]);

  const { tabs, active, draft } = useMemo(() => {
    const key = selectedChannelKey(members, state.selected.peerIds);
    const result = buildChannelTabs(roomId, state.channels, messages, key ?? state.selected.id, members, state.confirmed);
    return { ...result, draft: key === result.active.id };
  }, [roomId, state, messages, members]);
  const recipients = useMemo(() => active.id === MAIN_CHANNEL_ID ? undefined :
    membersForKey(members, active.canonicalKey), [members, active]);
  // Recipients are unique, validated room peer IDs, independent of the delivery targets.
  const sendTarget = useMemo(() => active.id === MAIN_CHANNEL_ID ? {} :
    draft ? { channel_peers: recipients } : { channel_id: active.id }, [active.id, draft, recipients]);
  const onChannelSent = useCallback((id: string) => {
    if (typeof id !== "string" || !id.trim() || id === active.id) return;
    setState(prev => {
      // Keep the mapping for a late ACK in this room without changing the current selection.
      if (prev.roomId !== roomId) return prev;
      // The list may already have won the race. Otherwise retain roster IDs, not the send-time node IDs.
      const confirmed = draft && id !== MAIN_CHANNEL_ID &&
        !prev.channels.some(channel => channel.room_id === roomId && channel.channel_id === id)
        ? new Map(prev.confirmed).set(id, state.selected.peerIds) : prev.confirmed;
      return { ...prev, selected: prev.selected === state.selected ? { id, peerIds: [] } : prev.selected, confirmed };
    });
  }, [roomId, state.selected, active.id, draft]);
  return { tabs, active, members, recipients, select, sendTarget, onChannelSent };
}

export interface ChannelTabsBarProps {
  tabs: readonly ChannelTab[];
  activeId: string;
  members: readonly ChannelMember[];
  onSelect: (channelId: string, peerIds?: string[]) => void;
  locale: string;
  panelId: string;
}

export function ChannelTabsBar({ tabs, activeId, members, onSelect, locale, panelId }: ChannelTabsBarProps) {
  const labels = getChannelMessages(locale);
  const [open, setOpen] = useState(false);
  const [selected, setSelected] = useState<string[]>([]);
  const key = selectedChannelKey(members, selected);
  const buttons = useRef(new Map<string, HTMLButtonElement>());
  useEffect(() => {
    buttons.current.get(activeId)?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [activeId]);

  function move(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    let next: number;
    switch (event.key) {
      case "ArrowLeft": next = (index + tabs.length - 1) % tabs.length; break;
      case "ArrowRight": next = (index + 1) % tabs.length; break;
      case "Home": next = 0; break;
      case "End": next = tabs.length - 1; break;
      default: return;
    }
    event.preventDefault();
    buttons.current.get(tabs[next].id)?.focus();
    onSelect(tabs[next].id);
  }

  return (
    <div className={styles.bar}>
      <div role="tablist" aria-label={labels.channels} className={styles.tabs}>
        {tabs.map((tab, index) => {
          const active = tab.id === activeId;
          const label = tab.id === MAIN_CHANNEL_ID ? labels.main : tab.label;
          return (
            <button
              key={tab.id}
              ref={node => { if (node) buttons.current.set(tab.id, node); else buttons.current.delete(tab.id); }}
              type="button" role="tab" data-channel-id={tab.id}
              id={active ? `${panelId}-tab` : undefined} aria-controls={panelId}
              aria-selected={active} tabIndex={active ? 0 : -1}
              className={styles.tab} title={label}
              onKeyDown={event => move(event, index)} onClick={() => onSelect(tab.id)}
            >
              <span className={styles.label}>{label}</span>
              <span className={styles.count} aria-label={labels.count(tab.count)}>{tab.count}</span>
            </button>
          );
        })}
      </div>
      <Popover open={open} onOpenChange={next => { setOpen(next); setSelected([]); }}>
        <PopoverTrigger asChild>
          <button type="button" className={styles.open} disabled={members.length < 2}>
            <Plus size={14} aria-hidden="true" />{labels.open}
          </button>
        </PopoverTrigger>
        <PopoverContent align="end" aria-label={labels.open}>
          <fieldset className={styles.picker}>
            <legend>{labels.choose}</legend>
            <div className={styles.choices}>
              {members.map(({ id }) => (
                <label key={id}>
                  <input type="checkbox" checked={selected.includes(id)} onChange={() => {
                    setSelected(prev => prev.includes(id) ? prev.filter(item => item !== id) : [...prev, id]);
                  }} />
                  {id}
                </label>
              ))}
            </div>
            <button type="button" disabled={!key} className={styles.confirm} onClick={() => {
              if (!key) return;
              onSelect(key, selected);
              setOpen(false);
              setSelected([]);
            }}>{labels.confirm}</button>
          </fieldset>
        </PopoverContent>
      </Popover>
    </div>
  );
}
