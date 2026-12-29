import { useMemo, useState } from "react";
import { Check, Cpu, RotateCcw } from "lucide-react";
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
import type { ComposerV2Messages } from "./messages";
import {
  DEFAULT_MODEL_CATALOG,
  groupModelCatalogForPeers,
  validateModelId,
  type ComposerV2Peer,
  type ModelCatalogGroup,
} from "./model";

export interface ModelSelectorProps {
  value: string;
  onChange: (modelId: string) => void;
  targetPeers: readonly ComposerV2Peer[];
  catalog?: readonly ModelCatalogGroup[];
  messages: ComposerV2Messages;
  disabled?: boolean;
}

export function ModelSelector({
  value,
  onChange,
  targetPeers,
  catalog = DEFAULT_MODEL_CATALOG,
  messages,
  disabled = false,
}: ModelSelectorProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [customError, setCustomError] = useState<string | null>(null);

  const orderedCatalog = useMemo(
    () => groupModelCatalogForPeers(catalog, targetPeers),
    [catalog, targetPeers],
  );

  const trimmedQuery = query.trim();
  const lowerQuery = trimmedQuery.toLocaleLowerCase();

  const filteredCatalog = useMemo(() => {
    if (!lowerQuery) return orderedCatalog;
    return orderedCatalog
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
  }, [lowerQuery, orderedCatalog]);

  const hasExactPreset = useMemo(
    () => orderedCatalog.some((group) => group.models.some((model) => model.id === trimmedQuery)),
    [orderedCatalog, trimmedQuery],
  );

  function applyModel(nextModel: string) {
    const trimmed = nextModel.trim();
    const issue = validateModelId(trimmed);
    if (issue === "leading-dash") {
      setCustomError(messages.modelCustomErrorDash);
      return;
    }
    if (issue === "control-char") {
      setCustomError(messages.modelCustomErrorControl);
      return;
    }
    setCustomError(null);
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
          setCustomError(null);
        }
      }}
    >
      <PopoverTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="sm"
          disabled={disabled}
          aria-label={messages.modelSelector}
          className={cn(
            "h-7 max-w-[168px] gap-1.5 rounded-lg px-2 text-xs font-normal",
            value
              ? "bg-primary/10 text-primary hover:bg-primary/15"
              : "text-muted-foreground hover:bg-secondary hover:text-foreground",
          )}
        >
          <Cpu className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <span className="truncate">{value || messages.modelDefault}</span>
        </Button>
      </PopoverTrigger>

      <PopoverContent align="end" side="top" className="w-72 overflow-hidden rounded-xl p-0 shadow-lg">
        <Command>
          <CommandInput
            value={query}
            onChange={(event) => {
              setQuery(event.currentTarget.value);
              setCustomError(null);
            }}
            placeholder={messages.modelSearchPlaceholder}
            onKeyDown={(event) => {
              if (event.key === "Enter" && trimmedQuery && !hasExactPreset) {
                event.preventDefault();
                applyModel(trimmedQuery);
              }
            }}
          />
          {customError && (
            <div role="alert" className="border-b border-border/50 bg-destructive/10 px-3 py-1.5 text-[11px] text-destructive">
              {customError}
            </div>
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

              {trimmedQuery && !hasExactPreset && (
                <CommandItem
                  value={trimmedQuery}
                  onSelect={() => applyModel(trimmedQuery)}
                  className="flex items-center justify-between text-xs font-medium text-primary"
                >
                  <span className="truncate">
                    {messages.modelUseCustom}: {trimmedQuery}
                  </span>
                </CommandItem>
              )}
            </CommandGroup>

            {filteredCatalog.length > 0 ? (
              <>
                <CommandSeparator />
                {filteredCatalog.map((group) => (
                  <CommandGroup key={group.harness} heading={group.label}>
                    {group.models.map((option) => {
                      const selected = value === option.id;
                      return (
                        <CommandItem
                          key={option.id}
                          value={`${group.label} ${option.id} ${option.label}`}
                          onSelect={() => applyModel(option.id)}
                          className="flex items-center justify-between text-xs"
                        >
                          <span className="truncate font-mono text-[11px]">{option.label}</span>
                          {selected && <Check className="h-3.5 w-3.5 shrink-0 text-primary" aria-hidden="true" />}
                        </CommandItem>
                      );
                    })}
                  </CommandGroup>
                ))}
              </>
            ) : (
              !trimmedQuery && (
                <CommandEmpty className="px-3 py-3 text-center text-xs text-muted-foreground">
                  {messages.modelEmpty}
                </CommandEmpty>
              )
            )}

            {trimmedQuery && filteredCatalog.length === 0 && (
              <div className="px-3 py-2 text-center text-[11px] text-muted-foreground">
                {messages.modelEmpty}
              </div>
            )}
          </CommandList>
        </Command>
      </PopoverContent>
    </Popover>
  );
}
