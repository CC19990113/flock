export type ComposerV2Locale = "zh" | "en";

export interface ComposerV2Messages {
  placeholder: string;
  send: string;
  sending: string;
  recipients: string;
  allMembers: string;
  noRecipients: string;
  clearTargets: string;
  mentionRoomMembers: string;
  mentionOnlinePeers: string;
  mentionOtherPeers: string;
  mentionNoMatches: string;
  mentionLabel: string;
  online: string;
  busy: string;
  offline: string;
  reply: string;
  cancelReply: string;
  attachFile: string;
  dropToUpload: string;
  uploading: string;
  uploadFailed: string;
  uploadTooLarge: string;
  uploadUnavailable: string;
  removeAttachment: string;
  retryUpload: string;
  waitForUploads: string;
  sessionStrategy: string;
  strategyAuto: string;
  strategyAutoHint: string;
  strategyExisting: string;
  strategyExistingHint: string;
  strategyNew: string;
  strategyNewHint: string;
  sessionLabel: string;
  noSessions: string;
  sessionTitleOptional: string;
  modelSelector: string;
  modelDefault: string;
  modelSearchPlaceholder: string;
  modelUseCustom: string;
  modelClear: string;
  modelCustomErrorDash: string;
  modelCustomErrorControl: string;
  modelEmpty: string;
  deliveriesSending: string;
  deliveriesIssue: string;
  deliveriesDismiss: string;
  deliveriesQueued: string;
  deliveriesWaiting: string;
  deliveriesDispatched: string;
  deliveriesFailed: string;
  deliveriesExpand: string;
  deliveriesCollapse: string;
  sendError: string;
  newRoom: string;
  newRoomDescription: string;
  roomTitle: string;
  roomTitlePlaceholder: string;
  members: string;
  membersPlaceholder: string;
  membersSearch: string;
  membersRequired: string;
  workspace: string;
  workspaceGeneral: string;
  workspaceCustomPlaceholder: string;
  worktreeToggle: string;
  worktreeHint: string;
  worktreeName: string;
  worktreeNameRequired: string;
  worktreeBranch: string;
  worktreeRepoRoot: string;
  firstMessage: string;
  firstMessagePlaceholder: string;
  createRoom: string;
  cancel: string;
  createError: string;
  noPeers: string;
}

const en: ComposerV2Messages = {
  placeholder: "Message agents… (@ to mention, Enter to send, Shift+Enter for newline)",
  send: "Send",
  sending: "Sending…",
  recipients: "Recipients",
  allMembers: "All members",
  noRecipients: "No eligible recipients",
  clearTargets: "Reset to room",
  mentionRoomMembers: "Room members",
  mentionOnlinePeers: "Online agents",
  mentionOtherPeers: "Other agents",
  mentionNoMatches: "No matching agents",
  mentionLabel: "Mention an agent",
  online: "Online",
  busy: "Busy",
  offline: "Offline",
  reply: "Replying to",
  cancelReply: "Cancel reply",
  attachFile: "Upload file or paste image",
  dropToUpload: "Drop files to attach",
  uploading: "Uploading…",
  uploadFailed: "Upload failed",
  uploadTooLarge: "File exceeds 20 MB limit.",
  uploadUnavailable: "File upload is not configured for this room.",
  removeAttachment: "Remove attachment",
  retryUpload: "Retry upload",
  waitForUploads: "Waiting for uploads to finish before sending.",
  sessionStrategy: "Session",
  strategyAuto: "Auto",
  strategyAutoHint: "Reuse active session or start one automatically",
  strategyExisting: "Existing",
  strategyExistingHint: "Continue a specific existing session",
  strategyNew: "New session",
  strategyNewHint: "Start a fresh session in this room workspace",
  sessionLabel: "Target session",
  noSessions: "No sessions available",
  sessionTitleOptional: "Session title (optional)",
  modelSelector: "Model",
  modelDefault: "Default model",
  modelSearchPlaceholder: "Search or type custom model ID…",
  modelUseCustom: "Use custom model",
  modelClear: "Reset to default",
  modelCustomErrorDash: "Model ID cannot start with \"-\".",
  modelCustomErrorControl: "Model ID cannot contain control characters.",
  modelEmpty: "No preset matches. Press Enter to use your custom ID.",
  deliveriesSending: "Sending",
  deliveriesIssue: "Delivery failed",
  deliveriesDismiss: "Dismiss",
  deliveriesQueued: "queued",
  deliveriesWaiting: "waiting",
  deliveriesDispatched: "dispatched",
  deliveriesFailed: "failed",
  deliveriesExpand: "Show deliveries",
  deliveriesCollapse: "Hide deliveries",
  sendError: "Message could not be sent.",
  newRoom: "New room",
  newRoomDescription: "Pick initial agents and an optional workspace for this conversation.",
  roomTitle: "Room title",
  roomTitlePlaceholder: "Optional title…",
  members: "Agents",
  membersPlaceholder: "Select at least one agent…",
  membersSearch: "Search agents…",
  membersRequired: "Select at least one agent to create a room.",
  workspace: "Workspace",
  workspaceGeneral: "General (unbound)",
  workspaceCustomPlaceholder: "Select or enter workspace path…",
  worktreeToggle: "Create isolated Worktree",
  worktreeHint: "Creates a lightweight flock_worktree bound to this new room.",
  worktreeName: "Worktree name",
  worktreeNameRequired: "Enter a worktree name to enable isolation.",
  worktreeBranch: "Branch (optional)",
  worktreeRepoRoot: "Repository root (optional)",
  firstMessage: "Opening message (optional)",
  firstMessagePlaceholder: "Kick off the conversation…",
  createRoom: "Create room",
  cancel: "Cancel",
  createError: "Room could not be created.",
  noPeers: "No agents available.",
};

