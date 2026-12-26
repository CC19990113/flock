import React, { useMemo, useState } from "react";
import { Check, Copy } from "lucide-react";

interface MarkdownLiteProps {
  text: string;
  highlightTerms?: string[];
  copyLabel?: string;
  copiedLabel?: string;
  className?: string;
}

type BlockNode =
  | { type: "heading"; level: number; content: string }
  | { type: "code"; lang: string; content: string }
  | { type: "ul"; items: string[] }
  | { type: "ol"; items: string[] }
  | { type: "blockquote"; lines: string[] }
  | { type: "hr" }
  | { type: "p"; content: string };

function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function buildHighlightRegex(terms: string[] | undefined): RegExp | null {
  if (!terms || terms.length === 0) return null;
  const usable = terms
    .map((t) => t.trim())
    .filter((t) => t.length >= 2)
    .sort((a, b) => b.length - a.length)
    .slice(0, 8);
  if (usable.length === 0) return null;
  try {
    return new RegExp(`(${usable.map(escapeRegExp).join("|")})`, "gi");
  } catch {
    return null;
  }
}

function renderWithHighlights(
  text: string,
  highlightRe: RegExp | null,
  keyPrefix: string
): React.ReactNode {
  if (!highlightRe || !text) return text;
  const parts = text.split(highlightRe);
  if (parts.length <= 1) return text;
  return parts.map((part, idx) => {
    if (idx % 2 === 1) {
      return (
        <mark key={`${keyPrefix}-m-${idx}`} className="sg-highlight">
          {part}
        </mark>
      );
    }
    return part ? <React.Fragment key={`${keyPrefix}-t-${idx}`}>{part}</React.Fragment> : null;
  });
}

function renderInline(
  text: string,
  highlightRe: RegExp | null,
  keyPrefix: string
): React.ReactNode[] {
  const nodes: React.ReactNode[] = [];
  const tokenRe = /(`[^`\n]+`|\*\*[^*\n]+\*\*)/g;
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  let seq = 0;

  while ((match = tokenRe.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(
        <React.Fragment key={`${keyPrefix}-p-${seq++}`}>
          {renderWithHighlights(text.slice(lastIndex, match.index), highlightRe, `${keyPrefix}-ph-${seq}`)}
        </React.Fragment>
      );
    }
    const token = match[0];
    if (token.startsWith("`") && token.endsWith("`")) {
      const inner = token.slice(1, -1);
      nodes.push(
        <code key={`${keyPrefix}-c-${seq++}`} className="gm-md-inline-code mono">
          {renderWithHighlights(inner, highlightRe, `${keyPrefix}-ch-${seq}`)}
        </code>
      );
    } else if (token.startsWith("**") && token.endsWith("**")) {
      const inner = token.slice(2, -2);
      nodes.push(
        <strong key={`${keyPrefix}-b-${seq++}`} className="gm-md-strong">
          {renderWithHighlights(inner, highlightRe, `${keyPrefix}-bh-${seq}`)}
        </strong>
      );
    }
    lastIndex = match.index + token.length;
  }

  if (lastIndex < text.length) {
    nodes.push(
      <React.Fragment key={`${keyPrefix}-tail`}>
        {renderWithHighlights(text.slice(lastIndex), highlightRe, `${keyPrefix}-th`)}
      </React.Fragment>
    );
  }
  return nodes;
}

function parseBlocks(raw: string): BlockNode[] {
  const lines = raw.replace(/\r\n/g, "\n").split("\n");
  const blocks: BlockNode[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Fenced code block
    const fenceMatch = line.match(/^\s*```([\w.+-]*)\s*$/);
    if (fenceMatch) {
      const lang = fenceMatch[1] || "";
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !/^\s*```\s*$/.test(lines[i])) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1;
      blocks.push({ type: "code", lang, content: codeLines.join("\n") });
      continue;
    }

    // Blank line
    if (!line.trim()) {
      i += 1;
      continue;
    }

    // Horizontal rule
    if (/^\s*(?:---+|\*\*\*+)\s*$/.test(line)) {
      blocks.push({ type: "hr" });
      i += 1;
      continue;
    }

    // Heading
    const headingMatch = line.match(/^\s*(#{1,4})\s+(.+?)\s*#*\s*$/);
    if (headingMatch) {
      blocks.push({
        type: "heading",
        level: headingMatch[1].length,
        content: headingMatch[2],
      });
      i += 1;
      continue;
    }

    // Blockquote
    if (/^\s*>\s?/.test(line)) {
      const quoteLines: string[] = [];
      while (i < lines.length && /^\s*>\s?/.test(lines[i])) {
        quoteLines.push(lines[i].replace(/^\s*>\s?/, ""));
        i += 1;
      }
      blocks.push({ type: "blockquote", lines: quoteLines });
      continue;
    }

    // Unordered list
    if (/^\s*[-*•]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*•]\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*[-*•]\s+/, ""));
        i += 1;
      }
      blocks.push({ type: "ul", items });
      continue;
    }

    // Ordered list
    if (/^\s*\d+[.)]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+[.)]\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*\d+[.)]\s+/, ""));
        i += 1;
      }
      blocks.push({ type: "ol", items });
      continue;
    }

    // Paragraph (coalesce contiguous non-special lines)
    const pLines: string[] = [line];
    i += 1;
    while (
      i < lines.length &&
      lines[i].trim() !== "" &&
      !/^\s*```/.test(lines[i]) &&
      !/^\s*#{1,4}\s+/.test(lines[i]) &&
      !/^\s*>\s?/.test(lines[i]) &&
      !/^\s*[-*•]\s+/.test(lines[i]) &&
      !/^\s*\d+[.)]\s+/.test(lines[i]) &&
      !/^\s*(?:---+|\*\*\*+)\s*$/.test(lines[i])
    ) {
      pLines.push(lines[i]);
      i += 1;
    }
    blocks.push({ type: "p", content: pLines.join("\n") });
  }

  return blocks;
}

