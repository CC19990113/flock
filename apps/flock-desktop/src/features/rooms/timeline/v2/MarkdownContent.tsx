import { useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Check, Copy } from "lucide-react";
import { cn } from "@/lib/utils";
import { copyToClipboard } from "../view/session";

export interface MarkdownContentProps {
  text: string;
  copyLabel?: string;
  copiedLabel?: string;
  className?: string;
}

const MAX_CHARS = 200_000;
const MAX_BLOCKS = 256;
const MAX_INLINE = 256;
const MAX_NODES = 2048;
const overBudget = Symbol("overBudget");

export function CodeBlockV2({
  lang,
  content,
  copyLabel = "Copy",
  copiedLabel = "Copied",
  className,
}: {
  lang: string;
  content: string;
  copyLabel?: string;
  copiedLabel?: string;
  className?: string;
}) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  useLayoutEffect(() => {
    setCopied(false);
    return () => clearTimeout(timer.current);
  }, [content]);

  async function handleCopy() {
    clearTimeout(timer.current);
    const ok = await copyToClipboard(content);
    if (!ok) return;
    setCopied(true);
    timer.current = setTimeout(() => setCopied(false), 1600);
  }

  const isDiff = lang.trim().toLowerCase() === "diff";
  const lines = isDiff ? content.split("\n") : null;

  return (
    <div
      className={cn(
        "my-2.5 min-w-0 max-w-full overflow-hidden rounded-xl border border-border/70 bg-muted/50 dark:bg-muted/35",
        className,
      )}
    >
      <div className="flex h-8 items-center justify-between gap-2 border-b border-border/60 bg-muted/60 px-3 dark:bg-muted/40">
        <span className="truncate font-mono text-[11px] font-medium lowercase text-muted-foreground">
          {lang || "text"}
        </span>
        <button
          type="button"
          onClick={() => void handleCopy()}
          aria-label={copied ? copiedLabel : copyLabel}
          className={cn(
            "inline-flex h-6 shrink-0 items-center gap-1 rounded-md px-2 text-[11px] font-medium transition-colors",
            copied
              ? "text-emerald-600 dark:text-emerald-400"
              : "text-muted-foreground hover:bg-background/70 hover:text-foreground",
          )}
        >
          {copied ? (
            <Check className="h-3 w-3" aria-hidden="true" />
          ) : (
            <Copy className="h-3 w-3" aria-hidden="true" />
          )}
          <span role="status" aria-live="polite">
            {copied ? copiedLabel : copyLabel}
          </span>
        </button>
      </div>
      <pre className="w-full max-w-full overflow-x-auto p-3 font-mono text-[12.5px] leading-relaxed text-foreground">
        {lines ? (
          <code className="block min-w-max">
            {lines.map((line, index) => {
              const isAdd = line.startsWith("+") && !line.startsWith("+++");
              const isDel = line.startsWith("-") && !line.startsWith("---");
              const isHunk = line.startsWith("@@");
              return (
                <span
                  key={index}
                  className={cn(
                    "block -mx-3 px-3 whitespace-pre",
                    isAdd &&
                      "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                    isDel && "bg-rose-500/12 text-rose-700 dark:text-rose-300",
                    isHunk && "bg-blue-500/10 text-blue-600 dark:text-blue-300",
                  )}
                >
                  {line || " "}
                </span>
              );
            })}
          </code>
        ) : (
          <code className="whitespace-pre">{content}</code>
        )}
      </pre>
    </div>
  );
}

function renderInline(text: string, spend: (n: number) => void): ReactNode[] {
  let remaining = MAX_INLINE;
  const take = (n: number) => {
    if ((remaining -= n) < 0) throw overBudget;
    spend(n);
  };

  const nodes: ReactNode[] = [];
  const pattern = /(`[^`\n]+`|\*\*[^*\n]+\*\*|\[([^\]\n]+)\]\((https?:\/\/[^\s)]+)\))/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text))) {
    take(1);
    if (match.index > lastIndex) {
      nodes.push(text.slice(lastIndex, match.index));
    }
    const token = match[0];
    if (token.startsWith("`")) {
      nodes.push(
        <code
          key={match.index}
          className="rounded-md bg-muted px-1.5 py-0.5 font-mono text-[0.87em] text-foreground break-words [overflow-wrap:anywhere]"
        >
          {token.slice(1, -1)}
        </code>,
      );
    } else if (token.startsWith("**")) {
      nodes.push(
        <strong key={match.index} className="font-semibold text-foreground">
          {token.slice(2, -2)}
        </strong>,
      );
    } else if (match[2] && match[3]) {
      nodes.push(
        <a
          key={match.index}
          href={match[3]}
          target="_blank"
          rel="noopener noreferrer"
          className="font-medium text-primary underline decoration-primary/40 underline-offset-2 hover:decoration-primary break-words [overflow-wrap:anywhere]"
        >
          {match[2]}
        </a>,
      );
    } else {
      nodes.push(token);
    }
    lastIndex = pattern.lastIndex;
  }
  if (lastIndex < text.length) {
    nodes.push(text.slice(lastIndex));
  }
  return nodes;
}

