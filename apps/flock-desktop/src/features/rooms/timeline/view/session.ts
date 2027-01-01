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

export function localSession(
  peerId: string, sessionId: string | null | undefined,
  peers: PeerStatusSummary[], sessions: SessionRef[],
) {
  if (!peerId.trim() || !sessionId?.trim()) return;
  const peer = peers.find(p => p.id === peerId);
  if (peer?.endpoint.kind !== "local") return;
  const kind = peer.harness_kind ?? resolvePeerHarnessKind(peerId, peers);
  if (kind === "remote" || kind === "cloud") return;
  const session = sessions.find(s => s.peer_id === peerId && s.session_id === sessionId);
  if (session) return { peer, kind, session };
}

export async function openSession(
  peerId: string, sessionId: string | null | undefined, peers: PeerStatusSummary[],
  sessions: SessionRef[], labels: Messages["rooms"], copyFailed: string,
): Promise<string> {
  if (!sessionId?.trim()) return labels.openFailedToast;
  if (!isTauriEnv()) {
    const peer = peers.find(p => p.id === peerId);
    if (peer?.endpoint.kind !== "local" || peer.harness_kind === "cloud") return labels.openFailedToast;
    return await copyToClipboard(sessionId) ? labels.copiedSessionToast : copyFailed;
  }
  const binding = localSession(peerId, sessionId, peers, sessions);
  if (!binding) return labels.openFailedToast;
  const { peer, kind, session } = binding;
  try {
    const { invoke } = await import("@tauri-apps/api/core");
    const result = await invoke<OpenResult>("open_in_harness", {
      harnessKind: kind,
      sessionId: session.session_id,
      workspacePath: session.workspace_path ?? null,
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
