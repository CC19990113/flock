import { usePreferences } from "../../PreferencesContext";
import type { ResolvedLocale } from "../../preferences";

export const uiMessages = {
  en: {
    close: "Close", clear: "Clear", choose: "Choose an option", noOptions: "No options",
    loading: "Loading…", refreshing: "Refreshing…", empty: "No results",
    failed: "Could not load data.", stale: "Showing the last successful result.",
    retry: "Retry", actionFailed: "The action failed.", code: "Code",
    primary: "List", secondary: "Content", detail: "Details", back: "Back",
  },
  "zh-CN": {
    close: "关闭", clear: "清除", choose: "请选择", noOptions: "暂无选项",
    loading: "正在加载…", refreshing: "正在刷新…", empty: "暂无结果",
    failed: "加载失败。", stale: "当前显示上次成功加载的结果。",
    retry: "重试", actionFailed: "操作失败。", code: "代码",
    primary: "列表", secondary: "内容", detail: "详情", back: "返回",
  },
} satisfies Record<ResolvedLocale, Record<string, string>>;

export function useUiMessages() {
  return uiMessages[usePreferences().resolvedLocale];
}
