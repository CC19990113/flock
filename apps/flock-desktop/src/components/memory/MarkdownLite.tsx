import React, { useLayoutEffect, useMemo, useRef, useState } from "react";
import { Check, Copy } from "lucide-react";
import { cn } from "@/lib/utils";

interface MarkdownLiteProps {
  text: string;
  highlightTerms?: string[];
  plainTextLabel?: string;
  copyLabel?: string;
  copiedLabel?: string;
  copyDisabled?: boolean;
  className?: string;
}

function copyWithTextarea(content: string): boolean {
  const area = document.createElement("textarea");
  try {
    area.value = content;
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    return document.execCommand("copy");
  } finally {
    area.remove();
  }
}

function CodeBlock({ lang, content, copyLabel, copiedLabel, copyDisabled }: {
  lang: string;
  content: string;
  copyLabel: string;
  copiedLabel: string;
  copyDisabled?: boolean;
}) {
  const [copied, setCopied] = useState(false);
  const attempt = useRef(0);
  const reset = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  useLayoutEffect(() => {
    setCopied(false);
    return () => {
      attempt.current++;
      clearTimeout(reset.current);
    };
  }, [content, copyDisabled]);

  const handleCopy = async () => {
    if (copyDisabled) return;
    const id = ++attempt.current;
    clearTimeout(reset.current);
    setCopied(false);
    let ok = false;
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(content);
        ok = true;
      }
    } catch {
      // Some webviews expose the clipboard but reject writes.
    }
    if (attempt.current !== id) return;
    if (!ok) {
      try {
        ok = copyWithTextarea(content);
      } catch {
        return;
      }
    }
    if (ok && attempt.current === id) {
      setCopied(true);
      reset.current = setTimeout(() => setCopied(false), 1600);
    }
  };

  return (
    <div className="my-2 overflow-hidden rounded-lg border border-border bg-secondary/50">
      <div className="flex items-center justify-between gap-2 border-b border-border/80 bg-secondary/70 px-3 py-1.5">
        <span className="font-mono text-[11px] font-medium text-muted-foreground">{lang}</span>
        <button
          type="button"
          className={cn(
            "gm-md-code-copy inline-flex cursor-pointer items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] font-medium transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50",
            copied
              ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
              : "text-muted-foreground hover:bg-card hover:text-foreground"
          )}
          disabled={copyDisabled}
          onClick={() => void handleCopy()}
        >
          {copied ? <Check size={11} /> : <Copy size={11} />}
          <span role="status" aria-live="polite">{copied ? copiedLabel : copyLabel}</span>
        </button>
      </div>
      <pre className="m-0 overflow-x-auto px-3 py-2.5 font-mono text-[12px] leading-relaxed text-foreground">
        <code>{content}</code>
      </pre>
    </div>
  );
}

const MAX_CHARS = 200_000;
const MAX_BLOCKS = 256;
const MAX_INLINE = 256;
const MAX_NODES = 2048;
const overBudget = Symbol("overBudget");

