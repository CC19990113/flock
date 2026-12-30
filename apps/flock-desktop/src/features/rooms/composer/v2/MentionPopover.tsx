import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { Badge } from "@/components/ui/badge";
import { ScrollArea } from "@/components/ui/scroll-area";
import { cn } from "@/lib/utils";
import type { ComposerV2Messages } from "./messages";
import {
  groupMentionSuggestions,
  peerInitials,
  shortHarnessBadge,
  type ComposerV2Peer,
} from "./model";

export interface MentionPopoverProps {
  id: string;
  peers: readonly ComposerV2Peer[];
  roomMembers: readonly string[] | undefined;
  query: string;
  highlightedIndex: number;
  messages: ComposerV2Messages;
  onHighlight: (index: number) => void;
  onSelect: (peer: ComposerV2Peer) => void;
  safeIdPart: (value: string) => string;
}

function presenceDotClass(peer: ComposerV2Peer): string {
  if (peer.busy) return "bg-amber-400";
  if (peer.online) return "bg-emerald-500";
  return "bg-muted-foreground/40";
}

function presenceLabel(peer: ComposerV2Peer, messages: ComposerV2Messages): string {
  if (peer.busy) return messages.busy;
  if (peer.online) return messages.online;
  return messages.offline;
}

export function MentionPopover({
  id,
  peers,
  roomMembers,
  query,
  highlightedIndex,
  messages,
  onHighlight,
  onSelect,
  safeIdPart,
}: MentionPopoverProps) {
  const groups = groupMentionSuggestions(peers, roomMembers, query);
  const groupTitle = (group: "room" | "online" | "other") => {
    if (group === "room") return messages.mentionRoomMembers;
    if (group === "online") return messages.mentionOnlinePeers;
    return messages.mentionOtherPeers;
  };

  let runningIndex = 0;

  return (
    <div
      id={id}
      role="listbox"
      aria-label={messages.mentionLabel}
      className={cn(
        "absolute bottom-full left-0 z-50 mb-2 w-full max-w-[360px] overflow-hidden rounded-xl",
        "bg-popover text-popover-foreground shadow-lg ring-1 ring-border/70",
      )}
    >
      {groups.length === 0 ? (
        <div className="px-3.5 py-3 text-xs text-muted-foreground">
          {messages.mentionNoMatches}
        </div>
      ) : (
        <ScrollArea className="max-h-64">
          <div className="p-1.5">
            {groups.map((section, sectionIdx) => (
              <div key={section.group} className={sectionIdx > 0 ? "mt-1.5 pt-1.5 border-t border-border/50" : undefined}>
                <div className="px-2.5 pb-1 text-[10px] font-medium uppercase tracking-wider text-muted-foreground">
                  {groupTitle(section.group)}
                </div>
                <div className="flex flex-col gap-0.5">
                  {section.peers.map((peer) => {
                    const index = runningIndex;
                    runningIndex += 1;
                    const highlighted = index === highlightedIndex;
                    const optionId = `${id}-option-${safeIdPart(peer.id)}-${index}`;
                    const harnessLabel = shortHarnessBadge(peer.harness_kind ?? peer.id);
                    return (
                      <button
                        key={peer.id}
                        id={optionId}
                        type="button"
                        role="option"
                        aria-selected={highlighted}
                        data-highlighted={highlighted || undefined}
                        onMouseDown={(event) => event.preventDefault()}
                        onMouseEnter={() => onHighlight(index)}
                        onClick={() => onSelect(peer)}
                        className={cn(
                          "flex w-full items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left transition-colors",
                          highlighted
                            ? "bg-secondary text-foreground"
                            : "text-foreground/90 hover:bg-secondary/60",
                        )}
                      >
                        <span className="relative shrink-0">
                          <Avatar className="h-6 w-6">
                            <AvatarFallback className="bg-primary/15 text-[10px] font-semibold text-primary">
                              {peerInitials(peer)}
                            </AvatarFallback>
                          </Avatar>
                          <span
                            title={presenceLabel(peer, messages)}
                            className={cn(
                              "absolute -bottom-0.5 -right-0.5 h-2 w-2 rounded-full ring-2 ring-popover",
                              presenceDotClass(peer),
                            )}
                          />
                        </span>

                        <span className="flex min-w-0 flex-1 flex-col">
                          <span className="truncate text-xs font-medium leading-tight">
                            {peer.display_name || peer.id}
                          </span>
                          <span className="truncate text-[11px] leading-tight text-muted-foreground">
                            @{peer.id}
                          </span>
                        </span>

                        <Badge
                          variant="secondary"
                          className="shrink-0 rounded-md px-1.5 py-0 text-[10px] font-medium text-muted-foreground"
                        >
                          {harnessLabel}
                        </Badge>
                      </button>
                    );
                  })}
                </div>
              </div>
            ))}
          </div>
        </ScrollArea>
      )}
    </div>
  );
}
