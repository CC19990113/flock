import type { MouseEvent } from "react";
import { BookOpen, ExternalLink } from "lucide-react";
import { isTauriEnv } from "../../api";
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

async function openInTauri(url: string): Promise<void> {
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("open_external_url", { url });
  } catch {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

export function DocsLink({ topic, locale, label, className }: DocsLinkProps) {
  const href = docsUrl(topic, locale);

  function handleClick(event: MouseEvent<HTMLAnchorElement>) {
    if (
      !isTauriEnv() ||
      event.button !== 0 ||
      event.metaKey ||
      event.ctrlKey ||
      event.shiftKey ||
      event.altKey
    ) {
      return;
    }

    event.preventDefault();
    void openInTauri(href);
  }

  return (
    <a
      className={[styles.link, className].filter(Boolean).join(" ")}
      href={href}
      target="_blank"
      rel="noopener noreferrer"
      onClick={handleClick}
    >
      <BookOpen size={13} aria-hidden="true" />
      <span>{label}</span>
      <ExternalLink size={12} aria-hidden="true" />
    </a>
  );
}
