import type { DeliveryStatus, RequestStatus } from "@/types";
import type { StopStatus } from "./roomCoord";

export interface TimelineV2Labels {
  control: {
    title: Record<"stop" | "pause" | "resume", string>;
    confirm: Record<"stop" | "pause" | "resume", string>;
    done: Record<"stop" | "pause" | "resume", string>;
    cancel: string; close: string; known: string; changed: string; pending: string; waiting: string; lastAction: string;
    status: Record<DeliveryStatus, string>;
    stopStatus: Record<StopStatus, string>;
  };
  human: {
    readOnly: string; enable: string; saved: string; message: string; admin: string;
    single: string; all: string; mention_only: string; strategy: string; automatic: string;
    recipients: string; preview: string; confirm: string; edit: string; changed: string;
    attach: string; remove: string; busy: string; failed: string;
  };
  messages: string;
  emptyTitle: string;
  emptyHint: string;
  loading: string;
  refreshing: string;
  offline: string;
  retry: string;
  stale: string;
  located: string;
  missing: string;
  legacyMissing: string;
  unsupportedLookup: string;
  supplement: string;
  searchCurrentChannel: string;
  channelOutsideHistory: string;
  limited: string;
  older: string;
  historyRange: string;
  direction: {
    unknown: string; none: string; replyTo: string; actionFor: string;
    pendingFor: string; claimedNow: string; claimed: string; unclaimed: string;
    required: string; yes: string; no: string; request: string; turn: string;
    noReceipt: string; noProjection: string;
    quote: string; source: string;
    stage: Record<"unknown" | RequestStatus, string>;
  };
  closeHit: string;
  copyMessage: string;
  copied: string;
  copyFailed: string;
  copySession: string;
  copiedSession: string;
  openInApp: string;
  reply: string;
  usageLabel: string;
  usageEstimatedPrefix: string;
  usageUnit: string;
  expandMessage: string;
  collapseMessage: string;
  statusRunning: string;
  statusCompleted: string;
  statusFailed: string;
  statusDelivering: string;
  expandCard: string;
  collapseCard: string;
  expandAll: string;
  collapseAll: string;
  viewSwitchAria: string;
  viewBoard: string;
  viewChat: string;
  board: {
    canvasAria: string;
    stepCount: string;
    nodeCount: string;
    turnCount: string;
    singleTurn: string;
    sessionTag: string;
    emptyTitle: string;
    emptyHint: string;
    statusSent: string;
    zoomIn: string;
    zoomOut: string;
    zoomReset: string;
    zoomFit: string;
    hint: string;
    upstream: string;
    downstream: string;
    jumpHint: string;
    deliveryPending: string;
    firstSpeaker: string;
    inferredLink: string;
  };
  scrollToBottom: string;
  newMessages: string;
  attachments: string;
  previewImage: string;
  closePreview: string;
  openAttachment: string;
  filePreview: string;
  searchToggle: string;
  searchPlaceholder: string;
  searchAllRooms: string;
  searchCurrentRoom: string;
  searchScope: string;
  searchSubmit: string;
  searchClear: string;
  searchEmpty: string;
  searchResults: string;
  searchLocate: string;
  searchRemovedRoom: string;
  workRecord: {
    pillLabel: string;
    liveLabel: string;
    oneStep: string;
    steps: string;
    thinking: string;
    streamingThinking: string;
    toolCall: string;
    toolResult: string;
    input: string;
    output: string;
    empty: string;
    unavailable: string;
    invalid: string;
    loading: string;
    failed: string;
    complete: string;
    running: string;
    noResult: string;
    emptyValue: string;
  };
  unknownSender: string;
  systemSender: string;
  today: string;
  yesterday: string;
  diagnostics: string;
  actionFailed: string;
}

