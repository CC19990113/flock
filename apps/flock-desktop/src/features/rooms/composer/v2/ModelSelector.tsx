import { useMemo, useState } from "react";
import { Check, Cpu, Loader2, RotateCcw } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
} from "@/components/ui/command";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { cn } from "@/lib/utils";
import type { PeerModelsResponse } from "../../../../types";
import type { ComposerV2Messages } from "./messages";
import type { ComposerV2Peer, ModelCatalogGroup } from "./model";
import { resolveAllowedModelsForPeers } from "./model";

export interface ModelSelectorProps {
  value: string;
  onChange: (modelId: string) => void;
  targetPeers: readonly ComposerV2Peer[];
  /** Live discovered models keyed by peer_id (from GET /api/v1/peers/:id/models). */
  peerModelsById?: Readonly<Record<string, PeerModelsResponse | undefined>>;
  /** Optional explicit catalog override for unit tests; defaults to empty (strict mode). */
  catalog?: readonly ModelCatalogGroup[];
  loading?: boolean;
  messages: ComposerV2Messages;
  disabled?: boolean;
}

export function ModelSelector({
  value,
  onChange,
  targetPeers,
  peerModelsById,
  catalog = [],
  loading = false,
  messages,
  disabled = false,
}: ModelSelectorProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");

  const resolved = useMemo(
    () => resolveAllowedModelsForPeers(targetPeers, peerModelsById, catalog),
    [catalog, peerModelsById, targetPeers],
  );

  const lowerQuery = query.trim().toLocaleLowerCase();

  const filteredGroups = useMemo(() => {
    if (!lowerQuery) return resolved.groups;
    return resolved.groups
      .map((group) => ({
        ...group,
        models: group.models.filter(
          (option) =>
            option.id.toLocaleLowerCase().includes(lowerQuery)
            || option.label.toLocaleLowerCase().includes(lowerQuery)
            || group.label.toLocaleLowerCase().includes(lowerQuery),
        ),
      }))
      .filter((group) => group.models.length > 0);
  }, [lowerQuery, resolved.groups]);

  const reasonText = useMemo(() => {
    if (loading && resolved.groups.length === 0) return messages.modelLoading;
    if (resolved.reason === "unsupported") return messages.modelUnsupported;
    if (resolved.reason === "multi-harness-disjoint") return messages.modelMultiHarnessHint;
    if (resolved.reason === "none-detected") return messages.modelNotDetected;
    return null;
  }, [loading, messages, resolved.groups.length, resolved.reason]);

  const selectedLabel = useMemo(() => {
    if (!value) return messages.modelDefault;
    for (const group of resolved.groups) {
      const hit = group.models.find((m) => m.id === value);
      if (hit) return hit.label || hit.id;
    }
    return value;
  }, [messages.modelDefault, resolved.groups, value]);

  const triggerDisabled = disabled || resolved.reason === "unsupported";

  function applyModel(nextModel: string) {
    const trimmed = nextModel.trim();
    if (trimmed && !resolved.allowedIds.has(trimmed)) {
      return;
    }
    onChange(trimmed);
    setQuery("");
    setOpen(false);
  }

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) {
          setQuery("");
        }
      }}
    >
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={triggerDisabled}
          aria-label={messages.modelSelector}
          title={reasonText ?? undefined}
          className={cn(
            "h-7 max-w-[168px] gap-1.5 rounded-lg px-2 text-xs font-normal",
            value
              ? "bg-primary/10 text-primary hover:bg-primary/15"
              : "text-muted-foreground hover:bg-secondary hover:text-foreground",
          )}
        >
          {loading ? (
            <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin" aria-hidden="true" />
          ) : (
            <Cpu className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          )}
          <span className="truncate">{selectedLabel}</span>
        </Button>
      </PopoverTrigger>

      <PopoverContent align="end" side="top" className="w-72 overflow-hidden rounded-xl p-0 shadow-lg">
        <Command>
          {resolved.groups.length > 0 && (
            <CommandInput
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
              placeholder={messages.modelSearchRealPlaceholder}
            />
          )}
          <CommandList className="max-h-64">
            <CommandGroup>
              <CommandItem
                value="__default__ default model"
                onSelect={() => applyModel("")}
                className="flex items-center justify-between text-xs"
              >
                <span className="flex items-center gap-2 text-muted-foreground">
                  <RotateCcw className="h-3.5 w-3.5" aria-hidden="true" />
                  <span>{messages.modelDefault}</span>
                </span>
                {!value && <Check className="h-3.5 w-3.5 text-primary" aria-hidden="true" />}
              </CommandItem>
            </CommandGroup>

            {filteredGroups.length > 0 ? (
              <>
                <CommandSeparator />
                {filteredGroups.map((group) => (
                  <CommandGroup key={group.harness} heading={group.label}>
                    {group.models.map((option) => {
                      const selected = value === option.id;
                      return (
                        <CommandItem
                          key={`${group.harness}:${option.id}`}
                          value={`${group.label} ${option.id} ${option.label}`}
                          onSelect={() => applyModel(option.id)}
                          className="flex items-center justify-between gap-2 text-xs"
                        >
                          <span className="flex min-w-0 flex-col">
                            <span className="truncate font-mono text-[11px]">{option.label}</span>
                            {option.label !== option.id && (
                              <span className="truncate font-mono text-[10px] text-muted-foreground">{option.id}</span>
                            )}
                          </span>
                          {selected && <Check className="h-3.5 w-3.5 shrink-0 text-primary" aria-hidden="true" />}
                        </CommandItem>
                      );
                    })}
                  </CommandGroup>
                ))}
              </>
            ) : reasonText ? (
              <div className="border-t border-border/50 px-3 py-3 text-center text-[11px] text-muted-foreground">
                {reasonText}
              </div>
            ) : (
              <CommandEmpty className="px-3 py-3 text-center text-xs text-muted-foreground">
                {messages.modelEmpty}
              </CommandEmpty>
            )}
          </CommandList>
        </Command>
      </PopoverContent>
    </Popover>
  );
}
