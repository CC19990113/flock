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
  renameLabel: string;
  renameSave: string;
  renameCancel: string;
  renameHint: string;
  participantsTitle: string;
  addParticipant: string;
  selectPeerPlaceholder: string;
  removeParticipant: string;
  unrestrictedMembers: string;
  emptyMembers: string;
  lastMemberHint: string;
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
    renameLabel: "Room title",
    renameSave: "Save",
    renameCancel: "Cancel",
    renameHint: "Click to rename",
    participantsTitle: "Participants",
    addParticipant: "Add",
    selectPeerPlaceholder: "Select agent…",
    removeParticipant: "Remove",
    unrestrictedMembers: "All online agents can join.",
    emptyMembers: "No members configured.",
    lastMemberHint: "Cannot remove the last participant.",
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
    renameLabel: "房间标题",
    renameSave: "保存",
    renameCancel: "取消",
    renameHint: "点击修改标题",
    participantsTitle: "参与者",
    addParticipant: "添加",
    selectPeerPlaceholder: "选择 Agent…",
    removeParticipant: "移除",
    unrestrictedMembers: "未限制房间参与者。",
    emptyMembers: "暂无参与者。",
    lastMemberHint: "不能移除最后一名参与者。",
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
