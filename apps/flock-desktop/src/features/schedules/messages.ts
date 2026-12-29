import { usePreferences } from "../../PreferencesContext";
import type { ResolvedLocale } from "../../preferences";

const en = {
  page: "Scheduled tasks", create: "New task", editTitle: "Edit scheduled task", list: "Tasks",
  empty: "No scheduled tasks", emptyHint: "Schedule a prompt for one or more conversations and review each run here.",
  loading: "Loading tasks…", loadError: "Couldn’t load scheduled tasks", retry: "Retry",
  runNow: "Run now", edit: "Edit", remove: "Delete", cancel: "Cancel", save: "Save changes", createTask: "Create task",
  confirmTitle: "Delete scheduled task?", confirmText: "“{name}” will stop running. This action can’t be undone.",
  openRoom: "Open room", next: "Next run", last: "Last run", never: "Not run yet", enabled: "Enabled",
  status: { succeeded: "Succeeded", partial: "Partial", failed: "Failed", skipped_paused: "Skipped while paused" },
  history: "Recent runs", historyEmpty: "No runs yet", historyError: "Couldn’t load recent runs",
  historyLoading: "Loading runs…", manual: "Manual", automatic: "Scheduled", dispatched: "Dispatched",
  name: "Task name", prompt: "Prompt", trigger: "Trigger", preset: "Preset", expression: "Cron expression",
  cronHint: "Minute · hour · day of month · month · weekday (0 or 7 is Sunday)",
  timezone: "Time zone", offset: "UTC offset (±HH:MM)", preview: "Next run in local time",
  noPreview: "No matching date found", every: "Every", unit: "Unit", runAt: "Run at (local time)",
  unitLabels: { seconds: "Seconds", minutes: "Minutes", hours: "Hours" },
  targets: "Targets", target: "Target {n}", addTarget: "Add target", removeTarget: "Remove target {n}",
  count: "{n} targets", single: "{n} target", summary: "Will dispatch to {n} targets when triggered",
  singleSummary: "Will dispatch to {n} target when triggered", peer: "AI tool", choosePeer: "Choose a tool",
  strategy: "Conversation", title: "Conversation title (optional)", workspace: "Workspace (optional)",
  search: "Search conversations", searchHint: "Title, session ID or workspace", chooseSession: "Choose a conversation",
  matches: "Live and past conversations", noMatches: "No matching conversations",
  live: "Live", offline: "Offline",
  sessionId: "Session ID", sessionHint: "Choose above or enter an ID manually.",
  fallback: "Start a new conversation if this one is unavailable",
  roomMode: "Room", reuse: "Reuse room", perRun: "New room per run", room: "Existing room (optional)",
  bindOnRun: "Create and reuse a room on first run", defaultCwd: "Default workspace (optional)",
  missingName: "Enter a task name.", missingPrompt: "Enter a prompt.", missingPeer: "Choose an AI tool for each target.",
  missingSession: "Choose a conversation or enter a session ID.",
  invalidCron: "Enter five valid cron fields.", invalidTimezone: "Use local, UTC or a valid ±HH:MM offset.",
  invalidInterval: "Enter a whole number for an interval of at least 10 seconds.", invalidOnce: "Choose a future time.",
  weekdays: "Weekdays at {time}", daily: "Daily at {time}",
  monday: "Mondays at {time}", local: "Local time", custom: "Custom",
  minute: "Every minute", minutes: "Every {n} minutes", hour: "Every hour", hours: "Every {n} hours",
  second: "Every second", seconds: "Every {n} seconds",
  fields: ["Minute", "Hour", "Day", "Month", "Weekday"],
  once: "Once", cron: "Cron", interval: "Interval",
  auto: "Auto", new: "New", existing: "Existing",
  fromRoom: "Schedule from room", createdFromRoom: "Scheduled task created.", viewSchedules: "View schedules", dismissNotice: "Dismiss",
};

