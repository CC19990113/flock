export const messages = {
  en: {
    region: "GitHub workflow", branch: "Branch", task: "Task", draft: "Draft",
    offline: "Operation unavailable", denied: "Approval required", busy: "Working…",
    ready: "Approved", stale: "Action expired",
    verify: "Verify the result before sending another request.",
    ci: { running: "Running", passed: "Passed", failed: "Failed" },
    repairs: "Repairs", limit: "Repair limit reached", unconfirmed: "Repair unconfirmed. Review before retrying.",
    handedOff: "Added to to-do list", checking: "Waiting for CI",
    goalStatus: {
      paused: "Goal paused", cancelled: "Goal cancelled", failed: "Goal failed",
      pending_approval: "Goal awaiting approval", needs_attention: "Goal needs attention",
    },
    linked: "PR linked", waiting: "Waiting for task completion",
    status: {
      pending: "Pending", running: "Running", needs_input: "Needs input", needs_review: "Needs review",
      done: "Done", failed: "Failed", cancelled: "Cancelled",
    },
    actions: {
      plan: "Create task", "create-pr": "Create PR", "update-pr": "Update PR",
      repair: "Repair and recheck", todo: "Send to to-do list",
    },
  },
  "zh-CN": {
    region: "GitHub 工作流", branch: "分支", task: "任务", draft: "草稿",
    offline: "操作端口未接入", denied: "需要授权", busy: "正在处理…",
    ready: "已授权", stale: "操作已过期",
    verify: "操作结果未确认，请先核对再继续。",
    ci: { running: "运行中", passed: "通过", failed: "失败" },
    repairs: "修复次数", limit: "已达修复上限", unconfirmed: "修复结果未确认，请先人工核对。",
    handedOff: "已转入待办", checking: "等待 CI 结果",
    goalStatus: {
      paused: "目标已暂停", cancelled: "目标已取消", failed: "目标失败",
      pending_approval: "目标等待审批", needs_attention: "目标需要处理",
    },
    linked: "已关联 PR", waiting: "等待任务完成",
    status: {
      pending: "待开始", running: "进行中", needs_input: "等待输入", needs_review: "待审核",
      done: "已完成", failed: "失败", cancelled: "已取消",
    },
    actions: {
      plan: "创建任务", "create-pr": "创建 PR", "update-pr": "更新 PR",
      repair: "修复并复检", todo: "转入待办",
    },
  },
};
