import { type ComponentProps, type HTMLAttributes, type ReactNode } from "react";
import { Streamdown, type StreamdownProps } from "streamdown";
import { cn } from "@/lib/utils";

export type MessageRole = "user" | "assistant" | "system" | "tool";

export interface MessageProps extends HTMLAttributes<HTMLElement> {
  role?: MessageRole;
  isStreaming?: boolean;
}

export function Message({
  role = "assistant",
  isStreaming = false,
  className,
  ...props
}: MessageProps) {
  return (
    <article
      data-slot="ai-message"
      data-role={role}
      data-streaming={isStreaming ? "true" : undefined}
      className={cn(
        "group/message flex w-full min-w-0 flex-col gap-1.5",
        role === "user" && "items-end",
        className,
      )}
      {...props}
    />
  );
}

export interface MessageHeaderProps
  extends Omit<HTMLAttributes<HTMLDivElement>, "title"> {
  avatar?: ReactNode;
  title?: ReactNode;
  meta?: ReactNode;
}

export function MessageHeader({
  avatar,
  title,
  meta,
  children,
  className,
  ...props
}: MessageHeaderProps) {
  return (
    <header
      data-slot="ai-message-header"
      className={cn(
        "flex min-w-0 items-center gap-2 text-xs text-muted-foreground",
        className,
      )}
      {...props}
    >
      {avatar}
      {title && (
        <span className="truncate font-semibold text-foreground">{title}</span>
      )}
      {meta}
      {children}
    </header>
  );
}

export type MessageContentProps = HTMLAttributes<HTMLDivElement>;

export function MessageContent({ className, ...props }: MessageContentProps) {
  return (
    <div
      data-slot="ai-message-content"
      className={cn(
        "min-w-0 max-w-full break-words text-[14.5px] leading-[1.68] text-foreground [overflow-wrap:anywhere]",
        className,
      )}
      {...props}
    />
  );
}

/**
 * Safe link sanitizer blocking dangerous schemes (`javascript:`, `vbscript:`,
 * `data:`, `file:`) while allowing standard web, mailto, and relative URLs.
 */
export function sanitizeMessageUrl(rawUrl: string): string {
  const url = rawUrl.trim();
  if (!url) return "";
  if (
    url.startsWith("#") ||
    url.startsWith("/") ||
    url.startsWith("./") ||
    url.startsWith("../")
  ) {
    return url;
  }
  const schemeMatch = /^([a-zA-Z][a-zA-Z\d+\-.]*):/.exec(url);
  if (!schemeMatch) return url;
  const scheme = schemeMatch[1].toLowerCase();
  if (scheme === "http" || scheme === "https" || scheme === "mailto") {
    return url;
  }
  return "";
}

const DEFAULT_STREAMDOWN_COMPONENTS: NonNullable<StreamdownProps["components"]> = {
  a: ({ href, children, className, ...props }) => {
    const safeHref = typeof href === "string" ? sanitizeMessageUrl(href) : "";
    if (!safeHref) {
      return (
        <span className={cn("text-muted-foreground", className)} {...props}>
          {children}
        </span>
      );
    }
    return (
      <a
        href={safeHref}
        target="_blank"
        rel="noopener noreferrer"
        className={cn(
          "font-medium text-primary underline decoration-primary/40 underline-offset-2 hover:decoration-primary",
          className,
        )}
        {...props}
      >
        {children}
      </a>
    );
  },
  pre: ({ className, ...props }) => (
    <pre
      className={cn(
        "my-2.5 w-full max-w-full overflow-x-auto rounded-xl border border-border/70 bg-muted/50 p-3 font-mono text-[12.5px] leading-relaxed text-foreground dark:bg-muted/35",
        className,
      )}
      {...props}
    />
  ),
  code: ({ className, ...props }) => {
    const isBlock = Boolean(className && /\blanguage-/.test(className));
    return (
      <code
        className={cn(
          isBlock
            ? "font-mono text-[12.5px]"
            : "rounded-md bg-muted px-1.5 py-0.5 font-mono text-[0.87em] text-foreground break-words [overflow-wrap:anywhere]",
          className,
        )}
        {...props}
      />
    );
  },
  blockquote: ({ className, ...props }) => (
    <blockquote
      className={cn(
        "border-l-2 border-primary/40 pl-3.5 text-muted-foreground",
        className,
      )}
      {...props}
    />
  ),
};

export interface MessageResponseProps
  extends Omit<StreamdownProps, "children" | "urlTransform"> {
  children: string;
  isStreaming?: boolean;
  urlTransform?: StreamdownProps["urlTransform"];
}

export function MessageResponse({
  children,
  isStreaming = false,
  className,
  mode,
  isAnimating,
  parseIncompleteMarkdown,
  controls = { code: true, table: true },
  components,
  urlTransform = sanitizeMessageUrl,
  ...props
}: MessageResponseProps) {
  const mergedComponents = components
    ? { ...DEFAULT_STREAMDOWN_COMPONENTS, ...components }
    : DEFAULT_STREAMDOWN_COMPONENTS;

  return (
    <div
      data-slot="ai-message-response"
      className={cn(
        "min-w-0 max-w-full space-y-2 text-[14.5px] leading-[1.68] text-foreground break-words [overflow-wrap:anywhere]",
        className,
      )}
    >
      <Streamdown
        mode={mode ?? (isStreaming ? "streaming" : "static")}
        isAnimating={isAnimating ?? isStreaming}
        parseIncompleteMarkdown={parseIncompleteMarkdown ?? isStreaming}
        controls={controls}
        components={mergedComponents}
        urlTransform={urlTransform}
        {...props}
      >
        {children}
      </Streamdown>
    </div>
  );
}

export type MessageFooterProps = ComponentProps<"footer">;

export function MessageFooter({ className, ...props }: MessageFooterProps) {
  return (
    <footer
      data-slot="ai-message-footer"
      className={cn(
        "flex min-w-0 flex-wrap items-center gap-2 pt-0.5 text-[11px] text-muted-foreground",
        className,
      )}
      {...props}
    />
  );
}
