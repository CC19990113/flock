import type { MouseEvent } from "react";
import { isTauriEnv } from "../api";

export async function openExternalUrl(url: string): Promise<void> {
  if (isTauriEnv()) {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      await invoke("open_external_url", { url });
      return;
    } catch {
      // Fall back to the browser if the native opener is unavailable.
    }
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
  void openUrl(url ?? event.currentTarget.href);
}
