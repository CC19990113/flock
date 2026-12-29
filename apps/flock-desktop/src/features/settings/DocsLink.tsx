import { BookOpen, ExternalLink } from "lucide-react";
import { handleExternalLinkClick } from "../../lib/externalUrl";
import type { ResolvedLocale } from "../../preferences";
import styles from "./docsLink.module.css";

export type DocsTopic =
  | "memory/sessiongraph-v7"
  | "tools/mcp-gateway"
  | "federation/iroh-and-relay"
  | "getting-started/faq";

export interface DocsLinkProps {
  topic: DocsTopic;
  locale: ResolvedLocale;
  label: string;
  className?: string;
}

function docsUrl(topic: DocsTopic, locale: ResolvedLocale): string {
  const languagePath = locale === "en" ? "en/" : "";
  return `https://cc19990113.github.io/flock/docs/${languagePath}${topic}/`;
}

export function DocsLink({ topic, locale, label, className }: DocsLinkProps) {
  const href = docsUrl(topic, locale);

  return (
    <a
      className={[styles.link, className].filter(Boolean).join(" ")}
      href={href}
      target="_blank"
      rel="noopener noreferrer"
      onClick={handleExternalLinkClick}
    >
      <BookOpen size={13} aria-hidden="true" />
      <span>{label}</span>
      <ExternalLink size={12} aria-hidden="true" />
    </a>
  );
}
