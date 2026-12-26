import { isTauriEnv } from "../../../../api";
import { fmt, type Messages } from "../../../../i18n";
import { resolvePeerHarnessKind } from "../../../../harnesses";
import type { PeerStatusSummary, SessionRef } from "../../../../types";

export async function copyToClipboard(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Older webviews can still copy the active selection.
  }
  const focus = document.activeElement;
  const field = document.createElement("textarea");
  field.className = "ui-sr-only";
  field.value = text;
  try {
    document.body.appendChild(field);
    field.select();
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    field.remove();
    if (focus instanceof HTMLElement) focus.focus({ preventScroll: true });
  }
}

interface OpenResult {
  mode: string;
  target: string;
  command?: string | null;
}

export async function openSession(
  peerId: string, sessionId: string | null | undefined, peers: PeerStatusSummary[],
  sessions: SessionRef[], labels: Messages["rooms"], copyFailed: string,
): Promise<string> {
  const peer = peers.find(p => p.id === peerId);
  const kind = peer?.harness_kind ?? resolvePeerHarnessKind(peerId, peers);
  if (peer?.endpoint.kind === "remote" || peer?.endpoint.kind === "cloud_pull" || kind === "cloud") {
    return labels.openFailedToast;
  }
  if (!isTauriEnv()) {
    return sessionId && await copyToClipboard(sessionId) ? labels.copiedSessionToast : copyFailed;
  }
  const session = sessions.find(s => s.peer_id === peerId && (!sessionId || s.session_id === sessionId));
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    const result = await invoke<OpenResult>("open_in_harness", {
      harnessKind: kind === "remote" ? peerId : kind,
      sessionId: sessionId ?? null,
      workspacePath: session?.workspace_path ?? null,
      dispatchPreference: peer?.permissions.dispatch_preference ?? null,
    });
    const { target } = result;
    if (result.mode === "terminal_session") return fmt(labels.openedTerminalToast, { target });
    if (result.mode === "app_activated") {
      const copied = sessionId && await copyToClipboard(sessionId);
      return fmt(copied ? labels.openedAppCopiedToast : labels.openedAppToast, { target });
    }
    return await copyToClipboard(result.command || sessionId || "") ? labels.copiedFallbackToast : copyFailed;
  } catch {
    return labels.openFailedToast;
  }
}
