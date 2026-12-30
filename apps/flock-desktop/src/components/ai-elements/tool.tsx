import { type ReactNode } from "react";
import { AlertCircle, CheckCircle2, Layers, Loader2, Wrench } from "lucide-react";
import { Chip, Disclosure } from "@heroui/react";
import { cn } from "@/lib/utils";

export type ToolStatus = "pending" | "running" | "completed" | "error";

export interface ToolProps {
  name: string;
  status?: ToolStatus;
  summary?: string;
  input?: unknown;
  output?: unknown;
  error?: string;
  defaultExpanded?: boolean;
  expanded?: boolean;
  onExpandedChange?: (expanded: boolean) => void;
  className?: string;
}

const STATUS_META: Record<
  ToolStatus,
  {
    label: string;
    color: "default" | "accent" | "success" | "danger";
  }
> = {
  pending: { label: "Pending", color: "default" },
  running: { label: "Running", color: "accent" },
  completed: { label: "Done", color: "success" },
  error: { label: "Error", color: "danger" },
};

function formatPayload(value: unknown): string {
  if (typeof value === "string") return value;
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

export function Tool({
  name,
  status = "completed",
  summary,
  input,
  output,
  error,
  defaultExpanded = false,
  expanded,
  onExpandedChange,
  className,
}: ToolProps) {
  const meta = STATUS_META[status];
  const hasInput = input !== undefined && input !== null && input !== "";
  const hasOutput = output !== undefined && output !== null && output !== "";
  const hasBody = hasInput || hasOutput || Boolean(error);

  return (
    <Disclosure
      data-slot="ai-tool"
      data-status={status}
      defaultExpanded={defaultExpanded}
      isExpanded={expanded}
      onExpandedChange={onExpandedChange}
      className={cn(
        "w-full min-w-0 rounded-xl border border-border/70 bg-surface-secondary/50 text-xs",
        status === "error" && "border-destructive/40",
        className,
      )}
    >
      <Disclosure.Heading className="m-0">
        <Disclosure.Trigger className="flex w-full min-w-0 items-center gap-2 rounded-xl px-3 py-2 text-left text-xs transition-colors hover:text-foreground">
          {status === "running" ? (
            <Loader2
              aria-hidden="true"
              className="h-3.5 w-3.5 shrink-0 animate-spin text-primary"
            />
          ) : status === "error" ? (
            <AlertCircle
              aria-hidden="true"
              className="h-3.5 w-3.5 shrink-0 text-destructive"
            />
          ) : status === "completed" ? (
            <CheckCircle2
              aria-hidden="true"
              className="h-3.5 w-3.5 shrink-0 text-success"
            />
          ) : (
            <Wrench
              aria-hidden="true"
              className="h-3.5 w-3.5 shrink-0 text-muted-foreground"
            />
          )}
          <span className="truncate font-mono text-[11.5px] font-medium text-foreground">
            {name}
          </span>
          {summary && (
            <span className="min-w-0 flex-1 truncate text-[11px] text-muted-foreground">
              {summary}
            </span>
          )}
          <Chip
            size="sm"
            variant="soft"
            color={meta.color}
            className="ml-auto shrink-0"
          >
            <Chip.Label>{meta.label}</Chip.Label>
          </Chip>
          {hasBody && (
            <Disclosure.Indicator className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          )}
        </Disclosure.Trigger>
      </Disclosure.Heading>
      {hasBody && (
        <Disclosure.Content>
          <Disclosure.Body className="flex flex-col gap-2 border-t border-border/50 px-3 py-2.5">
            {hasInput && (
              <div className="min-w-0">
                <div className="mb-1 text-[10px] font-semibold uppercase tracking-wide text-muted-foreground">
                  Input
                </div>
                <pre className="max-h-48 overflow-auto rounded-lg border border-border/60 bg-background/70 p-2 font-mono text-[11px] leading-relaxed text-foreground">
                  <code>{formatPayload(input)}</code>
                </pre>
              </div>
            )}
            {hasOutput && (
              <div className="min-w-0">
                <div className="mb-1 text-[10px] font-semibold uppercase tracking-wide text-muted-foreground">
                  Output
                </div>
                <pre className="max-h-56 overflow-auto rounded-lg border border-border/60 bg-background/70 p-2 font-mono text-[11px] leading-relaxed text-foreground">
                  <code>{formatPayload(output)}</code>
                </pre>
              </div>
            )}
            {error && (
              <div
                role="alert"
                className="rounded-lg border border-destructive/30 bg-destructive/10 px-2.5 py-1.5 font-mono text-[11px] text-destructive break-words [overflow-wrap:anywhere]"
              >
                {error}
              </div>
            )}
          </Disclosure.Body>
        </Disclosure.Content>
      )}
    </Disclosure>
  );
}

export interface ChainOfThoughtProps {
  children: ReactNode;
  title?: string;
  stepCount?: number;
  isStreaming?: boolean;
  defaultExpanded?: boolean;
  expanded?: boolean;
  onExpandedChange?: (expanded: boolean) => void;
  className?: string;
}

export function ChainOfThought({
  children,
  title = "Steps",
  stepCount,
  isStreaming = false,
  defaultExpanded = false,
  expanded,
  onExpandedChange,
  className,
}: ChainOfThoughtProps) {
  return (
    <Disclosure
      data-slot="ai-chain-of-thought"
      data-streaming={isStreaming ? "true" : undefined}
      defaultExpanded={defaultExpanded}
      isExpanded={expanded}
      onExpandedChange={onExpandedChange}
      className={cn("w-full min-w-0", className)}
    >
      <Disclosure.Heading className="m-0">
        <Disclosure.Trigger className="inline-flex max-w-full items-center gap-1.5 rounded-lg px-2 py-1 text-xs font-medium text-muted-foreground transition-colors hover:bg-surface-secondary hover:text-foreground">
          {isStreaming ? (
            <Loader2
              aria-hidden="true"
              className="h-3.5 w-3.5 shrink-0 animate-spin text-primary"
            />
          ) : (
            <Layers
              aria-hidden="true"
              className="h-3.5 w-3.5 shrink-0 text-muted-foreground"
            />
          )}
          <span className="truncate">{title}</span>
          {typeof stepCount === "number" && (
            <Chip size="sm" variant="soft" color="default" className="shrink-0">
              <Chip.Label className="tabular-nums">{stepCount}</Chip.Label>
            </Chip>
          )}
          <Disclosure.Indicator className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        </Disclosure.Trigger>
      </Disclosure.Heading>
      <Disclosure.Content>
        <Disclosure.Body className="mt-1.5 flex flex-col gap-2 border-l border-border/70 pl-3">
          {children}
        </Disclosure.Body>
      </Disclosure.Content>
    </Disclosure>
  );
}