export function MarkdownContent({
  text,
  copyLabel = "Copy",
  copiedLabel = "Copied",
  className,
}: MarkdownContentProps) {
  const rendered = useMemo(() => {
    const baseClass = cn(
      "min-w-0 max-w-full space-y-2 text-[14.5px] leading-[1.68] text-foreground break-words [overflow-wrap:anywhere]",
      className,
    );
    if (!text) return null;
    if (text.length > MAX_CHARS) {
      return (
        <div className={baseClass}>
          <p className="whitespace-pre-wrap">{text}</p>
        </div>
      );
    }

    let remaining = MAX_NODES;
    const spend = (n: number) => {
      if ((remaining -= n) < 0) throw overBudget;
    };

    try {
      const blocks: ReactNode[] = [];
      const input = text.replace(/\r\n/g, "\n");
      type Group = "p" | "ul" | "ol" | "blockquote";
      let group: Group = "p";
      let lines: string[] = [];
      let fence: { start: number; body: number; lang: string } | undefined;

      const add = (node: ReactNode) => {
        if (blocks.length >= MAX_BLOCKS) throw overBudget;
        spend(1);
        blocks.push(node);
      };

      const flush = () => {
        if (!lines.length) return;
        if (group === "p") {
          add(
            <p
              key={blocks.length}
              className="whitespace-pre-wrap min-w-0 max-w-full break-words [overflow-wrap:anywhere]"
            >
              {renderInline(lines.join("\n"), spend)}
            </p>,
          );
        } else if (group === "blockquote") {
          add(
            <blockquote
              key={blocks.length}
              className="border-l-2 border-primary/40 pl-3.5 text-muted-foreground whitespace-pre-wrap min-w-0 max-w-full break-words [overflow-wrap:anywhere]"
            >
              {renderInline(lines.join("\n"), spend)}
            </blockquote>,
          );
        } else if (group === "ul") {
          add(
            <ul key={blocks.length} className="list-disc space-y-1 pl-5">
              {lines.map((line, i) => (
                <li
                  key={i}
                  className="min-w-0 break-words [overflow-wrap:anywhere]"
                >
                  {renderInline(line, spend)}
                </li>
              ))}
            </ul>,
          );
        } else {
          add(
            <ol key={blocks.length} className="list-decimal space-y-1 pl-5">
              {lines.map((line, i) => (
                <li
                  key={i}
                  className="min-w-0 break-words [overflow-wrap:anywhere]"
                >
                  {renderInline(line, spend)}
                </li>
              ))}
            </ol>,
          );
        }
        lines = [];
      };

      for (let cursor = 0; cursor < input.length;) {
        const start = cursor;
        const newline = input.indexOf("\n", start);
        const end = newline < 0 ? input.length : newline;
        cursor = end + 1;
        const line = input.slice(start, end);
        const trimmed = line.trim();

        if (fence) {
          if (trimmed === "```") {
            spend(12);
            const code = input.slice(fence.body, Math.max(fence.body, start - 1));
            add(
              <CodeBlockV2
                key={blocks.length}
                lang={fence.lang}
                content={code}
                copyLabel={copyLabel}
                copiedLabel={copiedLabel}
              />,
            );
            fence = undefined;
          }
          continue;
        }

        if (!trimmed) {
          flush();
          continue;
        }

        const open = /^```([\w.+-]*)$/.exec(trimmed);
        if (open) {
          flush();
          fence = { start, body: cursor, lang: open[1] };
          continue;
        }

        if (/^(?:-{3,}|\*{3,})$/.test(trimmed)) {
          flush();
          add(<hr key={blocks.length} className="my-3 border-border/70" />);
          continue;
        }

        const heading = /^(#{1,4})\s+(.+)$/.exec(trimmed);
        if (heading) {
          flush();
          const rank = heading[1].length;
          const headingClass =
            rank === 1
              ? "text-lg font-semibold tracking-tight pt-1"
              : rank === 2
                ? "text-base font-semibold tracking-tight pt-1"
                : rank === 3
                  ? "text-[15px] font-semibold pt-0.5"
                  : "text-sm font-semibold pt-0.5";
          const contentText = heading[2].replace(/\s*#+$/, "");
          const Tag = rank <= 2 ? "h3" : rank === 3 ? "h4" : "h5";
          add(
            <Tag
              key={blocks.length}
              className={cn(headingClass, "text-foreground break-words [overflow-wrap:anywhere]")}
            >
              {renderInline(contentText, spend)}
            </Tag>,
          );
          continue;
        }

        const contentLine = line.trimStart();
        const marker = /^(>\s?|[-*•]\s+|\d+[.)]\s+)/.exec(contentLine)?.[0];
        const next: Group = !marker
          ? "p"
          : marker.startsWith(">")
            ? "blockquote"
            : /^\d/.test(marker)
              ? "ol"
              : "ul";
        if (next !== group) flush();
        group = next;
        if (marker) spend(1);
        lines.push(marker ? contentLine.slice(marker.length) : line);
      }

      flush();
      if (fence) {
        add(
          <p key={blocks.length} className="whitespace-pre-wrap">
            {input.slice(fence.start)}
          </p>,
        );
      }
      return <div className={baseClass}>{blocks}</div>;
    } catch (error) {
      if (error !== overBudget) throw error;
      return (
        <div className={baseClass}>
          <p className="whitespace-pre-wrap">{text}</p>
        </div>
      );
    }
  }, [text, copyLabel, copiedLabel, className]);

  return rendered;
}
