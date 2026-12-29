import type { ResolvedLocale } from "../../preferences";
import type { InboundMode } from "../../types";

export const harnessMessages = {
  "zh-CN": {
    cleanup: "预览清理残留配置",
    noMatch: "当前筛选条件下没有匹配的接入端。请切换筛选或显示未检测项。",
    awaiting: "尚未体检",
    checking: "正在体检…",
    retry: "重新体检",
    stale: "以下为上次体检结果，可能已过期。",
    noChecks: "未返回体检项，无法判断状态。",
    unknown: "未知",
    summary: "共 {total} 项，失败 {failed} 项，未知 {unknown} 项。",
    awaitPeer: "已提交成员设置，等待最新状态同步。请先核对，再进行下一次修改。",
    scope: "全部应用仅接入已安装且未配置的接入端。批量操作不受筛选影响，确认前请逐项核对。",
    readOnly: "此接入端仅支持查看。",
    offline: "连接已断开。恢复连接并刷新后才能变更配置。",
    invalid: "接入端列表无效，请刷新后重试。",
    invalidDoctor: "诊断报告无效，请重试。",
    restore: "恢复 CLI 审批",
    restoreImpact: "Flock 下次启动 {name} 的 CLI 时，将不再请求自动批准工具操作。",
    dispatchImpact: "将 {name} 后续任务的分发方式从“{from}”改为“{mode}”。",
    changed: "接入端或成员信息已变化。请重新核对变更。",
    zeroInterferenceBadge: "自动备份 · 零干扰 · 随时一键回滚",
    docsLinkLabel: "接入说明",
    docsUrl: "https://cc19990113.github.io/flock/docs/harnesses/overview/",
    modePushGui: "GUI 推送",
    modePushCli: "CLI 推送",
    modePullInbox: "收件箱拉取",
  },
  en: {
    cleanup: "Preview residual configuration cleanup",
    noMatch: "No matching harnesses. Change the filter or show undetected tools.",
    awaiting: "Not checked yet",
    checking: "Running checks…",
    retry: "Run checks again",
    stale: "These previous results may be out of date.",
    noChecks: "No checks returned. The status is unknown.",
    unknown: "Unknown",
    summary: "{total} checks, {failed} failed, {unknown} unknown.",
    awaitPeer: "Peer settings submitted. Wait for the updated status before making another change.",
    scope: "Apply All covers installed harnesses without an integration. Batch actions ignore filters. Review each change before confirming.",
    readOnly: "This harness is read-only.",
    offline: "Disconnected. Reconnect and refresh before changing configuration.",
    invalid: "Invalid harness list. Refresh to try again.",
    invalidDoctor: "Invalid diagnostic report. Run the checks again.",
    restore: "Restore CLI approval prompts",
    restoreImpact: "The next time Flock starts the CLI for {name}, it will no longer request automatic tool approval.",
    dispatchImpact: "Switch future tasks for {name} from {from} to {mode}.",
    changed: "Harness or peer information changed. Review the changes again.",
    zeroInterferenceBadge: "Auto-backup · Zero-Interference · One-click rollback",
    docsLinkLabel: "Setup Guide",
    docsUrl: "https://cc19990113.github.io/flock/docs/en/harnesses/overview/",
    modePushGui: "GUI push",
    modePushCli: "CLI push",
    modePullInbox: "Inbox pull",
  },
} satisfies Record<ResolvedLocale, Record<string, string>>;

export function getInboundModeInfo(mode: unknown, locale: ResolvedLocale) {
  switch (mode) {
    case "push_gui":
      return { mode: mode satisfies InboundMode, label: harnessMessages[locale].modePushGui };
    case "push_cli":
      return { mode: mode satisfies InboundMode, label: harnessMessages[locale].modePushCli };
    case "pull_inbox":
      return { mode: mode satisfies InboundMode, label: harnessMessages[locale].modePullInbox };
    default:
      return undefined;
  }
}
