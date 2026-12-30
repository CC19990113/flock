import { type ReactNode } from "react";
import { Brain } from "lucide-react";
import { Disclosure } from "@heroui/react";
import { cn } from "@/lib/utils";

export interface ReasoningProps {
  children: ReactNode;
  title?: string;
  isStreaming?: boolean;
  durationMs?: number;
  defaultExpanded?: boolean;
  expanded?: boolean;
  onExpandedChange?: (expanded: boolean) => void;
  className?: string;
}

function formatDuration(durationMs: number): string {
  if (!Number.isFinite(durationMs) || durationMs < 0) return "";
  if (durationMs < 1000) return `${Math.round(durationMs)}ms`;
  return `${(durationMs / 1000).toFixed(durationMs < 10_000 ? 1 : 0)}s`;
}

export function Reasoning({
  children,
  title = "Thinking",
  isStreaming = false,
  durationMs,
  defaultExpanded = false,
  expanded,
  onExpandedChange,
  className,
}: ReasoningProps) {
  const durationLabel =
    typeof durationMs === "number" ? formatDuration(durationMs) : "";

  return (
    <Disclosure
      data-slot="ai-reasoning"
      data-streaming={isStreaming ? "true" : undefined}
      defaultExpanded={defaultExpanded}
      isExpanded={expanded}
      onExpandedChange={onExpandedChange}
      className={cn(
        "w-full min-w-0 rounded-xl border border-border/65 bg-surface-secondary/60 text-xs",
        className,
      )}
    >
      <Disclosure.Heading className="m-0">
        <Disclosure.Trigger className="flex w-full items-center gap-2 rounded-xl px-3 py-2 text-left text-xs font-medium text-muted-foreground transition-colors hover:text-foreground">
          <span className="relative inline-flex h-3.5 w-3.5 shrink-0 items-center justify-center">
            {isStreaming && (
              <span
                aria-hidden="true"
                className="absolute inline-flex h-full w-full animate-ping rounded-full bg-primary/40"
              />
            )}
            <Brain
              aria-hidden="true"
              className={cn(
                "relative h-3.5 w-3.5",
                isStreaming ? "text-primary" : "text-muted-foreground",
              )}
            />
          </span>
          <span className="truncate">{title}</span>
          {durationLabel && (
            <span className="shrink-0 font-mono text-[10px] tabular-nums text-muted-foreground/80">
              {durationLabel}
            </span>
          )}
          <Disclosure.Indicator className="ml-auto h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        </Disclosure.Trigger>
      </Disclosure.Heading>
      <Disclosure.Content>
        <Disclosure.Body className="border-t border-border/50 px-3 py-2.5 text-[12.5px] leading-relaxed text-muted-foreground">
          {children}
        </Disclosure.Body>
      </Disclosure.Content>
    </Disclosure>
  );
}
