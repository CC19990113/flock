import type { MouseEvent } from "react";
import { reportFailure } from "../runtime/diagnostics";
import { isTauriEnv } from "../api";

export async function openExternalUrl(url: string): Promise<void> {
  if (isTauriEnv()) {
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("open_external_url", { url });
    return;
  }

  // Match the native opener before the browser can normalize the input.
  const authority = /^https:\/\/([^/?#]+)/i.exec(url)?.[1];
  if (!authority || /[@%]/.test(authority) || authority.endsWith(":") ||
      /[\\\s\p{Cc}]/u.test(url) || new TextEncoder().encode(url).length > 8192 ||
      new URL(url).port === "0") {
    throw new Error("Invalid external HTTPS URL");
  }
  window.open(url, "_blank", "noopener,noreferrer");
}

export function handleExternalLinkClick(
  event: MouseEvent<HTMLAnchorElement>,
  url?: string,
  openUrl = openExternalUrl,
): void {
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
  void Promise.resolve(openUrl(url ?? event.currentTarget.href)).catch((err) => {
    reportFailure("invoke", err);
  });
}
