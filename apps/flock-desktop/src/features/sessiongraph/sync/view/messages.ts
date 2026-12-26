import type { ResolvedLocale } from "../../../../preferences";

export const syncMessages = {
  en: {
    rescan: "Scan again",
    empty: "No history sources were found.",
    offline: "Connection lost. Reconnect to refresh sync status or start a sync.",
    startFailed: "The hub did not confirm the sync. Check its status before retrying.",
    waiting: "Waiting for progress",
    stopped: "Sync stopped without a final report.",
    failed: "Sync failed",
    incomplete: "{count} sessions could not be indexed",
    orbit: "Source activity",
    follow: "Jump to latest",
    recent: "No recent activity",
    sourceCount: "Sources ({count})",
    sourceStats: "Sessions {processed} / {total} · Entries {entries}",
  },
  "zh-CN": {
    rescan: "重新扫描",
    empty: "未发现历史会话来源。",
    offline: "连接已断开。重新连接后可刷新同步状态或开始同步。",
    startFailed: "未收到 Hub 的同步确认。请先核对同步状态再重试。",
    waiting: "等待同步进度",
    stopped: "同步已停止，未收到最终报告。",
    failed: "同步失败",
    incomplete: "{count} 个会话未能建立索引",
    orbit: "来源活动轨道",
    follow: "跳到最新",
    recent: "暂无活动记录",
    sourceCount: "{count} 个来源",
    sourceStats: "已处理 {processed} / {total} 个会话 · {entries} 条记录",
  },
} satisfies Record<ResolvedLocale, Record<string, string>>;