const zh: ComposerV2Messages = {
  placeholder: "发消息给 Agent…（输入 @ 提及，Enter 发送，Shift+Enter 换行）",
  send: "发送",
  sending: "发送中…",
  recipients: "收件人",
  allMembers: "全员",
  noRecipients: "没有可用收件人",
  clearTargets: "恢复为全员",
  mentionRoomMembers: "当前房间成员",
  mentionOnlinePeers: "其他在线 Agent",
  mentionOtherPeers: "其他 Agent",
  mentionNoMatches: "无匹配 Agent",
  mentionLabel: "选择 Agent 提及",
  online: "在线",
  busy: "运行中",
  offline: "离线",
  reply: "回复",
  cancelReply: "取消回复",
  attachFile: "上传文件或粘贴图片",
  dropToUpload: "松开上传文件",
  uploading: "上传中…",
  uploadFailed: "上传失败",
  uploadTooLarge: "文件超过 20 MB 上限。",
  uploadUnavailable: "当前房间未启用文件上传。",
  removeAttachment: "移除附件",
  retryUpload: "重试上传",
  waitForUploads: "请等待附件上传完成后发送。",
  sessionStrategy: "会话",
  strategyAuto: "自动",
  strategyAutoHint: "自动复用活跃会话或新建",
  strategyExisting: "复用",
  strategyExistingHint: "继续指定的已有会话",
  strategyNew: "新会话",
  strategyNewHint: "在当前房间工作区开启新会话",
  sessionLabel: "目标会话",
  noSessions: "暂无可用会话",
  sessionTitleOptional: "会话标题（可选）",
  modelSelector: "模型",
  modelDefault: "默认模型",
  modelSearchPlaceholder: "搜索或输入自定义 model ID…",
  modelUseCustom: "使用自定义模型",
  modelClear: "恢复默认模型",
  modelCustomErrorDash: "模型 ID 不能以 \"-\" 开头。",
  modelCustomErrorControl: "模型 ID 不能包含控制字符。",
  modelEmpty: "无预设匹配，按 Enter 直接使用自定义 ID。",
  deliveriesSending: "投递中",
  deliveriesIssue: "投递失败",
  deliveriesDismiss: "关闭提示",
  deliveriesQueued: "排队",
  deliveriesWaiting: "等待",
  deliveriesDispatched: "已派发",
  deliveriesFailed: "失败",
  deliveriesExpand: "展开投递列表",
  deliveriesCollapse: "收起投递列表",
  sendError: "消息发送失败。",
  newRoom: "新建房间",
  newRoomDescription: "选择初始协作 Agent，并可为新对话指定工作区。",
  roomTitle: "房间标题",
  roomTitlePlaceholder: "可选标题…",
  members: "初始成员",
  membersPlaceholder: "至少选择一名 Agent…",
  membersSearch: "搜索 Agent…",
  membersRequired: "请至少选择一名 Agent 后再创建房间。",
  workspace: "工作区",
  workspaceGeneral: "通用（未绑定）",
  workspaceCustomPlaceholder: "选择或输入工作区路径…",
  worktreeToggle: "创建独立 Worktree",
  worktreeHint: "为此新房间创建轻量 flock_worktree 隔离环境。",
  worktreeName: "Worktree 名称",
  worktreeNameRequired: "请输入 Worktree 名称以启用隔离。",
  worktreeBranch: "分支（可选）",
  worktreeRepoRoot: "仓库根目录（可选）",
  firstMessage: "首条消息（可选）",
  firstMessagePlaceholder: "输入开场消息…",
  createRoom: "创建房间",
  cancel: "取消",
  createError: "房间创建失败。",
  noPeers: "暂无可用 Agent。",
};

export function getComposerV2Messages(locale: ComposerV2Locale = "en"): ComposerV2Messages {
  return locale === "zh" ? zh : en;
}
