export interface OverviewMessages {
  pinOverview: string;
  unpinOverview: string;
  overviewTitle: string;
  roomIdLabel: string;
  copyRoomId: string;
  copiedRoomId: string;
  copyFailed: string;
  statusSummary: string;
  messagesCount: string;
  pendingApprovalsCount: string;
  activeDeliveriesCount: string;
  usageTitle: string;
  usageTotalLabel: string;
  usageEmpty: string;
  usageInput: string;
  usageOutput: string;
  usageCacheRead: string;
  usageCacheWrite: string;
  usageUnit: string;
  usageEstimatedHint: string;
  usageMessagesCount: string;
  renameLabel: string;
  renameSave: string;
  renameCancel: string;
  renameHint: string;
  participantsTitle: string;
  addParticipant: string;
  selectPeerPlaceholder: string;
  removeParticipant: string;
  confirmRemoval: string;
  unrestrictedMembers: string;
  emptyMembers: string;
  lastMemberHint: string;
  defaultModelLabel: string;
  editMemberModelAria: string;
  participantsDialogTitle: string;
  participantsDialogDescription: string;
  participantsSearchPlaceholder: string;
  participantsEmptySearch: string;
  participantsSelectedCount: string;
  participantsSave: string;
  participantsSaving: string;
  participantsOfflineBadge: string;
  participantsModelLoading: string;
  participantsModelUnsupported: string;
  participantsModelNone: string;
  participantsModelPlaceholder: string;
  workspaceReadOnlyTitle: string;
  workspaceReadOnlyHint: string;
  workspaceCwd: string;
  workspaceWorktree: string;
  workspaceUnset: string;
  cloudOptInTitle: string;
  cloudOptInWarning: string;
  cloudOptInOrphanBadge: string;
  cloudOptInSaved: string;
  cloudOptInFailed: string;
  cloudOptInAllow: string;
  cloudOptInConfirm: string;
  cloudOptInToggleAria: string;
  linkedGoalTitle: string;
  viewGoal: string;
  goalProgress: string;
  archiveRoom: string;
  unarchiveRoom: string;
  deleteRoom: string;
  deleteRoomTitle: string;
  deleteRoomConfirm: string;
  cancel: string;
  offlineHint: string;
  actionFailed: string;
  searchToggle: string;
  closeOverview: string;
}