function highlightPattern(terms: string[] = []) {
  const literals = terms.slice(0, 8)
    .filter(term => term.length <= 128)
    .map(term => term.trim())
    .filter(term => term.length >= 2)
    .sort((a, b) => b.length - a.length)
    .map(term => term.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  return literals.length ? new RegExp(literals.join("|"), "gi") : null;
}

function inlineRenderer(pattern: RegExp | null, spend: (count: number) => void) {
  return (text: string) => {
    let remaining = MAX_INLINE;
    function take(count: number) {
      if ((remaining -= count) < 0) throw overBudget;
      spend(count);
    }

    function highlight(value: string): React.ReactNode {
      take(1);
      if (!pattern) return value;
      pattern.lastIndex = 0;
      const parts: React.ReactNode[] = [];
      let from = 0;
      let match;
      while ((match = pattern.exec(value))) {
        take(3);
        if (match.index > from) parts.push(value.slice(from, match.index));
        parts.push(<mark key={match.index} className="sg-highlight">{match[0]}</mark>);
        from = pattern.lastIndex;
      }
      if (!from) return value;
      if (from < value.length) parts.push(value.slice(from));
      return parts;
    }

    // Only emit a run after its closer. Failed openers stay in the pending
    // plain text slice, so the cursor never needs to rewind or scan a suffix.
    const nodes: React.ReactNode[] = [];
    let start = 0;
    let open = -1;
    let width = 0;
    for (let i = 0; i < text.length; i++) {
      const char = text[i];
      if (char === "\n") {
        open = -1;
        continue;
      }
      if (char !== "`" && char !== "*") continue;
      const size = char === "`" ? 1 : text[i + 1] === "*" ? 2 : 0;
      if (open >= 0 && width !== size) {
        if (width === 2 && !size) open = -1;
        continue;
      }
      if (!size) continue;
      if (open < 0 || i === open + size) {
        open = i;
        width = size;
      } else {
        take(1);
        if (start < open) nodes.push(highlight(text.slice(start, open)));
        const children = highlight(text.slice(open + size, i));
        nodes.push(size === 1
          ? <code key={open} className="gm-md-inline-code mono">{children}</code>
          : <strong key={open} className="gm-md-strong">{children}</strong>);
        start = i + size;
        open = -1;
      }
      i += size - 1;
    }
    if (start < text.length) nodes.push(highlight(text.slice(start)));
    return nodes;
  };
}

// Build the React tree directly. The only fallback is a single verbatim text run.
export function parseMarkdownLite({
  text, highlightTerms, plainTextLabel = "text", copyLabel = "Copy", copiedLabel = "Copied", copyDisabled, className,
}: MarkdownLiteProps) {
  const style = cn(
    "text-[13px] leading-relaxed text-foreground break-words",
    "[&_.gm-md-p]:my-1.5 [&_.gm-md-p:first-child]:mt-0 [&_.gm-md-p:last-child]:mb-0 [&_.gm-md-p]:whitespace-pre-wrap",
    "[&_.gm-md-h]:mt-3 [&_.gm-md-h]:mb-1.5 [&_.gm-md-h]:font-semibold [&_.gm-md-h]:tracking-tight [&_.gm-md-h]:text-foreground",
    "[&_.gm-md-h1]:text-base [&_.gm-md-h2]:text-[15px] [&_.gm-md-h3]:text-sm [&_.gm-md-h4]:text-[13px]",
    "[&_.gm-md-list]:my-1.5 [&_.gm-md-list]:pl-5 [&_.gm-md-list]:space-y-0.5 [&_.gm-md-list]:list-disc",
    "[&_.gm-md-list.ordered]:list-decimal",
    "[&_.gm-md-quote]:my-2 [&_.gm-md-quote]:border-l-2 [&_.gm-md-quote]:border-primary/50 [&_.gm-md-quote]:pl-3 [&_.gm-md-quote]:text-muted-foreground",
    "[&_.gm-md-hr]:my-3 [&_.gm-md-hr]:border-0 [&_.gm-md-hr]:border-t [&_.gm-md-hr]:border-border",
    "[&_.gm-md-inline-code]:rounded [&_.gm-md-inline-code]:bg-secondary [&_.gm-md-inline-code]:px-1.5 [&_.gm-md-inline-code]:py-0.5 [&_.gm-md-inline-code]:font-mono [&_.gm-md-inline-code]:text-[12px] [&_.gm-md-inline-code]:text-foreground",
    "[&_.gm-md-strong]:font-semibold [&_.gm-md-strong]:text-foreground",
    "[&_.sg-highlight]:rounded-xs [&_.sg-highlight]:bg-indigo-500/20 [&_.sg-highlight]:px-0.5 [&_.sg-highlight]:font-medium [&_.sg-highlight]:text-indigo-900 dark:[&_.sg-highlight]:bg-indigo-400/28 dark:[&_.sg-highlight]:text-indigo-100",
    className
  );
  const plain = () => <div className={style}><p className="gm-md-p">{text}</p></div>;
  if (text.length > MAX_CHARS) return plain();

  let remaining = MAX_NODES - 1;
  function spend(count: number) {
    if ((remaining -= count) < 0) throw overBudget;
  }
  const inline = inlineRenderer(highlightPattern(highlightTerms), spend);
  const blocks: React.ReactNode[] = [];
  const headings: number[] = [];
  const input = text.replace(/\r\n/g, "\n");
  type Group = "p" | "ul" | "ol" | "blockquote";
  let group: Group = "p";
  let lines: string[] = [];
  let fence: { start: number; body: number; lang: string } | undefined;

  function add(block: React.ReactNode) {
    if (blocks.length >= MAX_BLOCKS) throw overBudget;
    spend(1);
    blocks.push(block);
  }

  function flush() {
    if (!lines.length) return;
    if (group === "p") {
      add(<p key={blocks.length} className="gm-md-p">{inline(lines.join("\n"))}</p>);
    } else {
      const List = group;
      const Item = group === "blockquote" ? "div" : "li";
      const css = group === "blockquote" ? "gm-md-quote" : group === "ol" ? "gm-md-list ordered" : "gm-md-list";
      add(
        <List key={blocks.length} className={css}>
          {lines.map((line, i) => <Item key={i}>{inline(line)}</Item>)}
        </List>
      );
    }
    lines = [];
  }

  try {
    for (let cursor = 0; cursor < input.length;) {
      const start = cursor;
      const newline = input.indexOf("\n", start);
      const end = newline < 0 ? input.length : newline;
      cursor = end + 1;
      const line = input.slice(start, end);
      const trimmed = line.trim();
      if (fence) {
        if (trimmed === "```") {
          spend(16); // CodeBlock includes the toolbar, copy icon and text nodes.
          add(<CodeBlock key={blocks.length} lang={fence.lang || plainTextLabel} content={input.slice(fence.body, start - 1)}
            copyLabel={copyLabel} copiedLabel={copiedLabel} copyDisabled={copyDisabled} />);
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
        add(<hr key={blocks.length} className="gm-md-hr" />);
        continue;
      }
      const heading = /^(#{1,4})\s+/.exec(trimmed);
      if (heading) {
        flush();
        const rank = heading[1].length;
        while (headings.length && headings.at(-1)! >= rank) headings.pop();
        headings.push(rank);
        const Heading = (["h2", "h3", "h4", "h5"] as const)[headings.length - 1];
        let stop = trimmed.length;
        while (trimmed[stop - 1] === "#") stop--;
        const title = trimmed.slice(heading[0].length, stop).trimEnd();
        add(<Heading key={blocks.length} className={`gm-md-h gm-md-h${rank}`}>{inline(title)}</Heading>);
        continue;
      }

      const content = line.trimStart();
      const marker = /^(>\s?|[-*•]\s+|\d+[.)]\s+)/.exec(content)?.[0];
      const next = !marker ? "p" : marker.startsWith(">") ? "blockquote" : /^\d/.test(marker) ? "ol" : "ul";
      if (next !== group) flush();
      group = next;
      if (marker) spend(1);
      lines.push(marker ? content.slice(marker.length) : line);
    }
    flush();
    if (fence) add(<p key={blocks.length} className="gm-md-p">{input.slice(fence.start)}</p>);
    return <div className={style}>{blocks}</div>;
  } catch (error) {
    if (error !== overBudget) throw error;
    return plain();
  }
}

export const MarkdownLite: React.FC<MarkdownLiteProps> = ({
  text, highlightTerms, plainTextLabel, copyLabel, copiedLabel, copyDisabled, className,
}) => useMemo(
  () => parseMarkdownLite({ text, highlightTerms, plainTextLabel, copyLabel, copiedLabel, copyDisabled, className }),
  [text, highlightTerms, plainTextLabel, copyLabel, copiedLabel, copyDisabled, className],
);

export const HighlightedSnippet: React.FC<{ text: string }> = ({ text }) => {
  if (text.length > MAX_CHARS) return <>{text}</>;
  const parts: React.ReactNode[] = [];
  const brackets = /\[([^[\]]+)\]/g;
  let start = 0;
  let match;
  while ((match = brackets.exec(text))) {
    if (parts.length >= MAX_INLINE) return <>{text}</>;
    if (match.index > start) parts.push(text.slice(start, match.index));
    parts.push(<mark key={match.index} className="sg-highlight">{match[1]}</mark>);
    start = brackets.lastIndex;
  }
  if (start < text.length) parts.push(text.slice(start));
  return <>{parts}</>;
};
