import { Layers } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { cn } from "@/lib/utils";
import type { SessionStrategy, TargetRoute } from "../../../../types";
import type { ComposerV2Messages } from "./messages";
import type { ComposerV2Peer, ComposerV2Session } from "./model";

export interface SessionStrategyPopoverProps {
  targetPeerIds: readonly string[];
  peers: readonly ComposerV2Peer[];
  sessions: readonly ComposerV2Session[];
  overrides: Readonly<Record<string, SessionStrategy>>;
  defaultRoutes: readonly TargetRoute[];
  messages: ComposerV2Messages;
  disabled?: boolean;
  onChangeStrategy: (peerId: string, strategy: SessionStrategy) => void;
}

function strategyKindLabel(kind: SessionStrategy["kind"], messages: ComposerV2Messages): string {
  if (kind === "existing") return messages.strategyExisting;
  if (kind === "new") return messages.strategyNew;
  return messages.strategyAuto;
}

/**
 * Inline session-strategy popover for existing rooms.
 * Strictly exposes auto / existing / new ONLY — workspace mutation is
 * intentionally forbidden inside existing rooms.
 */
export function SessionStrategyPopover({
  targetPeerIds,
  peers,
  sessions,
  overrides,
  defaultRoutes,
  messages,
  disabled = false,
  onChangeStrategy,
}: SessionStrategyPopoverProps) {
  const peerLabel = (peerId: string) =>
    peers.find((peer) => peer.id === peerId)?.display_name?.trim() || peerId;

  const currentStrategy = (peerId: string): SessionStrategy => {
    if (Object.prototype.hasOwnProperty.call(overrides, peerId)) {
      return overrides[peerId];
    }
    return defaultRoutes.find((route) => route.peer_id === peerId)?.session_strategy ?? { kind: "auto" };
  };

  const kinds = new Set(targetPeerIds.map((id) => currentStrategy(id).kind));
  const summaryLabel = kinds.size === 1
    ? strategyKindLabel([...kinds][0], messages)
    : messages.sessionStrategy;

  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={disabled || targetPeerIds.length === 0}
          aria-label={messages.sessionStrategy}
          className="h-7 gap-1.5 rounded-lg px-2 text-xs font-normal text-muted-foreground hover:bg-secondary hover:text-foreground"
        >
          <Layers className="h-3.5 w-3.5" aria-hidden="true" />
          <span className="max-w-[92px] truncate">{summaryLabel}</span>
        </Button>
      </PopoverTrigger>
      <PopoverContent align="start" side="top" className="w-80 rounded-xl p-3 shadow-lg">
        <div className="mb-2 text-xs font-medium text-foreground">{messages.sessionStrategy}</div>
        <div className="flex max-h-72 flex-col gap-3 overflow-y-auto pr-0.5">
          {targetPeerIds.map((peerId) => {
            const strategy = currentStrategy(peerId);
            const peerSessions = sessions.filter((session) => session.peer_id === peerId);
            const sessionList = [...peerSessions];
            if (
              strategy.kind === "existing"
              && !sessionList.some((session) => session.session_id === strategy.session_id)
            ) {
              sessionList.unshift({
                peer_id: peerId,
                session_id: strategy.session_id,
                title: undefined,
                workspace_path: undefined,
                updated_at: 0,
              });
            }

            return (
              <div key={peerId} className="flex flex-col gap-1.5">
                <div className="flex items-center justify-between">
                  <span className="truncate text-xs font-medium text-foreground">{peerLabel(peerId)}</span>
                  <span className="text-[10px] text-muted-foreground">@{peerId}</span>
                </div>

                <div className="grid grid-cols-3 gap-1 rounded-lg bg-secondary/60 p-0.5">
                  {(["auto", "existing", "new"] as const).map((kind) => {
                    const active = strategy.kind === kind;
                    const unavailable = kind === "existing" && sessionList.length === 0;
                    return (
                      <button
                        key={kind}
                        type="button"
                        disabled={disabled || unavailable}
                        aria-pressed={active}
                        onClick={() => {
                          if (kind === "auto") {
                            onChangeStrategy(peerId, { kind: "auto" });
                          } else if (kind === "existing") {
                            const firstId = sessionList[0]?.session_id;
                            if (firstId) onChangeStrategy(peerId, { kind: "existing", session_id: firstId });
                          } else {
                            onChangeStrategy(peerId, { kind: "new" });
                          }
                        }}
                        className={cn(
                          "rounded-md px-2 py-1 text-[11px] font-medium transition-colors",
                          active
                            ? "bg-card text-foreground shadow-sm"
                            : "text-muted-foreground hover:text-foreground",
                          unavailable && "cursor-not-allowed opacity-45",
                        )}
                      >
                        {strategyKindLabel(kind, messages)}
                      </button>
                    );
                  })}
                </div>

                {strategy.kind === "existing" && (
                  <Select
                    value={strategy.session_id}
                    disabled={disabled || sessionList.length === 0}
                    onValueChange={(nextId) => onChangeStrategy(peerId, { kind: "existing", session_id: nextId })}
                  >
                    <SelectTrigger className="h-8 text-xs" aria-label={`${messages.sessionLabel}: ${peerLabel(peerId)}`}>
                      <SelectValue placeholder={messages.noSessions} />
                    </SelectTrigger>
                    <SelectContent>
                      {sessionList.map((session) => (
                        <SelectItem key={session.session_id} value={session.session_id} className="text-xs">
                          {session.title?.trim() || session.session_id}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )}

                {strategy.kind === "new" && (
                  <Input
                    value={strategy.title ?? ""}
                    onChange={(event) => onChangeStrategy(peerId, { kind: "new", title: event.currentTarget.value })}
                    placeholder={messages.sessionTitleOptional}
                    aria-label={`${messages.sessionTitleOptional}: ${peerLabel(peerId)}`}
                    disabled={disabled}
                    className="h-8 text-xs"
                  />
                )}
              </div>
            );
          })}
        </div>
      </PopoverContent>
    </Popover>
  );
}
