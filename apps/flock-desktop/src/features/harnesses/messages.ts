import type { ResolvedLocale } from "../../preferences";

export const harnessMessages = {
  "zh-CN": {
    scope: "全部应用仅接入已安装且未配置的接入端。批量操作不受筛选影响，确认前请逐项核对。",
    readOnly: "此接入端仅支持查看。",
    offline: "连接已断开。恢复连接并刷新后才能变更配置。",
    invalid: "接入端列表无效，请刷新后重试。",
    invalidDoctor: "诊断报告无效，请重试。",
    restore: "恢复 CLI 审批",
    restoreImpact: "Flock 下次启动 {name} 的 CLI 时，将不再请求自动批准工具操作。",
    dispatchImpact: "将 {name} 后续任务的分发方式从“{from}”改为“{mode}”。",
    changed: "接入端或成员信息已变化。请重新核对变更。",
  },
  en: {
    scope: "Apply All covers installed harnesses without an integration. Batch actions ignore filters. Review each change before confirming.",
    readOnly: "This harness is read-only.",
    offline: "Disconnected. Reconnect and refresh before changing configuration.",
    invalid: "Invalid harness list. Refresh to try again.",
    invalidDoctor: "Invalid diagnostic report. Run the checks again.",
    restore: "Restore CLI approval prompts",
    restoreImpact: "The next time Flock starts the CLI for {name}, it will no longer request automatic tool approval.",
    dispatchImpact: "Switch future tasks for {name} from {from} to {mode}.",
    changed: "Harness or peer information changed. Review the changes again.",
  },
} satisfies Record<ResolvedLocale, Record<string, string>>;