const zh: typeof en = {
  page: "房间定时任务", create: "新建任务", editTitle: "编辑定时任务", list: "任务列表",
  empty: "暂无定时任务", emptyHint: "为一个或多个会话定时发送提示词，并在这里查看每次运行结果。",
  loading: "正在加载任务…", loadError: "无法加载定时任务", retry: "重试",
  runNow: "立即运行", edit: "编辑", remove: "删除", cancel: "取消", save: "保存更改", createTask: "创建任务",
  confirmTitle: "删除定时任务？", confirmText: "“{name}”将停止运行。此操作无法撤销。",
  openRoom: "打开房间", next: "下次运行", last: "上次运行", never: "尚未运行", enabled: "启用",
  status: { succeeded: "成功", partial: "部分成功", failed: "失败", skipped_paused: "暂停跳过" },
  history: "最近运行", historyEmpty: "暂无运行记录", historyError: "无法加载运行记录",
  historyLoading: "正在加载运行记录…", manual: "手动", automatic: "定时", dispatched: "已发送",
  name: "任务名称", prompt: "提示词", trigger: "触发方式", preset: "预设", expression: "Cron 表达式",
  cronHint: "分钟 · 小时 · 日期 · 月份 · 星期（0 或 7 表示周日）",
  timezone: "时区", offset: "UTC 偏移量（±HH:MM）", preview: "下次运行（本地时间）",
  noPreview: "未找到匹配的日期", every: "每隔", unit: "单位", runAt: "运行时间（本地时间）",
  unitLabels: { seconds: "秒", minutes: "分钟", hours: "小时" },
  targets: "发送目标", target: "目标 {n}", addTarget: "添加目标", removeTarget: "移除目标 {n}",
  count: "共 {n} 个目标", single: "共 {n} 个目标", summary: "到点将同时发送给 {n} 个目标",
  singleSummary: "到点将同时发送给 {n} 个目标", peer: "AI 工具", choosePeer: "选择工具",
  strategy: "会话", title: "会话标题（可选）", workspace: "工作区（可选）",
  search: "搜索会话", searchHint: "标题、会话 ID 或工作区", chooseSession: "选择会话",
  matches: "当前与历史会话", noMatches: "没有匹配的会话",
  live: "在线", offline: "离线",
  sessionId: "会话 ID", sessionHint: "可在上方选择，也可手动输入 ID。",
  fallback: "会话不可用时新建会话",
  roomMode: "房间", reuse: "复用房间", perRun: "每次新建房间", room: "已有房间（可选）",
  bindOnRun: "首次运行时创建并复用房间", defaultCwd: "默认工作区（可选）",
  missingName: "请输入任务名称。", missingPrompt: "请输入提示词。", missingPeer: "请为每个目标选择 AI 工具。",
  missingSession: "请选择会话或输入会话 ID。",
  invalidCron: "请输入有效的五段 Cron 表达式。", invalidTimezone: "请选择本地时间、UTC 或有效的 ±HH:MM 偏移量。",
  invalidInterval: "请输入整数，间隔至少为 10 秒。", invalidOnce: "请选择未来的时间。",
  weekdays: "工作日 {time}", daily: "每天 {time}",
  monday: "每周一 {time}", local: "本地时间", custom: "自定义",
  minute: "每分钟", minutes: "每 {n} 分钟", hour: "每小时", hours: "每 {n} 小时",
  second: "每秒", seconds: "每 {n} 秒",
  fields: ["分钟", "小时", "日期", "月份", "星期"],
  once: "单次", cron: "Cron", interval: "间隔",
  auto: "自动", new: "新建", existing: "已有",
  fromRoom: "定时发送", createdFromRoom: "定时任务已创建。", viewSchedules: "查看定时任务", dismissNotice: "关闭提示",
};

export const scheduleMessages = { en, "zh-CN": zh } satisfies Record<ResolvedLocale, typeof en>;

export function useScheduleMessages() {
  const { resolvedLocale: locale } = usePreferences();
  return { locale, t: scheduleMessages[locale] };
}

export function withCount(template: string, n: number) {
  return template.replace("{n}", String(n));
}
