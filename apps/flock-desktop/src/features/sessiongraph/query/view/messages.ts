import type { ResolvedLocale } from "../../../../preferences";
import { usePreferences } from "../../../../PreferencesContext";
import type { QueryError } from "../model";

export const queryMessages = {
  en: {
    query: "Search history", workspace: "Workspace", filters: "Filters", reset: "Clear search",
    recent: "Recent sessions", results: "Results", count: "{count} sessions", more: "Load more results",
    context: "Session context", back: "Back to results", copyFailed: "Copy failed",
    stalled: "Pagination stopped because the cursor did not advance safely.",
    partialEmpty: "No matches on the nodes that responded.",
    unknownNode: "Unknown node", requery: "This result has no node. Select a single node and search again.",
    invalidResponse: "The response was incomplete or did not match the request.",
    failed: "Could not load data.", stale: "Showing the last successful read.",
    offline: "Offline. Reconnect to read history or update the index.",
    partial: "Some nodes did not respond ({count})", clipped: "Shortened",
    signals: "Match details", bm25: "BM25 rank", vector: "Vector similarity",
    missing: "Unavailable", chunk: "Chunk {index}", pageBudget: "Latest page",
    index: "Local index", stats: "{count} digests", syncing: "Syncing", failedFiles: "{count} files failed",
    rebuild: "Rescan enabled sources and update the local index. Original sessions stay unchanged.",
    empty: "Search by topic or exact text. Leave the field blank to browse recent sessions.",
    noSessions: "No sessions match these filters.", retry: "Retry", cancel: "Cancel",
    syncingError: "Sync failed", raw: "Raw event", jump: "Jump to match",
  },
  "zh-CN": {
    query: "检索历史", workspace: "工作区", filters: "筛选", reset: "清空检索",
    recent: "最近会话", results: "检索结果", count: "{count} 个会话", more: "加载更多结果",
    context: "会话上下文", back: "返回结果", copyFailed: "复制失败",
    stalled: "分页游标未安全前进，已暂停加载。",
    partialEmpty: "已响应的节点中没有匹配记录。",
    unknownNode: "节点不明", requery: "此结果缺少节点信息。请选择单个节点重新检索。",
    invalidResponse: "响应不完整或与请求不符。", failed: "无法读取数据。", stale: "当前显示上次成功读取的数据。",
    offline: "连接已断开。重新连接后可读取历史或更新索引。",
    partial: "部分节点未响应（{count}）", clipped: "已截短",
    signals: "匹配依据", bm25: "BM25 排名", vector: "向量相似度",
    missing: "暂无数据", chunk: "分块 {index}", pageBudget: "最近一页",
    index: "本机索引", stats: "{count} 张精简卡", syncing: "正在同步", failedFiles: "{count} 个文件失败",
    rebuild: "重新扫描已启用的来源并更新本机索引。原始会话保持不变。",
    empty: "输入主题或原文进行检索。留空检索可浏览最近会话。",
    noSessions: "当前筛选条件下没有会话。", retry: "重试", cancel: "取消",
    syncingError: "同步失败", raw: "原始事件", jump: "定位匹配处",
  },
} satisfies Record<ResolvedLocale, Record<string, string>>;

export function useQueryMessages() {
  const { t, resolvedLocale } = usePreferences();
  const m = queryMessages[resolvedLocale];
  const sg = t.sessiongraph;
  const errorText = (error: QueryError) =>
    error.code === "failed" ? error.message || m.failed : m[error.code];
  return { sg, m, resolvedLocale, errorText };
}
