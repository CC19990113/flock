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
  chatgpt: {
    kind: "chatgpt",
    target: "chatgpt",
    defaultPeerId: "chatgpt",
    tone: "blue",
    colorVar: "var(--blue)",
  },
  claude: {
    kind: "claude",
    target: "claude",
    defaultPeerId: "claude",
    tone: "amber",
    colorVar: "var(--amber)",
  },
  grok: {
    kind: "grok",
    target: "grok",
    defaultPeerId: "grok",
    tone: "teal",
    colorVar: "var(--teal)",
  },
  workbuddy: {
    kind: "workbuddy",
    target: "workbuddy",
    defaultPeerId: "workbuddy",
    tone: "purple",
    colorVar: "var(--purple)",
  },
  workbuddy_ai: {
    kind: "workbuddy_ai",
    target: "workbuddy_ai",
    defaultPeerId: "workbuddy_ai",
    tone: "blue",
    colorVar: "var(--blue)",
  },
  codebuddy_cn: {
    kind: "codebuddy_cn",
    target: "codebuddy_cn",
    defaultPeerId: "codebuddy_cn",
    tone: "teal",
    colorVar: "var(--teal)",
  },
  codebuddy: {
    kind: "codebuddy",
    target: "codebuddy",
    defaultPeerId: "codebuddy",
    tone: "green",
    colorVar: "var(--green)",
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
  "chatgpt",
  "claude",
  "grok",
  "workbuddy",
  "workbuddy_ai",
  "codebuddy_cn",
  "codebuddy",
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
  if (
    norm === "chatgpt" ||
    norm === "codex" ||
    norm.includes("chatgpt") ||
    norm.includes("codex")
  ) {
    return "chatgpt";
  }
  if (
    norm === "claude" ||
    norm === "claude_code" ||
    norm === "claude_desktop" ||
    norm.includes("claude")
  ) {
    return "claude";
  }
  if (
    norm === "grok" ||
    norm === "grok_build" ||
    norm === "grokbuild" ||
    norm === "cursor" ||
    norm === "cursor_agent" ||
    norm === "agent" ||
    norm.includes("grok") ||
    norm.includes("cursor")
  ) {
    return "grok";
  }
  if (
    norm === "workbuddy_ai" ||
    norm === "workbuddy_ai_cli" ||
    (norm.includes("workbuddy") && norm.includes("ai"))
  ) {
    return "workbuddy_ai";
  }
  if (
    norm === "workbuddy" ||
    norm === "workbuddy_cli" ||
    norm.includes("workbuddy")
  ) {
    return "workbuddy";
  }
  if (
    norm === "codebuddy_cn" ||
    norm === "codebuddy_cn_cli" ||
    norm === "buddycn" ||
    (norm.includes("codebuddy") && norm.includes("cn"))
  ) {
    return "codebuddy_cn";
  }
  if (
    norm === "codebuddy" ||
    norm === "codebuddy_cli" ||
    norm === "buddy" ||
    norm === "cbc" ||
    norm.includes("codebuddy")
  ) {
    return "codebuddy";
  }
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