const CodeBlock: React.FC<{
  lang: string;
  content: string;
  copyLabel: string;
  copiedLabel: string;
}> = ({ lang, content, copyLabel, copiedLabel }) => {
  const [copied, setCopied] = useState(false);

  const handleCopy = async () => {
    let ok = false;
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(content);
        ok = true;
      }
    } catch {
      // fallback below
    }
    if (!ok) {
      try {
        const ta = document.createElement("textarea");
        ta.value = content;
        ta.style.position = "fixed";
        ta.style.opacity = "0";
        document.body.appendChild(ta);
        ta.select();
        ok = document.execCommand("copy");
        document.body.removeChild(ta);
      } catch {
        ok = false;
      }
    }
    if (ok) {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1600);
    }
  };

  return (
    <div className="gm-md-codeblock">
      <div className="gm-md-code-head">
        <span className="gm-md-code-lang mono">{lang || "text"}</span>
        <button
          type="button"
          className={`gm-md-code-copy ${copied ? "copied" : ""}`}
          onClick={() => void handleCopy()}
        >
          {copied ? <Check size={11} /> : <Copy size={11} />}
          <span>{copied ? copiedLabel : copyLabel}</span>
        </button>
      </div>
      <pre className="gm-md-code-pre mono">
        <code>{content}</code>
      </pre>
    </div>
  );
};

/**
 * Safe lightweight Markdown renderer using pure React elements (no dangerouslySetInnerHTML).
 */
export const MarkdownLite: React.FC<MarkdownLiteProps> = ({
  text,
  highlightTerms,
  copyLabel = "Copy",
  copiedLabel = "Copied",
  className,
}) => {
  const blocks = useMemo(() => parseBlocks(text || ""), [text]);
  const highlightRe = useMemo(
    () => buildHighlightRegex(highlightTerms),
    [highlightTerms]
  );

  return (
    <div className={`gm-md ${className ?? ""}`}>
      {blocks.map((block, idx) => {
        switch (block.type) {
          case "heading": {
            const levelClass = `gm-md-h gm-md-h${Math.min(4, Math.max(1, block.level))}`;
            return (
              <div key={idx} className={levelClass}>
                {renderInline(block.content, highlightRe, `h-${idx}`)}
              </div>
            );
          }
          case "code":
            return (
              <CodeBlock
                key={idx}
                lang={block.lang}
                content={block.content}
                copyLabel={copyLabel}
                copiedLabel={copiedLabel}
              />
            );
          case "ul":
            return (
              <ul key={idx} className="gm-md-list">
                {block.items.map((item, j) => (
                  <li key={j}>{renderInline(item, highlightRe, `ul-${idx}-${j}`)}</li>
                ))}
              </ul>
            );
          case "ol":
            return (
              <ol key={idx} className="gm-md-list ordered">
                {block.items.map((item, j) => (
                  <li key={j}>{renderInline(item, highlightRe, `ol-${idx}-${j}`)}</li>
                ))}
              </ol>
            );
          case "blockquote":
            return (
              <blockquote key={idx} className="gm-md-quote">
                {block.lines.map((ql, j) => (
                  <div key={j}>{renderInline(ql, highlightRe, `q-${idx}-${j}`)}</div>
                ))}
              </blockquote>
            );
          case "hr":
            return <hr key={idx} className="gm-md-hr" />;
          case "p":
          default:
            return (
              <p key={idx} className="gm-md-p">
                {renderInline(block.content, highlightRe, `p-${idx}`)}
              </p>
            );
        }
      })}
    </div>
  );
};

/**
 * Safely highlights `[bracketed]` FTS snippet markers (no dangerouslySetInnerHTML).
 */
export const HighlightedSnippet: React.FC<{ text: string }> = ({ text }) => {
  const parts = text.split(/(\[[^[\]]+\])/g);
  return (
    <>
      {parts.map((part, idx) => {
        if (part.startsWith("[") && part.endsWith("]") && part.length > 2) {
          return (
            <mark key={idx} className="sg-highlight">
              {part.slice(1, -1)}
            </mark>
          );
        }
        return <React.Fragment key={idx}>{part}</React.Fragment>;
      })}
    </>
  );
};
