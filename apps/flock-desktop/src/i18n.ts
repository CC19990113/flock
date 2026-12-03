import type { DeliveryStatus, RunState } from "./types";
import type {
  FontFamilyId,
  FontSizeId,
  MonoFamilyId,
  ResolvedLocale,
} from "./preferences";

export interface Messages {
  app: {
    brandFallbackSub: string;
    navConsole: string;
    navPreferences: string;
    tabs: {
      rooms: { nav: string; title: string; subtitle: string };
      roster: { nav: string; title: string; subtitle: string };
      harnesses: { nav: string; title: string; subtitle: string };
      activity: { nav: string; title: string; subtitle: string };
      settings: { nav: string; title: string; subtitle: string };
    };
    daemonOnline: string;
    daemonPaused: string;
    daemonOffline: string;
    daemonMeta: string;
    hideToMenuBar: string;
    onlineCount: string;
    queuedCount: string;
    killSwitchTooltip: string;
    resumeDeliveries: string;
    pauseDeliveries: string;
    connectingTitle: string;
    offlineTitle: string;
    offlineDescBefore: string;
    offlineDescMiddle: string;
    offlineDescAfter: string;
    retry: string;
    killSwitchBannerTitle: string;
    killSwitchBannerDesc: string;
    resumeNow: string;
  };
  rooms: {
    roomsHeading: string;
    newRoomTitle: string;
    newRoomBtn: string;
    defaultRoomSub: string;
    newBadge: string;
    roomFallbackTitle: string;
    roomMeta: string;
    roomMetaSingular: string;
    killSwitchPill: string;
    approvalBlocked: string;
    emptyTitle: string;
    emptyDescPrefix: string;
    emptyDescOr: string;
    emptyDescSuffix: string;
    humanSender: string;
    hopBadge: string;
    streaming: string;
    routeTo: string;
    strategyAria: string;
    strategyAuto: string;
    strategyNew: string;
    strategyExisting: string;
    sessionAria: string;
    chooseSession: string;
    composerPlaceholder: string;
    send: string;
    sending: string;
    deliveryTooltipError: string;
    deliveryTooltipAttempts: string;
    deliveryStatus: Record<DeliveryStatus, string>;
  };
  roster: {
    peersHeading: string;
    addBtn: string;
    peerSubStats: string;
    emptyTitle: string;
    emptyDesc: string;
    newPeerTitle: string;
    deleteBtn: string;
    saveBtn: string;
    savingBtn: string;
    savedFeedback: string;
    peerIdLabel: string;
    peerIdPlaceholder: string;
    displayNameLabel: string;
    displayNamePlaceholder: string;
    descriptionLabel: string;
    descriptionPlaceholder: string;
    capabilitiesLabel: string;
    removeCapabilityAria: string;
    capabilityPlaceholder: string;
    addTagBtn: string;
    permissionsHeading: string;
    canBeCalledTitle: string;
    canBeCalledDesc: string;
    canInitiateTitle: string;
    canInitiateDesc: string;
    allowNewSessionTitle: string;
    allowNewSessionDesc: string;
    allowReuseSessionTitle: string;
    allowReuseSessionDesc: string;
    maxHopsLabel: string;
    debounceLabel: string;
    allowedCallersLabel: string;
    allowedCallersPlaceholder: string;
  };
  harnesses: {
    headerTitle: string;
    headerDesc: string;
    refresh: string;
    doctor: string;
    previewDiffAll: string;
    applyAll: string;
    rollbackAll: string;
    restartRequired: string;
    restartAntigravity: string;
    restartDsh: string;
    dismiss: string;
    phase2Badge: string;
    installedBadge: string;
    notDetectedBadge: string;
    appliedBadge: string;
    notAppliedBadge: string;
    runningBadge: string;
    noDetails: string;
    dryRunDiff: string;
    apply: string;
    rollback: string;
    doctorReportTitle: string;
    close: string;
    colStatus: string;
    colCheck: string;
    colTarget: string;
    colDetails: string;
    pass: string;
    fail: string;
    previewTitleApply: string;
    previewTitleRollback: string;
    closeDiffAria: string;
    changesPending: string;
    upToDate: string;
    requiresRestart: string;
    noByteChanges: string;
    cancel: string;
    confirmApply: string;
    confirmRollback: string;
  };
  activity: {
    sessionsHeading: string;
    refresh: string;
    emptySessions: string;
    colState: string;
    colPeer: string;
    colSessionId: string;
    colTitleSummary: string;
    colWorkspace: string;
    colUpdated: string;
    untitledSession: string;
    deliveryQueueHeading: string;
    pendingOnly: string;
    emptyPending: string;
    emptyDeliveries: string;
    colStatus: string;
    colRoute: string;
    colRoomSession: string;
    colAttempts: string;
    colAction: string;
    roomPrefix: string;
    sessionPrefix: string;
    cancel: string;
    cancelling: string;
    runState: Record<RunState, string>;
    deliveryStatus: Record<DeliveryStatus, string>;
  };
  settings: {
    appearanceTitle: string;
    appearanceDesc: string;
    currentResolvedPrefix: string;
    themeNames: {
      system: string;
      light: string;
      dark: string;
    };
    themeDescs: {
      system: string;
      light: string;
      dark: string;
    };
    typographyTitle: string;
    typographyDesc: string;
    interfaceFontLabel: string;
    monoFontLabel: string;
    fontSizeLabel: string;
    fontFamilies: Record<FontFamilyId, { name: string; desc: string; specimen: string }>;
    monoFamilies: Record<MonoFamilyId, { name: string; desc: string; specimen: string }>;
    fontSizes: Record<FontSizeId, { label: string; px: string }>;
    livePreviewLabel: string;
    previewSender: string;
    previewSession: string;
    previewTime: string;
    previewBody: string;
    previewDelivery: string;
    languageTitle: string;
    languageDesc: string;
    languageSystem: string;
    languageZh: string;
    languageEn: string;
    languageActiveHint: string;
    languageResolvedZh: string;
    languageResolvedEn: string;
    zeroInterferenceTitle: string;
    zeroInterferenceDesc: string;
    resetDefaults: string;
  };
}

