export interface MessageTokenUsage {
  input_tokens?: number;
  output_tokens?: number;
  cache_read_tokens?: number;
  cache_write_tokens?: number;
  total_tokens?: number;
  estimated?: boolean;
}

function toPositiveInt(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0
    ? Math.round(value)
    : 0;
}

function formatExactCount(value: number): string {
  return Math.round(value).toLocaleString("en-US");
}

export function getTotalTokens(usage: MessageTokenUsage): number {
  const rawTotal = toPositiveInt(usage.total_tokens);
  if (rawTotal > 0) return rawTotal;
  return (
    toPositiveInt(usage.input_tokens) +
    toPositiveInt(usage.output_tokens) +
    toPositiveInt(usage.cache_read_tokens) +
    toPositiveInt(usage.cache_write_tokens)
  );
}

// A stored return can acquire an estimate and then a provider measurement.
// Replayed projections may arrive in either order, including a zero placeholder.
export function usageRank(usage?: MessageTokenUsage | null) {
  return !usage || !getTotalTokens(usage) ? 0 : usage.estimated ? 1 : 2;
}

export function formatCompactTokens(tokens: number): string {
  const safe = Number.isFinite(tokens) && tokens > 0 ? Math.round(tokens) : 0;
  if (safe < 1000) return String(safe);
  if (safe < 1_000_000) {
    const k = safe / 1000;
    return k >= 999.95 ? `${(safe / 1_000_000).toFixed(1)}M` : `${k.toFixed(1)}K`;
  }
  return `${(safe / 1_000_000).toFixed(1)}M`;
}

export function estimateMessageTokens(text: string): MessageTokenUsage {
  const total = text.length > 0 ? Math.ceil(text.length / 4) : 0;
  return {
    output_tokens: total,
    total_tokens: total,
    estimated: true,
  };
}

export function resolveMessageUsage(
  message:
    | { content?: string; token_usage?: MessageTokenUsage | null }
    | undefined,
  fallbackText?: string,
): MessageTokenUsage | null {
  const raw = message?.token_usage;
  if (raw && typeof raw === "object") {
    const input = toPositiveInt(raw.input_tokens);
    const output = toPositiveInt(raw.output_tokens);
    const cacheRead = toPositiveInt(raw.cache_read_tokens);
    const cacheWrite = toPositiveInt(raw.cache_write_tokens);
    const rawTotal = toPositiveInt(raw.total_tokens);
    const hasRealUsage = rawTotal > 0 || input + output > 0;

    if (hasRealUsage) {
      const total =
        rawTotal > 0 ? rawTotal : input + output + cacheRead + cacheWrite;
      return {
        ...(input > 0 ? { input_tokens: input } : {}),
        ...(output > 0 ? { output_tokens: output } : {}),
        ...(cacheRead > 0 ? { cache_read_tokens: cacheRead } : {}),
        ...(cacheWrite > 0 ? { cache_write_tokens: cacheWrite } : {}),
        total_tokens: total,
        estimated: Boolean(raw.estimated),
      };
    }
  }

  const candidate = (fallbackText ?? message?.content ?? "").trim();
  if (!candidate) return null;
  return estimateMessageTokens(candidate);
}

export function formatUsageTooltip(
  usage: MessageTokenUsage,
  zh: boolean,
): string {
  const input = toPositiveInt(usage.input_tokens);
  const output = toPositiveInt(usage.output_tokens);
  const cacheRead = toPositiveInt(usage.cache_read_tokens);
  const cacheWrite = toPositiveInt(usage.cache_write_tokens);
  const total = getTotalTokens(usage);

  const lines: string[] = [];
  if (usage.estimated) {
    lines.push(
      zh
        ? `估算值（未上报精确用量）：~${formatExactCount(total)} tok`
        : `Estimated (no reported usage): ~${formatExactCount(total)} tok`,
    );
    if (output > 0) {
      lines.push(
        zh
          ? `输出估算：~${formatExactCount(output)} tok`
          : `Est. output: ~${formatExactCount(output)} tok`,
      );
    }
    return lines.join("\n");
  }

  if (input > 0) {
    lines.push(
      zh
        ? `输入：${formatExactCount(input)} tok`
        : `Input: ${formatExactCount(input)} tok`,
    );
  }
  if (output > 0) {
    lines.push(
      zh
        ? `输出：${formatExactCount(output)} tok`
        : `Output: ${formatExactCount(output)} tok`,
    );
  }
  if (cacheRead > 0) {
    lines.push(
      zh
        ? `缓存读取：${formatExactCount(cacheRead)} tok`
        : `Cache read: ${formatExactCount(cacheRead)} tok`,
    );
  }
  if (cacheWrite > 0) {
    lines.push(
      zh
        ? `缓存写入：${formatExactCount(cacheWrite)} tok`
        : `Cache write: ${formatExactCount(cacheWrite)} tok`,
    );
  }
  lines.push(
    zh
      ? `总计：${formatExactCount(total)} tok`
      : `Total: ${formatExactCount(total)} tok`,
  );
  return lines.join("\n");
}
