export interface SidebarMessages {
  searchPlaceholder: string;
  searchClear: string;
  newRoom: string;
  newRoomInWorkspace: string;
  pinnedGroup: string;
  generalWorkspace: string;
  archivedGroup: string;
  expandGroup: string;
  collapseGroup: string;
  pinRoom: string;
  unpinRoom: string;
  archiveRoom: string;
  unarchiveRoom: string;
  deleteRoom: string;
  deleteRoomTitle: string;
  deleteRoomConfirm: string;
  cancel: string;
  settings: string;
  settingsTitle: string;
  roomCount: string;
  emptyActive: string;
  emptySearch: string;
  staleResults: string;
  retry: string;
  loading: string;
  statusApproval: string;
  statusError: string;
  statusRunning: string;
  statusIdle: string;
  agentOverflow: string;
  noAgents: string;
  offlineTooltip: string;
  sidebarAriaLabel: string;
  roomsListAriaLabel: string;
  untitledRoom: string;
  justNow: string;
  minutesAgo: string;
  hoursAgo: string;
  daysAgo: string;
}

export const sidebarMessages: Record<"en" | "zh-CN", SidebarMessages> = {
  en: {
    searchPlaceholder: "Search conversations…",
    searchClear: "Clear search",
    newRoom: "New chat",
    newRoomInWorkspace: "New chat in {name}",
    pinnedGroup: "Pinned",
    generalWorkspace: "General",
    archivedGroup: "Archived",
    expandGroup: "Expand {name}",
    collapseGroup: "Collapse {name}",
    pinRoom: "Pin conversation",
    unpinRoom: "Unpin conversation",
    archiveRoom: "Archive conversation",
    unarchiveRoom: "Restore conversation",
    deleteRoom: "Delete conversation",
    deleteRoomTitle: "Delete conversation?",
    deleteRoomConfirm: "Delete “{title}” and its history? This cannot be undone.",
    cancel: "Cancel",
    settings: "Settings",
    settingsTitle: "Open Settings Center",
    roomCount: "{count}",
    emptyActive: "No conversations yet",
    emptySearch: "No matching conversations",
    staleResults: "Showing cached rooms.",
    retry: "Retry",
    loading: "Loading rooms…",
    statusApproval: "Approval needed",
    statusError: "Delivery failed",
    statusRunning: "Running",
    statusIdle: "Idle / Ready",
    agentOverflow: "+{count}",
    noAgents: "No agents",
    offlineTooltip: "Hub is offline or asleep",
    sidebarAriaLabel: "Conversations",
    roomsListAriaLabel: "Conversations grouped by workspace",
    untitledRoom: "Untitled chat",
    justNow: "now",
    minutesAgo: "{n}m",
    hoursAgo: "{n}h",
    daysAgo: "{n}d",
  },
  "zh-CN": {
    searchPlaceholder: "搜索对话…",
    searchClear: "清除搜索",
    newRoom: "新建对话",
    newRoomInWorkspace: "在 {name} 中新建对话",
    pinnedGroup: "已置顶",
    generalWorkspace: "通用",
    archivedGroup: "已归档",
    expandGroup: "展开 {name}",
    collapseGroup: "折叠 {name}",
    pinRoom: "置顶对话",
    unpinRoom: "取消置顶",
    archiveRoom: "归档对话",
    unarchiveRoom: "取消归档",
    deleteRoom: "删除对话",
    deleteRoomTitle: "确认删除房间？",
    deleteRoomConfirm: "确定永久删除「{title}」及其消息记录吗？此操作无法撤销。",
    cancel: "取消",
    settings: "设置",
    settingsTitle: "打开设置中心",
    roomCount: "{count}",
    emptyActive: "暂无对话",
    emptySearch: "未找到匹配的对话",
    staleResults: "当前显示缓存列表。",
    retry: "重试",
    loading: "正在加载房间…",
    statusApproval: "需批准",
    statusError: "报错",
    statusRunning: "运行中",
    statusIdle: "已就绪",
    agentOverflow: "+{count}",
    noAgents: "未指定 Agent",
    offlineTooltip: "中心离线或休眠中",
    sidebarAriaLabel: "对话列表",
    roomsListAriaLabel: "按工作区分组的对话列表",
    untitledRoom: "未命名对话",
    justNow: "刚刚",
    minutesAgo: "{n}分钟",
    hoursAgo: "{n}小时",
    daysAgo: "{n}天",
  },
};

export function getSidebarMessages(locale: string): SidebarMessages {
  return locale.startsWith("zh") ? sidebarMessages["zh-CN"] : sidebarMessages.en;
}