const EN_MESSAGES: Messages = {
  app: {
    brandFallbackSub: "Agent Bus",
    navConsole: "Console",
    navPreferences: "Preferences",
    tabs: {
      rooms: {
        nav: "Live Rooms",
        title: "Live Rooms",
        subtitle: "Real-time multi-agent routing, streaming & busy-aware delivery",
      },
      roster: {
        nav: "Roster & Profiles",
        title: "Roster & Profiles",
        subtitle: "Communication capabilities, session policies & hop guardrails",
      },
      harnesses: {
        nav: "Harnesses",
        title: "Harnesses",
        subtitle: "Zero-interference plugin detection, dry-run diff & rollback",
      },
      activity: {
        nav: "Activity & Sessions",
        title: "Activity & Sessions",
        subtitle: "Live peer run states & queued delivery lifecycle",
      },
      settings: {
        nav: "Settings",
        title: "Settings",
        subtitle: "Appearance theme, typography & interface language",
      },
    },
    daemonOnline: "flockd · Online",
    daemonPaused: "flockd · Paused",
    daemonOffline: "flockd · Offline",
    daemonMeta: "pid {pid} · up {uptime}",
    hideToMenuBar: "Hide to Menu Bar",
    onlineCount: "{online}/{total} Online",
    queuedCount: "{count} Queued",
    killSwitchTooltip: "Global Kill Switch — pause or resume all queued deliveries",
    resumeDeliveries: "Resume Deliveries",
    pauseDeliveries: "Kill Switch: Pause",
    connectingTitle: "Connecting to flockd...",
    offlineTitle: "flockd offline",
    offlineDescBefore: "Waiting for daemon at",
    offlineDescMiddle: "Start with",
    offlineDescAfter: "if not auto-launched.",
    retry: "Retry",
    killSwitchBannerTitle: "Global Kill Switch Active:",
    killSwitchBannerDesc:
      "Autonomous routing and queued deliveries are paused until resumed.",
    resumeNow: "Resume Now",
  },
  rooms: {
    roomsHeading: "Rooms ({count})",
    newRoomTitle: "Start a new conversation room",
    newRoomBtn: "New",
    defaultRoomSub: "Send a message to begin",
    newBadge: "New",
    roomFallbackTitle: "Room: {id}",
    roomMeta: "room_id: {id} · {count} messages",
    roomMetaSingular: "room_id: {id} · {count} message",
    killSwitchPill: "Kill Switch Active — Deliveries Queued",
    approvalBlocked: "Approval Blocked:",
    emptyTitle: "No messages in this room yet",
    emptyDescPrefix: "Mention",
    emptyDescOr: "or",
    emptyDescSuffix:
      "below to route a message through Flock's Busy-Aware Delivery Queue.",
    humanSender: "Human",
    hopBadge: "hop #{count}",
    streaming: "Streaming...",
    routeTo: "Route to:",
    strategyAria: "Session routing strategy",
    strategyAuto: "Session: Auto",
    strategyNew: "Session: New",
    strategyExisting: "Session: Existing",
    sessionAria: "Select target session",
    chooseSession: "Choose session...",
    composerPlaceholder:
      "Write a message with @antigravity or @dsh (Cmd+Enter to send)...",
    send: "Send",
    sending: "Sending...",
    deliveryTooltipError: "Error: {error}",
    deliveryTooltipAttempts: "Attempts: {attempts}",
    deliveryStatus: {
      queued: "Queued",
      waiting_idle: "WaitingIdle",
      debouncing: "Debouncing",
      dispatched: "Dispatched",
      delivered: "Delivered",
      failed: "Failed",
      cancelled: "Cancelled",
    },
  },
  roster: {
    peersHeading: "Peers ({count})",
    addBtn: "Add",
    peerSubStats: "{sessions} sess · {queued} q",
    emptyTitle: "Select a peer to configure routing",
    emptyDesc:
      "Flock manages peer identity, capabilities, and delivery permissions only.",
    newPeerTitle: "New Peer Profile",
    deleteBtn: "Delete",
    saveBtn: "Save Profile",
    savingBtn: "Saving...",
    savedFeedback: "Saved profile for @{id}.",
    peerIdLabel: "Peer ID",
    peerIdPlaceholder: "e.g. antigravity or remote-worker",
    displayNameLabel: "Display Name",
    displayNamePlaceholder: "Human-readable name",
    descriptionLabel: "Description",
    descriptionPlaceholder: "What this peer handles in the flock",
    capabilitiesLabel: "Capability Tags",
    removeCapabilityAria: "Remove {cap}",
    capabilityPlaceholder: "Add capability tag (e.g. rust, review, terminal)",
    addTagBtn: "Add Tag",
    permissionsHeading: "Communication Permissions & Queue Guardrails",
    canBeCalledTitle: "Can Be Called",
    canBeCalledDesc: "Allow other peers to route messages here",
    canInitiateTitle: "Can Initiate",
    canInitiateDesc: "Allow this peer to send outbound messages",
    allowNewSessionTitle: "Allow New Session",
    allowNewSessionDesc: "Permit spawning fresh sessions on demand",
    allowReuseSessionTitle: "Allow Reuse Session",
    allowReuseSessionDesc: "Permit injecting into existing idle sessions",
    maxHopsLabel: "Max Autonomous Hops",
    debounceLabel: "Idle Debounce (ms)",
    allowedCallersLabel:
      "Allowed Callers (comma-separated peer IDs; leave empty for any)",
    allowedCallersPlaceholder: "e.g. antigravity, dsh, human",
  },
  harnesses: {
    headerTitle: "Harness Detection & Zero-Interference Installer",
    headerDesc:
      "Installs communication plugins only — never modifies harness settings, keys, or existing configurations.",
    refresh: "Refresh",
    doctor: "Doctor",
    previewDiffAll: "Preview Diff (All)",
    applyAll: "Apply All",
    rollbackAll: "Rollback All",
    restartRequired: "Restart Required",
    restartAntigravity:
      "Antigravity plugin files updated. Reload the Antigravity window if the Flock MCP server does not appear automatically.",
    restartDsh:
      "DeepSeek Harness (DSH Desktop) patch updated. Please restart DeepSeek Harness Desktop so it loads the dsh-plugin-flock bundle.",
    dismiss: "Dismiss",
    phase2Badge: "Phase 2 Preview",
    installedBadge: "Installed",
    notDetectedBadge: "Not Detected",
    appliedBadge: "Applied",
    notAppliedBadge: "Not Applied",
    runningBadge: "Running",
    noDetails: "No additional details",
    dryRunDiff: "Dry-Run Diff",
    apply: "Apply",
    rollback: "Rollback",
    doctorReportTitle: "Harness Doctor Report",
    close: "Close",
    colStatus: "Status",
    colCheck: "Check",
    colTarget: "Target",
    colDetails: "Details",
    pass: "PASS",
    fail: "FAIL",
    previewTitleApply: "Dry-Run Apply Preview —",
    previewTitleRollback: "Dry-Run Rollback Preview —",
    closeDiffAria: "Close diff preview",
    changesPending: "Changes Pending",
    upToDate: "Already Up To Date",
    requiresRestart: "Requires Harness Restart",
    noByteChanges: "(No file byte changes)",
    cancel: "Cancel",
    confirmApply: "Confirm & Apply",
    confirmRollback: "Confirm Rollback",
  },
  activity: {
    sessionsHeading: "Live Peer Sessions ({count})",
    refresh: "Refresh",
    emptySessions: "No active peer sessions reported yet.",
    colState: "State",
    colPeer: "Peer",
    colSessionId: "Session ID",
    colTitleSummary: "Title / Summary",
    colWorkspace: "Workspace",
    colUpdated: "Updated",
    untitledSession: "Untitled session",
    deliveryQueueHeading: "Delivery Queue ({count})",
    pendingOnly: "Pending only",
    emptyPending: "No pending deliveries.",
    emptyDeliveries: "No deliveries recorded yet.",
    colStatus: "Status",
    colRoute: "Route",
    colRoomSession: "Room / Target Session",
    colAttempts: "Attempts",
    colAction: "Action",
    roomPrefix: "room:",
    sessionPrefix: "session:",
    cancel: "Cancel",
    cancelling: "Cancelling...",
    runState: {
      idle: "IDLE",
      busy: "BUSY",
      waiting_approval: "WaitingApproval",
      offline: "Offline",
    },
    deliveryStatus: {
      queued: "Queued",
      waiting_idle: "WaitingIdle",
      debouncing: "Debouncing",
      dispatched: "Dispatched",
      delivered: "Delivered",
      failed: "Failed",
      cancelled: "Cancelled",
    },
  },
  settings: {
    appearanceTitle: "Appearance & Theme",
    appearanceDesc:
      "Choose how Flock Desktop looks. Syncs automatically with macOS native window appearance.",
    currentResolvedPrefix: "Currently active:",
    themeNames: {
      system: "Follow System",
      light: "Light",
      dark: "Dark",
    },
    themeDescs: {
      system: "Match macOS appearance automatically",
      light: "Crisp daylight surfaces & subtle borders",
      dark: "Low-glare charcoal canvas for night work",
    },
    typographyTitle: "Typography & Scale",
    typographyDesc:
      "Customize UI typeface, monospace font for session IDs & diffs, and overall text size.",
    interfaceFontLabel: "Interface Font",
    monoFontLabel: "Monospace Font",
    fontSizeLabel: "Text Size",
    fontFamilies: {
      system: {
        name: "System Default",
        desc: "SF Pro / PingFang SC",
        specimen: "Flock 协作总线 Aa Bb 123",
      },
      humanist: {
        name: "Humanist Sans",
        desc: "Avenir Next / PingFang SC",
        specimen: "Flock 协作总线 Aa Bb 123",
      },
      serif: {
        name: "Editorial Serif",
        desc: "New York / Songti SC",
        specimen: "Flock 协作总线 Aa Bb 123",
      },
      mono: {
        name: "Full Monospace",
        desc: "SF Mono / Terminal UI",
        specimen: "Flock 协作总线 Aa Bb 123",
      },
    },
    monoFamilies: {
      sf_mono: {
        name: "SF Mono",
        desc: "macOS native monospace",
        specimen: "room-a7f2 · 127.0.0.1:47200",
      },
      jetbrains: {
        name: "JetBrains Mono",
        desc: "Tall x-height coding font",
        specimen: "room-a7f2 · 127.0.0.1:47200",
      },
      fira: {
        name: "Fira Code",
        desc: "Clean technical ligatures",
        specimen: "room-a7f2 · 127.0.0.1:47200",
      },
      menlo: {
        name: "Menlo",
        desc: "Classic macOS terminal font",
        specimen: "room-a7f2 · 127.0.0.1:47200",
      },
    },
    fontSizes: {
      sm: { label: "Compact", px: "12px" },
      md: { label: "Standard", px: "13px" },
      lg: { label: "Comfortable", px: "14px" },
      xl: { label: "Large", px: "15px" },
    },
    livePreviewLabel: "Live Preview",
    previewSender: "antigravity",
    previewSession: "sess-09f4a2",
    previewTime: "17:12:08",
    previewBody:
      "Routing verified via 127.0.0.1:47200/mcp — waiting 2s idle debounce before injecting into @dsh.",
    previewDelivery: "→ dsh: Delivered",
    languageTitle: "Language",
    languageDesc:
      "Applies immediately to the desktop console and the macOS menu bar tray menu.",
    languageSystem: "Follow System",
    languageZh: "简体中文",
    languageEn: "English",
    languageActiveHint: "Active language:",
    languageResolvedZh: "简体中文 (zh-CN)",
    languageResolvedEn: "English (en)",
    zeroInterferenceTitle: "Local Desktop Preferences Only",
    zeroInterferenceDesc:
      "Stored locally for Flock Desktop UI — never reads or modifies any harness model, provider, or config.",
    resetDefaults: "Reset to Defaults",
  },
};

