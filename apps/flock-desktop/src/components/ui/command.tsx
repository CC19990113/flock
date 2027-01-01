import * as React from "react";
import { Search } from "lucide-react";
import { Dialog as DialogPrimitive } from "radix-ui";
import { cn } from "@/lib/utils";

interface CommandContextValue {
  query: string;
  setQuery: (next: string) => void;
}

const CommandContext = React.createContext<CommandContextValue>({
  query: "",
  setQuery: () => {},
});

function matchesQuery(value: string | undefined, query: string): boolean {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  if (!value) return true;
  return value.toLowerCase().includes(q);
}

function Command({
  className,
  children,
  query: controlledQuery,
  onQueryChange,
  ...props
}: React.ComponentProps<"div"> & {
  query?: string;
  onQueryChange?: (next: string) => void;
}) {
  const [internalQuery, setInternalQuery] = React.useState("");
  const query = controlledQuery ?? internalQuery;
  const setQuery = React.useCallback(
    (next: string) => {
      if (controlledQuery === undefined) setInternalQuery(next);
      onQueryChange?.(next);
    },
    [controlledQuery, onQueryChange]
  );
  const value = React.useMemo(() => ({ query, setQuery }), [query, setQuery]);

  return (
    <CommandContext.Provider value={value}>
      <div
        data-slot="command"
        className={cn(
          "flex h-full w-full flex-col overflow-hidden rounded-xl bg-popover text-popover-foreground",
          className
        )}
        {...props}
      >
        {children}
      </div>
    </CommandContext.Provider>
  );
}

function CommandDialog({
  open,
  onOpenChange,
  title = "Command Palette",
  description = "Search commands and navigate quickly.",
  enableGlobalShortcut = false,
  query,
  onQueryChange,
  className,
  children,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title?: string;
  description?: string;
  enableGlobalShortcut?: boolean;
  query?: string;
  onQueryChange?: (next: string) => void;
  className?: string;
  children: React.ReactNode;
}) {
  React.useEffect(() => {
    if (!enableGlobalShortcut) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        !event.defaultPrevented && !event.repeat && !event.isComposing && event.keyCode !== 229 &&
        (event.metaKey || event.ctrlKey) &&
        !event.altKey &&
        !event.shiftKey &&
        event.key.toLowerCase() === "k"
      ) {
        event.preventDefault();
        onOpenChange(!open);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [enableGlobalShortcut, open, onOpenChange]);

  return (
    <DialogPrimitive.Root open={open} onOpenChange={onOpenChange}>
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="fixed inset-0 z-[var(--z-modal,1000)] bg-black/55 backdrop-blur-xs" />
        <DialogPrimitive.Content
          aria-describedby={undefined}
          className={cn(
            "fixed top-[18%] left-1/2 z-[var(--z-modal,1000)] w-full max-w-lg -translate-x-1/2 overflow-hidden rounded-xl border border-border bg-popover p-0 text-popover-foreground shadow-2xl outline-none",
            className
          )}
        >
          <DialogPrimitive.Title className="sr-only">{title}</DialogPrimitive.Title>
          <span className="sr-only">{description}</span>
          <Command
            query={query}
            onQueryChange={onQueryChange}
            className="[&_[data-slot=command-group-heading]]:px-2.5 [&_[data-slot=command-group-heading]]:py-1.5 [&_[data-slot=command-group-heading]]:text-[11px] [&_[data-slot=command-group-heading]]:font-medium [&_[data-slot=command-group-heading]]:text-muted-foreground"
          >
            {children}
          </Command>
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  );
}

function CommandInput({
  className,
  value,
  onChange,
  ...props
}: React.ComponentProps<"input">) {
  const ctx = React.useContext(CommandContext);
  const controlled = value !== undefined;

  return (
    <div
      data-slot="command-input-wrapper"
      className="flex h-11 items-center gap-2 border-b border-border px-3"
    >
      <Search className="size-4 shrink-0 text-muted-foreground" />
      <input
        data-slot="command-input"
        value={controlled ? value : ctx.query}
        onChange={(event) => {
          if (!controlled) ctx.setQuery(event.target.value);
          onChange?.(event);
        }}
        className={cn(
          "flex h-9 w-full bg-transparent text-sm text-foreground outline-none placeholder:text-muted-foreground disabled:cursor-not-allowed disabled:opacity-50",
          className
        )}
        {...props}
      />
    </div>
  );
}

function CommandList({
  className,
  ...props
}: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="command-list"
      role="listbox"
      className={cn("max-h-72 overflow-x-hidden overflow-y-auto p-1.5", className)}
      {...props}
    />
  );
}

function CommandEmpty({
  className,
  ...props
}: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="command-empty"
      className={cn("py-6 text-center text-xs text-muted-foreground", className)}
      {...props}
    />
  );
}

function CommandGroup({
  className,
  heading,
  children,
  ...props
}: React.ComponentProps<"div"> & { heading?: React.ReactNode }) {
  return (
    <div
      data-slot="command-group"
      role="group"
      className={cn("overflow-hidden p-1 text-foreground", className)}
      {...props}
    >
      {heading && (
        <div
          data-slot="command-group-heading"
          className="px-2 py-1 text-[11px] font-medium text-muted-foreground"
        >
          {heading}
        </div>
      )}
      {children}
    </div>
  );
}

function CommandSeparator({
  className,
  ...props
}: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="command-separator"
      className={cn("-mx-1 my-1 h-px bg-border", className)}
      {...props}
    />
  );
}

function CommandItem({
  className,
  value,
  keywords,
  onSelect,
  onClick,
  children,
  ...props
}: React.ComponentProps<"button"> & {
  value?: string;
  keywords?: string[];
  onSelect?: (value: string) => void;
}) {
  const { query } = React.useContext(CommandContext);
  const haystack = [value, ...(keywords ?? [])].filter(Boolean).join(" ");
  if (!matchesQuery(haystack || undefined, query)) return null;

  return (
    <button
      type="button"
      role="option"
      data-slot="command-item"
      className={cn(
        "relative flex w-full cursor-pointer items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs text-foreground outline-none select-none transition-colors",
        "hover:bg-accent hover:text-accent-foreground focus-visible:bg-accent focus-visible:text-accent-foreground",
        "disabled:pointer-events-none disabled:opacity-50",
        "[&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4 [&_svg]:text-muted-foreground",
        className
      )}
      onClick={(event) => {
        onClick?.(event);
        onSelect?.(value ?? "");
      }}
      {...props}
    >
      {children}
    </button>
  );
}

function CommandShortcut({
  className,
  ...props
}: React.ComponentProps<"span">) {
  return (
    <span
      data-slot="command-shortcut"
      className={cn(
        "ml-auto text-[11px] tracking-widest text-muted-foreground",
        className
      )}
      {...props}
    />
  );
}

export {
  Command,
  CommandDialog,
  CommandInput,
  CommandList,
  CommandEmpty,
  CommandGroup,
  CommandItem,
  CommandShortcut,
  CommandSeparator,
};
