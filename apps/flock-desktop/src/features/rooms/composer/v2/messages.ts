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
  modelLoading: string;
  modelUnsupported: string;
  modelMultiHarnessHint: string;
  modelNotDetected: string;
  modelSearchRealPlaceholder: string;
  recipientsAllOption: string;
  recipientsAllHint: string;
  recipientsPickerTitle: string;
  workspaceSelectPeerHint: string;
  workspaceLoading: string;
  workspaceNoneForPeers: string;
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
  worktreeReuseArtifacts: string;
  worktreeReuseArtifactsHintUnix: string;
  worktreeReuseArtifactsHintWindows: string;
  worktreeName: string;
  worktreeNameRequired: string;
  worktreeBranch: string;
  worktreeRepoRoot: string;
  worktreeDestination: string;
  worktreeAccessDenied: string;
  worktreeAbsolutePath: string;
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
  modelEmpty: "No matching models for this harness.",
  modelLoading: "Loading models from harness…",
  modelUnsupported: "Model switching is not supported for this harness.",
  modelMultiHarnessHint: "Target a single harness via @ to choose a specific model.",
  modelNotDetected: "No models detected for this harness; default model will be used.",
  modelSearchRealPlaceholder: "Filter available models…",
  recipientsAllOption: "All room members",
  recipientsAllHint: "Send to every agent in this room",
  recipientsPickerTitle: "Recipients",
  workspaceSelectPeerHint: "Select an agent first to load its workspaces (defaults to unbound).",
  workspaceLoading: "Loading workspaces…",
  workspaceNoneForPeers: "No known workspaces for selected agent(s); leaving unbound.",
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
  worktreeReuseArtifacts: "Copy build artifacts (target / node_modules)",
  worktreeReuseArtifactsHintUnix: "Uses APFS clonefile / reflink when available.",
  worktreeReuseArtifactsHintWindows: "Off by default on Windows to avoid full byte-copy of large folders.",
  worktreeName: "Worktree name",
  worktreeNameRequired: "Enter a worktree name to enable isolation.",
  worktreeBranch: "Branch (optional)",
  worktreeRepoRoot: "Repository root (optional)",
  worktreeDestination: "Worktree destination (optional)",
  worktreeAccessDenied: "Access denied (Windows error 5). Check write access to the repository’s .git directory and the destination parent. Try a new path outside the repository under a writable folder.",
  worktreeAbsolutePath: "Enter an absolute path to a new directory outside the repository.",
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
  modelEmpty: "当前软件下无匹配模型。",
  modelLoading: "正在读取该软件可用模型…",
  modelUnsupported: "当前软件不支持切换模型。",
  modelMultiHarnessHint: "多端群发时请先通过 @ 指定单个软件再切换模型。",
  modelNotDetected: "未检测到该软件的可用模型，将使用默认模型。",
  modelSearchRealPlaceholder: "筛选当前软件可用模型…",
  recipientsAllOption: "全员（房间内所有成员）",
  recipientsAllHint: "发送给当前房间内全部 Agent",
  recipientsPickerTitle: "选择收件人",
  workspaceSelectPeerHint: "先选择软件/Agent 以加载其工作区，不选则默认不绑定工作区。",
  workspaceLoading: "正在读取所选软件的工作区…",
  workspaceNoneForPeers: "所选软件暂无历史工作区，将默认不绑定。",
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
  worktreeReuseArtifacts: "复制构建产物（target / node_modules）",
  worktreeReuseArtifactsHintUnix: "macOS / Linux 默认启用零拷贝 CoW（clonefile / reflink）。",
  worktreeReuseArtifactsHintWindows: "Windows 无 CoW，默认关闭避免全量深拷贝数 GB 产物。",
  worktreeName: "Worktree 名称",
  worktreeNameRequired: "请输入 Worktree 名称以启用隔离。",
  worktreeBranch: "分支（可选）",
  worktreeRepoRoot: "仓库根目录（可选）",
  worktreeDestination: "Worktree 目标目录（可选）",
  worktreeAccessDenied: "Windows 拒绝访问（错误 5）。请检查仓库 .git 目录和目标父目录的写入权限，也可以在仓库外的可写位置指定一个尚不存在的目标目录。",
  worktreeAbsolutePath: "请填写仓库外尚不存在的目录的绝对路径。",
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
