import type {
  SessionGraphHit, SessionGraphQueryRequest, SessionGraphRecallCard,
  SessionGraphTimelineSession, SessionGraphTouchedFile,
} from "../../../../types";

type FeedItem = (SessionGraphHit | SessionGraphRecallCard | SessionGraphTimelineSession |
  SessionGraphTouchedFile) & { nodeId?: string; peerPrefix?: string };

export type FeedPauseReason = "cursor-stalled" | "identity-uncertain";

export interface FeedPageResult<T extends FeedItem> {
  added: T[];
  next: FeedCursor | null;
  retry: FeedCursor;
  pauseReason: FeedPauseReason | null;
}

function hasSafeFeedIdentity(item: FeedItem) {
  if ("path" in item) return typeof item.path === "string" && item.path.trim().length > 0;
  if ("chunkIdx" in item) {
    return Boolean(item.sessionId?.trim()) && Number.isSafeInteger(item.chunkIdx) &&
      Number.isSafeInteger(item.startSeq) && Number.isSafeInteger(item.endSeq);
  }
  if ("seq" in item) {
    return Boolean(item.sessionId?.trim()) && Number.isSafeInteger(item.seq) &&
      Boolean(item.kind?.trim());
  }
  return Boolean(item.sessionId?.trim());
}

export function feedRowKey(item: FeedItem, scope: string) {
  const node = item.nodeId?.trim() || item.peerPrefix?.trim() || scope;
  const identity = !hasSafeFeedIdentity(item) ? ["unidentified", JSON.stringify(item)]
    : "path" in item ? ["file", item.path]
    : "chunkIdx" in item ? ["card", item.source, item.sessionId, item.chunkIdx, item.startSeq, item.endSeq]
    : "seq" in item ? ["hit", item.source, item.sessionId, item.seq, item.kind]
    : ["session", item.source, item.sessionId];
  return JSON.stringify([scope, node, ...identity]);
}

export function appendFeedItems<T extends FeedItem>(
  existing: readonly T[],
  incoming: readonly T[],
  scope: string,
): T[] {
  const seen = new Set(existing.map((item) => feedRowKey(item, scope)));
  const merged = [...existing];
  for (const item of incoming) {
    const key = feedRowKey(item, scope);
    if (seen.has(key)) continue;
    seen.add(key);
    merged.push(item);
  }
  return merged;
}
export function continuationOffset(
  response: object, offset: number, consumed: number, added: number,
): number | null {
  if (!("truncated" in response) || !response.truncated || !consumed || !added) return null;
  // An explicit terminal or stalled cursor must not fall back to an inferred offset.
  const next = "nextOffset" in response ? response.nextOffset : offset + consumed;
  return typeof next === "number" && Number.isSafeInteger(next) && next > offset ? next : null;
}

export interface FeedCursor {
  request: SessionGraphQueryRequest;
  seen: ReadonlySet<string>;
}

// Keep the exact query (including the original time boundary) for retries and continuations.
export function readFeedPage<T extends FeedItem>(
  request: SessionGraphQueryRequest, response: { truncated: boolean },
  items: readonly T[], prior?: FeedCursor,
): FeedPageResult<T> {
  const seen = new Set(prior?.seen);
  const added = items.filter(item => {
    const key = feedRowKey(item, request.node ?? "");
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
  const offset = continuationOffset(response, request.offset ?? 0, items.length, added.length);
  const identityUncertain = items.some(item => !hasSafeFeedIdentity(item));
  const pauseReason = response.truncated
    ? identityUncertain
      ? "identity-uncertain"
      : offset === null
        ? "cursor-stalled"
        : null
    : null;
  const retry = { request, seen };
  const next = pauseReason || offset === null ? null : { request: { ...request, offset }, seen };
  return { added, next, retry, pauseReason };
}
