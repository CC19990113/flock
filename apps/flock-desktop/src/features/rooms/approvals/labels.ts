import type {
  RoomApprovalKind,
  RoomApprovalScope,
  RoomApprovalSource,
  RoomApprovalStatus,
} from "./types";

export interface ApprovalLabels {
  sectionTitle: string;
  pendingCount: string;
  status: Record<RoomApprovalStatus, string>;
  source: Record<RoomApprovalSource, string>;
  kind: Record<RoomApprovalKind, string>;
  scope: Record<RoomApprovalScope, string>;
  approveOnce: string;
  approveSession: string;
  deny: string;
  noteLabel: string;
  notePlaceholder: string;
  showDetail: string;
  hideDetail: string;
  showPayload: string;
  hidePayload: string;
  openInApp: string;
  processing: string;
  actionFailed: string;
  offlineHint: string;
  decidedWith: string;
  sessionLabel: string;
}

export const approvalLabels: Record<"en" | "zh-CN", ApprovalLabels> = {
  en: {
    sectionTitle: "Approvals",
    pendingCount: "{count} pending",
    status: {
      pending: "Pending approval",
      approved: "Approved",
      denied: "Denied",
      expired: "Expired",
    },
    source: {
      codex_rpc: "Codex RPC",
      mcp: "MCP",
      goal: "Goal",
      adapter_blocked: "Blocked",
    },
    kind: {
      command: "Command",
      file_change: "File change",
      permissions: "Permissions",
      elicitation: "Question",
      custom: "Custom",
    },
    scope: {
      once: "Once",
      session: "This session",
    },
    approveOnce: "Approve once",
    approveSession: "Allow session",
    deny: "Deny",
    noteLabel: "Approval note",
    notePlaceholder: "Optional note or reason…",
    showDetail: "Show details",
    hideDetail: "Hide details",
    showPayload: "Show raw payload",
    hidePayload: "Hide raw payload",
    openInApp: "Open in app",
    processing: "Submitting…",
    actionFailed: "Failed to submit approval decision.",
    offlineHint: "Approvals are unavailable while offline or sleeping.",
    decidedWith: "Scope: {scope}",
    sessionLabel: "Session",
  },
  "zh-CN": {
    sectionTitle: "待处理审批",
    pendingCount: "{count} 项待批准",
    status: {
      pending: "待批准",
      approved: "已批准",
      denied: "已拒绝",
      expired: "已过期",
    },
    source: {
      codex_rpc: "Codex 实时审批",
      mcp: "MCP",
      goal: "Goal",
      adapter_blocked: "被拦截",
    },
    kind: {
      command: "命令",
      file_change: "修改文件",
      permissions: "权限",
      elicitation: "提问",
      custom: "自定义",
    },
    scope: {
      once: "仅本次",
      session: "本会话放行",
    },
    approveOnce: "批准本次",
    approveSession: "本会话放行",
    deny: "拒绝",
    noteLabel: "审批备注",
    notePlaceholder: "可选：填写备注或拒绝原因…",
    showDetail: "展开详情",
    hideDetail: "收起详情",
    showPayload: "查看原始载荷",
    hidePayload: "收起原始载荷",
    openInApp: "打开原端",
    processing: "提交中…",
    actionFailed: "审批提交失败，请重试。",
    offlineHint: "离线或休眠时无法处理审批。",
    decidedWith: "范围：{scope}",
    sessionLabel: "会话",
  },
};

export function getApprovalLabels(locale: string): ApprovalLabels {
  return locale.startsWith("zh") ? approvalLabels["zh-CN"] : approvalLabels.en;
}