export const timelineV2Labels: Record<"en" | "zh-CN", TimelineV2Labels> = {
  en: {
    control: {
      title: { stop: "Stop request", pause: "Pause room", resume: "Resume room" },
      confirm: { stop: "Confirm stop", pause: "Confirm pause", resume: "Confirm resume" },
      done: { stop: "Stop requested", pause: "Room paused", resume: "Room resumed" },
      cancel: "Cancel", close: "Close", pending: "Requesting…", waiting: "Awaiting stop confirmation",
      lastAction: "Last local action",
      known: "Known targets and deliveries. Unloaded history may include more.",
      changed: "Affected targets changed. Review the updated list before confirming.",
      status: { queued: "Queued", waiting_idle: "Waiting for idle", debouncing: "Debouncing",
        dispatched: "Dispatched", remote_waiting: "Waiting remotely", delivered: "Delivered",
        failed: "Failed", cancelled: "Cancelled" },
      stopStatus: { unconfirmed: "Stop unconfirmed", stopped: "Stopped", already_failed: "Already failed", already_received: "Already received" },
    },
    human: {
      readOnly: "Read only", enable: "Enable interaction", saved: "Unsent draft",
      message: "Message", admin: "Requires an online administrator and an active room.",
      single: "Single", all: "All", mention_only: "Mentions only", strategy: "Reply strategy",
      automatic: "From @mention or quote", recipients: "Recipients", preview: "Preview",
      confirm: "Confirm send", edit: "Edit", changed: "Room or recipients changed. Preview again.",
      attach: "Attach file", remove: "Remove", busy: "Working…", failed: "Could not confirm. Preview again to retry.",
    },
    messages: "Room messages",
    emptyTitle: "No messages yet",
    emptyHint: "Enable interaction in this room to compose a message.",
    loading: "Loading messages…",
    refreshing: "Refreshing…",
    offline: "Hub is offline or asleep. Changes are temporarily disabled.",
    retry: "Retry",
    stale: "The previous results may be out of date.",
    located: "Highlighted matching message",
    missing: "Message not found in the available history.",
    limited: "Only the matching message is available. Its context could not be loaded.",
    older: "Load earlier messages",
    historyRange: "This Hub only returns up to the latest {limit} messages per read.",
    direction: {
      unknown: "Unknown", none: "None", replyTo: "Reply to", actionFor: "Action for",
      pendingFor: "Pending delivery to", claimedNow: "Claimed now", claimed: "Yes", unclaimed: "No",
      required: "Your action", yes: "Required", no: "Not required", request: "Request", turn: "Turn",
      noReceipt: "No receipt available", noProjection: "Direction missing from history",
      quote: "Direct quote", source: "Source",
      stage: { unknown: "Request status unknown", stopped: "Request stopped", pending_answer: "Awaiting answer",
        pending_summary: "Awaiting summary", delivered: "Request delivered", partial_success: "Request partially delivered",
        failed: "Request failed", unconfirmed: "Request outcome unconfirmed" },
    },
    supplement: "Supplement request", searchCurrentChannel: "This channel",
    unsupportedLookup: "This Hub could not locate the original message by ID.",
    legacyMissing: "This message is outside the latest 500 messages.",
    channelOutsideHistory: "The loaded history contains no messages from this channel.",
    closeHit: "Back to timeline",
    copyMessage: "Copy",
    copied: "Copied",
    copyFailed: "Could not copy to clipboard.",
    copySession: "Copy session ID",
    copiedSession: "Session ID copied",
    openInApp: "Open in app",
    reply: "Reply",
    usageLabel: "Usage",
    usageEstimatedPrefix: "~",
    usageUnit: "tok",
    expandMessage: "Show all {lines} lines",
    collapseMessage: "Collapse",
    statusRunning: "Running",
    statusCompleted: "Completed",
    statusFailed: "Failed",
    statusDelivering: "Delivering",
    expandCard: "Expand",
    collapseCard: "Collapse",
    expandAll: "Expand all",
    collapseAll: "Collapse all",
    viewSwitchAria: "Switch room view",
    viewBoard: "Board",
    viewChat: "Chat",
    board: {
      canvasAria: "Conversation flow graph",
      stepCount: "{count} steps",
      nodeCount: "{count} nodes",
      turnCount: "{count} msgs",
      singleTurn: "1 msg",
      sessionTag: "Session #{index}",
      emptyTitle: "No flow steps yet",
      emptyHint: "The flow will appear here when the room has messages.",
      statusSent: "Sent",
      zoomIn: "Zoom in",
      zoomOut: "Zoom out",
      zoomReset: "Reset zoom",
      zoomFit: "Fit to view",
      hint: "Drag to pan · Scroll wheel to zoom · Click any step to open in chat",
      upstream: "Upstream",
      downstream: "Downstream",
      jumpHint: "Click to open in chat",
      deliveryPending: "Waiting for reply…",
      firstSpeaker: "First visible sender",
      inferredLink: "Inferred from timing",
    },
    scrollToBottom: "Jump to latest",
    newMessages: "{count} new",
    attachments: "Attachments",
    previewImage: "View full image",
    closePreview: "Close preview",
    openAttachment: "Open attachment",
    filePreview: "Text preview",
    searchToggle: "Search",
    searchPlaceholder: "Search messages…",
    searchAllRooms: "All rooms",
    searchCurrentRoom: "Current room",
    searchScope: "Search scope",
    searchSubmit: "Search",
    searchClear: "Clear",
    searchEmpty: "No messages match “{query}”.",
    searchResults: "{count} matches",
    searchLocate: "Jump to message",
    searchRemovedRoom: "Removed room",
    workRecord: {
      pillLabel: "Work record",
      liveLabel: "Working…",
      oneStep: "1 step",
      steps: "{count} steps",
      thinking: "Thinking",
      streamingThinking: "Thinking…",
      toolCall: "Tool call",
      toolResult: "Tool result",
      input: "Input",
      output: "Output",
      empty: "No recorded steps.",
      unavailable: "Work record unavailable.",
      invalid: "Work record data is malformed.",
      loading: "Loading work record…",
      failed: "Failed",
      complete: "Done",
      running: "Running",
      noResult: "No result",
      emptyValue: "(empty)",
    },
    unknownSender: "Unknown sender",
    systemSender: "System",
    today: "Today",
    yesterday: "Yesterday",
    diagnostics: "Delivery details",
    actionFailed: "Action failed. Please check the status and retry.",
  },
  "zh-CN": {
    control: {
      title: { stop: "停止请求", pause: "暂停房间", resume: "恢复房间" },
      confirm: { stop: "确认停止", pause: "确认暂停", resume: "确认恢复" },
      done: { stop: "已请求停止", pause: "房间已暂停", resume: "房间已恢复" },
      cancel: "取消", close: "关闭", pending: "请求中…", waiting: "等待停止回执",
      lastAction: "本机上次操作",
      known: "以下为已知目标与投递，未加载的历史可能还包含其他目标。",
      changed: "影响范围已变动，请核对最新名单后再次确认。",
      status: { queued: "已排队", waiting_idle: "等待空闲", debouncing: "防抖等待",
        dispatched: "已派发", remote_waiting: "远端等待", delivered: "已送达",
        failed: "失败", cancelled: "已取消" },
      stopStatus: { unconfirmed: "停止待确认", stopped: "已停止", already_failed: "此前已失败", already_received: "此前已签收" },
    },
    human: {
      readOnly: "只读", enable: "开启交互", saved: "有未发送草稿",
      message: "消息", admin: "需管理员在线且房间未归档。",
      single: "单人", all: "全部", mention_only: "仅 @ 成员", strategy: "回复策略",
      automatic: "按 @ 或引用选择", recipients: "接收成员", preview: "预览",
      confirm: "确认发送", edit: "返回编辑", changed: "房间成员或目标已变动，请重新预览确认。",
      attach: "添加附件", remove: "移除", busy: "处理中…", failed: "未能确认，请重新预览后重试。",
    },
    messages: "房间消息",
    emptyTitle: "暂无消息",
    emptyHint: "开启本房间交互后即可编写消息。",
    loading: "正在加载消息…",
    refreshing: "正在刷新…",
    offline: "中心离线或休眠中，暂不可操作。",
    retry: "重试",
    stale: "上次的结果可能已过期。",
    located: "已高亮定位匹配消息",
    missing: "可用历史中找不到该消息。",
    limited: "仅显示命中的消息，无法加载其上下文。",
    older: "加载更早消息",
    historyRange: "此 Hub 单次仅返回最近 {limit} 条以内的消息。",
    direction: {
      unknown: "未知", none: "无", replyTo: "期待回复给", actionFor: "待行动成员",
      pendingFor: "待投递成员", claimedNow: "本次领取", claimed: "是", unclaimed: "否",
      required: "你是否需要行动", yes: "需要", no: "无需", request: "请求", turn: "轮次",
      noReceipt: "暂无投递记录", noProjection: "历史记录缺少方向信息",
      quote: "直接引用", source: "来源",
      stage: { unknown: "请求状态未知", stopped: "请求已停止", pending_answer: "待回答", pending_summary: "待汇总",
        delivered: "已交付", partial_success: "请求部分交付", failed: "请求失败", unconfirmed: "请求结果未确认" },
    },
    supplement: "补充本请求", searchCurrentChannel: "当前频道",
    unsupportedLookup: "此 Hub 无法按 ID 定位原消息。",
    legacyMissing: "最近 500 条消息中找不到该消息。",
    channelOutsideHistory: "已加载的历史记录中没有该频道的消息。",
    closeHit: "返回时间线",
    copyMessage: "复制",
    copied: "已复制",
    copyFailed: "无法复制到剪贴板。",
    copySession: "复制会话 ID",
    copiedSession: "已复制会话 ID",
    openInApp: "打开原端",
    reply: "回复",
    usageLabel: "用量",
    usageEstimatedPrefix: "~",
    usageUnit: "tok",
    expandMessage: "展开全部 {lines} 行",
    collapseMessage: "收起",
    statusRunning: "运行中",
    statusCompleted: "已完成",
    statusFailed: "报错",
    statusDelivering: "投递中",
    expandCard: "展开",
    collapseCard: "收起",
    expandAll: "全部展开",
    collapseAll: "全部收起",
    viewSwitchAria: "切换房间视图",
    viewBoard: "面板",
    viewChat: "对话",
    board: {
      canvasAria: "对话流程图",
      stepCount: "共 {count} 步",
      nodeCount: "共 {count} 个节点",
      turnCount: "{count} 条",
      singleTurn: "1 条",
      sessionTag: "新会话 #{index}",
      emptyTitle: "暂无协作流程",
      emptyHint: "房间产生消息后，将在此显示协作流程。",
      statusSent: "已发送",
      zoomIn: "放大",
      zoomOut: "缩小",
      zoomReset: "重置缩放",
      zoomFit: "自适应画布",
      hint: "拖动平移 · 滚轮缩放 · 点击节点跳转到对应对话",
      upstream: "上游",
      downstream: "下游",
      jumpHint: "点击跳转对话",
      deliveryPending: "等待回复…",
      firstSpeaker: "最早发言",
      inferredLink: "按时间推测",
    },
    scrollToBottom: "回到底部",
    newMessages: "{count} 条新消息",
    attachments: "附件",
    previewImage: "点击查看大图",
    closePreview: "关闭预览",
    openAttachment: "打开附件",
    filePreview: "内容预览",
    searchToggle: "搜索",
    searchPlaceholder: "搜索消息…",
    searchAllRooms: "全部房间",
    searchCurrentRoom: "当前房间",
    searchScope: "搜索范围",
    searchSubmit: "搜索",
    searchClear: "清除",
    searchEmpty: "没有找到匹配「{query}」的消息。",
    searchResults: "找到 {count} 条结果",
    searchLocate: "跳转至消息",
    searchRemovedRoom: "房间已移除",
    workRecord: {
      pillLabel: "工作记录",
      liveLabel: "执行中…",
      oneStep: "1 步",
      steps: "{count} 步",
      thinking: "思考",
      streamingThinking: "思考中…",
      toolCall: "工具调用",
      toolResult: "工具结果",
      input: "输入",
      output: "输出",
      empty: "暂无工作记录。",
      unavailable: "工作记录不可用。",
      invalid: "工作记录数据异常。",
      loading: "正在加载工作记录…",
      failed: "失败",
      complete: "完成",
      running: "运行中",
      noResult: "无结果",
      emptyValue: "（空）",
    },
    unknownSender: "未知发信人",
    systemSender: "系统",
    today: "今天",
    yesterday: "昨天",
    diagnostics: "投递详情",
    actionFailed: "操作失败，请核实状态后重试。",
  },
};

export function getTimelineV2Labels(locale: string): TimelineV2Labels {
  return locale.startsWith("zh") ? timelineV2Labels["zh-CN"] : timelineV2Labels.en;
}
