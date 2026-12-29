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
  codebuddy_cn: {
    kind: "codebuddy_cn",
    target: "codebuddy_cn",
    defaultPeerId: "codebuddy_cn",
    tone: "teal",
    colorVar: "var(--teal)",
  },
  zcode: {
    kind: "zcode",
    target: "zcode",
    defaultPeerId: "zcode",
    tone: "purple",
    colorVar: "var(--purple)",
  },
  qoder: {
    kind: "qoder",
    target: "qoder",
    defaultPeerId: "qoder",
    tone: "green",
    colorVar: "var(--green)",
  },
  kimi: {
    kind: "kimi",
    target: "kimi",
    defaultPeerId: "kimi",
    tone: "blue",
    colorVar: "var(--blue)",
  },
  pi: {
    kind: "pi",
    target: "pi",
    defaultPeerId: "pi",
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
  cloud: {
    kind: "cloud",
    target: "all",
    defaultPeerId: "cloud",
    tone: "teal",
    colorVar: "var(--teal)",
  },
};

export const LOCAL_HARNESS_KINDS: HarnessKind[] = [
  "antigravity",
  "dsh_desktop",
  "chatgpt",
  "claude",
  "grok",
  "codebuddy_cn",
  "zcode",
  "qoder",
  "kimi",
  "pi",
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
    norm === "codebuddy_cn" ||
    norm === "codebuddy_cn_cli" ||
    norm === "buddycn" ||
    norm === "codebuddy" ||
    norm.includes("codebuddy")
  ) {
    return "codebuddy_cn";
  }
  if (
    norm === "zcode" ||
    norm === "zc" ||
    norm === "z_code" ||
    norm === "zcode_cli" ||
    norm.includes("zcode")
  ) {
    return "zcode";
  }
  if (
    norm === "qoder" ||
    norm === "qodercli" ||
    norm === "qoder_cli" ||
    norm === "qoderclicn" ||
    norm.includes("qoder")
  ) {
    return "qoder";
  }
  if (
    norm === "kimi" ||
    norm === "kimi_code" ||
    norm === "kimicode" ||
    norm === "kimi_cli" ||
    norm === "moonshot" ||
    norm.includes("kimi")
  ) {
    return "kimi";
  }
  if (
    norm === "pi" ||
    norm === "pi_code" ||
    norm === "pi_agent" ||
    norm === "pi_coding_agent"
  ) {
    return "pi";
  }
  if (
    norm === "cloud" ||
    norm === "cloud_pull" ||
    norm === "cloudpull" ||
    norm === "cloud_peer"
  ) {
    return "cloud";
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
  return kind === "remote" || kind === "cloud"
    ? "all"
    : HARNESS_META[kind].target;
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
  if (matched) {
    if (matched.endpoint.kind === "cloud_pull") {
      return "cloud";
    }
    if (
      matched.harness_kind === "remote" &&
      matched.endpoint.kind === "remote" &&
      matched.endpoint.remote_harness_kind
    ) {
      return matched.endpoint.remote_harness_kind;
    }
    return matched.harness_kind;
  }
  return normalizeHarnessKind(peerId);
}