const ZH_MESSAGES: Messages = {
  app: {
    brandFallbackSub: "智能体通信总线",
    navConsole: "控制台",
    navPreferences: "偏好设置",
    tabs: {
      rooms: {
        nav: "实时房间",
        title: "实时房间",
        subtitle: "跨 harness 实时路由、流式输出与空闲防抖投递",
      },
      roster: {
        nav: "节点名录",
        title: "节点名录与配置",
        subtitle: "通信能力标签、会话策略与自治跳数护栏",
      },
      harnesses: {
        nav: "接入管理",
        title: "Harness 接入",
        subtitle: "零侵入插件检测、Dry-Run Diff 预览与一键回滚",
      },
      activity: {
        nav: "状态与队列",
        title: "活跃会话与投递队列",
        subtitle: "实时 peer 运行状态与排队消息生命周期",
      },
      settings: {
        nav: "设置",
        title: "设置",
        subtitle: "外观主题、界面字体与显示语言",
      },
    },
    daemonOnline: "flockd · 在线",
    daemonPaused: "flockd · 已暂停",
    daemonOffline: "flockd · 离线",
    daemonMeta: "pid {pid} · 运行 {uptime}",
    hideToMenuBar: "收起到菜单栏",
    onlineCount: "{online}/{total} 在线",
    queuedCount: "{count} 排队中",
    killSwitchTooltip: "全局熔断开关 — 暂停或恢复全部排队投递",
    resumeDeliveries: "恢复全部投递",
    pauseDeliveries: "熔断：暂停投递",
    connectingTitle: "正在连接 flockd...",
    offlineTitle: "flockd 已离线",
    offlineDescBefore: "正在等待守护进程上线：",
    offlineDescMiddle: "如未自动拉起，请执行",
    offlineDescAfter: "启动。",
    retry: "重试",
    killSwitchBannerTitle: "全局熔断已开启：",
    killSwitchBannerDesc: "自治路由与队列投递已全部暂停，直到手动恢复。",
    resumeNow: "立即恢复",
  },
  rooms: {
    roomsHeading: "房间 ({count})",
    newRoomTitle: "新建对话房间",
    newRoomBtn: "新建",
    defaultRoomSub: "发送一条消息即可开始",
    newBadge: "新建",
    roomFallbackTitle: "房间：{id}",
    roomMeta: "room_id: {id} · 共 {count} 条消息",
    roomMetaSingular: "room_id: {id} · 共 {count} 条消息",
    killSwitchPill: "熔断开启中 — 消息已暂存队列",
    approvalBlocked: "等待人工审批：",
    emptyTitle: "当前房间暂无消息",
    emptyDescPrefix: "在下方输入",
    emptyDescOr: "或",
    emptyDescSuffix: "即可通过 Flock 空闲防抖队列投递给对应端。",
    humanSender: "Human",
    hopBadge: "第 {count} 跳",
    streaming: "流式输出中...",
    routeTo: "路由目标：",
    strategyAria: "会话路由策略",
    strategyAuto: "会话：自动选择",
    strategyNew: "会话：新建窗口",
    strategyExisting: "会话：复用已有",
    sessionAria: "选择目标会话",
    chooseSession: "选择会话...",
    composerPlaceholder:
      "输入消息并 @antigravity 或 @dsh（Cmd+Enter 发送）...",
    send: "发送",
    sending: "发送中...",
    deliveryTooltipError: "错误：{error}",
    deliveryTooltipAttempts: "尝试次数：{attempts}",
    deliveryStatus: {
      queued: "已入队",
      waiting_idle: "等待空闲",
      debouncing: "防抖合并中",
      dispatched: "已派发",
      delivered: "已送达",
      failed: "失败",
      cancelled: "已取消",
    },
  },
  roster: {
    peersHeading: "节点 ({count})",
    addBtn: "新增",
    peerSubStats: "{sessions} 会话 · {queued} 队列",
    emptyTitle: "选择一个节点以配置路由",
    emptyDesc: "Flock 仅管理节点身份、能力标签与通信投递权限。",
    newPeerTitle: "新建节点配置",
    deleteBtn: "删除",
    saveBtn: "保存配置",
    savingBtn: "保存中...",
    savedFeedback: "已保存 @{id} 的通信配置。",
    peerIdLabel: "Peer ID",
    peerIdPlaceholder: "例如 antigravity 或 remote-worker",
    displayNameLabel: "显示名称",
    displayNamePlaceholder: "便于识别的名称",
    descriptionLabel: "节点描述",
    descriptionPlaceholder: "该节点在协作网络中负责的任务",
    capabilitiesLabel: "能力标签",
    removeCapabilityAria: "移除 {cap}",
    capabilityPlaceholder: "添加能力标签（如 rust、review、terminal）",
    addTagBtn: "添加标签",
    permissionsHeading: "通信权限与队列护栏",
    canBeCalledTitle: "允许被调用",
    canBeCalledDesc: "允许其他节点向此节点路由消息",
    canInitiateTitle: "允许主动发起",
    canInitiateDesc: "允许此节点向外发送跨端消息",
    allowNewSessionTitle: "允许新建会话",
    allowNewSessionDesc: "允许按需在目标端创建新会话",
    allowReuseSessionTitle: "允许复用会话",
    allowReuseSessionDesc: "允许注入到空闲的现有会话中",
    maxHopsLabel: "最大自治跳数",
    debounceLabel: "空闲防抖时长 (ms)",
    allowedCallersLabel: "允许的调用方（逗号分隔 peer ID，留空表示不限）",
    allowedCallersPlaceholder: "例如 antigravity, dsh, human",
  },
  harnesses: {
    headerTitle: "Harness 检测与零侵入安装器",
    headerDesc:
      "仅安装通信插件 — 绝不修改目标端的模型、API Key、代理或现有配置文件。",
    refresh: "刷新",
    doctor: "诊断",
    previewDiffAll: "预览全部 Diff",
    applyAll: "全部应用",
    rollbackAll: "全部回滚",
    restartRequired: "需要重启生效",
    restartAntigravity:
      "Antigravity 插件已更新。如果未自动出现 Flock MCP 服务，请重载 Antigravity 窗口。",
    restartDsh:
      "DeepSeek Harness (DSH Desktop) 补丁已更新。请重启 DSH Desktop 以加载 dsh-plugin-flock。",
    dismiss: "知道了",
    phase2Badge: "Phase 2 规划",
    installedBadge: "已安装",
    notDetectedBadge: "未检测到",
    appliedBadge: "已接入",
    notAppliedBadge: "未接入",
    runningBadge: "运行中",
    noDetails: "暂无详细信息",
    dryRunDiff: "预览 Diff",
    apply: "应用接入",
    rollback: "回滚",
    doctorReportTitle: "Harness 诊断报告",
    close: "关闭",
    colStatus: "状态",
    colCheck: "检查项",
    colTarget: "目标",
    colDetails: "详情",
    pass: "通过",
    fail: "异常",
    previewTitleApply: "Dry-Run 应用预览 —",
    previewTitleRollback: "Dry-Run 回滚预览 —",
    closeDiffAria: "关闭 Diff 预览",
    changesPending: "有待应用变更",
    upToDate: "已是最新状态",
    requiresRestart: "应用后需重启目标端",
    noByteChanges: "（无文件字节变更）",
    cancel: "取消",
    confirmApply: "确认并应用",
    confirmRollback: "确认回滚",
  },
  activity: {
    sessionsHeading: "活跃节点会话 ({count})",
    refresh: "刷新",
    emptySessions: "暂未上报活跃会话。",
    colState: "状态",
    colPeer: "节点",
    colSessionId: "会话 ID",
    colTitleSummary: "标题 / 摘要",
    colWorkspace: "工作区",
    colUpdated: "更新时间",
    untitledSession: "未命名会话",
    deliveryQueueHeading: "投递队列 ({count})",
    pendingOnly: "仅看排队中",
    emptyPending: "当前没有排队中的投递。",
    emptyDeliveries: "暂无投递记录。",
    colStatus: "状态",
    colRoute: "路由路径",
    colRoomSession: "房间 / 目标会话",
    colAttempts: "重试",
    colAction: "操作",
    roomPrefix: "room:",
    sessionPrefix: "session:",
    cancel: "取消",
    cancelling: "取消中...",
    runState: {
      idle: "空闲",
      busy: "运行中",
      waiting_approval: "等待审批",
      offline: "离线",
    },
    deliveryStatus: {
      queued: "已入队",
      waiting_idle: "等待空闲",
      debouncing: "防抖合并中",
      dispatched: "已派发",
      delivered: "已送达",
      failed: "失败",
      cancelled: "已取消",
    },
  },
  settings: {
    appearanceTitle: "外观与主题",
    appearanceDesc: "选择 Flock Desktop 的配色外观，并同步 macOS 原生窗口主题。",
    currentResolvedPrefix: "当前生效：",
    themeNames: {
      system: "跟随系统",
      light: "浅色模式",
      dark: "深色模式",
    },
    themeDescs: {
      system: "自动匹配 macOS 系统外观",
      light: "明亮通透的日间桌面风格",
      dark: "低眩光深炭灰夜间工作界面",
    },
    typographyTitle: "字体与字号缩放",
    typographyDesc: "独立配置界面主字体、会话 ID / Diff 等宽字体以及全局基础字号。",
    interfaceFontLabel: "界面字体",
    monoFontLabel: "等宽代码字体",
    fontSizeLabel: "字号大小",
    fontFamilies: {
      system: {
        name: "系统默认",
        desc: "SF Pro / 苹方",
        specimen: "Flock 协作总线 Aa Bb 123",
      },
      humanist: {
        name: "人文无衬线",
        desc: "Avenir Next / 苹方",
        specimen: "Flock 协作总线 Aa Bb 123",
      },
      serif: {
        name: "衬线排版",
        desc: "New York / 宋体",
        specimen: "Flock 协作总线 Aa Bb 123",
      },
      mono: {
        name: "全等宽极客风",
        desc: "SF Mono / 终端风格",
        specimen: "Flock 协作总线 Aa Bb 123",
      },
    },
    monoFamilies: {
      sf_mono: {
        name: "SF Mono",
        desc: "macOS 原生等宽字体",
        specimen: "room-a7f2 · 127.0.0.1:47200",
      },
      jetbrains: {
        name: "JetBrains Mono",
        desc: "高 x-height 开发字体",
        specimen: "room-a7f2 · 127.0.0.1:47200",
      },
      fira: {
        name: "Fira Code",
        desc: "清爽工程连字等宽",
        specimen: "room-a7f2 · 127.0.0.1:47200",
      },
      menlo: {
        name: "Menlo",
        desc: "经典 macOS 终端等宽",
        specimen: "room-a7f2 · 127.0.0.1:47200",
      },
    },
    fontSizes: {
      sm: { label: "紧凑", px: "12px" },
      md: { label: "标准", px: "13px" },
      lg: { label: "舒适", px: "14px" },
      xl: { label: "大号", px: "15px" },
    },
    livePreviewLabel: "实时效果预览",
    previewSender: "antigravity",
    previewSession: "sess-09f4a2",
    previewTime: "17:12:08",
    previewBody:
      "已通过 127.0.0.1:47200/mcp 完成路由校验，等待 2s 空闲防抖合并后投递至 @dsh。",
    previewDelivery: "→ dsh: 已送达",
    languageTitle: "界面语言",
    languageDesc: "立即生效于桌面控制台与 macOS 顶部菜单栏托盘菜单。",
    languageSystem: "跟随系统",
    languageZh: "简体中文",
    languageEn: "English",
    languageActiveHint: "当前使用：",
    languageResolvedZh: "简体中文 (zh-CN)",
    languageResolvedEn: "English (en)",
    zeroInterferenceTitle: "仅限本机桌面控制台偏好",
    zeroInterferenceDesc:
      "所有设置仅保存在 Flock Desktop 本地存储，绝不读取或修改任何目标端模型、Provider 或配置。",
    resetDefaults: "恢复默认设置",
  },
};

export function getMessages(locale: ResolvedLocale): Messages {
  return locale === "zh-CN" ? ZH_MESSAGES : EN_MESSAGES;
}

export function fmt(
  template: string,
  params: Record<string, string | number>
): string {
  return template.replace(/\{(\w+)\}/g, (_, key: string) =>
    key in params ? String(params[key]) : `{${key}}`
  );
}
