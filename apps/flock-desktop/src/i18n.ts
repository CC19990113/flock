import type { DeliveryStatus, HarnessKind, HarnessTarget, RunState } from "./types";
import type {
  FontFamilyId,
  FontSizeId,
  MonoFamilyId,
  ResolvedLocale,
  UiStyleId,
} from "./preferences";

export interface Messages {
  app: {
    brandFallbackSub: string;
    navConsole: string;
    navPreferences: string;
    tabs: {
      rooms: { nav: string; title: string; subtitle: string };
      sessiongraph: { nav: string; title: string; subtitle: string };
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
    syncingPill: string;
    syncingPillTooltip: string;
    collapseSidebar: string;
    expandSidebar: string;
  };
  rooms: {
    roomsHeading: string;
    roomFallbackTitle: string;
    roomMeta: string;
    roomMetaSingular: string;
    messageCount: string;
    messageCountSingular: string;
    copyRoomIdTooltip: string;
    copiedRoomIdToast: string;
    killSwitchPill: string;
    approvalBlocked: string;
    emptyTitle: string;
    humanSender: string;
    hopBadge: string;
    streaming: string;
    deliveryTooltipError: string;
    deliveryTooltipAttempts: string;
    deliveryStatus: Record<DeliveryStatus, string>;
    showArchived: string;
    showArchivedCount: string;
    archivedBadge: string;
    noActiveRooms: string;
    renameTitle: string;
    renameSave: string;
    renameCancel: string;
    archiveRoom: string;
    unarchiveRoom: string;
    deleteRoom: string;
    deleteRoomTitle: string;
    deleteRoomConfirm: string;
    cancel: string;
    searchPlaceholder: string;
    searchBtn: string;
    clearSearch: string;
    searchResultsHeading: string;
    searchEmpty: string;
    searchAllRooms: string;
    searchCurrentRoom: string;
    jumpToRoom: string;
    emptyFilteredRooms: string;
    openInApp: string;
    openInTerminalTitle: string;
    openGuiAppTitle: string;
    openedTerminalToast: string;
    openedAppCopiedToast: string;
    openedAppToast: string;
    copiedFallbackToast: string;
    copiedSessionToast: string;
    openFailedToast: string;
    workRecord: {
      toggle: string;
      liveLabel: string;
      thinking: string;
      toolCall: string;
      toolResult: string;
      loading: string;
      empty: string;
      summary: string;
      streamingThinking: string;
      runningTool: string;
      input: string;
      output: string;
    };
  };
  roster: {
    peersHeading: string;
    addBtn: string;
    peerSubStats: string;
    emptyTitle: string;
    emptyDesc: string;
    newPeerTitle: string;
    deleteBtn: string;
    deletePeerTitle: string;
    deletePeerConfirm: string;
    cancel: string;
    saveBtn: string;
    savingBtn: string;
    savedFeedback: string;
    peerIdLabel: string;
    peerIdPlaceholder: string;
    harnessKindLabel: string;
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
    allowedCallersEmpty: string;
    clearSelection: string;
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
    restartMessages: Record<HarnessTarget, string>;
    allTargetsLabel: string;
    labels: Record<HarnessKind, string>;
    shortLabels: Record<HarnessKind, string>;
    dismiss: string;
    phase2Badge: string;
    installedBadge: string;
    notDetectedBadge: string;
    appliedBadge: string;
    notAppliedBadge: string;
    runningBadge: string;
    runningGuiBadge: string;
    runningCliBadge: string;
    cliStandbyBadge: string;
    cliStandbyTooltip: string;
    waitingAppBadge: string;
    dispatchModeLabel: string;
    dispatchModes: {
      app_first: string;
      app_only: string;
      cli_only: string;
    };
    dispatchModeSaved: string;
    noDetails: string;
    dryRunDiff: string;
    viewConfig: string;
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
    previewTitleApplied: string;
    previewTitleRollback: string;
    closeDiffAria: string;
    changesPending: string;
    upToDate: string;
    requiresRestart: string;
    noByteChanges: string;
    cancel: string;
    confirmApply: string;
    confirmRollback: string;
    emptyTitle: string;
    emptyDesc: string;
    showUndetectedCount: string;
    hideUndetected: string;
    filterAll: string;
    filterRunning: string;
    filterApplied: string;
    kpiDetected: string;
    kpiApplied: string;
    kpiRunning: string;
    kpiUndetected: string;
    colHarness: string;
    colLedgerStatus: string;
    colLedgerPath: string;
    colActions: string;
    kvPath: string;
    kvBinary: string;
    kvStatus: string;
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
    retry: string;
    retrying: string;
    nextRetryAt: string;
    searchSessionsPlaceholder: string;
    workspaceFilterPlaceholder: string;
    clearFilters: string;
    runState: Record<RunState, string>;
    deliveryStatus: Record<DeliveryStatus, string>;
  };
  sessiongraph: {
    searchPlaceholder: string;
    searchBtn: string;
    searching: string;
    sourceLabel: string;
    sourceAll: string;
    sources: Record<
      "dsh" | "codex" | "antigravity" | "claude" | "opencode" | "gemini" | "flock_rooms",
      string
    >;
    workspacePlaceholder: string;
    reindexBtn: string;
    reindexing: string;
    statsIndexed: string;
    statsNotIndexed: string;
    reindexDone: string;
    resultsHeading: string;
    truncatedNote: string;
    emptyPromptTitle: string;
    emptyPromptDesc: string;
    noResults: string;
    untitledSession: string;
    setupSourcesBtn: string;
    copySessionTooltip: string;
    copiedBadge: string;
  };
  wizard: {
    title: string;
    subtitle: string;
    discoveringTitle: string;
    discoveringDesc: string;
    selectTitle: string;
    selectDesc: string;
    selectAll: string;
    clearAll: string;
    availableBadge: string;
    unavailableBadge: string;
    sessionsCount: string;
    zeroInterferenceBadge: string;
    summarySelected: string;
    skipBtn: string;
    startSyncBtn: string;
    syncingTitle: string;
    syncingSubtitle: string;
    phaseLabels: Record<string, string>;
    metricProcessed: string;
    metricEntries: string;
    metricThroughput: string;
    metricElapsed: string;
    unitSessPerSec: string;
    liveFeedTitle: string;
    liveFeedLive: string;
    liveFeedWritingHint: string;
    liveFeedEmpty: string;
    runInBgBtn: string;
    doneTitle: string;
    doneSummary: string;
    openSearchBtn: string;
    enterConsoleBtn: string;
    resyncBtn: string;
    retrySyncBtn: string;
    sourceStatus: Record<string, string>;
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
    uiStyleLabel: string;
    uiStyleDesc: string;
    colorModeLabel: string;
    uiStyles: Record<UiStyleId, { name: string; desc: string }>;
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
    sessiongraphTitle: string;
    sessiongraphDesc: string;
    setupSourcesBtn: string;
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
      sessiongraph: {
        nav: "Session History",
        title: "Cross-Harness History",
        subtitle: "Chinese bigram & BM25 search across DSH, Codex, Antigravity, Claude & Flock rooms",
      },
      roster: {
        nav: "Roster & Profiles",
        title: "Roster & Profiles",
        subtitle: "Communication capabilities, session policies & hop guardrails",
      },
      harnesses: {
        nav: "Harnesses",
        title: "Harnesses",
        subtitle: "Zero-interference plugin detection, config preview & uninstall",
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
    syncingPill: "Syncing {pct}%",
    syncingPillTooltip: "SessionGraph sync in progress — click to view live progress",
    collapseSidebar: "Collapse Sidebar",
    expandSidebar: "Expand Sidebar",
  },
  rooms: {
    roomsHeading: "Rooms ({count})",
    roomFallbackTitle: "Room: {id}",
    roomMeta: "room_id: {id} · {count} messages",
    roomMetaSingular: "room_id: {id} · {count} message",
    messageCount: "{count} messages",
    messageCountSingular: "{count} message",
    copyRoomIdTooltip: "Click to copy room ID",
    copiedRoomIdToast: "Copied room ID to clipboard",
    killSwitchPill: "Kill Switch Active — Deliveries Queued",
    approvalBlocked: "Approval Blocked:",
    emptyTitle: "Waiting for agents to collaborate",
    humanSender: "Human",
    hopBadge: "hop #{count}",
    streaming: "Streaming...",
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
    showArchived: "Show archived",
    showArchivedCount: "Show archived ({count})",
    archivedBadge: "Archived",
    noActiveRooms:
      "No active rooms. Check \"Show archived\" to view history.",
    renameTitle: "Rename room",
    renameSave: "Save",
    renameCancel: "Cancel",
    archiveRoom: "Archive",
    unarchiveRoom: "Unarchive",
    deleteRoom: "Delete",
    deleteRoomTitle: "Delete Room",
    deleteRoomConfirm: "Delete room \"{title}\" and all its messages?",
    cancel: "Cancel",
    searchPlaceholder: "Search room messages...",
    searchBtn: "Search",
    clearSearch: "Clear",
    searchResultsHeading: "Search Results ({count})",
    searchEmpty: "No messages matched \"{query}\".",
    searchAllRooms: "All rooms",
    searchCurrentRoom: "This room",
    jumpToRoom: "Open Room",
    emptyFilteredRooms: "No active rooms. Toggle \"Show archived\" to view archived rooms.",
    openInApp: "Open in App",
    openInTerminalTitle: "Open terminal and resume this session",
    openGuiAppTitle: "Activate app and copy session ID",
    openedTerminalToast: "Opened {target} in Terminal",
    openedAppCopiedToast: "Activated {target} and copied session ID",
    openedAppToast: "Activated {target}",
    copiedFallbackToast: "Copied resume command to clipboard",
    copiedSessionToast: "Copied session ID to clipboard",
    openFailedToast: "Failed to open target app",
    workRecord: {
      toggle: "Work log",
      liveLabel: "Working trace",
      thinking: "Thinking",
      toolCall: "Tool call",
      toolResult: "Tool result",
      loading: "Loading work log from source session...",
      empty: "No thinking or tool steps recorded for this turn.",
      summary: "{steps} steps",
      streamingThinking: "Thinking...",
      runningTool: "Running...",
      input: "Input",
      output: "Output",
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
    deletePeerTitle: "Delete Peer",
    deletePeerConfirm: "Delete peer \"{id}\" from the roster?",
    cancel: "Cancel",
    saveBtn: "Save Profile",
    savingBtn: "Saving...",
    savedFeedback: "Saved profile for @{id}.",
    peerIdLabel: "Peer ID",
    peerIdPlaceholder: "e.g. antigravity, claude, codex, or remote-worker",
    harnessKindLabel: "Harness Type",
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
    allowedCallersLabel: "Allowed Callers (leave empty for any)",
    allowedCallersPlaceholder: "Any peer (select peers to restrict callers)",
    allowedCallersEmpty: "No other peers available",
    clearSelection: "Clear",
  },
  harnesses: {
    headerTitle: "Harness Detection & Zero-Interference Installer",
    headerDesc:
      "Installs communication plugins only — never modifies harness settings, keys, or existing configurations.",
    refresh: "Refresh",
    doctor: "Doctor",
    previewDiffAll: "Preview Diff (All)",
    applyAll: "Apply All",
    rollbackAll: "Uninstall All",
    restartRequired: "Restart Required",
    restartAntigravity:
      "Antigravity plugin files updated. Reload the Antigravity window if the Flock MCP server does not appear automatically.",
    restartDsh:
      "DeepSeek Harness (DSH Desktop) patch updated. Please restart DeepSeek Harness Desktop so it loads the dsh-plugin-flock bundle.",
    restartMessages: {
      all: "Harness integrations updated. Reload or restart any open desktop/CLI harness sessions so they pick up the updated Flock MCP configuration.",
      antigravity:
        "Antigravity plugin files updated. Reload the Antigravity window if the Flock MCP server does not appear automatically.",
      dsh_desktop:
        "DeepSeek Harness (DSH Desktop) patch updated. Please restart DeepSeek Harness Desktop so it loads the dsh-plugin-flock bundle.",
      claude_code:
        "Claude Code MCP configuration updated (~/.claude.json). Start a new `claude` session or reload MCP servers to activate Flock.",
      codex:
        "Codex MCP configuration updated (~/.codex/config.toml). Start a new `codex` session to load the Flock MCP server.",
      open_code:
        "OpenCode MCP configuration updated (~/.config/opencode). Start a new `opencode` session to load the Flock MCP server.",
      gemini_cli:
        "Gemini CLI MCP configuration updated (~/.gemini/settings.json). Start a new `gemini` session to load the Flock MCP server.",
    },
    allTargetsLabel: "All Harnesses",
    labels: {
      antigravity: "Antigravity",
      dsh_desktop: "DSH Desktop",
      claude_code: "Claude Code",
      codex: "Codex",
      open_code: "OpenCode",
      gemini_cli: "Gemini CLI",
      remote: "Remote Peer",
    },
    shortLabels: {
      antigravity: "Antigravity",
      dsh_desktop: "DSH",
      claude_code: "Claude",
      codex: "Codex",
      open_code: "OpenCode",
      gemini_cli: "Gemini",
      remote: "Remote",
    },
    dismiss: "Dismiss",
    phase2Badge: "Phase 2 Preview",
    installedBadge: "Installed",
    notDetectedBadge: "Not Detected",
    appliedBadge: "Applied",
    notAppliedBadge: "Not Applied",
    runningBadge: "Running",
    runningGuiBadge: "App Running",
    runningCliBadge: "Terminal Running",
    cliStandbyBadge: "CLI Ready",
    cliStandbyTooltip:
      "App is preferred; falls back to Terminal automatically when App is closed",
    waitingAppBadge: "Waiting for App",
    dispatchModeLabel: "Dispatch Mode",
    dispatchModes: {
      app_first: "App First (Auto)",
      app_only: "App Only",
      cli_only: "Terminal Only",
    },
    dispatchModeSaved: "Updated {name} dispatch mode: {mode}",
    noDetails: "No additional details",
    dryRunDiff: "Dry-Run Diff",
    viewConfig: "View Config",
    apply: "Apply",
    rollback: "Uninstall",
    doctorReportTitle: "Harness Doctor Report",
    close: "Close",
    colStatus: "Status",
    colCheck: "Check",
    colTarget: "Target",
    colDetails: "Details",
    pass: "PASS",
    fail: "FAIL",
    previewTitleApply: "Dry-Run Apply Preview —",
    previewTitleApplied: "Applied Config —",
    previewTitleRollback: "Uninstall Preview —",
    closeDiffAria: "Close diff preview",
    changesPending: "Changes Pending",
    upToDate: "Already Up To Date",
    requiresRestart: "Requires Harness Restart",
    noByteChanges: "(No file byte changes)",
    cancel: "Cancel",
    confirmApply: "Confirm & Apply",
    confirmRollback: "Confirm Uninstall",
    emptyTitle: "No installed harnesses detected",
    emptyDesc:
      "Install a supported GUI, TUI, or CLI harness (Antigravity, DSH Desktop, Claude Code, Codex, OpenCode, or Gemini CLI) and click Refresh.",
    showUndetectedCount: "Show undetected ({count})",
    hideUndetected: "Hide undetected",
    filterAll: "All ({count})",
    filterRunning: "Running ({count})",
    filterApplied: "Connected ({count})",
    kpiDetected: "Detected Harnesses",
    kpiApplied: "Connected",
    kpiRunning: "Running Now",
    kpiUndetected: "Not Detected",
    colHarness: "Harness",
    colLedgerStatus: "Status",
    colLedgerPath: "Config Path & Checks",
    colActions: "Actions",
    kvPath: "Config",
    kvBinary: "Binary",
    kvStatus: "Status",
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
    retry: "Retry",
    retrying: "Retrying...",
    nextRetryAt: "Next retry: {time}",
    searchSessionsPlaceholder: "Search title, summary, or session ID...",
    workspaceFilterPlaceholder: "Filter workspace path...",
    clearFilters: "Clear",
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
  sessiongraph: {
    searchPlaceholder: "Search cross-harness history (Chinese & English supported)...",
    searchBtn: "Search",
    searching: "Searching...",
    sourceLabel: "Source",
    sourceAll: "All Sources",
    sources: {
      dsh: "DSH Desktop",
      codex: "Codex",
      antigravity: "Antigravity",
      claude: "Claude Code",
      opencode: "OpenCode",
      gemini: "Gemini CLI",
      flock_rooms: "Flock Rooms",
    },
    workspacePlaceholder: "Filter workspace path...",
    reindexBtn: "Re-index",
    reindexing: "Indexing...",
    statsIndexed: "{sessions} sessions · {entries} entries · {workspaces} workspaces · {size}",
    statsNotIndexed: "Index not built yet — click Re-index to scan local sessions.",
    reindexDone: "Indexed {discovered} files ({added} added, {updated} updated, {skipped} skipped) in {elapsed}ms.",
    resultsHeading: "{count} results (total {total})",
    truncatedNote: "Showing top matches",
    emptyPromptTitle: "Search across all your AI harness histories",
    emptyPromptDesc:
      "Find past discussions, tool calls, and decisions across DSH, Codex, Antigravity, Claude Code, and Flock rooms.",
    noResults: "No matching entries found for \"{query}\".",
    untitledSession: "Untitled session",
    setupSourcesBtn: "Setup & Sync Sources",
    copySessionTooltip: "Click to copy full session ID",
    copiedBadge: "Copied",
  },
  wizard: {
    title: "SessionGraph Setup & Live Sync",
    subtitle: "Index local AI harness histories into Flock's isolated search graph",
    discoveringTitle: "Scanning Local AI Harnesses...",
    discoveringDesc:
      "Inspecting DSH, Codex, Antigravity, Claude Code, and Flock Rooms read-only without modifying any source files.",
    selectTitle: "Choose History Sources to Index",
    selectDesc:
      "Checked sources will be indexed into ~/.config/flock/sessiongraph.db. You can reconfigure anytime.",
    selectAll: "Select All",
    clearAll: "Clear",
    availableBadge: "Detected",
    unavailableBadge: "Not Found",
    sessionsCount: "{count} sessions",
    zeroInterferenceBadge:
      "Read-only scan · writes only to ~/.config/flock/sessiongraph.db · never touches source configs",
    summarySelected: "{sources} sources selected · {sessions} sessions · {size}",
    skipBtn: "Skip for now",
    startSyncBtn: "Start Sync",
    syncingTitle: "Building SessionGraph Index",
    syncingSubtitle: "Stage: {phase}",
    phaseLabels: {
      discovering: "Discovering",
      parsing: "Parsing & Tokenizing",
      writing: "Writing SQLite Index",
      done: "Completed",
      error: "Error",
      idle: "Idle",
    },
    metricProcessed: "Processed / Total",
    metricEntries: "Indexed Entries",
    metricThroughput: "Throughput",
    metricElapsed: "Elapsed",
    unitSessPerSec: "{rate} sess/s",
    liveFeedTitle: "Live Indexing Stream",
    liveFeedLive: "LIVE",
    liveFeedWritingHint: "Committing SQLite & FTS5 index...",
    liveFeedEmpty: "Waiting for parser telemetry...",
    runInBgBtn: "Run in Background",
    doneTitle: "SessionGraph Ready",
    doneSummary:
      "Indexed {sessions} sessions ({entries} entries across {workspaces} workspaces) in {elapsed}.",
    openSearchBtn: "Open SessionGraph Search",
    enterConsoleBtn: "Enter Console",
    resyncBtn: "Reconfigure Sources",
    retrySyncBtn: "Retry Sync",
    sourceStatus: {
      pending: "Pending",
      scanning: "Scanning",
      parsing: "Parsing",
      done: "Done",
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
    uiStyleLabel: "Interface Style",
    uiStyleDesc:
      "Choose layout character and surface craft — each style adapts to both Light and Dark modes.",
    colorModeLabel: "Color Mode",
    uiStyles: {
      instrument: {
        name: "Obsidian Instrument",
        desc: "Crisp 1px borders, emerald signal accents & 3-col telemetry cards",
      },
      graphite: {
        name: "macOS Graphite",
        desc: "Pure neutral vibrancy, inverted primary CTA & 2-col cards",
      },
      ledger: {
        name: "Architectural Ledger",
        desc: "Warm stone/charcoal contrast, KPI strip & horizontal audit rows",
      },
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
    sessiongraphTitle: "SessionGraph History Sources",
    sessiongraphDesc:
      "Configure which local AI harness histories are indexed into Flock's isolated search database.",
    setupSourcesBtn: "Setup & Sync Sources",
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
      sessiongraph: {
        nav: "跨端历史检索",
        title: "跨端历史检索",
        subtitle: "支持中文二元组与 BM25 排序的 DSH、Codex、Antigravity、Claude 与 Flock 房间检索",
      },
      roster: {
        nav: "节点名录",
        title: "节点名录与配置",
        subtitle: "通信能力标签、会话策略与自治跳数护栏",
      },
      harnesses: {
        nav: "接入管理",
        title: "Harness 接入",
        subtitle: "零侵入插件检测、配置预览与一键卸载",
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
    syncingPill: "同步中 {pct}%",
    syncingPillTooltip: "SessionGraph 正在后台同步 — 点击打开实时进度",
    collapseSidebar: "折叠侧边栏",
    expandSidebar: "展开侧边栏",
  },
  rooms: {
    roomsHeading: "房间 ({count})",
    roomFallbackTitle: "房间：{id}",
    roomMeta: "room_id: {id} · 共 {count} 条消息",
    roomMetaSingular: "room_id: {id} · 共 {count} 条消息",
    messageCount: "共 {count} 条消息",
    messageCountSingular: "共 {count} 条消息",
    copyRoomIdTooltip: "点击复制房间 ID",
    copiedRoomIdToast: "已复制房间 ID 到剪贴板",
    killSwitchPill: "熔断开启中 — 消息已暂存队列",
    approvalBlocked: "等待人工审批：",
    emptyTitle: "等待 Agent 发起协作",
    humanSender: "Human",
    hopBadge: "第 {count} 跳",
    streaming: "流式输出中...",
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
    showArchived: "显示已归档",
    showArchivedCount: "显示已归档 ({count})",
    archivedBadge: "已归档",
    noActiveRooms: "暂无未归档房间，可勾选「显示已归档」查看历史。",
    renameTitle: "重命名房间",
    renameSave: "保存",
    renameCancel: "取消",
    archiveRoom: "归档",
    unarchiveRoom: "取消归档",
    deleteRoom: "删除",
    deleteRoomTitle: "删除房间",
    deleteRoomConfirm: "确定删除房间「{title}」及其全部消息吗？",
    cancel: "取消",
    searchPlaceholder: "搜索房间消息...",
    searchBtn: "搜索",
    clearSearch: "清除",
    searchResultsHeading: "搜索结果 ({count})",
    searchEmpty: "未找到匹配「{query}」的消息。",
    searchAllRooms: "全部房间",
    searchCurrentRoom: "当前房间",
    jumpToRoom: "打开房间",
    emptyFilteredRooms: "暂无活跃房间，可勾选「显示已归档」查看历史。",
    openInApp: "打开原端",
    openInTerminalTitle: "在终端恢复并进入该会话",
    openGuiAppTitle: "唤起原应用并复制会话 ID",
    openedTerminalToast: "已在终端恢复并打开 {target}",
    openedAppCopiedToast: "已唤起 {target} 并复制会话 ID",
    openedAppToast: "已唤起 {target}",
    copiedFallbackToast: "已复制恢复命令到剪贴板",
    copiedSessionToast: "已复制会话 ID 到剪贴板",
    openFailedToast: "打开原端失败",
    workRecord: {
      toggle: "工作记录",
      liveLabel: "执行轨迹",
      thinking: "思考过程",
      toolCall: "工具调用",
      toolResult: "工具返回",
      loading: "正在从源会话日志加载工作记录...",
      empty: "该回合源日志中无思考或工具调用记录。",
      summary: "{steps} 步",
      streamingThinking: "思考中...",
      runningTool: "执行中...",
      input: "输入参数",
      output: "返回结果",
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
    deletePeerTitle: "删除节点",
    deletePeerConfirm: "确定从节点名录中删除「{id}」吗？",
    cancel: "取消",
    saveBtn: "保存配置",
    savingBtn: "保存中...",
    savedFeedback: "已保存 @{id} 的通信配置。",
    peerIdLabel: "Peer ID",
    peerIdPlaceholder: "例如 antigravity、claude、codex 或 remote-worker",
    harnessKindLabel: "Harness 类型",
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
    allowedCallersLabel: "允许的调用方（留空表示不限）",
    allowedCallersPlaceholder: "不限（点击从节点中多选限制调用方）",
    allowedCallersEmpty: "暂无其他可选节点",
    clearSelection: "清空",
  },
  harnesses: {
    headerTitle: "Harness 检测与零侵入安装器",
    headerDesc:
      "仅安装通信插件 — 绝不修改目标端的模型、API Key、代理或现有配置文件。",
    refresh: "刷新",
    doctor: "诊断",
    previewDiffAll: "预览全部 Diff",
    applyAll: "全部应用",
    rollbackAll: "全部卸载",
    restartRequired: "需要重启生效",
    restartAntigravity:
      "Antigravity 插件已更新。如果未自动出现 Flock MCP 服务，请重载 Antigravity 窗口。",
    restartDsh:
      "DeepSeek Harness (DSH Desktop) 补丁已更新。请重启 DSH Desktop 以加载 dsh-plugin-flock。",
    restartMessages: {
      all: "目标端接入配置已更新。请重载或重启已打开的桌面端 / CLI 会话，以加载最新的 Flock MCP 配置。",
      antigravity:
        "Antigravity 插件已更新。如果未自动出现 Flock MCP 服务，请重载 Antigravity 窗口。",
      dsh_desktop:
        "DeepSeek Harness (DSH Desktop) 补丁已更新。请重启 DSH Desktop 以加载 dsh-plugin-flock。",
      claude_code:
        "Claude Code MCP 配置已更新（~/.claude.json）。请开启新的 `claude` 会话或重载 MCP 服务以启用 Flock。",
      codex:
        "Codex MCP 配置已更新（~/.codex/config.toml）。请开启新的 `codex` 会话以加载 Flock MCP 服务。",
      open_code:
        "OpenCode MCP 配置已更新（~/.config/opencode）。请开启新的 `opencode` 会话以加载 Flock MCP 服务。",
      gemini_cli:
        "Gemini CLI MCP 配置已更新（~/.gemini/settings.json）。请开启新的 `gemini` 会话以加载 Flock MCP 服务。",
    },
    allTargetsLabel: "全部 Harness",
    labels: {
      antigravity: "Antigravity",
      dsh_desktop: "DSH Desktop",
      claude_code: "Claude Code",
      codex: "Codex",
      open_code: "OpenCode",
      gemini_cli: "Gemini CLI",
      remote: "远程节点",
    },
    shortLabels: {
      antigravity: "Antigravity",
      dsh_desktop: "DSH",
      claude_code: "Claude",
      codex: "Codex",
      open_code: "OpenCode",
      gemini_cli: "Gemini",
      remote: "远程",
    },
    dismiss: "知道了",
    phase2Badge: "Phase 2 规划",
    installedBadge: "已安装",
    notDetectedBadge: "未检测到",
    appliedBadge: "已接入",
    notAppliedBadge: "未接入",
    runningBadge: "运行中",
    runningGuiBadge: "App 运行中",
    runningCliBadge: "终端运行中",
    cliStandbyBadge: "终端待命",
    cliStandbyTooltip: "当前优先使用 App；App 关闭时自动切换终端拉起",
    waitingAppBadge: "等待 App 打开",
    dispatchModeLabel: "调用方式",
    dispatchModes: {
      app_first: "App 优先（自动）",
      app_only: "仅 App",
      cli_only: "仅终端",
    },
    dispatchModeSaved: "已更新 {name} 调用方式：{mode}",
    noDetails: "暂无详细信息",
    dryRunDiff: "预览 Diff",
    viewConfig: "查看配置",
    apply: "应用接入",
    rollback: "卸载",
    doctorReportTitle: "Harness 诊断报告",
    close: "关闭",
    colStatus: "状态",
    colCheck: "检查项",
    colTarget: "目标",
    colDetails: "详情",
    pass: "通过",
    fail: "异常",
    previewTitleApply: "Dry-Run 应用预览 —",
    previewTitleApplied: "已写入配置 —",
    previewTitleRollback: "卸载预览 —",
    closeDiffAria: "关闭 Diff 预览",
    changesPending: "有待应用变更",
    upToDate: "已是最新状态",
    requiresRestart: "应用后需重启目标端",
    noByteChanges: "（无文件字节变更）",
    cancel: "取消",
    confirmApply: "确认并应用",
    confirmRollback: "确认卸载",
    emptyTitle: "未检测到本机已安装的接入端",
    emptyDesc:
      "安装任意支持的 GUI、TUI 或 CLI（Antigravity、DSH Desktop、Claude Code、Codex、OpenCode、Gemini CLI）后点击刷新即可显示。",
    showUndetectedCount: "显示未检测到 ({count})",
    hideUndetected: "隐藏未检测到",
    filterAll: "全部 ({count})",
    filterRunning: "运行中 ({count})",
    filterApplied: "已接入 ({count})",
    kpiDetected: "已发现终端",
    kpiApplied: "已完成接入",
    kpiRunning: "当前运行中",
    kpiUndetected: "未检测到",
    colHarness: "终端应用",
    colLedgerStatus: "运行状态",
    colLedgerPath: "接入配置路径与检查",
    colActions: "操作",
    kvPath: "配置路径",
    kvBinary: "二进制",
    kvStatus: "状态检查",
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
    retry: "重试",
    retrying: "重试中...",
    nextRetryAt: "下次重试：{time}",
    searchSessionsPlaceholder: "搜索标题、摘要或会话 ID...",
    workspaceFilterPlaceholder: "按工作区路径筛选...",
    clearFilters: "清空",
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
  sessiongraph: {
    searchPlaceholder: "输入关键词检索跨端历史（支持中文与英文）...",
    searchBtn: "检索",
    searching: "检索中...",
    sourceLabel: "来源",
    sourceAll: "全部来源",
    sources: {
      dsh: "DSH Desktop",
      codex: "Codex",
      antigravity: "Antigravity",
      claude: "Claude Code",
      opencode: "OpenCode",
      gemini: "Gemini CLI",
      flock_rooms: "Flock 房间",
    },
    workspacePlaceholder: "按工作区路径过滤...",
    reindexBtn: "重建索引",
    reindexing: "索引中...",
    statsIndexed: "{sessions} 个会话 · {entries} 条记录 · {workspaces} 个工作区 · {size}",
    statsNotIndexed: "索引尚未建立 — 点击「重建索引」扫描本机会话。",
    reindexDone: "已索引 {discovered} 个文件（新增 {added}，更新 {updated}，跳过 {skipped}），耗时 {elapsed}ms。",
    resultsHeading: "展示 {count} 条结果（共 {total} 条）",
    truncatedNote: "仅显示前排匹配结果",
    emptyPromptTitle: "统一检索跨端 AI 协作历史",
    emptyPromptDesc:
      "在 DSH、Codex、Antigravity、Claude Code 与 Flock 房间历史中检索过往讨论、工具调用与决策。",
    noResults: "未找到与「{query}」匹配的记录。",
    untitledSession: "未命名会话",
    setupSourcesBtn: "配置同步源",
    copySessionTooltip: "点击复制完整 Session ID",
    copiedBadge: "已复制",
  },
  wizard: {
    title: "SessionGraph 初始化与实时同步",
    subtitle: "将本机多端 AI 协作历史只读索引至 Flock 独立检索图谱",
    discoveringTitle: "正在扫描本机 AI 协作历史...",
    discoveringDesc:
      "正在只读扫描 DSH、Codex、Antigravity、Claude Code 与 Flock 房间目录，绝不修改任何源端文件。",
    selectTitle: "选择要索引的历史来源",
    selectDesc:
      "选中的来源将被索引至 ~/.config/flock/sessiongraph.db，之后可随时重新配置。",
    selectAll: "全选",
    clearAll: "清空",
    availableBadge: "已检测到",
    unavailableBadge: "未找到",
    sessionsCount: "{count} 个会话",
    zeroInterferenceBadge:
      "仅只读扫描并独立写入 ~/.config/flock/sessiongraph.db，不改动任何源端配置",
    summarySelected: "已选 {sources} 个来源 · 共 {sessions} 个会话 · {size}",
    skipBtn: "稍后再说",
    startSyncBtn: "开始同步 SessionGraph",
    syncingTitle: "正在构建 SessionGraph 索引",
    syncingSubtitle: "当前阶段：{phase}",
    phaseLabels: {
      discovering: "目录扫描中",
      parsing: "并行解析与中文分词中",
      writing: "写入独立 SQLite 索引",
      done: "同步完成",
      error: "同步出错",
      idle: "空闲",
    },
    metricProcessed: "已处理 / 总会话",
    metricEntries: "已索引条目",
    metricThroughput: "解析速率",
    metricElapsed: "已耗时",
    unitSessPerSec: "{rate} 会话/秒",
    liveFeedTitle: "实时索引流",
    liveFeedLive: "实时",
    liveFeedWritingHint: "正在写入独立 SQLite 与全文索引...",
    liveFeedEmpty: "等待解析工作线程回报...",
    runInBgBtn: "后台继续",
    doneTitle: "SessionGraph 同步完成",
    doneSummary:
      "已在 {elapsed} 内完成 {sessions} 个会话（{workspaces} 个工作区，共 {entries} 条记录）的索引。",
    openSearchBtn: "体验跨端检索",
    enterConsoleBtn: "进入控制台",
    resyncBtn: "重新选择同步源",
    retrySyncBtn: "重试同步",
    sourceStatus: {
      pending: "等待中",
      scanning: "扫描中",
      parsing: "解析中",
      done: "已完成",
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
    uiStyleLabel: "界面风格",
    uiStyleDesc:
      "选择排版骨架与视觉材质，三种风格均独立适配浅色与深色模式。",
    colorModeLabel: "明暗模式",
    uiStyles: {
      instrument: {
        name: "精密仪器台",
        desc: "1px 精密框线、翡翠信号灯与三列参数表卡片",
      },
      graphite: {
        name: "原生石墨",
        desc: "零色偏中性石墨、反色主按钮与分段双栏卡片",
      },
      ledger: {
        name: "建筑台账",
        desc: "暖石/暖炭高反差、顶部数字标尺与全宽横向台账",
      },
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
    sessiongraphTitle: "SessionGraph 历史索引来源",
    sessiongraphDesc:
      "配置需要索引到 Flock 独立检索库的本机 AI 协作历史来源（只读扫描，零侵入）。",
    setupSourcesBtn: "配置同步源",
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
