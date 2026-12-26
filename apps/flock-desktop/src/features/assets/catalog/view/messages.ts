import type { ResolvedLocale } from "../../../../preferences";

export const catalogMessages = {
  en: {
    filter: "Filter assets", search: "Search assets", status: "Status", layout: "View",
    all: "All", installed: "Installed", running: "Running", applied: "Applied",
    managed: "Managed", unmanaged: "Unmanaged", conflict: "Conflict",
    detected: "Installed or applied only", list: "List", cards: "Cards",
    overview: "Overview", details: "Details", results: "{count} results",
    noMatch: "No assets match these filters.", empty: "No assets yet.", clear: "Clear filters",
    pending: "The selected asset is no longer listed. Waiting for the current action to finish.",
    sources: "Sources", peers: "Enabled for", notRunning: "Not running", missing: "Path not found",
    removeTitle: "Remove scan source?", removeImpact: "Flock will stop scanning this path. Files on disk will stay in place.",
    removeFailed: "The source was not removed.", loadFailed: "Could not load scan sources.",
    refreshFailed: "The change was saved, but the catalog could not be refreshed.",
  },
  "zh-CN": {
    filter: "筛选资产", search: "搜索资产", status: "状态", layout: "视图",
    all: "全部", installed: "已安装", running: "运行中", applied: "已接入",
    managed: "已托管", unmanaged: "未托管", conflict: "冲突",
    detected: "仅显示已安装或已接入", list: "列表", cards: "卡片",
    overview: "概览", details: "详情", results: "共 {count} 项",
    noMatch: "没有符合筛选条件的资产。", empty: "暂无资产。", clear: "清除筛选",
    pending: "选中的资产已不在列表中，正在等待当前操作结束。",
    sources: "来源", peers: "已启用的客户端", notRunning: "未运行", missing: "路径不存在",
    removeTitle: "移除扫描来源？", removeImpact: "Flock 将停止扫描此路径，磁盘上的文件会保留。",
    removeFailed: "未能移除此来源。", loadFailed: "无法加载扫描来源。",
    refreshFailed: "变更已保存，但资产目录刷新失败。",
  },
} satisfies Record<ResolvedLocale, Record<string, string>>;