export const overviewMessages: Record<"en" | "zh-CN", OverviewMessages> = {
  en: {
    pinOverview: "Pin room overview",
    unpinOverview: "Unpin room overview",
    overviewTitle: "Room overview",
    roomIdLabel: "Room ID",
    copyRoomId: "Copy room ID",
    copiedRoomId: "Copied",
    copyFailed: "Could not copy",
    statusSummary: "Status",
    messagesCount: "{count} messages",
    pendingApprovalsCount: "{count} pending",
    activeDeliveriesCount: "{count} running",
    usageTitle: "Token usage",
    usageTotalLabel: "Total",
    usageEmpty: "No usage yet",
    usageInput: "Input",
    usageOutput: "Output",
    usageCacheRead: "Cache read",
    usageCacheWrite: "Cache write",
    usageUnit: "tok",
    usageEstimatedHint: "{count} est.",
    usageMessagesCount: "{count} msgs",
    renameLabel: "Room title",
    renameSave: "Save",
    renameCancel: "Cancel",
    renameHint: "Click to rename",
    participantsTitle: "Participants",
    addParticipant: "Add",
    selectPeerPlaceholder: "Select agent…",
    removeParticipant: "Remove",
    confirmRemoval: "Remove {members} from this room?",
    unrestrictedMembers: "All online agents can join.",
    emptyMembers: "No members configured.",
    lastMemberHint: "Cannot remove the last participant.",
    defaultModelLabel: "Default model",
    editMemberModelAria: "Change model for @{peer}",
    participantsDialogTitle: "Manage participants & models",
    participantsDialogDescription: "Select room agents and optionally assign a model to each participant.",
    participantsSearchPlaceholder: "Search agents…",
    participantsEmptySearch: "No matching agents",
    participantsSelectedCount: "{count} selected",
    participantsSave: "Save",
    participantsSaving: "Saving…",
    participantsOfflineBadge: "offline",
    participantsModelLoading: "Loading models…",
    participantsModelUnsupported: "Model override unsupported",
    participantsModelNone: "No models detected",
    participantsModelPlaceholder: "Default model",
    workspaceReadOnlyTitle: "Workspace (read-only)",
    workspaceReadOnlyHint: "Bound at creation time.",
    workspaceCwd: "Directory",
    workspaceWorktree: "Worktree",
    workspaceUnset: "General (not bound to a workspace)",
    cloudOptInTitle: "Cloud Opt-In",
    cloudOptInWarning: "Messages in this room will be sent to external cloud peers.",
    cloudOptInOrphanBadge: "detached",
    cloudOptInSaved: "Cloud opt-in saved.",
    cloudOptInFailed: "Failed to save cloud opt-in: {error}",
    cloudOptInAllow: "Allow",
    cloudOptInConfirm: "Allow @{peer} to receive messages from “{room}” in the cloud?",
    cloudOptInToggleAria: "Allow cloud peer @{peer} in this room",
    linkedGoalTitle: "Linked goal",
    viewGoal: "View goal",
    goalProgress: "{done}/{total} done",
    archiveRoom: "Archive",
    unarchiveRoom: "Restore",
    deleteRoom: "Delete",
    deleteRoomTitle: "Delete room?",
    deleteRoomConfirm: "Delete “{title}” and its history? This cannot be undone.",
    cancel: "Cancel",
    offlineHint: "Hub is offline or asleep. Editing is disabled.",
    actionFailed: "Action failed. Please try again.",
    searchToggle: "Search messages",
    closeOverview: "Close overview",
  },
  "zh-CN": {
    pinOverview: "固钉概览面板",
    unpinOverview: "取消固钉概览面板",
    overviewTitle: "房间概览",
    roomIdLabel: "房间 ID",
    copyRoomId: "复制房间 ID",
    copiedRoomId: "已复制",
    copyFailed: "复制失败",
    statusSummary: "状态摘要",
    messagesCount: "{count} 条消息",
    pendingApprovalsCount: "{count} 项待批",
    activeDeliveriesCount: "{count} 项投递中",
    usageTitle: "Token 统计",
    usageTotalLabel: "总用量",
    usageEmpty: "暂无用量",
    usageInput: "输入",
    usageOutput: "输出",
    usageCacheRead: "缓存读取",
    usageCacheWrite: "缓存写入",
    usageUnit: "tok",
    usageEstimatedHint: "含 {count} 条估算",
    usageMessagesCount: "{count} 条",
    renameLabel: "房间标题",
    renameSave: "保存",
    renameCancel: "取消",
    renameHint: "点击修改标题",
    participantsTitle: "参与者",
    addParticipant: "添加",
    selectPeerPlaceholder: "选择 Agent…",
    removeParticipant: "移除",
    confirmRemoval: "确定要从当前房间移除 {members} 吗？",
    unrestrictedMembers: "未限制房间参与者。",
    emptyMembers: "暂无参与者。",
    lastMemberHint: "不能移除最后一名参与者。",
    defaultModelLabel: "默认模型",
    editMemberModelAria: "修改 @{peer} 的模型",
    participantsDialogTitle: "管理参与者与模型",
    participantsDialogDescription: "勾选房间参与者，并可为每个参与者指定默认模型。",
    participantsSearchPlaceholder: "搜索 Agent…",
    participantsEmptySearch: "未找到匹配的 Agent",
    participantsSelectedCount: "已选 {count}",
    participantsSave: "保存",
    participantsSaving: "保存中…",
    participantsOfflineBadge: "离线",
    participantsModelLoading: "加载模型中…",
    participantsModelUnsupported: "不支持切换模型",
    participantsModelNone: "未检测到可用模型",
    participantsModelPlaceholder: "默认模型",
    workspaceReadOnlyTitle: "工作区（只读）",
    workspaceReadOnlyHint: "工作区在创建房间时绑定，不可变更。",
    workspaceCwd: "目录",
    workspaceWorktree: "Worktree",
    workspaceUnset: "通用（未绑定工作区目录）",
    cloudOptInTitle: "云端 Opt-In",
    cloudOptInWarning: "开启后此房间消息将发送至外部云端节点。",
    cloudOptInOrphanBadge: "已离群",
    cloudOptInSaved: "云端授权已保存。",
    cloudOptInFailed: "保存云端授权失败：{error}",
    cloudOptInAllow: "允许",
    cloudOptInConfirm: "允许 @{peer} 在云端接收「{room}」的消息？",
    cloudOptInToggleAria: "允许云端节点 @{peer} 接收此房间消息",
    linkedGoalTitle: "关联 Goal",
    viewGoal: "查看 Goal",
    goalProgress: "已完成 {done}/{total}",
    archiveRoom: "归档",
    unarchiveRoom: "取消归档",
    deleteRoom: "删除",
    deleteRoomTitle: "确认删除房间？",
    deleteRoomConfirm: "确定永久删除「{title}」及其消息记录吗？此操作无法撤销。",
    cancel: "取消",
    offlineHint: "中心离线或休眠中，暂不可编辑。",
    actionFailed: "操作失败，请稍后重试。",
    searchToggle: "搜索消息",
    closeOverview: "关闭概览",
  },
};

export function getOverviewMessages(locale: string): OverviewMessages {
  return locale.startsWith("zh") ? overviewMessages["zh-CN"] : overviewMessages.en;
}
