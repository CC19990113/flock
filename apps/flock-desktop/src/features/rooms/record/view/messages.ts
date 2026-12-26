import type { ResolvedLocale } from "../../../../preferences";

export const recordMessages = {
  en: {
    oneStep: "1 step",
    complete: "Completed",
    failed: "Failed",
    noResult: "No result",
    emptyValue: "(empty)",
    unavailable: "The source session has no work log available.",
    invalid: "The source returned an invalid work log.",
  },
  "zh-CN": {
    oneStep: "1 步",
    complete: "已完成",
    failed: "失败",
    noResult: "暂无结果",
    emptyValue: "（空）",
    unavailable: "源会话的工作记录不可用。",
    invalid: "源会话返回的工作记录格式有误。",
  },
} satisfies Record<ResolvedLocale, Record<string, string>>;
