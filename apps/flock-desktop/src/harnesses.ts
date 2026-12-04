import type { Messages } from "./i18n";
import type { HarnessKind, HarnessTarget, PeerStatusSummary } from "./types";

export type HarnessPillTone =
  | "green"
  | "accent"
  | "amber"
  | "blue"
  | "teal"
  | "purple"
  | "slate";

export interface HarnessVisualMeta {
  kind: HarnessKind;
  target: HarnessTarget;
  defaultPeerId: string;
  tone: HarnessPillTone;
  colorVar: string;
}

const HARNESS_META: Record<HarnessKind, HarnessVisualMeta> = {
  antigravity: {
    kind: "antigravity",
    target: "antigravity",
    defaultPeerId: "antigravity",
    tone: "green",
    colorVar: "var(--green)",
  },
  dsh_desktop: {
    kind: "dsh_desktop",
    target: "dsh_desktop",
    defaultPeerId: "dsh",
    tone: "accent",
    colorVar: "var(--accent)",
  },
  claude_code: {
    kind: "claude_code",
    target: "claude_code",
    defaultPeerId: "claude",
    tone: "amber",
    colorVar: "var(--amber)",
  },
  codex: {
    kind: "codex",
    target: "codex",
    defaultPeerId: "codex",
    tone: "blue",
    colorVar: "var(--blue)",
  },
  open_code: {
    kind: "open_code",
    target: "open_code",
    defaultPeerId: "opencode",
    tone: "teal",
    colorVar: "var(--teal)",
  },
  gemini_cli: {
    kind: "gemini_cli",
    target: "gemini_cli",
    defaultPeerId: "gemini",
    tone: "purple",
    colorVar: "var(--purple)",
  },
  remote: {
    kind: "remote",
    target: "all",
    defaultPeerId: "remote",
    tone: "slate",
    colorVar: "var(--text-secondary)",
  },
};

export const LOCAL_HARNESS_KINDS: HarnessKind[] = [
  "antigravity",
  "dsh_desktop",
  "claude_code",
  "codex",
  "open_code",
  "gemini_cli",
];

/**
 * Normalize any peer ID, SessionGraph source, HarnessDetection ID, or HarnessTarget
 * into a canonical HarnessKind.
 */
export function normalizeHarnessKind(raw?: string | null): HarnessKind {
  if (!raw) return "remote";
  const norm = raw.trim().toLowerCase().replace(/-/g, "_");
  if (norm === "antigravity" || norm.includes("antigravity")) return "antigravity";
  if (norm === "dsh" || norm === "dsh_desktop" || norm.includes("dsh")) return "dsh_desktop";
  if (norm === "claude" || norm === "claude_code" || norm.includes("claude")) return "claude_code";
  if (norm === "codex" || norm.includes("codex")) return "codex";
  if (norm === "opencode" || norm === "open_code" || norm.includes("opencode")) return "open_code";
  if (norm === "gemini" || norm === "gemini_cli" || norm.includes("gemini")) return "gemini_cli";
  return "remote";
}

export function getHarnessMeta(raw?: string | null): HarnessVisualMeta {
  return HARNESS_META[normalizeHarnessKind(raw)];
}

export function toHarnessTarget(id: string): HarnessTarget {
  const norm = id.trim().toLowerCase().replace(/-/g, "_");
  if (norm === "all") return "all";
  const kind = normalizeHarnessKind(norm);
  return kind === "remote" ? "all" : HARNESS_META[kind].target;
}

export function getHarnessLabel(t: Messages, raw?: string | null): string {
  const norm = (raw ?? "").trim().toLowerCase().replace(/-/g, "_");
  if (norm === "all") return t.harnesses.allTargetsLabel;
  const kind = normalizeHarnessKind(norm);
  return t.harnesses.labels[kind] ?? raw ?? "";
}

export function getHarnessShortLabel(t: Messages, raw?: string | null): string {
  const norm = (raw ?? "").trim().toLowerCase().replace(/-/g, "_");
  if (norm === "all") return t.harnesses.allTargetsLabel;
  const kind = normalizeHarnessKind(norm);
  return t.harnesses.shortLabels[kind] ?? raw ?? "";
}

export function getHarnessRestartNotice(t: Messages, target: HarnessTarget): string {
  return t.harnesses.restartMessages[target] ?? t.harnesses.restartMessages.all;
}

export function resolvePeerHarnessKind(
  peerId: string,
  peers: PeerStatusSummary[]
): HarnessKind {
  const matched = peers.find((p) => p.id === peerId);
  if (matched) return matched.harness_kind;
  return normalizeHarnessKind(peerId);
}
