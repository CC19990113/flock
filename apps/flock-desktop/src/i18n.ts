import type {
  CodexPermissionMode,
  DeliveryStatus,
  ElicitationPolicy,
  HarnessKind,
  HarnessTarget,
  SessionGraphSource,
} from "./types";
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
      goals: { nav: string; title: string; subtitle: string };
      schedules: { nav: string; title: string; subtitle: string };
      sessiongraph: { nav: string; title: string; subtitle: string };
      roster: { nav: string; title: string; subtitle: string };
      federation: { nav: string; title: string; subtitle: string };
      harnesses: { nav: string; title: string; subtitle: string };
      webhooks: { nav: string; title: string; subtitle: string };
      mcp: { nav: string; title: string; subtitle: string };
      skills: { nav: string; title: string; subtitle: string };
      logs: { nav: string; title: string; subtitle: string };
      settings: { nav: string; title: string; subtitle: string };
    };
    daemonOnline: string;
    daemonPaused: string;
    daemonOffline: string;
    daemonMeta: string;
    hideToMenuBar: string;
    onlineCount: string;
    queuedCount: string;
    queueTooltip: string;
    queuePopoverTitle: string;
    queueEmpty: string;
    queueOpenRoom: string;
    queueCancel: string;
    queueRetry: string;
    queueRefresh: string;
    killSwitchTooltip: string;
    resumeDeliveries: string;
    pauseDeliveries: string;
    connectingTitle: string;
    offlineTitle: string;
    offlineDescBefore: string;
    offlineDescMiddle: string;
    offlineDescAfter: string;
    authSyncTitle: string;
    authSyncDesc: string;
    webUnlockTitle: string;
    webUnlockDesc: string;
    webUnlockPlaceholder: string;
    webUnlockBtn: string;
    webUnlockHint: string;
    retry: string;
    killSwitchBannerTitle: string;
    killSwitchBannerDesc: string;
    resumeNow: string;
    syncingPill: string;
    syncingPillTooltip: string;
    collapseSidebar: string;
    expandSidebar: string;
    onboardingBtn: string;
    onboardingTooltip: string;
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
    deliveryTooltipWaitReason: string;
    deliveryTooltipAttempts: string;
    cancelDeliveryTitle: string;
    retryDeliveryTitle: string;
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
    scrollToBottom: string;
    cloudOptInTitle: string;
    cloudOptInWarning: string;
    cloudOptInToggleAria: string;
    cloudOptInBadge: string;
    cloudOptInSavedToast: string;
    cloudOptInFailedToast: string;
    unknownSender: string;
    systemSender: string;
    filterRoomsPlaceholder: string;
    clearRoomFilter: string;
    sortRoomsLabel: string;
    sortRecent: string;
    sortTitle: string;
    sortMembers: string;
    filterAll: string;
    filterActive: string;
    filterArchived: string;
    roomSearchNoMatches: string;
    toggleInspector: string;
    inspectorTitle: string;
    inspectorOverview: string;
    inspectorWorkspace: string;
    inspectorParticipants: string;
    inspectorNoMembers: string;
    inspectorAddPeer: string;
    inspectorRemovePeer: string;
    inspectorDangerZone: string;
    inspectorNoCwd: string;
    inspectorNoWorktree: string;
    inspectorOnline: string;
    inspectorBusy: string;
    inspectorOffline: string;
    inspectorRemote: string;
    inspectorCloud: string;
    toggleMessageSearch: string;
    copyMessage: string;
    copiedMessageToast: string;
    expandMessage: string;
    collapseMessage: string;
    longMessageHint: string;
    newMessagesCount: string;
    todayLabel: string;
    yesterdayLabel: string;
    unreadBadge: string;
    queuedDeliveriesBar: string;
    queuedDeliveriesCount: string;
    emptySelectRoom: string;
    emptySelectRoomHint: string;
    emptyTimelineHint: string;
    jumpToQuoted: string;
    membersCount: string;
    modelOverrideLabel: string;
    modelOverridePlaceholder: string;
    kpiMessages: string;
    kpiPeers: string;
    kpiQueued: string;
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
    tabLocal: string;
    tabRemote: string;
    tabCloud: string;
    tabsAria: string;
    emptyTabLocal: string;
    emptyTabRemote: string;
    emptyTabCloud: string;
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
    aliasesLabel: string;
    aliasesHint: string;
    aliasPlaceholder: string;
    addAliasBtn: string;
    removeAliasAria: string;
    aliasReservedError: string;
    aliasInvalidError: string;
    aliasSelfError: string;
    aliasConflictIdError: string;
    aliasConflictPeerError: string;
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
    elicitationPolicyLabel: string;
    elicitationPolicyHint: string;
    elicitationPolicies: Record<ElicitationPolicy, { label: string; desc: string }>;
    codexPermissionModeLabel: string;
    codexPermissionModes: Record<CodexPermissionMode, { label: string; desc: string }>;
    skipPermissionsTitle: string;
    skipPermissionsDesc: string;
    skipPermissionsBadge: string;
    skipPermissionsFlags: Partial<Record<HarnessKind, string>>;
    allowedCallersLabel: string;
    allowedCallersPlaceholder: string;
    allowedCallersEmpty: string;
    clearSelection: string;
    remoteBadge: string;
    remoteEndpointTitle: string;
    remoteHubIdLabel: string;
    remotePeerIdLabel: string;
    remoteUrlLabel: string;
    remoteUrlPlaceholder: string;
    remoteUrlRequired: string;
    remotePeerIdPlaceholder: string;
    remoteAuthRefLabel: string;
    remoteAuthRefPlaceholder: string;
    remoteAuthRefKeepPlaceholder: string;
    remoteAuthRefHint: string;
    remoteAuthConfiguredValue: string;
    cloudBadge: string;
    cloudWarningTitle: string;
    cloudWarningDesc: string;
    cloudNodeIdLabel: string;
    cloudNodeIdPlaceholder: string;
    cloudTokenIdLabel: string;
    cloudTokenIdPlaceholder: string;
    cloudTokenIdHint: string;
    cloudStatusTitle: string;
    cloudStatusOnline: string;
    cloudStatusOffline: string;
    cloudBusyBadge: string;
    stalledBadge: string;
    remoteWaitingBadge: string;
    cloudUnackedLabel: string;
    cloudLastPollLabel: string;
    cloudNeverPolled: string;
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
    skipPermissionsLabel: string;
    skipPermissionsBadge: string;
    skipPermissionsSavedOn: string;
    skipPermissionsSavedOff: string;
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
    newInstalledToastTitle: string;
    newInstalledToastDesc: string;
    goConfigure: string;
  };
  sessiongraph: {
    searchPlaceholder: string;
    searchBtn: string;
    searching: string;
    sourceLabel: string;
    sourceAll: string;
    sources: Record<SessionGraphSource, string>;
    workspacePlaceholder: string;
    reindexBtn: string;
    reindexing: string;
    statsIndexed: string;
    statsNotIndexed: string;
    rebuildRequired: string;
    rebuildHint: string;
    rebuildRemoteHint: string;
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
    nodeLabel: string;
    nodeLocal: string;
    nodeAll: string;
    modeLabel: string;
    modeRecall: string;
    modeSearch: string;
    modeRecallHint: string;
    modeSearchHint: string;
    anchorLabel: string;
    anchorSeqRange: string;
    anchorTurnRange: string;
    recallMeta: string;
    degradedBadge: string;
    embeddingSectionTitle: string;
    refinerSectionTitle: string;
    scoreLabel: string;
    filesLabel: string;
    expandWindowBtn: string;
    closeWindowBtn: string;
    loadingWindow: string;
    windowHeader: string;
    windowEmpty: string;
    foldToolsLabel: string;
    foldedBadge: string;
    expandToolBtn: string;
    collapseToolBtn: string;
    loadingEvent: string;
    toolExitCodeLabel: string;
    budgetLabel: string;
    budgetUsage: string;
    budgetTruncatedBadge: string;
    loadMoreBtn: string;
    loadingMoreBtn: string;
    entryKinds: {
      user: string;
      assistant: string;
      tool: string;
      tool_result: string;
      title: string;
      session_link: string;
    };
    engineBadge: string;
    searchShortcutHint: string;
    workspaceAll: string;
    workspaceLabel: string;
    timeRangeLabel: string;
    timeRangeAll: string;
    timeRange24h: string;
    timeRange7d: string;
    timeRange30d: string;
    clearFiltersBtn: string;
    recentMemoriesTitle: string;
    recentMemoriesCount: string;
    activeWorkspacesTitle: string;
    quickQueriesLabel: string;
    quickQueries: string[];
    digestIntentTag: string;
    digestAnswerTag: string;
    digestErrorTag: string;
    digestFilesTag: string;
    inspectorTitle: string;
    inspectorEmptyTitle: string;
    inspectorEmptyDesc: string;
    inspectorLayer1Title: string;
    inspectorLayer1Desc: string;
    inspectorLayer2Title: string;
    inspectorLayer2Desc: string;
    inspectorLayer3Title: string;
    inspectorLayer3Desc: string;
    inspectorCloseBtn: string;
    inspectorBackBtn: string;
    foldedCountBadge: string;
    copyRawBtn: string;
    recentSessionMeta: string;
    windowRangeNote: string;
    windowSliceNote: string;
    recallModeShort: string;
    searchModeShort: string;
    notIndexedCta: string;
    loadMoreNextSeq: string;
    modeTouched: string;
    modeTouchedHint: string;
    touchedSearchPlaceholder: string;
    touchedCountBadge: string;
    touchedSessionsLabel: string;
    touchedEmpty: string;
    touchedFilterTip: string;
    roleFilterLabel: string;
    roleAll: string;
    sourceMapTitle: string;
    metricSessions: string;
    metricDigests: string;
    metricWorkspaces: string;
    metricSize: string;
    lastSyncedLabel: string;
    recentSearchesLabel: string;
    clearHistoryBtn: string;
    loadMoreHistoryBtn: string;
    inspectorTabContext: string;
    inspectorTabFiles: string;
    inspectorTabLineage: string;
    windowTurnsLabel: string;
    budgetUnlimited: string;
    jumpToAnchorBtn: string;
    copyMarkdownBtn: string;
    copiedMarkdownBadge: string;
    lineageAncestors: string;
    lineageDescendants: string;
    lineageCurrent: string;
    lineageEmpty: string;
    lineageLoading: string;
    filesLoading: string;
    filesEmpty: string;
    keyboardHint: string;
    signalBm25: string;
    signalVec: string;
    copyMsgTooltip: string;
    sourceChipAll: string;
    searchModeRecallBadge: string;
    errorsOnlyToggle: string;
    errorsOnlyHint: string;
    loadMoreResultsBtn: string;
    loadEarlierBtn: string;
    loadingEarlierBtn: string;
    engineTooltip: string;
    signalExactAnd: string;
    signalCoverage: string;
    signalBm25Tooltip: string;
    signalVecTooltip: string;
    signalExactAndTooltip: string;
    signalCoverageTooltip: string;
    recentErrorsTitle: string;
    recentErrorsEmpty: string;
    recentErrorsHint: string;
    sendToCollabBtn: string;
    sendToCollabTooltip: string;
    sendDialogTitle: string;
    sendModeRoom: string;
    sendModePeer: string;
    sendSelectRoomLabel: string;
    sendNoRoomsHint: string;
    sendSelectPeersLabel: string;
    sendNoPeersHint: string;
    sendRoomTitleLabel: string;
    sendRoomTitlePlaceholder: string;
    sendContentFormatLabel: string;
    sendFormatDigest: string;
    sendFormatMarkdown: string;
    sendNoteLabel: string;
    sendNotePlaceholder: string;
    sendPreviewLabel: string;
    sendSubmitBtn: string;
    sendingBtn: string;
    sendToastSent: string;
    sendToastOpenRoom: string;
    sendOnlineBadge: string;
    sendOfflineBadge: string;
    sendErrorNoPeer: string;
    sendErrorNoRoom: string;
    sendCloseBtn: string;
    codeCopyBtn: string;
    codeCopiedBadge: string;
    cancelBtn: string;
    vault: {
      title: string;
      scopeLabel: string;
      scope: Record<"all" | "global" | "workspace" | "agent" | "shared", string>;
      typeLabel: string;
      allTypes: string;
      type: Record<"user" | "feedback" | "project" | "reference", string>;
      search: string;
      filter: string;
      clearFilters: string;
      refresh: string;
      empty: string;
      noMatches: string;
      loading: string;
      loadError: string;
      retry: string;
      noteTitle: string;
      noteContent: string;
      create: string;
      edit: string;
      save: string;
      saving: string;
      saved: string;
      saveError: string;
      delete: string;
      deletePrompt: string;
      confirmDelete: string;
      deleted: string;
      deleteError: string;
      cancel: string;
      capacity: {
        label: string;
        linesAria: string;
        bytesAria: string;
        lines: string;
        bytes: string;
        warning: string;
        exceeded: string;
      };
      staleness: {
        age: string;
        review: string;
        expired: string;
      };
      etagConflict: string;
      concurrentEdit: string;
      reload: string;
      overwrite: string;
      overwritePrompt: string;
      rejected: string;
      unavailable: string;
      offline: string;
      consolidate: {
        title: string;
        dryRun: string;
        dryRunHint: string;
        wouldMerge: string;
        wouldRemove: string;
        wouldSkip: string;
        run: string;
        running: string;
        complete: string;
        report: string;
        merged: string;
        removed: string;
        skipped: string;
        error: string;
      };
    };
    // Only use hybrid when the query actually used 512d vector retrieval and RRF.
    rag: {
      hybrid: string;
      hybridHint: string;
      bm25: string;
      bm25Hint: string;
      degraded: string;
      modelMismatch: string;
      dimensionMismatch: string;
      vectorUnavailable: string;
    };
    inspector: {
      title: string;
      rawEvent: string;
      expand: string;
      collapse: string;
      truncated: string;
      anchorMismatch: string;
      earlier: string;
      newer: string;
      loading: string;
      loadError: string;
      copy: string;
      share: string;
      close: string;
      tabsAria: string;
      paginationAria: string;
      copyAria: string;
      shareAria: string;
      closeAria: string;
    };
    sendMemory: {
      destination: string;
      offline: string;
      onePeer: string;
      requireSession: string;
      loadingSessions: string;
      sessionError: string;
      emptySessions: string;
      sessionPicker: string;
      shared: string;
      roomPrefix: string;
      title: string;
      target: string;
      chooseTarget: string;
      loading: string;
      loadError: string;
      empty: string;
      retry: string;
      strategyLabel: string;
      strategy: Record<"auto" | "new" | "existing", string>;
      workspace: string;
      sessionTitle: string;
      sessionId: string;
      characters: string;
      bytes: string;
      overLimit: string;
      send: string;
      sending: string;
      timeout: string;
      cancel: string;
      cancelled: string;
      queued: string;
      sent: string;
      error: string;
    };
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
    sync: {
      partialFailure: string;
      disclosure: string;
      report: Record<"failed" | "skipped" | "added" | "updated" | "removed", string>;
      progressAria: string;
      running: string;
      backoff: string;
      pollError: string;
      cancelled: string;
      complete: string;
    };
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
    powerTitle: string;
    powerDesc: string;
    powerOff: string;
    power30m: string;
    power60m: string;
    powerStatusAwake: string;
    powerStatusSleeping: string;
    powerSleepNow: string;
    powerWakeNow: string;
    powerBannerText: string;
    powerHint: string;
    zeroInterferenceTitle: string;
    zeroInterferenceDesc: string;
    resetDefaults: string;
    replayOnboarding: string;
    sessiongraphTitle: string;
    sessiongraphDesc: string;
    setupSourcesBtn: string;
    update: {
      title: string;
      desc: string;
      currentVersionLabel: string;
      latestVersionLabel: string;
      upToDateBadge: string;
      availableBadge: string;
      checkBtn: string;
      checkingBtn: string;
      installBtn: string;
      installingBtn: string;
      openGithubBtn: string;
      notesToggleShow: string;
      notesToggleHide: string;
      uncheckedHint: string;
      upToDateHint: string;
      desktopOnlyHint: string;
      noAssetHint: string;
      checkFailedToast: string;
      installFailedToast: string;
      upToDateToast: string;
      availableToast: string;
      updateNowAction: string;
      viewUpdateAction: string;
      postUpdateApplyFailedTitle: string;
      postUpdateDoctorWarnTitle: string;
      postUpdateCheckHint: string;
    };
  };
  mcp: {
    headerTitle: string;
    headerDesc: string;
    refreshScan: string;
    addMcp: string;
    globalRollback: string;
    searchPlaceholder: string;
    filterAll: string;
    filterManaged: string;
    filterUnmanaged: string;
    kpiManaged: string;
    kpiActive: string;
    kpiTools: string;
    kpiDiscovered: string;
    managedHeading: string;
    managedEmptyTitle: string;
    managedEmptyDesc: string;
    discoveredHeading: string;
    discoveredEmptyTitle: string;
    discoveredEmptyDesc: string;
    toolCount: string;
    toolCountSingular: string;
    toolsInspectorTooltip: string;
    peerAccessLabel: string;
    keepAliveLabel: string;
    keepAliveTooltip: string;
    refreshTools: string;
    disconnect: string;
    edit: string;
    rollback: string;
    deleteBtn: string;
    stashedBadge: string;
    conflictBadge: string;
    lockedBadge: string;
    readOnlyBadge: string;
    builtinGatewayBadge: string;
    builtinGatewayDesc: string;
    builtinGatewayManagedBy: string;
    builtinGatewayPeersLabel: string;
    adoptBtn: string;
    runtimeStatuses: Record<string, string>;
    lastUsedLabel: string;
    toolsUpdatedLabel: string;
    kvTransport: string;
    kvCommandUrl: string;
    kvPeers: string;
    kvStatus: string;
    colServer: string;
    colTransportStatus: string;
    colPeersMatrix: string;
    colActions: string;
    formModalAddTitle: string;
    formModalEditTitle: string;
    tabForm: string;
    tabRawJson: string;
    serverIdLabel: string;
    serverIdPlaceholder: string;
    descriptionLabel: string;
    descriptionPlaceholder: string;
    transportTypeLabel: string;
    commandLabel: string;
    commandPlaceholder: string;
    argsLabel: string;
    argsPlaceholder: string;
    cwdLabel: string;
    cwdPlaceholder: string;
    urlLabel: string;
    urlPlaceholder: string;
    envVarsLabel: string;
    headersLabel: string;
    addPairBtn: string;
    keyPlaceholder: string;
    valuePlaceholder: string;
    idleTimeoutLabel: string;
    callTimeoutLabel: string;
    rawJsonLabel: string;
    rawJsonHint: string;
    rawJsonInvalid: string;
    saveServerBtn: string;
    savingBtn: string;
    savedToast: string;
    deletedToast: string;
    refreshedToolsToast: string;
    disconnectedToast: string;
    deleteTitle: string;
    deleteConfirm: string;
    inspectorTitle: string;
    inspectorSearchPlaceholder: string;
    inspectorEmptyTools: string;
    inspectorSelectTool: string;
    inspectorInputSchema: string;
    inspectorLoading: string;
    adoptTitle: string;
    adoptSourceLabel: string;
    adoptConflictTitle: string;
    adoptPeersLabel: string;
    adoptTakeOverLabel: string;
    adoptTakeOverHint: string;
    adoptPreviewBtn: string;
    adoptConfirmBtn: string;
    rollbackPreviewTitle: string;
    rollbackGlobalTitle: string;
    rollbackSingleTitle: string;
    rollbackNoActions: string;
    rollbackConfirmBtn: string;
    mutationPreviewActions: string;
    cancel: string;
    close: string;
    back: string;
    validationIdRequired: string;
    validationCommandRequired: string;
    validationUrlRequired: string;
    externalSourcesBtn: string;
  };
  skills: {
    headerTitle: string;
    headerDesc: string;
    refreshScan: string;
    newSkill: string;
    importSkill: string;
    globalRollback: string;
    searchPlaceholder: string;
    filterAll: string;
    filterManaged: string;
    filterUnmanaged: string;
    kpiManaged: string;
    kpiDistributed: string;
    kpiDiscovered: string;
    kpiConflicts: string;
    managedHeading: string;
    managedEmptyTitle: string;
    managedEmptyDesc: string;
    discoveredHeading: string;
    discoveredEmptyTitle: string;
    discoveredEmptyDesc: string;
    fileCount: string;
    fileCountSingular: string;
    sourceOriginLabel: string;
    peerAccessLabel: string;
    editSkillMd: string;
    rollback: string;
    deleteBtn: string;
    stashedBadge: string;
    conflictBadge: string;
    lockedBadge: string;
    readOnlyBadge: string;
    symlinkBadge: string;
    hashLabel: string;
    adoptBtn: string;
    colSkill: string;
    colMeta: string;
    colPeersMatrix: string;
    colActions: string;
    editorNewTitle: string;
    editorEditTitle: string;
    skillIdLabel: string;
    skillIdPlaceholder: string;
    skillMdLabel: string;
    skillMdPlaceholder: string;
    loadingContent: string;
    saveSkillBtn: string;
    savingBtn: string;
    savedToast: string;
    importedToast: string;
    deletedToast: string;
    importModalTitle: string;
    importPathLabel: string;
    importPathPlaceholder: string;
    importPathHint: string;
    importOverrideIdLabel: string;
    importOverrideIdPlaceholder: string;
    importConfirmBtn: string;
    deleteTitle: string;
    deleteConfirm: string;
    adoptTitle: string;
    adoptSourceLabel: string;
    adoptConflictTitle: string;
    adoptPeersLabel: string;
    adoptTakeOverLabel: string;
    adoptTakeOverHint: string;
    adoptPreviewBtn: string;
    adoptConfirmBtn: string;
    rollbackGlobalTitle: string;
    rollbackSingleTitle: string;
    rollbackNoActions: string;
    rollbackConfirmBtn: string;
    mutationPreviewActions: string;
    cancel: string;
    close: string;
    back: string;
    validationIdRequired: string;
    validationContentRequired: string;
    validationPathRequired: string;
    externalSourcesBtn: string;
  };
  externalSources: {
    modalTitleMcp: string;
    modalTitleSkill: string;
    modalDesc: string;
    autoHeading: string;
    customHeading: string;
    emptyAuto: string;
    emptyCustom: string;
    labelField: string;
    labelPlaceholder: string;
    pathFieldMcp: string;
    pathFieldSkill: string;
    pathPlaceholderMcp: string;
    pathPlaceholderSkill: string;
    addBtn: string;
    removeBtn: string;
    addedToast: string;
    removedToast: string;
    autoBadge: string;
    customBadge: string;
    linkedLibLabel: string;
  };
  goals: {
    attentionHeading: string;
    attentionEmpty: string;
    filterAll: string;
    filterActive: string;
    filterAttention: string;
    emptyList: string;
    selectPrompt: string;
    progressLabel: string;
    originLabel: string;
    workspaceLabel: string;
    taskWorkspaceLabel: string;
    objectiveLabel: string;
    instructionLabel: string;
    acceptanceLabel: string;
    openRoomBtn: string;
    pauseBtn: string;
    resumeBtn: string;
    cancelBtn: string;
    approveGoalBtn: string;
    confirmApprovePrompt: string;
    confirmApproveYes: string;
    skipVerifyBtn: string;
    approveTaskBtn: string;
    retryTaskBtn: string;
    confirmCancelPrompt: string;
    confirmCancelYes: string;
    confirmCancelNo: string;
    collapseAttentionBtn: string;
    expandAttentionBtn: string;
    loadMoreEventsBtn: string;
    loadingEventsLabel: string;
    approvedGoalToast: string;
    skippedVerifyToast: string;
    cancelledGoalToast: string;
    deleteBtn: string;
    confirmDeletePrompt: string;
    confirmDeleteYes: string;
    deletedGoalToast: string;
    answerPlaceholder: string;
    answerBtn: string;
    verifyHeading: string;
    blockedByLabel: string;
    lockLabel: string;
    attemptLabel: string;
    retryLabel: string;
    leaseLabel: string;
    summaryLabel: string;
    verifyOutputLabel: string;
    eventsHeading: string;
    roomBannerViewGoal: string;
    roomBannerProgress: string;
    dag: {
      heading: string;
      empty: string;
      hint: string;
      upstream: string;
      downstream: string;
      zoomIn: string;
      zoomOut: string;
      reset: string;
      fit: string;
      expand: string;
      collapse: string;
      locate: string;
      details: string;
      distribution: string;
      nextStatus: string;
      canvas: string;
      minimap: string;
      issues: string;
      invalid: string;
      duplicateKey: string;
      duplicateDependency: string;
      unresolved: string;
      cycle: string;
      blockedByDependency: string;
      blockedByFailed: string;
      blockedByCancelled: string;
      blockedByLock: string;
      blockedByInvalid: string;
      locateBlocker: string;
      search: string;
      searchPlaceholder: string;
      searchCount: string;
      searchAll: string;
      clearSearch: string;
      nextMatch: string;
    };
    statuses: Record<string, string>;
    taskStatuses: Record<string, string>;
    toastAction: string;
    toastPendingApproval: string;
    toastPendingApprovalWithDetail: string;
    toastNeedsInput: string;
    toastNeedsReview: string;
    toastCompleted: string;
    toastCompletedSimple: string;
    toastFailed: string;
  };
  logs: {
    tabCommands: string;
    tabDaemon: string;
    searchPlaceholder: string;
    daemonSearchPlaceholder: string;
    filterAll: string;
    filterCli: string;
    filterMcp: string;
    filterHook: string;
    filterWorker: string;
    filterFailed: string;
    filterOk: string;
    refresh: string;
    loadMore: string;
    loadingMore: string;
    clearLogs: string;
    confirmClearPrompt: string;
    confirmClearYes: string;
    cancel: string;
    clearedToast: string;
    liveBadge: string;
    offlineBadge: string;
    retentionSummary: string;
    emptyCommands: string;
    emptyDaemon: string;
    selectHint: string;
    copyCommand: string;
    copyOutput: string;
    copyAll: string;
    copied: string;
    labelSource: string;
    labelExitCode: string;
    labelDuration: string;
    labelPid: string;
    labelCwd: string;
    labelTime: string;
    labelArguments: string;
    labelOutput: string;
    labelError: string;
    noOutput: string;
    daemonPathLabel: string;
    daemonLinesLabel: string;
    daemonMatchedLabel: string;
    daemonNewestFirst: string;
    daemonOldestFirst: string;
    daemonTruncatedNote: string;
    daemonLevelAll: string;
    daemonCollapseDupes: string;
    daemonCopyLine: string;
    daemonRepeatTooltip: string;
  };
  federation: {
    tabComputers: string;
    tabCloudAi: string;
    tabAdvanced: string;
    statusEnabledBadge: string;
    statusDisabledBadge: string;
    statusConnectedCount: string;
    inviteCreateTitle: string;
    inviteCreateDesc: string;
    inviteLabelPlaceholder: string;
    inviteGenerateBtn: string;
    inviteGeneratingBtn: string;
    inviteCopyCodeBtn: string;
    inviteCreatedTitle: string;
    inviteCreatedHint: string;
    inviteDefaultLabel: string;
    inviteActiveListTitle: string;
    inviteExpiresAt: string;
    inviteRevokeBtn: string;
    inviteRevokedToast: string;
    inviteNeedP2pHint: string;
    inviteRedeemTitle: string;
    inviteRedeemDesc: string;
    inviteCodePlaceholder: string;
    invitePrefixPlaceholder: string;
    inviteConnectBtn: string;
    inviteConnectingBtn: string;
    inviteConnectedToast: string;
    inviteConnectedOneWayToast: string;
    moreComputersToggle: string;
    moreComputersDesc: string;
    genericCloudKit: string;
    gptBotsTool: string;
    gptBotsBridge: string;
    gptBotsToolDesc: string;
    gptBotsHttps: string;
    copyOpenApi: string;
    copyBridge: string;
    grokBridge: string;
    gptBotsHint: string;
    grokHint: string;
    bridgeTokenHint: string;
    bridgeIntro: string;
    bridgeDesc: string;
    cloudIntroText: string;
    cloudUrlCardTitle: string;
    cloudUrlCardDesc: string;
    cloudUrlPlaceholder: string;
    cloudUrlSaveBtn: string;
    cloudUrlSavedToast: string;
    cloudUrlInvalidToast: string;
    cloudKitCardTitle: string;
    cloudKitCardDesc: string;
    cloudAgentNamePlaceholder: string;
    cloudGenerateKitBtn: string;
    cloudGeneratingKitBtn: string;
    cloudKitCreatedTitle: string;
    cloudKitCreatedHint: string;
    cloudCopyFullKitBtn: string;
    cloudPeerAutoRegisteredToast: string;
    cloudQuickFillPeerHint: string;
    cloudTokensTitle: string;
    cloudNoTokensHint: string;
    refreshBtn: string;
    localCardTitle: string;
    localCardDesc: string;
    enabledLabel: string;
    enabledDesc: string;
    displayNameLabel: string;
    listenModeLabel: string;
    listenLoopback: string;
    listenLan: string;
    discoverableLabel: string;
    discoverableDesc: string;
    allowLanPairingLabel: string;
    allowLanPairingDesc: string;
    externalUrlLabel: string;
    externalUrlPlaceholder: string;
    allowedHostsLabel: string;
    allowedHostsPlaceholder: string;
    allowAnyTunnelHostLabel: string;
    allowAnyTunnelHostDesc: string;
    allowRemoteVerifyLabel: string;
    allowRemoteVerifyDesc: string;
    workspaceProjectionLabel: string;
    workspaceProjectionDesc: string;
    workspaceProjectionWarning: string;
    workspaceAutoApplyLabel: string;
    workspaceAutoApplyDesc: string;
    workspaceMaxMbLabel: string;
    workspaceTotalMaxMbLabel: string;
    workspaceTtlHoursLabel: string;
    workspaceTokenGrantScopesLabel: string;
    workspaceTokenGrantScopesDesc: string;
    workspaceStorageTitle: string;
    workspaceStorageDesc: string;
    workspaceSandboxRootLabel: string;
    workspaceBlobCacheLabel: string;
    workspaceTotalUsageLabel: string;
    workspaceGcBtn: string;
    workspaceGcDoneToast: string;
    workspaceNoProjectionsHint: string;
    workspaceDiffBtn: string;
    workspaceApplyBtn: string;
    workspaceRollbackBtn: string;
    workspaceDeleteBtn: string;
    workspaceDeleteConfirmTitle: string;
    workspaceDeleteConfirmDesc: string;
    workspaceDeleteOriginConfirmDesc: string;
    workspaceGcConfirmTitle: string;
    workspaceGcConfirmDesc: string;
    workspaceRollbackConfirmTitle: string;
    workspaceRollbackConfirmDesc: string;
    workspaceFilesUnit: string;
    workspaceDeletedToast: string;
    workspaceAppliedToast: string;
    workspaceRollbackToast: string;
    workspaceDiffTitle: string;
    workspaceConflictsBanner: string;
    irohEnabledLabel: string;
    irohEnabledDesc: string;
    irohRelayModeLabel: string;
    irohRelayDefault: string;
    irohRelayCustom: string;
    irohRelayDisabled: string;
    irohCustomRelayUrlLabel: string;
    irohCustomRelayUrlPlaceholder: string;
    irohAddressLabel: string;
    irohHomeRelayLabel: string;
    irohOnlineBadge: string;
    irohOfflineBadge: string;
    irohNotInstalledBadge: string;
    irohNotInstalledHint: string;
    irohDownloadBtn: string;
    irohDownloadingBtn: string;
    irohUninstallBtn: string;
    irohUninstallingBtn: string;
    irohDownloadStartedToast: string;
    irohUninstalledToast: string;
    irohUpdateBadge: string;
    irohUpdateBtn: string;
    irohUpdatingBtn: string;
    irohUpdateStartedToast: string;
    irohUpdateFailedToast: string;
    irohPostUpdateSyncToast: string;
    irohPostUpdateSyncToastVersion: string;
    copyIrohUrlBtn: string;
    transportIrohDirect: string;
    transportIrohRelay: string;
    transportWssRelay: string;
    transportWs: string;
    saveConfigBtn: string;
    savingConfigBtn: string;
    configSavedToast: string;
    restartRequiredHint: string;
    bindAddrLabel: string;
    lanUrlsLabel: string;
    nodeIdLabel: string;
    tokensTitle: string;
    tokenModalTitle: string;
    tokenLabelLabel: string;
    tokenLabelPlaceholder: string;
    tokenRemoteNodeLabel: string;
    tokenRemoteNodePlaceholder: string;
    tokenQuickFillNodeHint: string;
    tokenScopePresetLabel: string;
    tokenScopePresetFull: string;
    tokenScopePresetFullDesc: string;
    tokenScopePresetCloudPeer: string;
    tokenScopePresetCloudPeerDesc: string;
    tokenScopesLabel: string;
    tokenRemoteNodeBadgePrefix: string;
    createTokenBtn: string;
    tokenCreatedTitle: string;
    tokenCreatedHint: string;
    copyTokenBtn: string;
    copyConnectSnippetBtn: string;
    copyCloudGuideBtn: string;
    cloudGuidePromptTemplate: string;
    copiedToast: string;
    revokeTokenBtn: string;
    confirmRevokeTokenTitle: string;
    confirmRevokeTokenDesc: string;
    noTokensHint: string;
    lanTitle: string;
    lanDesc: string;
    lanEmpty: string;
    pairBtn: string;
    pairingBtn: string;
    pairedBadge: string;
    pairingDisabledBadge: string;
    pairPromptPrefixLabel: string;
    pairStartedToast: string;
    manualPairUrlPlaceholder: string;
    manualPairBtn: string;
    incomingPairTitle: string;
    outgoingPairTitle: string;
    verifyCodeLabel: string;
    approveBtn: string;
    rejectBtn: string;
    approvedToast: string;
    rejectedToast: string;
    remoteHubsTitle: string;
    addManualHubBtn: string;
    editHubBtn: string;
    testBtn: string;
    syncBtn: string;
    deleteBtn: string;
    remoteHubsEmpty: string;
    hubOnline: string;
    hubOffline: string;
    hubDisabled: string;
    hubLatency: string;
    hubPrefixLabel: string;
    hubModePaired: string;
    hubModeManual: string;
    hubUrlLabel: string;
    hubFallbackUrlsLabel: string;
    hubFallbackUrlsPlaceholder: string;
    hubTokenLabel: string;
    hubTokenKeepPlaceholder: string;
    hubAutoSyncLabel: string;
    hubNameLabel: string;
    hubModalAddTitle: string;
    hubModalEditTitle: string;
    saveHubBtn: string;
    cancelBtn: string;
    testSuccessToast: string;
    testFailedToast: string;
    hubDeletedToast: string;
    hubSavedToast: string;
    confirmDeleteHubTitle: string;
    confirmDeleteHubDesc: string;
    pairToastTitle: string;
    pairToastDesc: string;
    viewFederationBtn: string;
    guideBtnShow: string;
    guideBtnHide: string;
    guideTitle: string;
    guideSubtitle: string;
    guideModeIrohTab: string;
    guideModeIrohBadge: string;
    guideModeIrohSummary: string;
    guideModeIrohSteps: Array<{ title: string; detail: string }>;
    guideModeLanTab: string;
    guideModeLanBadge: string;
    guideModeLanSummary: string;
    guideModeLanSteps: Array<{ title: string; detail: string }>;
    guideModeTunnelTab: string;
    guideModeTunnelBadge: string;
    guideModeTunnelSummary: string;
    guideModeTunnelSteps: Array<{ title: string; detail: string }>;
    guideUsageTitle: string;
    guideUsageItems: Array<{ label: string; detail: string }>;
    guideSecurityNote: string;
  };
  onboarding: {
    dialogAria: string;
    badge: string;
    stepCounter: string;
    skipBtn: string;
    prevBtn: string;
    nextBtn: string;
    finishBtn: string;
    livePeersHint: string;
    liveHarnessesHint: string;
    steps: [
      {
        navLabel: string;
        title: string;
        subtitle: string;
        highlights: Array<{ title: string; desc: string }>;
        zeroInterference: string;
      },
      {
        navLabel: string;
        title: string;
        subtitle: string;
        bullets: Array<{ title: string; desc: string }>;
        actionLabel: string;
      },
      {
        navLabel: string;
        title: string;
        subtitle: string;
        bullets: Array<{ title: string; desc: string }>;
        actionLabel: string;
      },
      {
        navLabel: string;
        title: string;
        subtitle: string;
        bullets: Array<{ title: string; desc: string }>;
        actionLabel: string;
      },
      {
        navLabel: string;
        title: string;
        subtitle: string;
        bullets: Array<{ title: string; desc: string }>;
        federationTip: string;
        quickJumpHarnesses: string;
        quickJumpFederation: string;
      }
    ];
  };
  webhooks: {
    tabOutbound: string;
    tabInbound: string;
    addOutbound: string;
    addInbound: string;
    editTitle: string;
    save: string;
    cancel: string;
    delete: string;
    testSend: string;
    testing: string;
    rotateToken: string;
    copyUrl: string;
    copyToken: string;
    copied: string;
    enabled: string;
    disabled: string;
    nameLabel: string;
    urlLabel: string;
    secretLabel: string;
    secretKeepHint: string;
    eventsLabel: string;
    allEventsHint: string;
    headersLabel: string;
    headersHint: string;
    retryLabel: string;
    maxRetries: string;
    backoffMs: string;
    timeoutMs: string;
    actionLabel: string;
    actionSendMessage: string;
    actionCreateGoal: string;
    defaultPeerLabel: string;
    defaultRoomLabel: string;
    defaultCwdLabel: string;
    defaultModelLabel: string;
    allowModelOverrideLabel: string;
    deliveriesHeading: string;
    deliveriesFilterAll: string;
    deliveriesEmpty: string;
    emptyOutbound: string;
    emptyInbound: string;
    tokenOnceTitle: string;
    tokenOnceDesc: string;
    dismiss: string;
    refresh: string;
    hmacBadge: string;
    noHmacBadge: string;
    modelOverrideBadge: string;
    neverTriggered: string;
    lastTriggered: string;
    attempts: string;
  };
  roomStatus: {
    approval: string;
    error: string;
    running: string;
    idle: string;
    approvalTooltip: string;
    errorTooltip: string;
    runningTooltip: string;
    idleTooltip: string;
  };
  workspaceSidebar: {
    workspacesHeading: string;
    generalGroup: string;
    generalGroupUnbound: string;
    newChatInWorkspace: string;
    newChatInWorkspaceLabel: string;
    expandGroup: string;
    collapseGroup: string;
    pinRoom: string;
    unpinRoom: string;
    pinnedGroup: string;
    archivedGroup: string;
    roomCount: string;
    roomCountSingular: string;
    settingsEntry: string;
    settingsTooltip: string;
    moreAgents: string;
    emptyGroup: string;
  };
  roomApprovals: {
    pendingBadge: string;
    approvedBadge: string;
    deniedBadge: string;
    expiredBadge: string;
    sourceLabel: string;
    sources: {
      codex_rpc: string;
      mcp: string;
      goal: string;
      adapter_blocked: string;
    };
    kindLabel: string;
    kinds: {
      command: string;
      file_change: string;
      permission: string;
      permissions: string;
      question: string;
      elicitation: string;
      custom: string;
    };
    approveOnce: string;
    approveSession: string;
    deny: string;
    noteLabel: string;
    notePlaceholder: string;
    detailsToggleShow: string;
    detailsToggleHide: string;
    resolvedBy: string;
    fromAgent: string;
    submitting: string;
    submitFailed: string;
  };
  attachments: {
    uploadFile: string;
    pasteImage: string;
    dropHint: string;
    uploading: string;
    uploadFailed: string;
    retryUpload: string;
    removeAttachment: string;
    viewFullImage: string;
    closePreview: string;
    imageAlt: string;
    fileFallbackName: string;
    downloadFile: string;
  };
  mentions: {
    pickerTitle: string;
    pickerPlaceholder: string;
    noMatches: string;
    keyboardHint: string;
  };
  roomOverview: {
    pinOverview: string;
    unpinOverview: string;
    title: string;
    workspaceReadOnly: string;
    copyRoomId: string;
    copiedRoomId: string;
    statusSummary: string;
    participants: string;
    linkedGoals: string;
    noLinkedGoals: string;
    noWorkspace: string;
    close: string;
  };
  settingsCenter: {
    title: string;
    searchPlaceholder: string;
    noMatches: string;
    clearSearch: string;
    backToChat: string;
    groups: {
      preferences: string;
      work: string;
      connections: string;
      extensions: string;
    };
    appearance: {
      label: string;
      light: string;
      dark: string;
      system: string;
    };
  };
  modules: {
    title: string;
    description: string;
    refresh: string;
    offline: string;
    loading: string;
    empty: string;
    summary: string;
    installed: string;
    notInstalled: string;
    running: string;
    stopped: string;
    enabled: string;
    disabled: string;
    standalone: string;
    updateAvailable: string;
    installing: string;
    install: string;
    installRelease: string;
    update: string;
    uninstall: string;
    uninstallConfirmTitle: string;
    uninstallConfirmDesc: string;
    cancel: string;
    dependencies: string;
    mcpTools: string;
    cliAliases: string;
    source: string;
    version: string;
    port: string;
    binaryPath: string;
    existingDataTitle: string;
    existingDataDesc: string;
    installNow: string;
    cliHint: string;
    gatingWorktreeHint: string;
    gatingMemoryHint: string;
    openModulesSettings: string;
    installSuccess: string;
    updateSuccess: string;
    uninstallSuccess: string;
    toggleSuccess: string;
    actionError: string;
    worktreeBlocked: string;
    externallyManaged: string;
    actionAccepted: string;
    actionTimeout: string;
    actionUnconfirmed: string;
    uninstallChanged: string;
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
      goals: {
        nav: "Goal DAGs",
        title: "Goal DAGs",
        subtitle: "Deterministic dependency scheduling, cross-goal locks & verification gates",
      },
      schedules: {
        nav: "Schedules",
        title: "Scheduled Tasks",
        subtitle: "Timed room dispatches across AI peers or pinned conversations",
      },
      sessiongraph: {
        nav: "Global Memory",
        title: "Global Memory",
        subtitle: "Tiered cross-harness RAG memory · L1/L2 hybrid recall & L3 anchor drill-down",
      },
      roster: {
        nav: "Roster & Profiles",
        title: "Roster & Profiles",
        subtitle: "Communication capabilities, session policies & hop guardrails",
      },
      federation: {
        nav: "Federation",
        title: "Cross-Machine Federation",
        subtitle: "Mac ↔ Windows collaboration over LAN auto-pairing or NAT traversal tunnels",
      },
      harnesses: {
        nav: "Harnesses",
        title: "Harnesses",
        subtitle: "Zero-interference plugin detection, config preview & uninstall",
      },
      webhooks: {
        nav: "Webhooks",
        title: "Bidirectional Webhooks",
        subtitle: "Outbound event push with HMAC-SHA256 & retries, plus inbound token-authenticated triggers",
      },
      mcp: {
        nav: "MCP",
        title: "MCP Hub",
        subtitle: "Unified stdio / HTTP / SSE gateway, per-harness access & non-destructive takeover",
      },
      skills: {
        nav: "Skills",
        title: "Skills Library",
        subtitle: "Centralized SKILL.md library, per-harness distribution & conflict takeover",
      },
      logs: {
        nav: "Logs",
        title: "Runtime & Command Logs",
        subtitle: "Every flock CLI & MCP tool invocation, output, and daemon log (3-day auto-retention)",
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
    queueTooltip: "Click to inspect pending and failed deliveries",
    queuePopoverTitle: "Delivery Queue",
    queueEmpty: "No pending or failed deliveries.",
    queueOpenRoom: "Room",
    queueCancel: "Cancel",
    queueRetry: "Retry",
    queueRefresh: "Refresh",
    killSwitchTooltip: "Global Kill Switch — pause or resume all queued deliveries",
    resumeDeliveries: "Resume Deliveries",
    pauseDeliveries: "Kill Switch: Pause",
    connectingTitle: "Connecting to flockd...",
    offlineTitle: "flockd offline",
    offlineDescBefore: "Waiting for daemon at",
    offlineDescMiddle: "Start with",
    offlineDescAfter: "if not auto-launched.",
    authSyncTitle: "Syncing admin credentials with flockd...",
    authSyncDesc: "flockd is online, refreshing desktop admin.token for live updates and human approvals.",
    webUnlockTitle: "Unlock Local Web Console",
    webUnlockDesc: "Run `flock web` in your terminal to open with a one-time link, or paste your local admin token below.",
    webUnlockPlaceholder: "Paste local admin.token",
    webUnlockBtn: "Unlock Console",
    webUnlockHint: "Stored only in this browser tab's sessionStorage and restricted to localhost.",
    retry: "Retry",
    killSwitchBannerTitle: "Global Kill Switch Active:",
    killSwitchBannerDesc:
      "Autonomous routing and queued deliveries are paused until resumed.",
    resumeNow: "Resume Now",
    syncingPill: "Syncing {pct}%",
    syncingPillTooltip: "SessionGraph sync in progress — click to view live progress",
    collapseSidebar: "Collapse Sidebar",
    expandSidebar: "Expand Sidebar",
    onboardingBtn: "Guide",
    onboardingTooltip: "Open quick start onboarding tour",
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
    deliveryTooltipWaitReason: "Waiting: {reason}",
    deliveryTooltipAttempts: "Attempts: {attempts}",
    cancelDeliveryTitle: "Cancel queued delivery",
    retryDeliveryTitle: "Retry delivery",
    deliveryStatus: {
      queued: "Queued",
      waiting_idle: "WaitingIdle",
      debouncing: "Debouncing",
      dispatched: "Dispatched",
      remote_waiting: "In remote room (waiting)",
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
    scrollToBottom: "Scroll to bottom",
    cloudOptInTitle: "Cloud Opt-In (per room)",
    cloudOptInWarning:
      "Messages sent to opted-in cloud peers leave this machine and are uploaded to the cloud. Only this room is opted in.",
    cloudOptInToggleAria: "Toggle cloud opt-in for {peer}",
    cloudOptInBadge: "Cloud {count}",
    cloudOptInSavedToast: "Updated cloud opt-in for this room.",
    cloudOptInFailedToast: "Failed to update cloud opt-in: {error}",
    unknownSender: "Unknown sender",
    systemSender: "System",
    filterRoomsPlaceholder: "Filter rooms...",
    clearRoomFilter: "Clear filter",
    sortRoomsLabel: "Sort rooms",
    sortRecent: "Recent",
    sortTitle: "Title",
    sortMembers: "Members",
    filterAll: "All",
    filterActive: "Active",
    filterArchived: "Archived",
    roomSearchNoMatches: "No rooms match \"{query}\".",
    toggleInspector: "Room details",
    inspectorTitle: "Room Inspector",
    inspectorOverview: "Overview",
    inspectorWorkspace: "Workspace",
    inspectorParticipants: "Participants ({count})",
    inspectorNoMembers: "No members assigned yet.",
    inspectorAddPeer: "Add peer",
    inspectorRemovePeer: "Remove {peer}",
    inspectorDangerZone: "Room Actions",
    inspectorNoCwd: "No default workspace path",
    inspectorNoWorktree: "Shared workspace (no worktree)",
    inspectorOnline: "Online",
    inspectorBusy: "Busy",
    inspectorOffline: "Offline",
    inspectorRemote: "Remote",
    inspectorCloud: "Cloud",
    toggleMessageSearch: "Search messages",
    copyMessage: "Copy",
    copiedMessageToast: "Copied message to clipboard",
    expandMessage: "Show full message ({lines} lines)",
    collapseMessage: "Collapse message",
    longMessageHint: "Long output folded",
    newMessagesCount: "{count} new",
    todayLabel: "Today",
    yesterdayLabel: "Yesterday",
    unreadBadge: "{count} unread",
    queuedDeliveriesBar: "Deliveries in flight",
    queuedDeliveriesCount: "{count} active",
    emptySelectRoom: "Select a collaboration room",
    emptySelectRoomHint: "Choose a room on the left or start a new multi-agent chat.",
    emptyTimelineHint: "Mention @peer below or write to all room members to start collaborating.",
    jumpToQuoted: "Jump to quoted message",
    membersCount: "{count} members",
    modelOverrideLabel: "Model override",
    modelOverridePlaceholder: "Optional model ID",
    kpiMessages: "Messages",
    kpiPeers: "Peers",
    kpiQueued: "Queued",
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
    tabLocal: "Local",
    tabRemote: "Remote",
    tabCloud: "Cloud",
    tabsAria: "Node categories",
    emptyTabLocal: "No local nodes configured.",
    emptyTabRemote: "No remote nodes paired yet. Connect another computer in Federation.",
    emptyTabCloud: "No cloud nodes yet. Click + Add or register one in Federation.",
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
    peerIdPlaceholder: "e.g. antigravity, dsh, chatgpt, claude, grok, codebuddy_cn, zcode, qoder, kimi, pi, or remote-worker",
    harnessKindLabel: "Harness Type",
    displayNameLabel: "Display Name",
    displayNamePlaceholder: "Human-readable name",
    descriptionLabel: "Description",
    descriptionPlaceholder: "What this peer handles in the flock",
    aliasesLabel: "Aliases",
    aliasesHint: "Optional short names (e.g. cc for claude) that other agents can target directly.",
    aliasPlaceholder: "Add alias (e.g. cc, gpt; comma-separated)",
    addAliasBtn: "Add Alias",
    removeAliasAria: "Remove alias {alias}",
    aliasReservedError: "Alias \"{alias}\" is reserved and cannot be used.",
    aliasInvalidError: "Alias \"{alias}\" cannot contain spaces.",
    aliasSelfError: "Alias \"{alias}\" matches this peer's own ID.",
    aliasConflictIdError: "Alias \"{alias}\" conflicts with existing peer @{peer}.",
    aliasConflictPeerError: "Alias \"{alias}\" is already used by @{peer}.",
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
    elicitationPolicyLabel: "MCP Elicitation Approval Policy",
    elicitationPolicyHint:
      "Controls how Flock responds to live MCP elicitation requests (such as Computer Use app access) during autonomous dispatch.",
    elicitationPolicies: {
      approve_computer_use: {
        label: "Auto-approve Computer Use only (Default)",
        desc: "Approves computer-use session requests; declines unknown MCP elicitations with an audit alert",
      },
      approve_all: {
        label: "Auto-approve all MCP elicitations",
        desc: "Approves all MCP server elicitation requests for the active session",
      },
      deny_all: {
        label: "Decline all MCP elicitations",
        desc: "Declines every MCP elicitation request and emits an Approval Blocked notice",
      },
    },
    codexPermissionModeLabel: "Codex permission mode",
    codexPermissionModes: {
      default: {
        label: "Use Codex settings",
        desc: "Use ~/.codex/config.toml without overrides.",
      },
      never: {
        label: "Never ask for approval",
        desc: "Skip approval prompts but keep the native sandbox.",
      },
      approve_for_me: {
        label: "Automatic review",
        desc: "Use on-request + auto_review + workspace-write.",
      },
      dangerously_bypass: {
        label: "Danger: bypass approvals and sandbox",
        desc: "Codex can run commands without approval or sandbox restrictions.",
      },
    },
    skipPermissionsTitle: "Skip CLI Permission Prompts (Auto Mode)",
    skipPermissionsDesc:
      "Passes native headless auto-approve flags when Flock spawns this CLI. Disabled by default (Zero-Interference): {flags}",
    skipPermissionsBadge: "Auto-Approve",
    skipPermissionsFlags: {
      antigravity: "--mode auto --dangerously-skip-permissions",
      claude: "--dangerously-skip-permissions",
      chatgpt: "approvalPolicy=never sandbox=danger-full-access / --dangerously-bypass-approvals-and-sandbox",
      grok: "--force",
      codebuddy_cn: "--dangerously-skip-permissions",
      zcode: "--mode yolo (guarded when off)",
      qoder: "--dangerously-skip-permissions",
      kimi: "Not needed — non-interactive -p mode auto-approves (--yolo is mutually exclusive with --prompt)",
      pi: "Not needed — headless -p --mode json runs without skip-permission overrides",
    },
    allowedCallersLabel: "Allowed Callers (leave empty for any)",
    allowedCallersPlaceholder: "Any peer (select peers to restrict callers)",
    allowedCallersEmpty: "No other peers available",
    clearSelection: "Clear",
    remoteBadge: "Remote",
    remoteEndpointTitle: "Federated Remote Endpoint",
    remoteHubIdLabel: "Remote Hub",
    remotePeerIdLabel: "Remote Peer",
    remoteUrlLabel: "Endpoint URL",
    remoteUrlPlaceholder: "http://192.168.1.50:47200 or https://node.example.com",
    remoteUrlRequired: "Remote endpoint URL is required.",
    remotePeerIdPlaceholder: "Optional target peer ID (defaults to this peer ID)",
    remoteAuthRefLabel: "Auth Token / Ref",
    remoteAuthRefPlaceholder: "flk_fed_..., env:VAR_NAME, or file:/path/to/token",
    remoteAuthRefKeepPlaceholder: "Saved token configured (leave blank to keep)",
    remoteAuthRefHint: "Supports raw Bearer token, hub:<id>, env:VAR, or file:/path.",
    remoteAuthConfiguredValue: "Configured (redacted)",
    cloudBadge: "Cloud Pull",
    cloudWarningTitle: "Cloud Pull Peer — Content Leaves This Machine",
    cloudWarningDesc:
      "Messages sent to this peer are uploaded to the cloud. Delivery also requires explicit per-room opt-in; unless a room opts in, messages stay local.",
    cloudNodeIdLabel: "Cloud Node ID",
    cloudNodeIdPlaceholder: "Remote cloud node_id (optional)",
    cloudTokenIdLabel: "Token ID (optional)",
    cloudTokenIdPlaceholder: "Cloud inbox token_id (optional)",
    cloudTokenIdHint:
      "Identifies the cloud-side endpoint/token used for pull inbox polling. Stores communication identity only.",
    cloudStatusTitle: "CloudPull Runtime Status",
    cloudStatusOnline: "Online",
    cloudStatusOffline: "Offline",
    cloudBusyBadge: "Busy",
    stalledBadge: "Stalled ({count})",
    remoteWaitingBadge: "Remote waiting ({count})",
    cloudUnackedLabel: "{count} unacked",
    cloudLastPollLabel: "Last poll: {time}",
    cloudNeverPolled: "Never polled",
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
    restartMessages: {
      all: "Harness integrations updated. Reload or restart any open desktop/CLI harness sessions so they pick up the updated Flock MCP configuration.",
      antigravity:
        "Antigravity plugin files updated. Reload the Antigravity window if the Flock MCP server does not appear automatically.",
      dsh_desktop:
        "DeepSeek Harness (DSH Desktop) patch updated. Please restart DeepSeek Harness Desktop so it loads the dsh-plugin-flock bundle.",
      chatgpt:
        "ChatGPT (Codex CLI) MCP configuration updated (~/.codex/config.toml). Start a new `codex` session or reopen ChatGPT to load the Flock MCP server.",
      claude:
        "Claude MCP configuration updated (~/.claude.json & Claude Desktop config). Start a new `claude` CLI session or restart Claude.app to load the Flock MCP server.",
      grok:
        "Grok Build (Cursor) MCP configuration updated (~/.cursor/mcp.json). Start a new `agent` CLI session or restart Grok Build (Cursor) to load the Flock MCP server.",
      codebuddy_cn:
        "CodeBuddy CN MCP configuration updated (~/.codebuddy/mcp.json). Start a new `buddycn --cli` session or restart CodeBuddy CN.app to load the Flock MCP server.",
      zcode:
        "ZCode MCP configuration updated (~/.zcode/cli/config.json -> mcp.servers.flock). Start a new `zcode` session or restart ZCode.app to load the Flock MCP server.",
      qoder:
        "Qoder MCP configuration updated (~/.qoder/settings.json -> mcpServers.flock). Start a new `qoder` session or restart Qoder.app to load the Flock MCP server.",
      kimi:
        "Kimi Code MCP configuration updated (~/.kimi-code/mcp.json -> mcpServers.flock). Start a new `kimi` CLI session or restart Kimi Code Desktop to load the Flock MCP server.",
      pi:
        "Pi MCP configuration updated (~/.pi/agent/mcp.json -> mcpServers.flock with \"exposure\": \"direct\"). Start a new `pi` session to load the Flock MCP server.",
    },
    allTargetsLabel: "All Harnesses",
    labels: {
      antigravity: "Antigravity",
      dsh_desktop: "DSH Desktop",
      chatgpt: "ChatGPT",
      claude: "Claude",
      grok: "Grok Build (Cursor)",
      codebuddy_cn: "CodeBuddy CN",
      zcode: "ZCode",
      qoder: "Qoder",
      kimi: "Kimi Code",
      pi: "Pi",
      remote: "Remote Peer",
      cloud: "Cloud Peer",
    },
    shortLabels: {
      antigravity: "Antigravity",
      dsh_desktop: "DSH",
      chatgpt: "ChatGPT",
      claude: "Claude",
      grok: "Grok Build",
      codebuddy_cn: "CodeBuddy CN",
      zcode: "ZCode",
      qoder: "Qoder",
      kimi: "Kimi Code",
      pi: "Pi",
      remote: "Remote",
      cloud: "Cloud",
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
    skipPermissionsLabel: "Auto-Approve",
    skipPermissionsBadge: "Skip Permissions",
    skipPermissionsSavedOn: "Enabled skip-permissions (auto mode) for {name}",
    skipPermissionsSavedOff: "Disabled skip-permissions for {name}",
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
      "Install a supported harness (Antigravity, DSH Desktop, ChatGPT, Claude, Grok Build, CodeBuddy CN, ZCode, Qoder, Kimi Code, or Pi) and click Refresh.",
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
    newInstalledToastTitle: "New harness detected: {names}",
    newInstalledToastDesc: "Not connected to Flock yet. Configure now?",
    goConfigure: "Configure",
  },
  sessiongraph: {
    searchPlaceholder: "Search cross-harness history (Chinese & English supported)...",
    searchBtn: "Search",
    searching: "Searching...",
    sourceLabel: "Source",
    sourceAll: "All Sources",
    sources: {
      dsh: "DSH Desktop",
      antigravity: "Antigravity",
      chatgpt: "ChatGPT",
      claude: "Claude",
      grok: "Grok Build",
      codebuddy: "CodeBuddy CN",
      zcode: "ZCode",
      qoder: "Qoder",
      kimi: "Kimi Code",
      pi: "Pi",
      flock_rooms: "Flock Rooms",
    },
    workspacePlaceholder: "Filter workspace path...",
    reindexBtn: "Re-index",
    reindexing: "Indexing...",
    statsIndexed: "{sessions} sessions · {entries} entries · {workspaces} workspaces · {size}",
    statsNotIndexed: "Index not built yet — click Re-index to scan local sessions.",
    rebuildRequired: "This index was built by an older version of Flock",
    rebuildHint: "Rebuild from the selected session sources to search your history. Check that the original files are available first.",
    rebuildRemoteHint: "Open Flock on the computer that owns this index to rebuild it.",
    reindexDone: "Indexed {discovered} files ({added} added, {updated} updated, {skipped} skipped) in {elapsed}ms.",
    resultsHeading: "{count} results (total {total})",
    truncatedNote: "Showing top matches",
    emptyPromptTitle: "Search across all your AI harness histories",
    emptyPromptDesc:
      "Find past discussions, tool calls, and decisions across DSH, Antigravity, ChatGPT, Claude, Grok Build, CodeBuddy CN, ZCode, Qoder, Kimi Code, Pi, and Flock Rooms.",
    noResults: "No matching entries found for \"{query}\".",
    untitledSession: "Untitled session",
    setupSourcesBtn: "Setup & Sync Sources",
    copySessionTooltip: "Click to copy full session ID",
    copiedBadge: "Copied",
    nodeLabel: "Node",
    nodeLocal: "Local Node Only",
    nodeAll: "All Nodes (Local + Remote)",
    modeLabel: "Mode",
    modeRecall: "Thin Cards (Recall)",
    modeSearch: "Exact Snippets",
    modeRecallHint: "BM25 + local vector hybrid recall with compact anchors",
    modeSearchHint: "Full-text exact snippet matches",
    anchorLabel: "Anchor",
    anchorSeqRange: "seq {start}–{end}",
    anchorTurnRange: "turns {start}–{end}",
    recallMeta: "{cards} cards · ~{tokens} tokens ({chars} chars)",
    degradedBadge: "BM25 fallback",
    embeddingSectionTitle: "Embeddings and indexing",
    refinerSectionTitle: "Memory refiner",
    scoreLabel: "Score {score}",
    filesLabel: "Files",
    expandWindowBtn: "Inspect Local Window",
    closeWindowBtn: "Close Window",
    loadingWindow: "Loading session window...",
    windowHeader: "Local Context · seq {start}–{end}",
    windowEmpty: "No entries in this window.",
    foldToolsLabel: "Fold heavy tool outputs",
    foldedBadge: "Folded ({chars} chars)",
    expandToolBtn: "Expand Full Tool Output",
    collapseToolBtn: "Collapse Tool Output",
    loadingEvent: "Loading full event...",
    toolExitCodeLabel: "Exit {code}",
    budgetLabel: "Char budget",
    budgetUsage: "{used} / {budget} chars",
    budgetTruncatedBadge: "Budget capped",
    loadMoreBtn: "Load More Snippets",
    loadingMoreBtn: "Loading...",
    entryKinds: {
      user: "User",
      assistant: "Assistant",
      tool: "Tool",
      tool_result: "Tool Result",
      title: "Title",
      session_link: "Session Link",
    },
    engineBadge: "v6 RAG",
    searchShortcutHint: "⌘K",
    workspaceAll: "All Workspaces",
    workspaceLabel: "Workspace",
    timeRangeLabel: "Time range",
    timeRangeAll: "All",
    timeRange24h: "24h",
    timeRange7d: "7d",
    timeRange30d: "30d",
    clearFiltersBtn: "Reset filters",
    recentMemoriesTitle: "Recent Cross-Harness Memories",
    recentMemoriesCount: "{count} sessions",
    activeWorkspacesTitle: "Active Workspaces",
    quickQueriesLabel: "Try recalling",
    quickQueries: ["error failed", "migration upgrade", "build compile", "config auth"],
    digestIntentTag: "Intent",
    digestAnswerTag: "Conclusion",
    digestErrorTag: "Error",
    digestFilesTag: "Files",
    inspectorTitle: "Context Reader",
    inspectorEmptyTitle: "Cross-Harness Memory Overview",
    inspectorEmptyDesc:
      "Select any memory card or session on the left to read its focused context slice, check touched files, or share it with a room.",
    inspectorLayer1Title: "1 · Unified Local Index",
    inspectorLayer1Desc: "Scans and indexes conversations across all connected AI tools locally without modifying source files.",
    inspectorLayer2Title: "2 · Compact Memory Cards",
    inspectorLayer2Desc: "Highlights intent, conclusion, errors, and touched files so you can scan matches at a glance.",
    inspectorLayer3Title: "3 · Focused Context Reader",
    inspectorLayer3Desc: "Opens right at the matching turn with long tool outputs collapsed by default and adjustable reading length.",
    inspectorCloseBtn: "Close inspector",
    inspectorBackBtn: "Back to memories",
    foldedCountBadge: "{count} folded",
    copyRawBtn: "Copy JSON",
    recentSessionMeta: "{turns} turns · {entries} entries",
    windowRangeNote: "around #{seq} · ±{turns} turns",
    windowSliceNote: "paginated slice",
    recallModeShort: "Recall",
    searchModeShort: "Exact",
    notIndexedCta: "Configure Sources",
    loadMoreNextSeq: "Load more from seq #{seq}",
    modeTouched: "File Trail",
    modeTouchedHint: "Trace files modified or inspected across all harnesses",
    touchedSearchPlaceholder: "Filter file path (e.g. query.rs, styles.css)...",
    touchedCountBadge: "{count}× touched",
    touchedSessionsLabel: "Sessions",
    touchedEmpty: "No matching file activity found.",
    touchedFilterTip: "Click a file chip to trace it across all harnesses",
    roleFilterLabel: "Role",
    roleAll: "All Roles",
    sourceMapTitle: "Cross-Harness Memory Map",
    metricSessions: "Sessions",
    metricDigests: "Memory Cards",
    metricWorkspaces: "Workspaces",
    metricSize: "Index Size",
    lastSyncedLabel: "Last indexed {time}",
    recentSearchesLabel: "Recent",
    clearHistoryBtn: "Clear",
    loadMoreHistoryBtn: "Load more history",
    inspectorTabContext: "Context",
    inspectorTabFiles: "Files",
    inspectorTabLineage: "Lineage",
    windowTurnsLabel: "Turns",
    budgetUnlimited: "Full",
    jumpToAnchorBtn: "Jump to anchor",
    copyMarkdownBtn: "Copy Markdown",
    copiedMarkdownBadge: "Copied MD",
    lineageAncestors: "Parent Sessions",
    lineageDescendants: "Child Sessions",
    lineageCurrent: "Current",
    lineageEmpty: "No parent or child sessions linked.",
    lineageLoading: "Loading session lineage...",
    filesLoading: "Extracting touched files...",
    filesEmpty: "No tool-touched files recorded in this session.",
    keyboardHint: "⌘K search · ↑↓ navigate · Esc back",
    signalBm25: "Lexical",
    signalVec: "Semantic",
    copyMsgTooltip: "Copy message text",
    sourceChipAll: "All",
    searchModeRecallBadge: "Smart Match",
    errorsOnlyToggle: "Errors only",
    errorsOnlyHint: "Only show memory cards containing real error signals",
    loadMoreResultsBtn: "Load more results",
    loadEarlierBtn: "Load earlier context",
    loadingEarlierBtn: "Loading earlier...",
    engineTooltip: "v6 RAG local hybrid engine: CJK/EN BM25 + 512-dim offline hashed vectors fused via RRF",
    signalExactAnd: "Exact",
    signalCoverage: "{pct}% match",
    signalBm25Tooltip: "Lexical BM25 rank #{rank}",
    signalVecTooltip: "Local vector similarity score {score}",
    signalExactAndTooltip: "All query terms matched directly (exact AND)",
    signalCoverageTooltip: "Query term coverage: {pct}%",
    recentErrorsTitle: "Recent Error Memories",
    recentErrorsEmpty: "No recent error memories detected.",
    recentErrorsHint: "Click to jump straight to the failing context",
    sendToCollabBtn: "Send to Room",
    sendToCollabTooltip: "Send this memory digest or excerpt to a collaboration room or peer",
    sendDialogTitle: "Share Memory to Collaboration",
    sendModeRoom: "Existing Room",
    sendModePeer: "New Room with Peer",
    sendSelectRoomLabel: "Destination room",
    sendNoRoomsHint: "No active rooms yet — switch to \"New Room with Peer\" to start one.",
    sendSelectPeersLabel: "Notify peer(s)",
    sendNoPeersHint: "No peers registered yet.",
    sendRoomTitleLabel: "New room title (optional)",
    sendRoomTitlePlaceholder: "e.g. Follow up on build failure",
    sendContentFormatLabel: "Content format",
    sendFormatDigest: "Compact Digest",
    sendFormatMarkdown: "L3 Context Markdown",
    sendNoteLabel: "Lead-in note (optional)",
    sendNotePlaceholder: "Add context or ask a follow-up question...",
    sendPreviewLabel: "Message preview",
    sendSubmitBtn: "Send Memory",
    sendingBtn: "Sending...",
    sendToastSent: "Sent memory to {target}",
    sendToastOpenRoom: "Open Room",
    sendOnlineBadge: "online",
    sendOfflineBadge: "offline",
    sendErrorNoPeer: "Select at least one target peer to deliver this message.",
    sendErrorNoRoom: "Select an existing room first.",
    sendCloseBtn: "Close",
    codeCopyBtn: "Copy",
    codeCopiedBadge: "Copied",
    cancelBtn: "Cancel",
    vault: {
      title: "Memory vault",
      scopeLabel: "Scope",
      scope: {
        all: "All scopes",
        global: "Global",
        workspace: "Workspace",
        agent: "Agent",
        shared: "Shared",
      },
      typeLabel: "Note type",
      allTypes: "All types",
      type: {
        user: "User",
        feedback: "Feedback",
        project: "Project",
        reference: "Reference",
      },
      search: "Search notes",
      filter: "Filter notes",
      clearFilters: "Clear filters",
      refresh: "Refresh notes",
      empty: "No notes yet. Create your first note to get started.",
      noMatches: "No notes match your search or filters.",
      loading: "Loading notes…",
      loadError: "Could not load notes. {error}",
      retry: "Retry",
      noteTitle: "Title",
      noteContent: "Content",
      create: "New note",
      edit: "Edit note",
      save: "Save",
      saving: "Saving…",
      saved: "Note saved",
      saveError: "Could not save this note. {error}",
      delete: "Delete note",
      deletePrompt: "Delete “{title}”? This cannot be undone.",
      confirmDelete: "Confirm deletion",
      deleted: "Note deleted",
      deleteError: "Could not delete this note. {error}",
      cancel: "Cancel",
      capacity: {
        label: "MEMORY.md usage",
        linesAria: "MEMORY.md line usage",
        bytesAria: "MEMORY.md size in bytes",
        lines: "{lines} / 200 lines",
        bytes: "{bytes} bytes / 25 KB",
        warning: "MEMORY.md is at 80% or more of its line or size limit.",
        exceeded: "MEMORY.md exceeds 200 lines or 25 KB. Shorten the index.",
      },
      staleness: {
        age: "Days since last update · {days}",
        review: "Needs review",
        expired: "Expired",
      },
      etagConflict: "412 · The note’s ETag has changed. Reload the latest version before saving.",
      concurrentEdit: "409 · Another edit conflicts with yours. Review the latest changes.",
      reload: "Reload latest version",
      overwrite: "Save and overwrite",
      overwritePrompt: "Overwrite the latest version? Your draft will replace changes made by others.",
      rejected: "422 · Content safety check failed. The note was not saved. Review the content and try again.",
      unavailable: "404 · Vault unavailable. Recall cards are read-only.",
      offline: "Offline. Recall cards are available in read-only mode.",
      consolidate: {
        title: "Auto-Dream · Consolidate notes",
        dryRun: "Preview changes",
        dryRunHint: "Preview only (dry_run). No notes will be changed.",
        wouldMerge: "To merge · {count}",
        wouldRemove: "To remove · {count}",
        wouldSkip: "To skip · {count}",
        run: "Consolidate notes",
        running: "Consolidating notes…",
        complete: "Consolidation complete",
        report: "Consolidation report",
        merged: "Merged · {count}",
        removed: "Removed · {count}",
        skipped: "Skipped · {count}",
        error: "Could not consolidate notes. {error}",
      },
    },
    rag: {
      hybrid: "Hybrid · 512d RRF",
      hybridHint: "This search used BM25 and 512-dimensional vector retrieval, combined with RRF.",
      bm25: "BM25",
      bm25Hint: "Lexical search only. No vector results were used.",
      degraded: "BM25 fallback",
      modelMismatch: "The embedding model differs from the indexed model.",
      dimensionMismatch: "Vector dimensions do not match the index.",
      vectorUnavailable: "Vector retrieval is unavailable.",
    },
    inspector: {
      title: "Session details",
      rawEvent: "Raw event",
      expand: "Show full text",
      collapse: "Collapse",
      truncated: "This event was truncated. Only part of the content is shown.",
      anchorMismatch: "The event does not match the anchor. Copying and sharing are disabled.",
      earlier: "Earlier events",
      newer: "Newer events",
      loading: "Loading events…",
      loadError: "Could not load events. {error}",
      copy: "Copy",
      share: "Share",
      close: "Close",
      tabsAria: "Session detail tabs",
      paginationAria: "Browse session events",
      copyAria: "Copy event content",
      shareAria: "Share event content",
      closeAria: "Close session details",
    },
    sendMemory: {
      destination: "Destination mode",
      offline: "Offline. Reconnect to send this draft.",
      onePeer: "Choose exactly one peer to use an existing session.",
      requireSession: "Enter or select a session ID.",
      loadingSessions: "Loading sessions…",
      sessionError: "Unable to load sessions",
      emptySessions: "No sessions found. Enter a session ID manually.",
      sessionPicker: "Loaded sessions",
      shared: "Shared memory",
      roomPrefix: "Memory",
      title: "Send memory",
      target: "Send to",
      chooseTarget: "Choose a recipient",
      loading: "Loading recipients…",
      loadError: "Could not load recipients. {error}",
      empty: "No recipients available.",
      retry: "Retry",
      strategyLabel: "Session strategy",
      strategy: {
        auto: "Auto",
        new: "New session",
        existing: "Existing session",
      },
      workspace: "Session working directory (optional)",
      sessionTitle: "Session title (optional)",
      sessionId: "Existing session ID",
      characters: "Characters · {chars}",
      bytes: "{bytes} bytes / 64 KiB",
      overLimit: "Message exceeds 64 KiB. Shorten it before sending.",
      send: "Send",
      sending: "Sending…",
      timeout: "Timed out after 30 seconds. Check delivery before retrying.",
      cancel: "Cancel",
      cancelled: "Stopped waiting for confirmation. Delivery is unknown.",
      queued: "Recipient offline. Message queued for delivery.",
      sent: "Memory sent to {target}",
      error: "Could not send memory. {error}",
    },
  },
  wizard: {
    title: "SessionGraph Setup & Live Sync",
    subtitle: "Index local AI harness histories into Flock's isolated search graph",
    discoveringTitle: "Scanning Local AI Harnesses...",
    discoveringDesc:
      "Inspecting DSH, Antigravity, ChatGPT, Claude, Grok Build, CodeBuddy CN, ZCode, Qoder, Kimi Code, Pi, and Flock Rooms read-only without modifying any source files.",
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
    openSearchBtn: "Open Global Memory",
    enterConsoleBtn: "Enter Console",
    resyncBtn: "Reconfigure Sources",
    retrySyncBtn: "Retry Sync",
    sourceStatus: {
      pending: "Pending",
      scanning: "Scanning",
      parsing: "Parsing",
      done: "Done",
    },
    sync: {
      partialFailure: "Sync completed with partial failures",
      disclosure: "Some sessions could not be synced. Expand the report to review failures and skipped sessions.",
      report: {
        failed: "Failed · {count}",
        skipped: "Skipped · {count}",
        added: "Added · {count}",
        updated: "Updated · {count}",
        removed: "Removed · {count}",
      },
      progressAria: "Sync progress",
      running: "Syncing…",
      backoff: "Retrying in {seconds} s…",
      pollError: "Could not check sync progress. {error}",
      cancelled: "Sync cancelled",
      complete: "Sync complete · 100%",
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
    powerTitle: "Power & Hibernation",
    powerDesc:
      "Automatically put flockd into deep sleep after inactivity, stopping the Iroh P2P sidecar and idle downstream MCP servers. Any local MCP, CLI, or UI call wakes it instantly.",
    powerOff: "Off",
    power30m: "30 min",
    power60m: "1 hour",
    powerStatusAwake: "Active",
    powerStatusSleeping: "Sleeping (on-demand wake)",
    powerSleepNow: "Sleep Now",
    powerWakeNow: "Wake Now",
    powerBannerText: "Flock is in deep sleep to save battery — any MCP/CLI call or click wakes it instantly.",
    powerHint: "Recommended: 30m/1h on MacBook batteries; Off on always-on Mac mini / server hosts needing 24/7 inbound P2P.",
    zeroInterferenceTitle: "Local Desktop Preferences Only",
    zeroInterferenceDesc:
      "Stored locally for Flock Desktop UI — never reads or modifies any harness model, provider, or config.",
    resetDefaults: "Reset to Defaults",
    replayOnboarding: "Replay Quick Tour",
    sessiongraphTitle: "SessionGraph History Sources",
    sessiongraphDesc:
      "Configure which local AI harness histories are indexed into Flock's isolated search database.",
    setupSourcesBtn: "Setup & Sync Sources",
    update: {
      title: "Software Update",
      desc: "Check GitHub Releases, verify SHA-256 checksums, and update Flock Desktop & bundled CLI/adapters.",
      currentVersionLabel: "Current",
      latestVersionLabel: "Latest",
      upToDateBadge: "Up to date",
      availableBadge: "v{version} available",
      checkBtn: "Check for Updates",
      checkingBtn: "Checking...",
      installBtn: "Download & Update",
      installingBtn: "Updating...",
      openGithubBtn: "View on GitHub",
      notesToggleShow: "Show Release Notes",
      notesToggleHide: "Hide Release Notes",
      uncheckedHint: "Click \"Check for Updates\" to query GitHub Releases.",
      upToDateHint: "You are running the latest version.",
      desktopOnlyHint: "In-app updates are only available inside Flock Desktop.",
      noAssetHint: "No prebuilt installer matched this platform; please download manually from GitHub.",
      checkFailedToast: "Failed to check updates: {err}",
      installFailedToast: "Update failed: {err}",
      upToDateToast: "Flock v{version} is already up to date.",
      availableToast: "New version Flock v{version} is available.",
      updateNowAction: "Update Now",
      viewUpdateAction: "View Update",
      postUpdateApplyFailedTitle: "Post-update plugin sync failed (v{version})",
      postUpdateDoctorWarnTitle: "Post-update check for v{version} found {count} issue(s)",
      postUpdateCheckHint: "Open Integrations to inspect and re-apply.",
    },
  },
  mcp: {
    headerTitle: "Unified MCP Gateway & Discovery",
    headerDesc:
      "Manage global stdio / HTTP / SSE MCP servers, gate per-harness access, and adopt unmanaged configs with one-click rollback.",
    refreshScan: "Refresh / Scan",
    addMcp: "Add MCP",
    globalRollback: "Global Rollback",
    searchPlaceholder: "Filter managed or discovered MCP servers...",
    filterAll: "All ({count})",
    filterManaged: "Managed ({count})",
    filterUnmanaged: "Discovered ({count})",
    kpiManaged: "Managed Servers",
    kpiActive: "Running / Cached",
    kpiTools: "Cached Tools",
    kpiDiscovered: "Unmanaged Groups",
    managedHeading: "Managed MCP Gateway ({count})",
    managedEmptyTitle: "No managed MCP servers yet",
    managedEmptyDesc:
      "Click Add MCP to register a server in Flock's gateway, or adopt a discovered server below.",
    discoveredHeading: "Discovered Unmanaged MCPs ({count})",
    discoveredEmptyTitle: "No unmanaged MCP servers discovered",
    discoveredEmptyDesc:
      "Local harness MCP configurations are clean or already managed by Flock.",
    toolCount: "{count} tools",
    toolCountSingular: "{count} tool",
    toolsInspectorTooltip: "Click to inspect cached tools & JSON schemas",
    peerAccessLabel: "Harness Access Matrix",
    keepAliveLabel: "Keep Alive",
    keepAliveTooltip:
      "Keep warm instead of closing after idle timeout (default 600s). Mainly useful for stdio servers to avoid cold-start spawn latency and keep in-process state; HTTP/SSE servers run externally so toggling this has minimal effect.",
    refreshTools: "Refresh Tools",
    disconnect: "Disconnect",
    edit: "Edit",
    rollback: "Rollback",
    deleteBtn: "Delete",
    stashedBadge: "{count} stashed",
    conflictBadge: "Conflict",
    lockedBadge: "Locked",
    readOnlyBadge: "Read-only source",
    builtinGatewayBadge: "Built-in Gateway",
    builtinGatewayDesc:
      "Flock's built-in MCP gateway. Managed via Harnesses; exposes collaboration and downstream proxy tools.",
    builtinGatewayManagedBy: "Managed in Harnesses",
    builtinGatewayPeersLabel: "Configured Harnesses",
    adoptBtn: "Adopt & Take Over",
    runtimeStatuses: {
      running: "Running",
      connected: "Connected",
      cached: "Cached",
      idle: "Idle",
      stopped: "Stopped",
      error: "Error",
      unindexed: "Unindexed",
    },
    lastUsedLabel: "Last used: {time}",
    toolsUpdatedLabel: "Tools cached: {time}",
    kvTransport: "Transport",
    kvCommandUrl: "Endpoint",
    kvPeers: "Harnesses",
    kvStatus: "Runtime",
    colServer: "MCP Server",
    colTransportStatus: "Endpoint & Runtime",
    colPeersMatrix: "Harness Access",
    colActions: "Controls",
    formModalAddTitle: "Add Managed MCP Server",
    formModalEditTitle: "Edit MCP Server — {id}",
    tabForm: "Form",
    tabRawJson: "Raw JSON",
    serverIdLabel: "Server ID",
    serverIdPlaceholder: "e.g. chrome-devtools, filesystem, github",
    descriptionLabel: "Description (optional)",
    descriptionPlaceholder: "What tools or capabilities this MCP server provides",
    transportTypeLabel: "Transport",
    commandLabel: "Command",
    commandPlaceholder: "e.g. npx, uvx, node",
    argsLabel: "Arguments (one per line)",
    argsPlaceholder: "-y\n@modelcontextprotocol/server-filesystem\n/path/to/dir",
    cwdLabel: "Working Directory (optional)",
    cwdPlaceholder: "/path/to/workspace",
    urlLabel: "Endpoint URL",
    urlPlaceholder: "https://example.com/mcp",
    envVarsLabel: "Environment Variables",
    headersLabel: "HTTP Headers",
    addPairBtn: "Add",
    keyPlaceholder: "KEY",
    valuePlaceholder: "VALUE",
    idleTimeoutLabel: "Idle Timeout (s)",
    callTimeoutLabel: "Call Timeout (s)",
    rawJsonLabel: "Server Config JSON",
    rawJsonHint:
      "Supports full server payload or standard { \"command\", \"args\", \"env\" } / { \"url\", \"headers\" } / { \"mcpServers\": { ... } } format.",
    rawJsonInvalid: "Invalid JSON configuration: {error}",
    saveServerBtn: "Save Server",
    savingBtn: "Saving...",
    savedToast: "Saved MCP server \"{id}\"",
    deletedToast: "Removed MCP server \"{id}\" and restored any stashed configs",
    refreshedToolsToast: "Refreshed {count} tools for \"{id}\"",
    disconnectedToast: "Disconnected \"{id}\"",
    deleteTitle: "Delete MCP Server",
    deleteConfirm:
      "Remove \"{id}\" from Flock's managed MCP gateway? Any stashed original configs will be restored automatically and reappear under Discovered.",
    inspectorTitle: "Tool & Schema Inspector — {id}",
    inspectorSearchPlaceholder: "Filter tools by name or description...",
    inspectorEmptyTools: "No cached tools found for this server yet.",
    inspectorSelectTool: "Select a tool on the left to inspect its input schema.",
    inspectorInputSchema: "Input Schema (JSON Schema)",
    inspectorLoading: "Loading schema...",
    adoptTitle: "Adopt & Take Over MCP — {id}",
    adoptSourceLabel: "Choose Source of Truth",
    adoptConflictTitle: "Cross-Harness Configuration Diff",
    adoptPeersLabel: "Enable in Flock Gateway For",
    adoptTakeOverLabel: "Replace Original Config With Flock Stash",
    adoptTakeOverHint:
      "Checked harnesses will have their original MCP entry stashed and replaced by Flock's unified gateway.",
    adoptPreviewBtn: "Preview Dry-Run Diff",
    adoptConfirmBtn: "Confirm Adopt & Take Over",
    rollbackPreviewTitle: "Dry-Run Rollback Preview",
    rollbackGlobalTitle: "Global MCP Rollback Preview",
    rollbackSingleTitle: "Rollback MCP — {id}",
    rollbackNoActions: "No stashed MCP configurations to roll back.",
    rollbackConfirmBtn: "Confirm Rollback",
    mutationPreviewActions: "Planned File Actions ({count})",
    cancel: "Cancel",
    close: "Close",
    back: "Back",
    validationIdRequired: "Server ID is required",
    validationCommandRequired: "Command is required for stdio transport",
    validationUrlRequired: "URL is required for HTTP/SSE transport",
    externalSourcesBtn: "External Sources",
  },
  skills: {
    headerTitle: "Centralized Skills Library & Discovery",
    headerDesc:
      "Author or import SKILL.md packages once, toggle per-harness distribution, and adopt unmanaged skills without conflicts.",
    refreshScan: "Refresh / Scan",
    newSkill: "New Skill",
    importSkill: "Import Folder / .zip",
    globalRollback: "Global Rollback",
    searchPlaceholder: "Search managed or discovered skills...",
    filterAll: "All ({count})",
    filterManaged: "Managed ({count})",
    filterUnmanaged: "Discovered ({count})",
    kpiManaged: "Managed Skills",
    kpiDistributed: "Active Links",
    kpiDiscovered: "Unmanaged Groups",
    kpiConflicts: "Conflicts",
    managedHeading: "Managed Skills Library ({count})",
    managedEmptyTitle: "No managed skills yet",
    managedEmptyDesc:
      "Create a new SKILL.md, import a local folder or .zip archive, or adopt a discovered skill below.",
    discoveredHeading: "Discovered Unmanaged Skills ({count})",
    discoveredEmptyTitle: "No unmanaged skills discovered",
    discoveredEmptyDesc:
      "All scanned harness skill directories are clean or already managed by Flock.",
    fileCount: "{count} files",
    fileCountSingular: "{count} file",
    sourceOriginLabel: "Origin: {origin}",
    peerAccessLabel: "Harness Distribution",
    editSkillMd: "View / Edit SKILL.md",
    rollback: "Rollback",
    deleteBtn: "Delete",
    stashedBadge: "{count} stashed",
    conflictBadge: "Hash Conflict",
    lockedBadge: "Locked",
    readOnlyBadge: "Read-only source",
    symlinkBadge: "-> {target}",
    hashLabel: "hash: {hash}",
    adoptBtn: "Adopt & Take Over",
    colSkill: "Skill",
    colMeta: "Files & Origin",
    colPeersMatrix: "Harness Distribution",
    colActions: "Actions",
    editorNewTitle: "New Skill",
    editorEditTitle: "Edit SKILL.md — {id}",
    skillIdLabel: "Skill ID",
    skillIdPlaceholder: "e.g. code-review, release-checklist",
    skillMdLabel: "SKILL.md Content",
    skillMdPlaceholder: "---\nname: my-skill\ndescription: When to use this skill\n---\n\n# Instructions\n",
    loadingContent: "Loading SKILL.md...",
    saveSkillBtn: "Save Skill",
    savingBtn: "Saving...",
    savedToast: "Saved skill \"{id}\"",
    importedToast: "Imported skill \"{id}\"",
    deletedToast: "Deleted skill \"{id}\"",
    importModalTitle: "Import Local Folder or .zip Archive",
    importPathLabel: "Local Folder or .zip Path",
    importPathPlaceholder: "/Users/you/skills/my-skill or ~/Downloads/my-skill.zip",
    importPathHint: "Folder must contain SKILL.md (or a single top-level folder inside the .zip).",
    importOverrideIdLabel: "Skill ID Override (optional)",
    importOverrideIdPlaceholder: "Leave blank to infer from folder or .zip name",
    importConfirmBtn: "Import Skill",
    deleteTitle: "Delete Skill",
    deleteConfirm:
      "Delete managed skill \"{id}\" from Flock's library? Distributed symlinks for this skill will be cleaned up.",
    adoptTitle: "Adopt & Take Over Skill — {id}",
    adoptSourceLabel: "Choose Source of Truth",
    adoptConflictTitle: "Content Hash Conflict Diff",
    adoptPeersLabel: "Distribute Managed Skill To",
    adoptTakeOverLabel: "Replace Original Directories With Flock Links",
    adoptTakeOverHint:
      "Checked harnesses will have their original skill directory/symlink stashed and replaced by Flock's central copy.",
    adoptPreviewBtn: "Preview Dry-Run Diff",
    adoptConfirmBtn: "Confirm Adopt & Take Over",
    rollbackGlobalTitle: "Global Skills Rollback Preview",
    rollbackSingleTitle: "Rollback Skill — {id}",
    rollbackNoActions: "No stashed skill entries to roll back.",
    rollbackConfirmBtn: "Confirm Rollback",
    mutationPreviewActions: "Planned File Actions ({count})",
    cancel: "Cancel",
    close: "Close",
    back: "Back",
    validationIdRequired: "Skill ID is required",
    validationContentRequired: "SKILL.md content cannot be empty",
    validationPathRequired: "Source folder or .zip path is required",
    externalSourcesBtn: "External Sources",
  },
  externalSources: {
    modalTitleMcp: "External MCP Scan Sources",
    modalTitleSkill: "External Skill Scan Sources",
    modalDesc:
      "Auto-detected third-party managers plus your custom paths. You can take them over into Flock with full backup and one-click rollback.",
    autoHeading: "Auto-Detected Sources",
    customHeading: "Custom Scan Sources",
    emptyAuto: "No extra external sources detected on disk.",
    emptyCustom: "No custom scan sources added yet.",
    labelField: "Source Name",
    labelPlaceholder: "e.g. Cursor / Dotfiles / Team Hub",
    pathFieldMcp: "MCP Config Path (.json or .toml)",
    pathFieldSkill: "Skills Directory Path",
    pathPlaceholderMcp: "~/.cursor/mcp.json or /path/to/config.json",
    pathPlaceholderSkill: "~/.agents/skills or /path/to/skills",
    addBtn: "Add Scan Source",
    removeBtn: "Remove",
    addedToast: "Added custom source `{label}`",
    removedToast: "Removed custom source `{id}`",
    autoBadge: "Auto",
    customBadge: "Custom",
    linkedLibLabel: "External Library",
  },
  goals: {
    attentionHeading: "Needs Your Attention",
    attentionEmpty: "Everything is running quietly.",
    filterAll: "All",
    filterActive: "Active",
    filterAttention: "Attention",
    emptyList: "No Goal DAGs yet. Ask any connected peer (cc, codex, dsh, antigravity) to create one via flock_goal.",
    selectPrompt: "Select a Goal DAG to inspect tasks and progress.",
    progressLabel: "{done}/{total} done",
    originLabel: "Origin",
    workspaceLabel: "Workspace",
    taskWorkspaceLabel: "Task Workspace",
    objectiveLabel: "Goal Objective",
    instructionLabel: "Task Instruction",
    acceptanceLabel: "Acceptance",
    openRoomBtn: "Open Room",
    pauseBtn: "Pause",
    resumeBtn: "Resume",
    cancelBtn: "Cancel Goal",
    approveGoalBtn: "Approve Cmds & Start",
    confirmApprovePrompt: "Run these shell commands on your machine?",
    confirmApproveYes: "Confirm & Run",
    skipVerifyBtn: "Reject Cmds, Run Tasks",
    approveTaskBtn: "Approve Done",
    retryTaskBtn: "Retry",
    confirmCancelPrompt: "Cancel entire goal?",
    confirmCancelYes: "Confirm Cancel",
    confirmCancelNo: "Keep",
    collapseAttentionBtn: "Collapse",
    expandAttentionBtn: "Expand",
    loadMoreEventsBtn: "Load more events",
    loadingEventsLabel: "Loading...",
    approvedGoalToast: "Commands approved; Goal started.",
    skippedVerifyToast: "Commands rejected; tasks started without verify_cmd.",
    cancelledGoalToast: "Goal cancelled (kept in All list).",
    deleteBtn: "Delete",
    confirmDeletePrompt: "Delete this goal record?",
    confirmDeleteYes: "Confirm Delete",
    deletedGoalToast: "Goal deleted.",
    answerPlaceholder: "Type your answer (click Submit or press ⌘/Ctrl+Enter)...",
    answerBtn: "Submit Answer",
    verifyHeading: "Verification Commands Requiring Approval",
    blockedByLabel: "Blocked by",
    lockLabel: "Lock",
    attemptLabel: "Attempt",
    retryLabel: "Retries",
    leaseLabel: "Lease expires",
    summaryLabel: "Delivery Summary",
    verifyOutputLabel: "Verify Output",
    eventsHeading: "Recent Events",
    roomBannerViewGoal: "View Goal",
    roomBannerProgress: "Goal Progress: {done}/{total} done",
    dag: {
      heading: "Dependencies",
      empty: "This goal has no tasks yet.",
      hint: "Select a task to trace its dependencies. Drag the canvas to pan.",
      upstream: "Upstream",
      downstream: "Downstream",
      zoomIn: "Zoom in",
      zoomOut: "Zoom out",
      reset: "Reset to 100%",
      fit: "Fit all tasks",
      expand: "Focus view",
      collapse: "Exit focus view",
      locate: "Show in graph",
      details: "Task details",
      distribution: "Tasks by status",
      nextStatus: "{status} ({count}) · Show next task with this status",
      canvas: "Task graph. Use the arrow keys to scroll.",
      minimap: "Task overview. Click to jump or drag the visible area to pan.",
      issues: "Tasks with dependency issues ({count})",
      invalid: "Invalid task key or dependency data",
      duplicateKey: "Duplicate key",
      duplicateDependency: "Repeated dependencies shown once",
      unresolved: "Missing or ambiguous dependencies",
      cycle: "Dependency cycle. Edges within the cycle are hidden.",
      blockedByDependency: "Waiting for {tasks}",
      blockedByFailed: "Blocked by failed upstream: {tasks}",
      blockedByCancelled: "Blocked by cancelled upstream: {tasks}",
      blockedByLock: "Waiting for lock held by {holder}",
      blockedByInvalid: "Cannot schedule because dependency data is invalid",
      locateBlocker: "Show blocker",
      search: "Find tasks",
      searchPlaceholder: "Search key, title or assignee",
      searchCount: "{matches}/{total} matched",
      searchAll: "{total} tasks",
      clearSearch: "Clear task search",
      nextMatch: "Show next match",
    },
    statuses: {
      pending_approval: "Pending Approval",
      active: "Active",
      paused: "Paused",
      needs_attention: "Needs Attention",
      completed: "Completed",
      failed: "Failed",
      cancelled: "Cancelled",
    },
    taskStatuses: {
      pending: "Ready to schedule",
      blocked: "Blocked",
      locked: "Waiting for lock",
      paused: "Goal paused",
      approval: "Awaiting approval",
      unknown: "Unknown",
      running: "Running",
      needs_input: "Needs Input",
      needs_review: "Needs Review",
      done: "Done",
      failed: "Failed",
      cancelled: "Cancelled",
    },
    toastAction: "Open Goals",
    toastPendingApproval: "Approval needed before running verify commands",
    toastPendingApprovalWithDetail: "Approval needed: {detail}",
    toastNeedsInput: "Needs reply: {detail}",
    toastNeedsReview: "Needs human review: {detail}",
    toastCompleted: "Goal completed ({detail})",
    toastCompletedSimple: "Goal completed",
    toastFailed: "Execution failed: {detail}",
  },
  logs: {
    tabCommands: "Command Logs",
    tabDaemon: "Daemon Logs",
    searchPlaceholder: "Search flock CLI / MCP commands, output, errors, or cwd...",
    daemonSearchPlaceholder: "Filter daemon log lines...",
    filterAll: "All",
    filterCli: "CLI",
    filterMcp: "MCP",
    filterHook: "Hook",
    filterWorker: "Worker",
    filterFailed: "Failed",
    filterOk: "OK",
    refresh: "Refresh",
    loadMore: "Load older ({shown}/{total})",
    loadingMore: "Loading...",
    clearLogs: "Clear",
    confirmClearPrompt: "Clear all command logs?",
    confirmClearYes: "Confirm Clear",
    cancel: "Cancel",
    clearedToast: "Command logs cleared.",
    liveBadge: "Live",
    offlineBadge: "Offline",
    retentionSummary: "{count} records · {size} · {days}d retention (CLI/MCP ≤ {cliMax}, Hook ≤ {hookMax})",
    emptyCommands: "No flock command logs match the current filter.",
    emptyDaemon: "No daemon log lines found.",
    selectHint: "Select a command entry to inspect full output and metadata.",
    copyCommand: "Copy Command",
    copyOutput: "Copy Output",
    copyAll: "Copy All",
    copied: "Copied",
    labelSource: "Source",
    labelExitCode: "Exit Code",
    labelDuration: "Duration",
    labelPid: "PID",
    labelCwd: "Working Dir",
    labelTime: "Time",
    labelArguments: "Tool Arguments",
    labelOutput: "Stdout / Output",
    labelError: "Error",
    noOutput: "(empty output)",
    daemonPathLabel: "Log file",
    daemonLinesLabel: "{shown} lines (scanned {total})",
    daemonMatchedLabel: "{shown} of {matched} matched (scanned {total})",
    daemonNewestFirst: "Newest first",
    daemonOldestFirst: "Oldest first",
    daemonTruncatedNote: "Showing tail 2 MiB",
    daemonLevelAll: "All",
    daemonCollapseDupes: "Collapse repeats",
    daemonCopyLine: "Copy line",
    daemonRepeatTooltip: "Repeated {count} times ({from} – {to})",
  },
  federation: {
    tabComputers: "Computers",
    tabCloudAi: "Cloud AI",
    tabAdvanced: "Advanced",
    statusEnabledBadge: "Federation On",
    statusDisabledBadge: "Federation Off",
    statusConnectedCount: "{count} connected",
    inviteCreateTitle: "Let Another Computer Connect",
    inviteCreateDesc: "One click turns on direct P2P and creates a 10-minute, single-use invite code. Send it to your other computer.",
    inviteLabelPlaceholder: "Note (optional, e.g. Office Mac)",
    inviteGenerateBtn: "Generate Connect Code",
    inviteGeneratingBtn: "Generating...",
    inviteCopyCodeBtn: "Copy & Send",
    inviteCreatedTitle: "One-Time Connect Code Ready",
    inviteCreatedHint: "Valid 10 min · single use · auto-connects both sides",
    inviteDefaultLabel: "One-time Connect",
    inviteActiveListTitle: "Unused Codes ({count})",
    inviteExpiresAt: "Expires {time}",
    inviteRevokeBtn: "Revoke",
    inviteRevokedToast: "Connect code revoked",
    inviteNeedP2pHint: "Download the free P2P module first so two computers can connect directly across networks with zero server setup.",
    inviteRedeemTitle: "Connect to Another Computer",
    inviteRedeemDesc: "Paste the flock-invite:// code from the other computer. Both sides bind and sync automatically.",
    inviteCodePlaceholder: "Paste flock-invite://v1/... here",
    invitePrefixPlaceholder: "Short alias (optional, e.g. win / mac)",
    inviteConnectBtn: "Connect Now",
    inviteConnectingBtn: "Connecting...",
    inviteConnectedToast: "Connected bidirectionally to {name} ({count} peers synced)",
    inviteConnectedOneWayToast: "Connected to {name} ({count} peers synced). Enable P2P or an external URL here for reverse access.",
    moreComputersToggle: "More: Same Wi-Fi Nearby Computers & P2P Module",
    moreComputersDesc: "LAN discovery, manual 6-digit pairing, and built-in Iroh P2P module updates.",
    genericCloudKit: "General cloud peer (Muse)",
    gptBotsTool: "GPTBots.ai → Flock · Custom tool",
    gptBotsBridge: "Flock → GPTBots.ai · Local bridge",
    gptBotsToolDesc: "Import the OpenAPI schema into a private GPTBots tool. Set its token authentication to the generated token. The tool can discover agents, dispatch tasks and read its own task rooms.",
    gptBotsHttps: "Save a public HTTPS address without credentials, query or fragment first.",
    copyOpenApi: "Copy OpenAPI schema",
    copyBridge: "Copy bridge command",
    grokBridge: "Flock → Grok API · Local bridge",
    gptBotsHint: "Set GPTBOTS_API_KEY for this agent and choose its data center (sg, jp or th).",
    grokHint: "Set XAI_API_KEY and replace MODEL_ID with an available model. Add --remember to store responses with xAI for multi-turn chats.",
    bridgeTokenHint: "Use this token locally as FLOCK_CLOUD_TOKEN. Keep it out of prompts and cloud agent settings.",
    bridgeIntro: "Run the bridge beside Flock. Enable federation in Advanced. No public URL is needed. Only text sent to this peer in opted-in rooms is forwarded to the chosen agent.",
    bridgeDesc: "Add a cloud peer with peer ID and node ID {id}. Allow calls in both directions and opt in the room. Supply FLOCK_CLOUD_TOKEN to the bridge process.",
    cloudIntroText: "Cloud AI agents (like Muse) cannot speak direct P2P — they connect via a standard HTTPS address (such as Tailscale Serve or Cloudflare Tunnel). For Mac ↔ Windows computers, just use the Computers tab.",
    cloudUrlCardTitle: "1. HTTPS Tunnel Address",
    cloudUrlCardDesc: "Enter your public HTTPS address once. Saving automatically adds its hostname to the allowlist — no manual Host header config needed.",
    cloudUrlPlaceholder: "https://your-mac.tailnet.ts.net",
    cloudUrlSaveBtn: "Save Address",
    cloudUrlSavedToast: "Saved HTTPS address and updated allowed host automatically.",
    cloudUrlInvalidToast: "Please enter a valid http:// or https:// URL.",
    cloudKitCardTitle: "2. Generate Cloud Agent Connect Kit",
    cloudAgentNamePlaceholder: "Agent name (e.g. muse)",
    cloudKitCardDesc: "Creates a least-privilege token pinned to the agent name, paired with the skill discovery guide.",
    cloudGenerateKitBtn: "Generate Connect Kit",
    cloudGeneratingKitBtn: "Generating...",
    cloudKitCreatedTitle: "Cloud Connect Kit Ready (token shown once)",
    cloudKitCreatedHint: "Save the token into your cloud agent's vault or env — never paste it into public chats or rooms.",
    cloudCopyFullKitBtn: "Copy Full Connect Info",
    cloudPeerAutoRegisteredToast: "Registered cloud peer '@{id}' in Roster",
    cloudQuickFillPeerHint: "Existing cloud peers:",
    cloudTokensTitle: "Issued Cloud Credentials",
    cloudNoTokensHint: "No cloud AI credentials yet.",
    refreshBtn: "Refresh",
    localCardTitle: "Local Node & Tunnel Exposure",
    localCardDesc:
      "Controls how remote Flock nodes connect to this machine over built-in Iroh P2P NAT traversal, LAN direct, or external tunnels (Tailscale, Cloudflare Tunnel, frp, SSH -L).",
    enabledLabel: "Enable Inbound Federation",
    enabledDesc: "Allow paired or token-authenticated remote Flock nodes to connect and invoke peers here.",
    displayNameLabel: "Node Display Name",
    listenModeLabel: "Listen Interface",
    listenLoopback: "127.0.0.1 Only (Loopback / Local Tunnel)",
    listenLan: "0.0.0.0 All Interfaces (LAN Direct + Tunnel)",
    discoverableLabel: "Same Wi-Fi Auto-Discovery",
    discoverableDesc: "Say hello on local Wi-Fi so nearby Mac/Windows devices show up automatically (like AirDrop). Not needed across different networks.",
    allowLanPairingLabel: "Allow Consent Pairing Requests (LAN / Iroh)",
    allowLanPairingDesc: "Accept incoming pairing requests (LAN or iroh://) that require your explicit 6-digit code approval.",
    externalUrlLabel: "External Tunnel / Public URL",
    externalUrlPlaceholder: "https://mac-flock.trycloudflare.com (optional)",
    allowedHostsLabel: "Allowed Tunnel / Proxy Hostnames (comma-separated)",
    allowedHostsPlaceholder: "*.trycloudflare.com, my-frp.example.com:47200",
    allowAnyTunnelHostLabel: "Allow Any Reverse-Proxy Host Header",
    allowAnyTunnelHostDesc: "Permit any Host header for Bearer-authenticated requests (useful behind dynamic tunnels; browser Origin remains strictly blocked).",
    allowRemoteVerifyLabel: "Allow Remote Goal verify_cmd",
    allowRemoteVerifyDesc: "Security gate: disabled by default so remote Goals cannot execute shell verify commands on this machine.",
    workspaceProjectionLabel: "Allow Cross-Machine Workspace Projection",
    workspaceProjectionDesc: "Accept incremental BLAKE3 manifests and isolated workspace sandboxes from explicitly authorized peers.",
    workspaceProjectionWarning: "Security notice: directory isolation is NOT an OS sandbox. Remote agents still execute with your local user permissions (e.g. if skip_permissions is enabled, scripts may read local files or credentials). Only enable for trusted peers.",
    workspaceAutoApplyLabel: "Auto-Apply Conflict-Free Diffs (with Backup)",
    workspaceAutoApplyDesc: "Automatically back up pre-images and apply returned diffs on origin when every target file still matches base_manifest. Any single conflict halts the entire batch for preview.",
    workspaceMaxMbLabel: "Max Single Projection (MB)",
    workspaceTotalMaxMbLabel: "Max Total Storage Quota (MB)",
    workspaceTtlHoursLabel: "Sandbox Idle TTL (hours)",
    workspaceTokenGrantScopesLabel: "Also grant explicit Workspace Projection scopes",
    workspaceTokenGrantScopesDesc: "Grants federation:workspace:seed & :fetch & :submit. Legacy Full (*) tokens never inherit projection permissions automatically.",
    workspaceStorageTitle: "Workspace Sandboxes & Storage",
    workspaceStorageDesc: "Inspect exact disk locations and sizes of remote sandboxes and the shared BLAKE3 blob cache. Delete any sandbox immediately to reclaim disk space.",
    workspaceSandboxRootLabel: "Sandboxes Root",
    workspaceBlobCacheLabel: "Blob Cache",
    workspaceTotalUsageLabel: "Total Disk Usage",
    workspaceGcBtn: "Clean Expired & Orphan Blobs",
    workspaceGcDoneToast: "GC done: removed {sandboxes} sandbox(es), {blobs} blob(s), reclaimed {size}.",
    workspaceNoProjectionsHint: "No workspace projections stored on this machine yet.",
    workspaceDiffBtn: "Diff / Conflicts",
    workspaceApplyBtn: "Apply Clean Diff",
    workspaceRollbackBtn: "Rollback Backup",
    workspaceDeleteBtn: "Delete",
    workspaceDeleteConfirmTitle: "Delete Workspace Projection?",
    workspaceDeleteConfirmDesc: "Physically delete sandbox directory '{path}' ({size}) and remove unreferenced blob cache entries? This cannot be undone.",
    workspaceDeleteOriginConfirmDesc: "Remove origin tracking record for '{id}' and GC unreferenced blobs? Your local source directory '{path}' will NOT be deleted.",
    workspaceGcConfirmTitle: "Clean Expired Sandboxes & Orphan Blobs?",
    workspaceGcConfirmDesc: "Remove all unlocked expired worker sandboxes and unreferenced BLAKE3 cache entries?",
    workspaceRollbackConfirmTitle: "Rollback Last Applied Projection?",
    workspaceRollbackConfirmDesc: "Restore files for '{id}' from the last backup and reset its revision state?",
    workspaceFilesUnit: "files",
    workspaceDeletedToast: "Deleted projection '{id}', reclaimed {size}.",
    workspaceAppliedToast: "Applied {written} written, {deleted} deleted file(s).",
    workspaceRollbackToast: "Rolled back {count} file(s) from backup.",
    workspaceDiffTitle: "Projection Diff & Conflicts",
    workspaceConflictsBanner: "{count} conflict(s) detected — entire batch halted without modifying local files.",
    irohEnabledLabel: "Built-in P2P NAT Traversal (Iroh QUIC)",
    irohEnabledDesc: "Zero-TUN, zero-admin encrypted QUIC hole punching with public/custom relay fallback. Inactive with zero outbound network traffic when Federation is disabled.",
    irohRelayModeLabel: "Iroh Relay Mode",
    irohRelayDefault: "Default Public Relays (n0, Zero-Server)",
    irohRelayCustom: "Custom Self-Hosted iroh-relay",
    irohRelayDisabled: "Disabled (Direct IP / LAN Only)",
    irohCustomRelayUrlLabel: "Custom iroh-relay URL",
    irohCustomRelayUrlPlaceholder: "https://relay.example.com",
    irohAddressLabel: "Iroh P2P Address",
    irohHomeRelayLabel: "Home Relay",
    irohOnlineBadge: "Iroh Ready",
    irohOfflineBadge: "Iroh Inactive",
    irohNotInstalledBadge: "Module Not Installed",
    irohNotInstalledHint:
      "Iroh P2P NAT traversal is an optional on-demand module kept out of the base installer to keep downloads small. Download it once to enable zero-config cross-NAT QUIC direct links.",
    irohDownloadBtn: "Download Iroh Module",
    irohDownloadingBtn: "Downloading {pct}%...",
    irohUninstallBtn: "Uninstall Module",
    irohUninstallingBtn: "Uninstalling...",
    irohDownloadStartedToast: "Downloading Iroh P2P module in the background...",
    irohUninstalledToast: "Uninstalled optional Iroh P2P module",
    irohUpdateBadge: "Update available",
    irohUpdateBtn: "Update module",
    irohUpdatingBtn: "Updating {pct}%...",
    irohUpdateStartedToast: "Updating Iroh P2P module in the background...",
    irohUpdateFailedToast: "Iroh module update failed: {error}",
    irohPostUpdateSyncToast: "The Iroh gateway module is updating in the background.",
    irohPostUpdateSyncToastVersion:
      "The Iroh gateway module is updating in the background (target v{version}).",
    copyIrohUrlBtn: "Copy iroh:// Address",
    transportIrohDirect: "Iroh Direct",
    transportIrohRelay: "Iroh Relay",
    transportWssRelay: "WSS Relay",
    transportWs: "WS",
    saveConfigBtn: "Save Node Settings",
    savingConfigBtn: "Saving...",
    configSavedToast: "Federation settings saved.",
    restartRequiredHint: "Listen interface changes take effect on daemon restart.",
    bindAddrLabel: "Bound Address",
    lanUrlsLabel: "LAN URLs",
    nodeIdLabel: "Node ID",
    tokensTitle: "Inbound Share Tokens (Manual Remote Add)",
    tokenModalTitle: "Generate Inbound Token",
    tokenLabelLabel: "Token Label",
    tokenLabelPlaceholder: "Token label (e.g. Windows Work PC)",
    tokenRemoteNodeLabel: "Remote Node ID (optional)",
    tokenRemoteNodePlaceholder: "Pin token to a remote node_id",
    tokenQuickFillNodeHint: "Quick-fill paired node:",
    tokenScopePresetLabel: "Scope Preset",
    tokenScopePresetFull: "Full Federation",
    tokenScopePresetFullDesc: "Grants all federation endpoints (default)",
    tokenScopePresetCloudPeer: "Cloud Peer Minimal",
    tokenScopePresetCloudPeerDesc:
      "Only info, peers, dispatch, rooms:read, cloud:inbox, cloud:reply",
    tokenScopesLabel: "Scopes",
    tokenRemoteNodeBadgePrefix: "node: {id}",
    createTokenBtn: "Generate Token",
    tokenCreatedTitle: "New Federation Token (shown once)",
    tokenCreatedHint: "Copy this token or the CLI command now — it will be masked afterwards.",
    copyTokenBtn: "Copy Token",
    copyConnectSnippetBtn: "Copy CLI Add Command",
    copyCloudGuideBtn: "Copy Cloud Agent Guide",
    cloudGuidePromptTemplate:
      "Connect to this Flock node ({url}). First fetch GET {url}/api/v1/federation/skill using the configured node authentication header (store the token securely in your vault or env; never paste it into chat/rooms) and follow all protocol rules, especially passing `reply_to: item.message_id` on POST /api/v1/federation/reply.",
    copiedToast: "Copied to clipboard",
    revokeTokenBtn: "Revoke",
    confirmRevokeTokenTitle: "Revoke Inbound Token",
    confirmRevokeTokenDesc:
      "Revoke \"{label}\" ({preview})? Any remote node or connector using this token will immediately lose access. This cannot be undone.",
    noTokensHint: "No inbound share tokens yet.",
    lanTitle: "LAN Auto-Discovery & Consent Pairing",
    lanDesc: "Nearby machines running Flock appear here automatically. Pairing always requires recipient approval.",
    lanEmpty: "No other Flock nodes discovered on the LAN yet.",
    pairBtn: "Pair (Require Approval)",
    pairingBtn: "Pairing...",
    pairedBadge: "Paired",
    pairingDisabledBadge: "Pairing Off",
    pairPromptPrefixLabel: "Optional peer prefix (e.g. win)",
    pairStartedToast: "Pairing request sent — verification code: {code}",
    manualPairUrlPlaceholder: "Enter target LAN/Tunnel URL or iroh://<EndpointId>",
    manualPairBtn: "Send Pair Request",
    incomingPairTitle: "Incoming Approval Requests ({count})",
    outgoingPairTitle: "Outgoing Pairing Status",
    verifyCodeLabel: "Verification Code",
    approveBtn: "Approve",
    rejectBtn: "Reject",
    approvedToast: "Approved pairing request from {name}",
    rejectedToast: "Rejected pairing request",
    remoteHubsTitle: "Connected Remote Nodes ({count})",
    addManualHubBtn: "Add Remote Node Manually",
    editHubBtn: "Edit",
    testBtn: "Test",
    syncBtn: "Sync Peers",
    deleteBtn: "Remove",
    remoteHubsEmpty: "No remote nodes configured yet. Pair over LAN or add a tunnel/LAN node manually.",
    hubOnline: "Online",
    hubOffline: "Offline",
    hubDisabled: "Disabled",
    hubLatency: "{ms}ms",
    hubPrefixLabel: "Prefix",
    hubModePaired: "Paired",
    hubModeManual: "Manual",
    hubUrlLabel: "Primary URL (http / https / iroh://)",
    hubFallbackUrlsLabel: "Fallback URLs (LAN, Tunnel, or iroh://; one per line or comma-separated)",
    hubFallbackUrlsPlaceholder: "iroh://<EndpointId>\nhttp://192.168.1.88:47200",
    hubTokenLabel: "Remote Federation Bearer Token",
    hubTokenKeepPlaceholder: "Leave empty to keep existing token",
    hubAutoSyncLabel: "Auto-sync remote peers into Roster (as prefix:peer)",
    hubNameLabel: "Display Name",
    hubModalAddTitle: "Manually Add Remote Flock Node",
    hubModalEditTitle: "Edit Remote Node — {name}",
    saveHubBtn: "Save Remote Node",
    cancelBtn: "Cancel",
    testSuccessToast: "Connected to {url} in {ms}ms ({count} peers)",
    testFailedToast: "Connection test failed: {err}",
    hubDeletedToast: "Removed remote node",
    hubSavedToast: "Saved remote node",
    confirmDeleteHubTitle: "Remove Remote Node",
    confirmDeleteHubDesc: "Remove \"{name}\" and its synced remote peers from this node?",
    pairToastTitle: "LAN Pairing Request from {name}",
    pairToastDesc: "Code: {code} ({ip})",
    viewFederationBtn: "Review",
    guideBtnShow: "Usage Guide",
    guideBtnHide: "Hide Guide",
    guideTitle: "How to Use Remote Federation",
    guideSubtitle: "Connect Flock across Mac and Windows machines in 3–4 steps, then call remote AIs just like local peers.",
    guideModeIrohTab: "Internet P2P (Iroh)",
    guideModeIrohBadge: "Recommended · Zero Server",
    guideModeIrohSummary: "Best for connecting machines across different networks (home ↔ office / Mac ↔ Windows) without configuring VPN, router ports, or servers.",
    guideModeIrohSteps: [
      {
        title: "Download the optional Iroh module on both machines",
        detail: "In the \"Local Iroh NAT Address\" card below, click \"Download Iroh Module\" on both machines (downloaded on demand into ~/.flock/bin so the base installer stays small).",
      },
      {
        title: "Enable inbound Federation + Iroh & copy your iroh:// address",
        detail: "Turn on \"Enable Remote Federation Inbound\" and \"Built-in P2P NAT Gateway (Iroh QUIC)\", then click \"Save Local Config\". Once status shows \"Iroh Ready\", copy the iroh://... address.",
      },
      {
        title: "Establish trust (6-digit pairing OR manual token)",
        detail: "Option A (Pairing): On the target machine, turn on \"Allow Consent Pairing Requests\" and save. On the initiating machine, paste the target's iroh://... address into the Pairing box below, send request, verify the 6-digit code on both sides, and approve. Option B (Manual): Generate an Inbound Token (flk_fed_...) on the target, then click \"Add Remote Node Manually\" on the other side and fill in the iroh:// URL + token.",
      },
      {
        title: "Verify connection & transport",
        detail: "In \"Connected Remote Nodes\" at the bottom, confirm the node shows Online + \"Iroh Direct\" (or \"Iroh Relay\"), then click \"Test\" or \"Sync Peers\".",
      },
    ],
    guideModeLanTab: "Same LAN Auto-Discovery",
    guideModeLanBadge: "Fastest on Same Wi-Fi",
    guideModeLanSummary: "Best when both machines share the same local Wi-Fi or Ethernet network and you want direct sub-millisecond LAN traffic.",
    guideModeLanSteps: [
      {
        title: "Enable inbound & LAN discovery on both machines",
        detail: "Turn on \"Enable Remote Federation Inbound\", \"LAN UDP Discovery Broadcast\", and \"Allow Consent Pairing Requests\". Change \"Listen Interface Mode\" to \"0.0.0.0 All Interfaces\" and click \"Save Local Config\".",
      },
      {
        title: "Allow local firewall access",
        detail: "Make sure macOS/Windows Firewall allows Flock on TCP port 47200 and LAN UDP discovery broadcasts.",
      },
      {
        title: "Click Pair on the discovered node",
        detail: "Within a few seconds, the other machine appears under \"LAN Auto-Discovery & Consent Pairing\". Set a short prefix (e.g. win or mac) and click \"Pair\".",
      },
      {
        title: "Match the 6-digit code & approve",
        detail: "Confirm the 6-digit verification code matches on both screens and click \"Approve\" on the receiving machine. Bidirectional trust and peer sync complete automatically.",
      },
    ],
    guideModeTunnelTab: "Existing Tunnel / Reverse Proxy",
    guideModeTunnelBadge: "Tailscale · frp · Cloudflare",
    guideModeTunnelSummary: "Use your existing Tailscale, WireGuard, Cloudflare Tunnel, frp, or SSH -L setup, optionally combining with iroh:// as an automatic fallback.",
    guideModeTunnelSteps: [
      {
        title: "Expose port 47200 over your tunnel",
        detail: "Start your Tailscale / frp / Cloudflare Tunnel pointing to the target machine's Flock port (default 47200).",
      },
      {
        title: "Configure allowed Host & generate an Inbound Token",
        detail: "On the target machine, enable \"Enable Remote Federation Inbound\", add your tunnel domain to \"Allowed Tunnel / Proxy Hostnames\" (or enable \"Allow Any Reverse-Proxy Host\"), save, and create an Inbound Token (flk_fed_...).",
      },
      {
        title: "Add the remote node with optional fallback URLs",
        detail: "On the other machine, click \"Add Remote Node Manually\", enter http://<tailscale-ip>:47200 or https://<domain> as Primary URL, paste the token, and optionally put the target's iroh://... address in Fallback URLs for automatic failover.",
      },
    ],
    guideUsageTitle: "How to Use Remote Nodes After Connecting",
    guideUsageItems: [
      {
        label: "Rooms & Roster",
        detail: "Remote peers appear automatically with your chosen prefix (e.g. win:claude, win:chatgpt, mac:antigravity). Mention or target them in Rooms just like local AIs.",
      },
      {
        label: "Goals (Cross-Machine DAG)",
        detail: "Assign tasks to remote peers and specify the workspace path on that remote machine (e.g. C:\\Users\\...\\project).",
      },
      {
        label: "SessionGraph Search",
        detail: "Filter by a specific remote node or \"All Nodes\" in Cross-Harness Search to query past conversations across machines.",
      },
    ],
    guideSecurityNote: "Security: \"Allow Remote Goal verify_cmd\" stays OFF by default so remote tasks cannot run arbitrary shell commands on this machine. You can revoke any inbound token or disable inbound Federation at any time.",
  },
  onboarding: {
    dialogAria: "Flock Quick Start Guide",
    badge: "Quick Start",
    stepCounter: "Step {current} of {total}",
    skipBtn: "Skip Tour",
    prevBtn: "Previous",
    nextBtn: "Next",
    finishBtn: "Start Using Flock",
    livePeersHint: "{online}/{total} peers online",
    liveHarnessesHint: "{installed} harnesses integrated",
    steps: [
      {
        navLabel: "Welcome",
        title: "Welcome to Flock — Your Multi-AI Communication Bus",
        subtitle: "Connect Antigravity, Claude Code, ChatGPT/Codex, DSH, Grok Build, CodeBuddy CN, ZCode, Qoder, Kimi Code, and Pi so your AI coding agents can collaborate directly.",
        highlights: [
          {
            title: "Multi-Harness Collaboration",
            desc: "Let different AI tools call each other, hand off reviews, and reply asynchronously through local flockd.",
          },
          {
            title: "Unified History & Tools",
            desc: "Search past conversations across every AI tool and manage MCP servers & Skills from one console.",
          },
          {
            title: "Cross-Machine Federation",
            desc: "Bridge Mac and Windows workstations over LAN or optional on-demand Iroh P2P NAT traversal.",
          },
        ],
        zeroInterference: "Zero-Interference Guarantee: Flock handles communication only — it never modifies your AI models, API keys, proxies, or provider presets.",
      },
      {
        navLabel: "Harnesses",
        title: "Step 1: Connect Your AI Tools & Permissions",
        subtitle: "Start in Harnesses to wire Flock MCP & hooks into the AI tools installed on this machine, then fine-tune permissions in Roster.",
        bullets: [
          {
            title: "One-Click Integration (Harnesses)",
            desc: "Auto-detects installed desktop apps and CLIs and installs the Flock MCP endpoint without touching model configs.",
          },
          {
            title: "Fine-Grained Control (Roster)",
            desc: "Configure per-peer callability, new/reuse session permissions, aliases, and autonomous hop limits.",
          },
          {
            title: "Busy-Aware Delivery Queue",
            desc: "Messages sent to a busy AI wait cleanly in queue and deliver once the session turns idle — no dropped turns.",
          },
        ],
        actionLabel: "Open Harnesses",
      },
      {
        navLabel: "Rooms & Goals",
        title: "Step 2: Collaborate in Rooms & Long-Running Goals",
        subtitle: "Watch multi-AI conversations unfold live, or orchestrate structured multi-step workflows with dependency gates.",
        bullets: [
          {
            title: "Live Rooms",
            desc: "Inspect real-time streaming output, thinking traces, and tool calls across peers, or jump in directly as @human.",
          },
          {
            title: "Goals (Multi-Peer DAG)",
            desc: "Break complex work into tasks with blocked_by dependencies, parallel locks, and human approval checkpoints.",
          },
          {
            title: "Global Kill Switch",
            desc: "Hit \"Pause Deliveries\" in the top bar anytime to immediately halt autonomous cross-peer dispatches.",
          },
        ],
        actionLabel: "Open Rooms",
      },
      {
        navLabel: "History & Tools",
        title: "Step 3: Cross-Harness History, MCP & Skills",
        subtitle: "Find any past decision across all your AI tools in seconds and share MCP tools & Skills cleanly.",
        bullets: [
          {
            title: "SessionGraph Search",
            desc: "Full-text BM25 search across sessions, touched files, timelines, and Flock rooms across all harnesses.",
          },
          {
            title: "Centralized MCP Hub",
            desc: "Configure MCP servers once and expose selected tools across connected AI harnesses.",
          },
          {
            title: "Skills Matrix",
            desc: "Inspect and sync agent skills across tools from a single dashboard.",
          },
        ],
        actionLabel: "Open Cross-Harness Search",
      },
      {
        navLabel: "Federation",
        title: "Step 4: Cross-Machine Federation (Mac ↔ Windows)",
        subtitle: "Link another computer over the same Wi-Fi or across the Internet with the optional downloadable Iroh P2P module.",
        bullets: [
          {
            title: "Optional On-Demand Iroh Module",
            desc: "Download the lightweight NAT gateway right inside the Federation page only when you need cross-Internet P2P.",
          },
          {
            title: "Prefix-Routed Remote Peers",
            desc: "Paired remote AIs show up as win:claude, mac:chatgpt, etc., usable in Rooms, Goals, and SessionGraph.",
          },
          {
            title: "Built-in Step-by-Step Guide",
            desc: "Open the Federation page anytime to view the full Usage Guide covering Iroh P2P, LAN pairing, and tunnels.",
          },
        ],
        federationTip: "You can reopen this tour anytime from the top bar Guide button or Settings.",
        quickJumpHarnesses: "Go to Harnesses",
        quickJumpFederation: "Go to Remote Federation",
      },
    ],
  },
  webhooks: {
    tabOutbound: "Outbound",
    tabInbound: "Inbound",
    addOutbound: "New Outbound",
    addInbound: "New Inbound",
    editTitle: "Edit Webhook",
    save: "Save",
    cancel: "Cancel",
    delete: "Delete",
    testSend: "Test Send",
    testing: "Sending...",
    rotateToken: "Rotate Token",
    copyUrl: "Copy URL",
    copyToken: "Copy Token",
    copied: "Copied",
    enabled: "Enabled",
    disabled: "Disabled",
    nameLabel: "Name",
    urlLabel: "Target URL",
    secretLabel: "Signing Secret (HMAC-SHA256, optional)",
    secretKeepHint: "Leave blank to keep existing secret",
    eventsLabel: "Subscribed Events",
    allEventsHint: "Leave all unchecked to receive every event",
    headersLabel: "Custom Headers (one Key=Value per line)",
    headersHint: "X-Custom-Source=flock",
    retryLabel: "Retry Policy",
    maxRetries: "Max Retries",
    backoffMs: "Initial Backoff (ms)",
    timeoutMs: "Timeout (ms)",
    actionLabel: "Action",
    actionSendMessage: "Send Message",
    actionCreateGoal: "Create Goal",
    defaultPeerLabel: "Default Peer ID",
    defaultRoomLabel: "Default Room ID",
    defaultCwdLabel: "Default Working Directory",
    defaultModelLabel: "Default Model",
    allowModelOverrideLabel: "Allow caller payload to override model",
    deliveriesHeading: "Recent Deliveries",
    deliveriesFilterAll: "All Webhooks",
    deliveriesEmpty: "No delivery attempts recorded yet.",
    emptyOutbound: "No outbound webhooks configured.",
    emptyInbound: "No inbound webhooks configured.",
    tokenOnceTitle: "Copy your inbound token now",
    tokenOnceDesc: "Flock only stores a SHA-256 hash. This plaintext token will not be shown again.",
    dismiss: "Dismiss",
    refresh: "Refresh",
    hmacBadge: "HMAC-SHA256",
    noHmacBadge: "Unsigned",
    modelOverrideBadge: "Model override",
    neverTriggered: "Never triggered",
    lastTriggered: "Last triggered",
    attempts: "attempts",
  },
  roomStatus: {
    approval: "Approval needed",
    error: "Error",
    running: "Running",
    idle: "Completed",
    approvalTooltip: "Action waiting for your approval",
    errorTooltip: "Last turn failed or needs attention",
    runningTooltip: "Agents are currently running",
    idleTooltip: "Ready — last run completed",
  },
  workspaceSidebar: {
    workspacesHeading: "Workspaces",
    generalGroup: "General",
    generalGroupUnbound: "General (unbound)",
    newChatInWorkspace: "New chat in this workspace",
    newChatInWorkspaceLabel: "New chat in {name}",
    expandGroup: "Expand group",
    collapseGroup: "Collapse group",
    pinRoom: "Pin",
    unpinRoom: "Unpin",
    pinnedGroup: "Pinned",
    archivedGroup: "Archived",
    roomCount: "{count} rooms",
    roomCountSingular: "{count} room",
    settingsEntry: "Settings",
    settingsTooltip: "Open settings center",
    moreAgents: "+{count}",
    emptyGroup: "No conversations in this workspace",
  },
  roomApprovals: {
    pendingBadge: "Pending approval",
    approvedBadge: "Approved",
    deniedBadge: "Denied",
    expiredBadge: "Expired",
    sourceLabel: "Source",
    sources: {
      codex_rpc: "Codex Live Approval",
      mcp: "MCP",
      goal: "Goal",
      adapter_blocked: "Blocked",
    },
    kindLabel: "Type",
    kinds: {
      command: "Command",
      file_change: "File change",
      permission: "Permission",
      permissions: "Permissions",
      question: "Question",
      elicitation: "Question",
      custom: "Custom",
    },
    approveOnce: "Approve once",
    approveSession: "Allow for session",
    deny: "Deny",
    noteLabel: "Approval note",
    notePlaceholder: "Optional note for this decision...",
    detailsToggleShow: "Show details",
    detailsToggleHide: "Hide details",
    resolvedBy: "Resolved by {actor}",
    fromAgent: "From {agent}",
    submitting: "Submitting...",
    submitFailed: "Failed to submit approval decision",
  },
  attachments: {
    uploadFile: "Upload file",
    pasteImage: "Paste image",
    dropHint: "Drop files here to upload",
    uploading: "Uploading...",
    uploadFailed: "Upload failed",
    retryUpload: "Retry upload",
    removeAttachment: "Remove attachment",
    viewFullImage: "Click to view full image",
    closePreview: "Close preview",
    imageAlt: "Image attachment",
    fileFallbackName: "Attachment",
    downloadFile: "Download file",
  },
  mentions: {
    pickerTitle: "Mention an agent",
    pickerPlaceholder: "Filter agents...",
    noMatches: "No matching agents",
    keyboardHint: "Enter to select · Esc to close",
  },
  roomOverview: {
    pinOverview: "Pin overview panel",
    unpinOverview: "Unpin overview panel",
    title: "Room Overview",
    workspaceReadOnly: "Workspace (read-only)",
    copyRoomId: "Copy room ID",
    copiedRoomId: "Room ID copied",
    statusSummary: "Status",
    participants: "Participants",
    linkedGoals: "Linked Goals",
    noLinkedGoals: "No linked goals",
    noWorkspace: "Not bound to a workspace",
    close: "Close overview",
  },
  settingsCenter: {
    title: "Settings",
    searchPlaceholder: "Search settings...",
    noMatches: "No matching settings",
    clearSearch: "Clear search",
    backToChat: "Back to chat",
    groups: {
      preferences: "Preferences",
      work: "Work & Collaboration",
      connections: "Connections & Nodes",
      extensions: "Extensions",
    },
    appearance: {
      label: "Appearance",
      light: "Light",
      dark: "Dark",
      system: "System",
    },
  },
  modules: {
    title: "Modules",
    description: "Install, update, and toggle optional standalone Flock modules.",
    refresh: "Refresh",
    offline: "Connect to flockd to manage optional modules.",
    loading: "Loading modules...",
    empty: "No optional modules reported by this hub.",
    summary: "{installed} / {total} installed · {running} running",
    installed: "Installed",
    notInstalled: "Not installed",
    running: "Running",
    stopped: "Stopped",
    enabled: "Enabled",
    disabled: "Disabled",
    standalone: "Standalone",
    updateAvailable: "Update {version}",
    installing: "Installing ({progress}%)",
    install: "Install (npm)",
    installRelease: "Release",
    update: "Update",
    uninstall: "Uninstall",
    uninstallConfirmTitle: "Uninstall {name}?",
    uninstallConfirmDesc: "This removes the managed binary for {name}. Existing local data is kept intact.",
    cancel: "Cancel",
    dependencies: "Dependencies",
    mcpTools: "MCP tools",
    cliAliases: "CLI aliases",
    source: "Source",
    version: "Version",
    port: "Port",
    binaryPath: "Binary",
    existingDataTitle: "Existing data detected ({count})",
    existingDataDesc: "Install {name} to access and manage your existing local data.",
    installNow: "Install",
    cliHint: "CLI: flock module install {id}",
    gatingWorktreeHint: "Git Worktree module is not installed or enabled.",
    gatingMemoryHint: "Memory v2 module (Vault & Auto-Dream) is not installed or enabled. SessionGraph search remains active.",
    openModulesSettings: "Manage modules",
    installSuccess: "Installed {name}.",
    updateSuccess: "Updated {name}.",
    uninstallSuccess: "Uninstalled {name}.",
    toggleSuccess: "Updated {name} state.",
    actionError: "Module action failed: {error}",
    worktreeBlocked: "Worktree isolation is unavailable. Wait for the module to recover or turn off isolation before creating the room.",
    externallyManaged: "Externally managed",
    actionAccepted: "{name}: request accepted; checking status…",
    actionTimeout: "{name}: timed out waiting for completion. Refresh to check.",
    actionUnconfirmed: "{name}: could not confirm completion. Refresh to check.",
    uninstallChanged: "Module status changed. Refresh before uninstalling.",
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
      goals: {
        nav: "长期目标",
        title: "长期目标 (Goal DAG)",
        subtitle: "确定性依赖调度、跨目标事务锁与人工审批门禁",
      },
      schedules: {
        nav: "定时任务",
        title: "定时任务",
        subtitle: "按房间路由定时向多个 AI 工具或指定对话批量投递消息",
      },
      sessiongraph: {
        nav: "全局记忆",
        title: "全局记忆",
        subtitle: "跨端分层 RAG 记忆库 · L1/L2 混合召回与 L3 锚点直达",
      },
      roster: {
        nav: "节点名录",
        title: "节点名录与配置",
        subtitle: "通信能力标签、会话策略与自治跳数护栏",
      },
      federation: {
        nav: "跨机互联",
        title: "跨机互联 (Remote Federation)",
        subtitle: "支持 Mac ↔ Windows 局域网自动发现配对与内网穿透远程协同",
      },
      harnesses: {
        nav: "接入管理",
        title: "Harness 接入",
        subtitle: "零侵入插件检测、配置预览与一键卸载",
      },
      webhooks: {
        nav: "Webhooks",
        title: "双向 Webhook",
        subtitle: "带 HMAC-SHA256 与退避重试的出站事件推送，以及令牌鉴权的入站触发端点",
      },
      mcp: {
        nav: "MCP",
        title: "MCP 统一网关",
        subtitle: "全局 stdio / HTTP / SSE 网关、按端授权矩阵与无损接管回滚",
      },
      skills: {
        nav: "Skills",
        title: "Skills 技能库",
        subtitle: "集中式 SKILL.md 管理、按端独立分发与冲突接管回滚",
      },
      logs: {
        nav: "日志",
        title: "运行日志",
        subtitle: "每次 flock CLI 与 MCP 工具调用记录、输出详情与守护进程日志（默认保留 3 天）",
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
    queueTooltip: "点击查看排队中与失败投递",
    queuePopoverTitle: "投递队列",
    queueEmpty: "当前没有排队中或失败的投递。",
    queueOpenRoom: "前往房间",
    queueCancel: "取消",
    queueRetry: "重试",
    queueRefresh: "刷新",
    killSwitchTooltip: "全局熔断开关 — 暂停或恢复全部排队投递",
    resumeDeliveries: "恢复全部投递",
    pauseDeliveries: "熔断：暂停投递",
    connectingTitle: "正在连接 flockd...",
    offlineTitle: "flockd 已离线",
    offlineDescBefore: "正在等待守护进程上线：",
    offlineDescMiddle: "如未自动拉起，请执行",
    offlineDescAfter: "启动。",
    authSyncTitle: "正在同步管理员凭证...",
    authSyncDesc: "flockd 守护进程已在线，正在重新加载桌面端 admin.token 以恢复实时连接与人类审批权限。",
    webUnlockTitle: "解锁本地 Web 控制台",
    webUnlockDesc: "请在终端运行 `flock web` 用一次性链接自动登录，或在下方粘贴本机 admin.token 解锁。",
    webUnlockPlaceholder: "粘贴本机 admin.token 令牌",
    webUnlockBtn: "解锁控制台",
    webUnlockHint: "仅保存在当前浏览器标签页的 sessionStorage 中，且仅允许本机环回访问。",
    retry: "重试",
    killSwitchBannerTitle: "全局熔断已开启：",
    killSwitchBannerDesc: "自治路由与队列投递已全部暂停，直到手动恢复。",
    resumeNow: "立即恢复",
    syncingPill: "同步中 {pct}%",
    syncingPillTooltip: "SessionGraph 正在后台同步 — 点击打开实时进度",
    collapseSidebar: "折叠侧边栏",
    expandSidebar: "展开侧边栏",
    onboardingBtn: "引导",
    onboardingTooltip: "重新打开新手初始化引导",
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
    deliveryTooltipWaitReason: "等待原因：{reason}",
    deliveryTooltipAttempts: "尝试次数：{attempts}",
    cancelDeliveryTitle: "取消此投递",
    retryDeliveryTitle: "重新投递",
    deliveryStatus: {
      queued: "已入队",
      waiting_idle: "等待空闲",
      debouncing: "防抖合并中",
      dispatched: "已派发",
      remote_waiting: "已到对端房间（未进会话）",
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
    openInTerminalTitle: "打开终端并恢复此会话",
    openGuiAppTitle: "唤起原应用并复制会话 ID",
    openedTerminalToast: "已在终端恢复并打开 {target}",
    openedAppCopiedToast: "已唤起 {target} 并复制会话 ID",
    openedAppToast: "已唤起 {target}",
    copiedFallbackToast: "已复制恢复命令到剪贴板",
    copiedSessionToast: "已复制会话 ID 到剪贴板",
    openFailedToast: "打开原端失败",
    scrollToBottom: "回到底部",
    cloudOptInTitle: "云端授权（按房间）",
    cloudOptInWarning:
      "发送给已授权云端节点的消息会离开本机并上传至云端。仅当前房间生效。",
    cloudOptInToggleAria: "切换 {peer} 的云端授权",
    cloudOptInBadge: "云端 {count}",
    cloudOptInSavedToast: "已更新当前房间的云端授权。",
    cloudOptInFailedToast: "更新云端授权失败：{error}",
    unknownSender: "未知发信人",
    systemSender: "系统",
    filterRoomsPlaceholder: "筛选房间...",
    clearRoomFilter: "清空筛选",
    sortRoomsLabel: "房间排序",
    sortRecent: "最近活跃",
    sortTitle: "名称",
    sortMembers: "成员数",
    filterAll: "全部",
    filterActive: "活跃",
    filterArchived: "已归档",
    roomSearchNoMatches: "未找到匹配「{query}」的房间。",
    toggleInspector: "房间详情",
    inspectorTitle: "房间信息",
    inspectorOverview: "概览",
    inspectorWorkspace: "工作区",
    inspectorParticipants: "参与者 ({count})",
    inspectorNoMembers: "暂未指定成员。",
    inspectorAddPeer: "添加成员",
    inspectorRemovePeer: "移除 {peer}",
    inspectorDangerZone: "房间操作",
    inspectorNoCwd: "未设置默认工作区路径",
    inspectorNoWorktree: "共享工作区（未绑定 Worktree）",
    inspectorOnline: "在线",
    inspectorBusy: "忙碌",
    inspectorOffline: "离线",
    inspectorRemote: "远程",
    inspectorCloud: "云端",
    toggleMessageSearch: "搜索消息",
    copyMessage: "复制",
    copiedMessageToast: "已复制消息内容",
    expandMessage: "展开完整内容（共 {lines} 行）",
    collapseMessage: "收起内容",
    longMessageHint: "长内容已折叠",
    newMessagesCount: "{count} 条新消息",
    todayLabel: "今天",
    yesterdayLabel: "昨天",
    unreadBadge: "{count} 未读",
    queuedDeliveriesBar: "投递队列处理中",
    queuedDeliveriesCount: "{count} 进行中",
    emptySelectRoom: "选择一个协作房间",
    emptySelectRoomHint: "从左侧选择房间，或点击「新建聊天」发起多 Agent 协作。",
    emptyTimelineHint: "在下方输入消息或使用 @成员 即可开始协作对话。",
    jumpToQuoted: "跳转到引用消息",
    membersCount: "{count} 位成员",
    modelOverrideLabel: "模型覆写",
    modelOverridePlaceholder: "可选 model ID",
    kpiMessages: "消息",
    kpiPeers: "成员",
    kpiQueued: "队列",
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
    tabLocal: "本机节点",
    tabRemote: "远程节点",
    tabCloud: "云端节点",
    tabsAria: "节点分类",
    emptyTabLocal: "暂无本机节点",
    emptyTabRemote: "暂无远程节点，可在「跨机互联」中配对其他电脑",
    emptyTabCloud: "暂无云端节点，可点击「新增」或在「跨机互联」中创建",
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
    peerIdPlaceholder: "例如 antigravity、dsh、chatgpt、claude、grok、codebuddy_cn、zcode、qoder、kimi、pi 或 remote-worker",
    harnessKindLabel: "Harness 类型",
    displayNameLabel: "显示名称",
    displayNamePlaceholder: "便于识别的名称",
    descriptionLabel: "节点描述",
    descriptionPlaceholder: "该节点在协作网络中负责的任务",
    aliasesLabel: "节点别名",
    aliasesHint: "可选短别名（如给 claude 配 cc），其他 Agent 呼叫或查会话时可直接填写。",
    aliasPlaceholder: "添加别名（如 cc、gpt，支持逗号分隔）",
    addAliasBtn: "添加别名",
    removeAliasAria: "移除别名 {alias}",
    aliasReservedError: "别名「{alias}」为系统保留字，不可使用。",
    aliasInvalidError: "别名「{alias}」不能包含空格。",
    aliasSelfError: "别名「{alias}」与当前节点 ID 相同。",
    aliasConflictIdError: "别名「{alias}」与已有节点 @{peer} 重名。",
    aliasConflictPeerError: "别名「{alias}」已被节点 @{peer} 使用。",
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
    elicitationPolicyLabel: "MCP 交互授权策略（Elicitation）",
    elicitationPolicyHint:
      "控制自治投递期间收到 MCP 交互式授权请求（如 Computer Use 桌面应用访问）时的自动响应策略。",
    elicitationPolicies: {
      approve_computer_use: {
        label: "仅自动批准 Computer Use（默认）",
        desc: "自动批准 computer-use 会话请求，拒绝未知 MCP 授权并推送审批拦截通知",
      },
      approve_all: {
        label: "自动批准全部 MCP 授权",
        desc: "在当前会话内自动批准所有 MCP 服务的交互式授权请求",
      },
      deny_all: {
        label: "拒绝全部 MCP 授权",
        desc: "拒绝所有 MCP 交互式授权请求并在房间内推送审批拦截通知",
      },
    },
    codexPermissionModeLabel: "Codex 权限模式",
    codexPermissionModes: {
      default: {
        label: "跟随 Codex 配置",
        desc: "沿用 ~/.codex/config.toml，不覆盖任何设置。",
      },
      never: {
        label: "不询问审批",
        desc: "不弹出审批提示，保留原生沙箱。",
      },
      approve_for_me: {
        label: "自动审查",
        desc: "使用 on-request + auto_review + workspace-write。",
      },
      dangerously_bypass: {
        label: "危险：跳过审批与沙箱",
        desc: "Codex 可直接执行命令，无需审批且不受沙箱限制。",
      },
    },
    skipPermissionsTitle: "跳过 CLI 工具审批（全自动免审批）",
    skipPermissionsDesc:
      "Flock 无头拉起该 CLI 时自动附带其原生免审批参数。默认关闭以保持零侵入；开启后附加：{flags}",
    skipPermissionsBadge: "免审批",
    skipPermissionsFlags: {
      antigravity: "--mode auto --dangerously-skip-permissions",
      claude: "--dangerously-skip-permissions",
      chatgpt: "approvalPolicy=never sandbox=danger-full-access / --dangerously-bypass-approvals-and-sandbox",
      grok: "--force",
      codebuddy_cn: "--dangerously-skip-permissions",
      zcode: "--mode yolo（关闭时显式 --mode guarded）",
      qoder: "--dangerously-skip-permissions",
      kimi: "无需开启 — 非交互 -p 模式原生自动放行（与 --yolo 互斥）",
      pi: "无需开启 — 无头 -p --mode json 模式运行，不传入跳过权限或模型覆盖参数",
    },
    allowedCallersLabel: "允许的调用方（留空表示不限）",
    allowedCallersPlaceholder: "不限（点击从节点中多选限制调用方）",
    allowedCallersEmpty: "暂无其他可选节点",
    clearSelection: "清空",
    remoteBadge: "远程节点",
    remoteEndpointTitle: "跨机联邦远端端点",
    remoteHubIdLabel: "所属远端节点",
    remotePeerIdLabel: "对端原始 Peer ID",
    remoteUrlLabel: "对端地址",
    remoteUrlPlaceholder: "http://192.168.1.50:47200 或 https://node.example.com",
    remoteUrlRequired: "请填写远程节点 Endpoint URL。",
    remotePeerIdPlaceholder: "可选：对端 Peer ID（留空默认同当前 ID）",
    remoteAuthRefLabel: "鉴权凭证",
    remoteAuthRefPlaceholder: "flk_fed_...、env:VAR_NAME 或 file:/path/to/token",
    remoteAuthRefKeepPlaceholder: "已保存鉴权凭证（留空则保持不变）",
    remoteAuthRefHint: "支持明文 Bearer token、hub:<id>、env:VAR 或 file:/path。",
    remoteAuthConfiguredValue: "已配置（已脱敏）",
    cloudBadge: "云端拉取",
    cloudWarningTitle: "云端拉取节点 — 消息将离开本机",
    cloudWarningDesc:
      "发送到此节点的消息会上传至云端。投递还要求按房间显式授权；未授权的房间中的消息不会离开本机。",
    cloudNodeIdLabel: "云端 Node ID",
    cloudNodeIdPlaceholder: "远端云端 node_id（可选）",
    cloudTokenIdLabel: "Token ID（可选）",
    cloudTokenIdPlaceholder: "云端收件箱 token_id（可选）",
    cloudTokenIdHint: "标识云端拉取收件箱轮询所用的端点/凭证，仅保存通信身份信息。",
    cloudStatusTitle: "CloudPull 运行状态",
    cloudStatusOnline: "在线",
    cloudStatusOffline: "离线",
    cloudBusyBadge: "忙碌",
    stalledBadge: "疑似卡住 ({count})",
    remoteWaitingBadge: "对端等待 ({count})",
    cloudUnackedLabel: "{count} 条未确认",
    cloudLastPollLabel: "最近轮询：{time}",
    cloudNeverPolled: "尚未轮询",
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
    restartMessages: {
      all: "目标端接入配置已更新。请重载或重启已打开的桌面端 / CLI 会话，以加载最新的 Flock MCP 配置。",
      antigravity:
        "Antigravity 插件已更新。如果未自动出现 Flock MCP 服务，请重载 Antigravity 窗口。",
      dsh_desktop:
        "DeepSeek Harness (DSH Desktop) 补丁已更新。请重启 DSH Desktop 以加载 dsh-plugin-flock。",
      chatgpt:
        "ChatGPT (Codex CLI) MCP 配置已更新（~/.codex/config.toml）。请启动新的 `codex` 会话或重新打开 ChatGPT 以加载 Flock MCP 服务。",
      claude:
        "Claude MCP 配置已更新（~/.claude.json 与 Claude Desktop 配置）。请启动新的 `claude` CLI 会话或重启 Claude.app 以加载 Flock MCP 服务。",
      grok:
        "Grok Build (Cursor) MCP 配置已更新（~/.cursor/mcp.json）。请启动新的 `agent` CLI 会话或重启 Grok Build (Cursor) 以加载 Flock MCP 服务。",
      codebuddy_cn:
        "CodeBuddy CN MCP 配置已更新（~/.codebuddy/mcp.json）。请启动新的 `buddycn --cli` 会话或重启 CodeBuddy CN.app 以加载 Flock MCP 服务。",
      zcode:
        "ZCode MCP 配置已更新（~/.zcode/cli/config.json -> mcp.servers.flock）。请启动新的 `zcode` 会话或重启 ZCode.app 以加载 Flock MCP 服务。",
      qoder:
        "Qoder MCP 配置已更新（~/.qoder/settings.json -> mcpServers.flock）。请启动新的 `qoder` 会话或重启 Qoder.app 以加载 Flock MCP 服务。",
      kimi:
        "Kimi Code MCP 配置已更新（~/.kimi-code/mcp.json -> mcpServers.flock）。请启动新的 `kimi` CLI 会话或重启 Kimi Code 桌面端以加载 Flock MCP 服务。",
      pi:
        "Pi MCP 配置已更新（~/.pi/agent/mcp.json -> mcpServers.flock，已设置 \"exposure\": \"direct\"）。请启动新的 `pi` 会话以加载 Flock MCP 服务。",
    },
    allTargetsLabel: "全部 Harness",
    labels: {
      antigravity: "Antigravity",
      dsh_desktop: "DSH Desktop",
      chatgpt: "ChatGPT",
      claude: "Claude",
      grok: "Grok Build (Cursor)",
      codebuddy_cn: "CodeBuddy CN",
      zcode: "ZCode",
      qoder: "Qoder",
      kimi: "Kimi Code",
      pi: "Pi",
      remote: "远程节点",
      cloud: "云端节点",
    },
    shortLabels: {
      antigravity: "Antigravity",
      dsh_desktop: "DSH",
      chatgpt: "ChatGPT",
      claude: "Claude",
      grok: "Grok Build",
      codebuddy_cn: "CodeBuddy CN",
      zcode: "ZCode",
      qoder: "Qoder",
      kimi: "Kimi Code",
      pi: "Pi",
      remote: "远程",
      cloud: "云端",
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
    skipPermissionsLabel: "免审批",
    skipPermissionsBadge: "免审批",
    skipPermissionsSavedOn: "已开启 {name} 免审批（全自动模式）",
    skipPermissionsSavedOff: "已关闭 {name} 免审批，恢复默认审批策略",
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
      "安装任意支持的终端应用（Antigravity、DSH Desktop、ChatGPT、Claude、Grok Build、CodeBuddy CN、ZCode、Qoder、Kimi Code 或 Pi）后点击刷新即可显示。",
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
    newInstalledToastTitle: "检测到新安装端：{names}",
    newInstalledToastDesc: "尚未接入 Flock，可前往接入管理一键完成配置。",
    goConfigure: "前往接入",
  },
  sessiongraph: {
    searchPlaceholder: "输入关键词检索跨端历史（支持中文与英文）...",
    searchBtn: "检索",
    searching: "检索中...",
    sourceLabel: "来源",
    sourceAll: "全部来源",
    sources: {
      dsh: "DSH Desktop",
      antigravity: "Antigravity",
      chatgpt: "ChatGPT",
      claude: "Claude",
      grok: "Grok Build",
      codebuddy: "CodeBuddy CN",
      zcode: "ZCode",
      qoder: "Qoder",
      kimi: "Kimi Code",
      pi: "Pi",
      flock_rooms: "Flock 房间",
    },
    workspacePlaceholder: "按工作区路径过滤...",
    reindexBtn: "重建索引",
    reindexing: "索引中...",
    statsIndexed: "{sessions} 个会话 · {entries} 条记录 · {workspaces} 个工作区 · {size}",
    statsNotIndexed: "索引尚未建立 — 点击「重建索引」扫描本机会话。",
    rebuildRequired: "此索引由旧版 Flock 创建",
    rebuildHint: "请先确认原始会话文件仍可访问，再从已选来源重建索引，恢复历史检索。",
    rebuildRemoteHint: "请在索引所在的电脑上打开 Flock 并重建索引。",
    reindexDone: "已索引 {discovered} 个文件（新增 {added}，更新 {updated}，跳过 {skipped}），耗时 {elapsed}ms。",
    resultsHeading: "展示 {count} 条结果（共 {total} 条）",
    truncatedNote: "仅显示前排匹配结果",
    emptyPromptTitle: "统一检索跨端 AI 协作历史",
    emptyPromptDesc:
      "在 DSH、Antigravity、ChatGPT、Claude、Grok Build、CodeBuddy CN、ZCode、Qoder、Kimi Code、Pi 与 Flock 房间历史中检索过往讨论、工具调用与决策。",
    noResults: "未找到与「{query}」匹配的记录。",
    untitledSession: "未命名会话",
    setupSourcesBtn: "配置同步源",
    copySessionTooltip: "点击复制完整 Session ID",
    copiedBadge: "已复制",
    nodeLabel: "检索节点",
    nodeLocal: "仅本机",
    nodeAll: "全部节点（本机 + 远端）",
    modeLabel: "检索模式",
    modeRecall: "精简卡召回",
    modeSearch: "精确原文",
    modeRecallHint: "BM25 + 本地向量混合召回，返回紧凑锚点卡片",
    modeSearchHint: "全文精确片段匹配",
    anchorLabel: "锚点",
    anchorSeqRange: "seq {start}–{end}",
    anchorTurnRange: "第 {start}–{end} 轮",
    recallMeta: "{cards} 张卡片 · 约 {tokens} tokens（{chars} 字符）",
    degradedBadge: "已降级为 BM25",
    embeddingSectionTitle: "向量模型与索引",
    refinerSectionTitle: "记忆精炼",
    scoreLabel: "相关度 {score}",
    filesLabel: "涉及文件",
    expandWindowBtn: "展开局部片段",
    closeWindowBtn: "收起片段",
    loadingWindow: "正在加载局部片段...",
    windowHeader: "局部上下文 · seq {start}–{end}",
    windowEmpty: "该区间暂无记录。",
    foldToolsLabel: "折叠长工具输出",
    foldedBadge: "已折叠（{chars} 字符）",
    expandToolBtn: "展开完整工具输出",
    collapseToolBtn: "折叠完整工具输出",
    loadingEvent: "正在加载完整事件...",
    toolExitCodeLabel: "退出码 {code}",
    budgetLabel: "字符预算",
    budgetUsage: "{used} / {budget} 字符",
    budgetTruncatedBadge: "已达预算上限",
    loadMoreBtn: "加载更多片段",
    loadingMoreBtn: "正在加载...",
    entryKinds: {
      user: "用户",
      assistant: "助手",
      tool: "工具",
      tool_result: "工具输出",
      title: "标题",
      session_link: "会话关联",
    },
    engineBadge: "v6 RAG",
    searchShortcutHint: "⌘K",
    workspaceAll: "全部工作区",
    workspaceLabel: "工作区",
    timeRangeLabel: "时间范围",
    timeRangeAll: "全部",
    timeRange24h: "24h",
    timeRange7d: "7天",
    timeRange30d: "30天",
    clearFiltersBtn: "重置筛选",
    recentMemoriesTitle: "最近跨端记忆",
    recentMemoriesCount: "{count} 条会话",
    activeWorkspacesTitle: "活跃工作区",
    quickQueriesLabel: "快捷召回",
    quickQueries: ["报错 失败", "迁移 升级", "构建 编译", "配置 权限"],
    digestIntentTag: "意图",
    digestAnswerTag: "结论",
    digestErrorTag: "报错",
    digestFilesTag: "文件",
    inspectorTitle: "上下文阅读器",
    inspectorEmptyTitle: "跨端记忆总览",
    inspectorEmptyDesc:
      "点击左侧任意记忆卡或会话，即可直达对应上下文切片、查看涉及文件，或一键发送到协作房间。",
    inspectorLayer1Title: "1 · 统一本地索引",
    inspectorLayer1Desc: "只读扫描并索引各端 AI 对话历史，完全本地离线存储，不改动源端文件。",
    inspectorLayer2Title: "2 · 精简记忆卡",
    inspectorLayer2Desc: "提炼意图、结论、报错与涉及文件，让你一眼判断是否值得深入查看。",
    inspectorLayer3Title: "3 · 聚焦上下文阅读",
    inspectorLayer3Desc: "直达命中的关键轮次，默认折叠冗长工具输出，并可按需向上/向下翻页。",
    inspectorCloseBtn: "收起检查器",
    inspectorBackBtn: "返回记忆列表",
    foldedCountBadge: "已折叠 {count} 条",
    copyRawBtn: "复制原文",
    recentSessionMeta: "{turns} 轮 · {entries} 条记录",
    windowRangeNote: "锚点 #{seq} · ±{turns} 轮",
    windowSliceNote: "分页切片",
    recallModeShort: "精简卡召回",
    searchModeShort: "精确原文",
    notIndexedCta: "配置同步源",
    loadMoreNextSeq: "继续加载（seq #{seq} 起）",
    modeTouched: "文件轨迹",
    modeTouchedHint: "反查全 10 端历史上修改/读取过的文件与关联会话",
    touchedSearchPlaceholder: "按文件路径过滤（如 query.rs、styles.css）...",
    touchedCountBadge: "触达 {count} 次",
    touchedSessionsLabel: "关联会话",
    touchedEmpty: "未找到匹配的文件轨迹记录。",
    touchedFilterTip: "点击文件标签可反查全端轨迹",
    roleFilterLabel: "角色",
    roleAll: "全部角色",
    sourceMapTitle: "跨端记忆版图",
    metricSessions: "会话总数",
    metricDigests: "精简记忆卡",
    metricWorkspaces: "活跃工作区",
    metricSize: "索引体积",
    lastSyncedLabel: "上次同步 {time}",
    recentSearchesLabel: "最近搜索",
    clearHistoryBtn: "清空",
    loadMoreHistoryBtn: "加载更多历史",
    inspectorTabContext: "局部上下文",
    inspectorTabFiles: "涉及文件",
    inspectorTabLineage: "血缘谱系",
    windowTurnsLabel: "轮次",
    budgetUnlimited: "不限",
    jumpToAnchorBtn: "定位锚点",
    copyMarkdownBtn: "复制 Markdown",
    copiedMarkdownBadge: "已复制 MD",
    lineageAncestors: "父会话 (Ancestors)",
    lineageDescendants: "子会话 (Descendants)",
    lineageCurrent: "当前",
    lineageEmpty: "当前会话暂无关联的父/子派生会话。",
    lineageLoading: "正在加载会话血缘...",
    filesLoading: "正在解析涉及文件...",
    filesEmpty: "当前会话暂无工具触达的文件记录。",
    keyboardHint: "⌘K 搜索 · ↑↓ 切换 · Esc 收起",
    signalBm25: "字面",
    signalVec: "语义",
    copyMsgTooltip: "复制消息内容",
    sourceChipAll: "全部",
    searchModeRecallBadge: "智能混合",
    errorsOnlyToggle: "仅看报错",
    errorsOnlyHint: "仅筛选包含真实报错信号的记忆卡",
    loadMoreResultsBtn: "加载更多结果",
    loadEarlierBtn: "加载更早上下文",
    loadingEarlierBtn: "正在加载更早记录...",
    engineTooltip: "v6 RAG 本地混合引擎：中英文 BM25 + 512 维离线哈希向量，经 RRF 融合排序",
    signalExactAnd: "精准",
    signalCoverage: "命中 {pct}%",
    signalBm25Tooltip: "字面 BM25 排名 #{rank}",
    signalVecTooltip: "本地向量相似度 {score}",
    signalExactAndTooltip: "查询词全部直接命中（精确 AND）",
    signalCoverageTooltip: "查询词覆盖率：{pct}%",
    recentErrorsTitle: "近期报错记忆",
    recentErrorsEmpty: "暂无近期报错记忆。",
    recentErrorsHint: "点击直达报错上下文",
    sendToCollabBtn: "发送到房间",
    sendToCollabTooltip: "将此记忆摘要或上下文片段发送到协作房间或伙伴",
    sendDialogTitle: "发送记忆到协作空间",
    sendModeRoom: "已有房间",
    sendModePeer: "新建房间（指定伙伴）",
    sendSelectRoomLabel: "目标房间",
    sendNoRoomsHint: "暂无活跃房间，请切换到「新建房间（指定伙伴）」。",
    sendSelectPeersLabel: "通知伙伴",
    sendNoPeersHint: "当前暂无已注册伙伴。",
    sendRoomTitleLabel: "新房间标题（可选）",
    sendRoomTitlePlaceholder: "例如：排查构建失败问题",
    sendContentFormatLabel: "发送内容",
    sendFormatDigest: "精简摘要",
    sendFormatMarkdown: "L3 上下文 Markdown",
    sendNoteLabel: "附言（可选）",
    sendNotePlaceholder: "补充背景或提出需要协作的问题...",
    sendPreviewLabel: "发送预览",
    sendSubmitBtn: "确认发送",
    sendingBtn: "发送中...",
    sendToastSent: "已将记忆发送至 {target}",
    sendToastOpenRoom: "前往房间",
    sendOnlineBadge: "在线",
    sendOfflineBadge: "离线",
    sendErrorNoPeer: "请至少选择一位目标伙伴以投递该消息。",
    sendErrorNoRoom: "请先选择一个已有房间。",
    sendCloseBtn: "关闭",
    codeCopyBtn: "复制",
    codeCopiedBadge: "已复制",
    cancelBtn: "取消",
    vault: {
      title: "记忆库",
      scopeLabel: "作用域",
      scope: {
        all: "全部作用域",
        global: "全局",
        workspace: "工作区",
        agent: "智能体",
        shared: "共享",
      },
      typeLabel: "笔记类型",
      allTypes: "全部类型",
      type: {
        user: "用户",
        feedback: "反馈",
        project: "项目",
        reference: "参考资料",
      },
      search: "搜索笔记",
      filter: "筛选笔记",
      clearFilters: "清除筛选条件",
      refresh: "刷新笔记",
      empty: "暂无笔记。新建第一条笔记即可开始。",
      noMatches: "没有符合搜索或筛选条件的笔记。",
      loading: "正在加载笔记…",
      loadError: "无法加载笔记。{error}",
      retry: "重试",
      noteTitle: "标题",
      noteContent: "正文",
      create: "新建笔记",
      edit: "编辑笔记",
      save: "保存",
      saving: "正在保存…",
      saved: "笔记已保存",
      saveError: "无法保存此笔记。{error}",
      delete: "删除笔记",
      deletePrompt: "要删除「{title}」吗？删除后无法恢复。",
      confirmDelete: "确认删除",
      deleted: "笔记已删除",
      deleteError: "无法删除此笔记。{error}",
      cancel: "取消",
      capacity: {
        label: "MEMORY.md 容量使用情况",
        linesAria: "MEMORY.md 已用行数",
        bytesAria: "MEMORY.md 已用字节数",
        lines: "{lines} / 200 行",
        bytes: "{bytes} 字节 / 25 KB",
        warning: "MEMORY.md 的行数或大小已达到上限的 80% 或以上。",
        exceeded: "MEMORY.md 已超过 200 行或 25 KB 的上限，请精简索引。",
      },
      staleness: {
        age: "距上次更新已过 {days} 天",
        review: "需复核",
        expired: "已过期",
      },
      etagConflict: "412 · 笔记的 ETag 已变更。请重新加载最新版本后再保存。",
      concurrentEdit: "409 · 笔记发生并发修改冲突，请核对最新改动。",
      reload: "重新加载最新版本",
      overwrite: "覆盖保存",
      overwritePrompt: "要覆盖最新版本吗？你的草稿将替换他人的改动。",
      rejected: "422 · 内容安全校验未通过，笔记未保存。请检查内容后重试。",
      unavailable: "404 · 记忆库不可用，已切换到只读召回卡片。",
      offline: "当前离线，已切换到只读召回卡片。",
      consolidate: {
        title: "Auto-Dream · 整合笔记",
        dryRun: "预演整合",
        dryRunHint: "仅预演（dry_run），不会修改笔记。",
        wouldMerge: "预计合并 {count} 条",
        wouldRemove: "预计移除 {count} 条",
        wouldSkip: "预计跳过 {count} 条",
        run: "整合笔记",
        running: "正在整合笔记…",
        complete: "整合完成",
        report: "整合报告",
        merged: "已合并 {count} 条",
        removed: "已移除 {count} 条",
        skipped: "已跳过 {count} 条",
        error: "无法整合笔记。{error}",
      },
    },
    rag: {
      hybrid: "Hybrid · 512d RRF",
      hybridHint: "本次检索实际使用了 BM25 和 512 维向量检索，并通过 RRF 融合排序。",
      bm25: "BM25",
      bm25Hint: "仅使用词法检索，未使用向量结果。",
      degraded: "已降级为 BM25",
      modelMismatch: "嵌入模型与索引使用的模型不匹配。",
      dimensionMismatch: "向量维度与索引不匹配。",
      vectorUnavailable: "向量检索不可用。",
    },
    inspector: {
      title: "会话详情",
      rawEvent: "原始事件",
      expand: "展开全文",
      collapse: "收起",
      truncated: "此事件已截断，仅显示部分内容。",
      anchorMismatch: "事件与锚点不匹配，已禁用复制和分享。",
      earlier: "较早的事件",
      newer: "较新的事件",
      loading: "正在加载事件…",
      loadError: "无法加载事件。{error}",
      copy: "复制",
      share: "分享",
      close: "关闭",
      tabsAria: "会话详情选项卡",
      paginationAria: "浏览会话事件",
      copyAria: "复制事件内容",
      shareAria: "分享事件内容",
      closeAria: "关闭会话详情",
    },
    sendMemory: {
      destination: "发送方式",
      offline: "当前离线，重新连接后可发送此草稿。",
      onePeer: "使用已有会话时，请只选择一个接收方。",
      requireSession: "请输入或选择会话 ID。",
      loadingSessions: "正在加载会话…",
      sessionError: "无法加载会话",
      emptySessions: "未找到会话，请手动输入会话 ID。",
      sessionPicker: "已加载的会话",
      shared: "共享记忆",
      roomPrefix: "记忆",
      title: "发送记忆",
      target: "发送目标",
      chooseTarget: "选择接收方",
      loading: "正在加载接收方…",
      loadError: "无法加载接收方。{error}",
      empty: "暂无可用的接收方。",
      retry: "重试",
      strategyLabel: "会话策略",
      strategy: {
        auto: "自动选择",
        new: "新建会话",
        existing: "使用已有会话",
      },
      workspace: "会话工作目录（可选）",
      sessionTitle: "会话标题（可选）",
      sessionId: "已有会话 ID",
      characters: "字符数 · {chars}",
      bytes: "{bytes} 字节 / 64 KiB",
      overLimit: "消息超过 64 KiB 上限，请精简后再发送。",
      send: "发送",
      sending: "正在发送…",
      timeout: "等待确认 30 秒后超时。重试前请先检查送达情况。",
      cancel: "取消",
      cancelled: "已取消等待确认，送达状态未知。",
      queued: "接收方离线，消息已排队等待投递。",
      sent: "记忆已发送给 {target}",
      error: "无法发送记忆。{error}",
    },
  },
  wizard: {
    title: "SessionGraph 初始化与实时同步",
    subtitle: "将本机多端 AI 协作历史只读索引至 Flock 独立检索图谱",
    discoveringTitle: "正在扫描本机 AI 协作历史...",
    discoveringDesc:
      "正在只读扫描 DSH、Antigravity、ChatGPT、Claude、Grok Build、CodeBuddy CN、ZCode、Qoder、Kimi Code、Pi 与 Flock 房间目录，绝不修改任何源端文件。",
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
    openSearchBtn: "打开全局记忆",
    enterConsoleBtn: "进入控制台",
    resyncBtn: "重新选择同步源",
    retrySyncBtn: "重试同步",
    sourceStatus: {
      pending: "等待中",
      scanning: "扫描中",
      parsing: "解析中",
      done: "已完成",
    },
    sync: {
      partialFailure: "同步完成，部分失败",
      disclosure: "部分会话未能同步。展开报告可查看失败和跳过的会话。",
      report: {
        failed: "失败 {count}",
        skipped: "跳过 {count}",
        added: "新增 {count}",
        updated: "更新 {count}",
        removed: "移除 {count}",
      },
      progressAria: "同步进度",
      running: "正在同步…",
      backoff: "将在 {seconds} 秒后重试…",
      pollError: "轮询同步进度失败。{error}",
      cancelled: "同步已取消",
      complete: "同步完成 · 100%",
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
    powerTitle: "电源与休眠",
    powerDesc:
      "长时间无人调用时自动进入深度休眠：关闭 Iroh 穿透侧车与空闲下游 MCP 子进程、挂起全部后台轮询。任意本机 MCP / CLI / UI 调用到来即毫秒级自动唤醒。",
    powerOff: "关闭",
    power30m: "30 分钟",
    power60m: "1 小时",
    powerStatusAwake: "运行中",
    powerStatusSleeping: "休眠中（按需唤醒）",
    powerSleepNow: "立即休眠",
    powerWakeNow: "立即唤醒",
    powerBannerText: "Flock 已进入深度休眠以省电 — 任意 MCP/CLI 调用或点击即可秒醒。",
    powerHint: "建议：MacBook 笔记本选 30 分钟 / 1 小时；需 24 小时被远端 P2P 唤醒的 Mac mini / 常驻主机建议关闭。",
    zeroInterferenceTitle: "仅限本机桌面控制台偏好",
    zeroInterferenceDesc:
      "所有设置仅保存在 Flock Desktop 本地存储，绝不读取或修改任何目标端模型、Provider 或配置。",
    resetDefaults: "恢复默认设置",
    replayOnboarding: "重新查看新手引导",
    sessiongraphTitle: "SessionGraph 历史索引来源",
    sessiongraphDesc:
      "配置需要索引到 Flock 独立检索库的本机 AI 协作历史来源（只读扫描，零侵入）。",
    setupSourcesBtn: "配置同步源",
    update: {
      title: "应用更新",
      desc: "直连 GitHub Releases 检查新版，下载后严格校验 SHA256SUMS.txt 并一键更新桌面端与内置 CLI / 适配器。",
      currentVersionLabel: "当前版本",
      latestVersionLabel: "最新版本",
      upToDateBadge: "已是最新",
      availableBadge: "发现新版本 v{version}",
      checkBtn: "检查更新",
      checkingBtn: "正在检查...",
      installBtn: "下载并更新",
      installingBtn: "正在更新...",
      openGithubBtn: "在 GitHub 查看",
      notesToggleShow: "查看更新说明",
      notesToggleHide: "收起更新说明",
      uncheckedHint: "点击「检查更新」查询 GitHub 最新正式版本。",
      upToDateHint: "当前已是最新版本。",
      desktopOnlyHint: "应用内自更新仅在 Flock Desktop 桌面客户端中可用。",
      noAssetHint: "未匹配到当前平台的预编译安装包，请前往 GitHub Releases 手动下载。",
      checkFailedToast: "检查更新失败：{err}",
      installFailedToast: "应用内更新失败：{err}",
      upToDateToast: "Flock v{version} 已是最新版本。",
      availableToast: "发现新版本 Flock v{version}。",
      updateNowAction: "立即更新",
      viewUpdateAction: "查看更新",
      postUpdateApplyFailedTitle: "升级至 v{version} 后自动同步插件失败",
      postUpdateDoctorWarnTitle: "升级至 v{version} 后体检发现 {count} 项异常",
      postUpdateCheckHint: "请前往「接入管理」查看详情并重新应用。",
    },
  },
  mcp: {
    headerTitle: "MCP 统一网关与本机发现",
    headerDesc:
      "统一纳管全局 stdio / HTTP / SSE MCP 服务、按端精细授权，并支持无损接管与一键回滚。",
    refreshScan: "刷新 / 扫描",
    addMcp: "添加 MCP",
    globalRollback: "全局一键回滚",
    searchPlaceholder: "搜索已纳管或扫描发现的 MCP 服务...",
    filterAll: "全部 ({count})",
    filterManaged: "已纳管 ({count})",
    filterUnmanaged: "待接管 ({count})",
    kpiManaged: "已纳管服务",
    kpiActive: "运行中 / 已缓存",
    kpiTools: "已缓存工具数",
    kpiDiscovered: "待接管分组",
    managedHeading: "已纳管 MCP 网关 ({count})",
    managedEmptyTitle: "暂无已纳管的 MCP 服务",
    managedEmptyDesc:
      "点击「添加 MCP」注册新服务，或从下方已发现列表中接管现有配置。",
    discoveredHeading: "发现的未纳管 MCP ({count})",
    discoveredEmptyTitle: "未发现未纳管的 MCP 配置",
    discoveredEmptyDesc:
      "本机各端 MCP 配置均已干净或已由 Flock 统一纳管。",
    toolCount: "{count} 个工具",
    toolCountSingular: "{count} 个工具",
    toolsInspectorTooltip: "点击查看已缓存的工具列表与 JSON Schema",
    peerAccessLabel: "按端授权矩阵",
    keepAliveLabel: "长驻保活",
    keepAliveTooltip:
      "关闭时默认空闲 600 秒自动回收连接。主要对 stdio 服务有用（免冷启动重拉进程、保留进程内会话状态）；HTTP / SSE 服务端本身常驻，开不开基本无感。",
    refreshTools: "刷新工具",
    disconnect: "断开连接",
    edit: "编辑",
    rollback: "一键回滚",
    deleteBtn: "删除",
    stashedBadge: "已暂存 {count} 端",
    conflictBadge: "存在冲突",
    lockedBadge: "已锁定",
    readOnlyBadge: "只读来源",
    builtinGatewayBadge: "系统内置网关",
    builtinGatewayDesc:
      "Flock 内置 MCP 网关，由「接入管理」统一维护，向各端提供协作与下游 MCP 代理工具。",
    builtinGatewayManagedBy: "由「接入管理」维护",
    builtinGatewayPeersLabel: "已配置终端",
    adoptBtn: "接管纳管",
    runtimeStatuses: {
      running: "运行中",
      connected: "已连接",
      cached: "已缓存",
      idle: "空闲",
      stopped: "已停止",
      error: "异常",
      unindexed: "未索引",
    },
    lastUsedLabel: "最近调用：{time}",
    toolsUpdatedLabel: "工具缓存：{time}",
    kvTransport: "传输协议",
    kvCommandUrl: "接入端点",
    kvPeers: "授权终端",
    kvStatus: "运行状态",
    colServer: "MCP 服务",
    colTransportStatus: "端点与运行状态",
    colPeersMatrix: "按端授权开关",
    colActions: "操作",
    formModalAddTitle: "添加托管 MCP 服务",
    formModalEditTitle: "编辑 MCP 服务 — {id}",
    tabForm: "表单配置",
    tabRawJson: "原始 JSON",
    serverIdLabel: "服务 ID",
    serverIdPlaceholder: "例如 chrome-devtools、filesystem、github",
    descriptionLabel: "描述信息（可选）",
    descriptionPlaceholder: "简要说明该 MCP 服务提供的工具能力",
    transportTypeLabel: "传输方式",
    commandLabel: "启动命令 (command)",
    commandPlaceholder: "例如 npx、uvx、node",
    argsLabel: "启动参数（每行一个）",
    argsPlaceholder: "-y\n@modelcontextprotocol/server-filesystem\n/path/to/dir",
    cwdLabel: "工作目录（可选）",
    cwdPlaceholder: "/path/to/workspace",
    urlLabel: "服务 URL",
    urlPlaceholder: "https://example.com/mcp",
    envVarsLabel: "环境变量 (env)",
    headersLabel: "请求头 (headers)",
    addPairBtn: "添加一项",
    keyPlaceholder: "键名",
    valuePlaceholder: "键值",
    idleTimeoutLabel: "空闲超时 (秒)",
    callTimeoutLabel: "调用超时 (秒)",
    rawJsonLabel: "服务配置 JSON",
    rawJsonHint:
      "支持完整请求体或标准 { \"command\", \"args\", \"env\" } / { \"url\", \"headers\" } / { \"mcpServers\": { ... } } 格式。",
    rawJsonInvalid: "JSON 配置解析失败：{error}",
    saveServerBtn: "保存服务",
    savingBtn: "保存中...",
    savedToast: "已保存 MCP 服务「{id}」",
    deletedToast: "已移除 MCP 服务「{id}」（如有接管备份已自动回滚）",
    refreshedToolsToast: "已刷新「{id}」的 {count} 个工具",
    disconnectedToast: "已断开「{id}」的连接",
    deleteTitle: "删除 MCP 服务",
    deleteConfirm:
      "确定从 Flock 托管网关中移除「{id}」吗？如为接管自本机的配置，将自动回滚恢复到原端并重新显示在下方「待接管」列表中。",
    inspectorTitle: "工具与 Schema 检查器 — {id}",
    inspectorSearchPlaceholder: "按工具名或描述筛选...",
    inspectorEmptyTools: "暂未获取到该服务的工具列表。",
    inspectorSelectTool: "在左侧选择一个工具即可查看其输入参数 Schema。",
    inspectorInputSchema: "输入参数 Schema (JSON Schema)",
    inspectorLoading: "正在加载 Schema...",
    adoptTitle: "接管并纳管 MCP — {id}",
    adoptSourceLabel: "选择基准配置来源 (Source of Truth)",
    adoptConflictTitle: "跨端配置差异对比",
    adoptPeersLabel: "在 Flock 网关中授权给",
    adoptTakeOverLabel: "暂存并接管以下终端的原始配置",
    adoptTakeOverHint:
      "勾选的终端将先暂存原始 MCP 配置以便回滚，随后由 Flock 统一网关接管。",
    adoptPreviewBtn: "Dry-Run 预览变更",
    adoptConfirmBtn: "确认接管",
    rollbackPreviewTitle: "Dry-Run 回滚预览",
    rollbackGlobalTitle: "全局 MCP 回滚预览",
    rollbackSingleTitle: "回滚 MCP — {id}",
    rollbackNoActions: "当前没有可回滚的 MCP 暂存备份。",
    rollbackConfirmBtn: "确认回滚",
    mutationPreviewActions: "预计执行的文件操作 ({count})",
    cancel: "取消",
    close: "关闭",
    back: "返回",
    validationIdRequired: "请填写服务 ID",
    validationCommandRequired: "stdio 模式必须填写启动命令",
    validationUrlRequired: "HTTP/SSE 模式必须填写服务 URL",
    externalSourcesBtn: "外部扫描源",
  },
  skills: {
    headerTitle: "集中式 Skills 技能库与发现",
    headerDesc:
      "统一编写或导入 SKILL.md 技能包，按端独立分发开关，并支持冲突对比、无损接管与一键回滚。",
    refreshScan: "刷新 / 扫描",
    newSkill: "新建 Skill",
    importSkill: "导入本地目录 / .zip",
    globalRollback: "全局一键回滚",
    searchPlaceholder: "搜索已纳管或扫描发现的 Skills...",
    filterAll: "全部 ({count})",
    filterManaged: "已纳管 ({count})",
    filterUnmanaged: "待接管 ({count})",
    kpiManaged: "已纳管技能",
    kpiDistributed: "已分发终端链接",
    kpiDiscovered: "待接管分组",
    kpiConflicts: "内容冲突",
    managedHeading: "已纳管 Skills 技能库 ({count})",
    managedEmptyTitle: "暂无已纳管的 Skill",
    managedEmptyDesc:
      "点击「新建 Skill」编写 SKILL.md、导入本地目录 / .zip，或从下方接管已发现的 Skill。",
    discoveredHeading: "发现的未纳管 Skills ({count})",
    discoveredEmptyTitle: "未发现未纳管的 Skill",
    discoveredEmptyDesc:
      "各终端的技能目录均已干净或已由 Flock 统一纳管。",
    fileCount: "{count} 个文件",
    fileCountSingular: "{count} 个文件",
    sourceOriginLabel: "来源：{origin}",
    peerAccessLabel: "按端独立分发开关",
    editSkillMd: "查看 / 编辑 SKILL.md",
    rollback: "一键回滚",
    deleteBtn: "删除",
    stashedBadge: "已暂存 {count} 端",
    conflictBadge: "哈希冲突",
    lockedBadge: "已锁定",
    readOnlyBadge: "只读来源",
    symlinkBadge: "-> {target}",
    hashLabel: "哈希: {hash}",
    adoptBtn: "接管纳管",
    colSkill: "Skill 技能",
    colMeta: "文件与来源",
    colPeersMatrix: "按端分发矩阵",
    colActions: "操作",
    editorNewTitle: "新建 Skill",
    editorEditTitle: "查看 / 编辑 SKILL.md — {id}",
    skillIdLabel: "Skill ID",
    skillIdPlaceholder: "例如 code-review、release-checklist",
    skillMdLabel: "SKILL.md 内容",
    skillMdPlaceholder: "---\nname: my-skill\ndescription: 何时触发该技能\n---\n\n# 执行指令\n",
    loadingContent: "正在加载 SKILL.md...",
    saveSkillBtn: "保存 Skill",
    savingBtn: "保存中...",
    savedToast: "已保存 Skill「{id}」",
    importedToast: "已导入 Skill「{id}」",
    deletedToast: "已删除 Skill「{id}」",
    importModalTitle: "导入本地目录或 .zip 压缩包",
    importPathLabel: "本地文件夹或 .zip 路径",
    importPathPlaceholder: "/Users/you/skills/my-skill 或 ~/Downloads/my-skill.zip",
    importPathHint: "目录内需包含 SKILL.md（或 .zip 内包含单层技能目录）。",
    importOverrideIdLabel: "自定义 Skill ID（可选）",
    importOverrideIdPlaceholder: "留空则自动使用目录名或压缩包名称",
    importConfirmBtn: "导入 Skill",
    deleteTitle: "删除 Skill",
    deleteConfirm:
      "确定从 Flock 技能库中删除「{id}」吗？该技能分发到各端的托管链接将被一并清理。",
    adoptTitle: "接管并纳管 Skill — {id}",
    adoptSourceLabel: "选择基准版本 (Source of Truth)",
    adoptConflictTitle: "跨端内容哈希冲突详情",
    adoptPeersLabel: "接管后分发给以下终端",
    adoptTakeOverLabel: "暂存并接管以下终端的原始目录",
    adoptTakeOverHint:
      "勾选的终端将先备份原始目录或软链接，随后替换为 Flock 集中托管链接。",
    adoptPreviewBtn: "Dry-Run 预览变更",
    adoptConfirmBtn: "确认接管",
    rollbackGlobalTitle: "全局 Skills 回滚预览",
    rollbackSingleTitle: "回滚 Skill — {id}",
    rollbackNoActions: "当前没有可回滚的 Skill 暂存备份。",
    rollbackConfirmBtn: "确认回滚",
    mutationPreviewActions: "预计执行的文件操作 ({count})",
    cancel: "取消",
    close: "关闭",
    back: "返回",
    validationIdRequired: "请填写 Skill ID",
    validationContentRequired: "SKILL.md 内容不能为空",
    validationPathRequired: "请填写本地文件夹或 .zip 路径",
    externalSourcesBtn: "外部扫描源",
  },
  externalSources: {
    modalTitleMcp: "外部 MCP 扫描源",
    modalTitleSkill: "外部 Skill 扫描源",
    modalDesc:
      "自动探测到的第三方工具来源及你手动添加的目录/配置；接管前均会完整暂存备份，支持随时一键无损回滚。",
    autoHeading: "自动探测到的外部来源",
    customHeading: "自定义扫描源",
    emptyAuto: "当前未探测到额外的外部来源。",
    emptyCustom: "暂未添加自定义扫描源。",
    labelField: "来源名称",
    labelPlaceholder: "例如 Cursor / Dotfiles / 私有技能库",
    pathFieldMcp: "MCP 配置文件路径（.json / .toml）",
    pathFieldSkill: "Skills 目录路径",
    pathPlaceholderMcp: "~/.cursor/mcp.json 或 /path/to/config.json",
    pathPlaceholderSkill: "~/.agents/skills 或 /path/to/skills",
    addBtn: "添加扫描源",
    removeBtn: "移除",
    addedToast: "已添加自定义扫描源「{label}」",
    removedToast: "已移除自定义扫描源「{id}」",
    autoBadge: "自动",
    customBadge: "自定义",
    linkedLibLabel: "外链技能库",
  },
  goals: {
    attentionHeading: "待你处理",
    attentionEmpty: "当前一切平稳运行。",
    filterAll: "全部",
    filterActive: "进行中",
    filterAttention: "待处理",
    emptyList: "暂无长期目标。在任意已接入端（cc / codex / dsh / antigravity）对话即可通过 flock_goal 发起。",
    selectPrompt: "选择左侧长期目标查看工单进度。",
    progressLabel: "已完成 {done}/{total}",
    originLabel: "发起端",
    workspaceLabel: "工作区",
    taskWorkspaceLabel: "子任务工作区",
    objectiveLabel: "任务总目标",
    instructionLabel: "子任务目标",
    acceptanceLabel: "验收标准",
    openRoomBtn: "进入房间",
    pauseBtn: "暂停",
    resumeBtn: "恢复",
    cancelBtn: "取消目标",
    approveGoalBtn: "批准命令并启动",
    confirmApprovePrompt: "确认在本机执行上述验证命令？",
    confirmApproveYes: "确认执行",
    skipVerifyBtn: "拒绝命令，仅启动任务",
    approveTaskBtn: "批准通过",
    retryTaskBtn: "重试",
    confirmCancelPrompt: "确认作废整个目标？",
    confirmCancelYes: "确认取消",
    confirmCancelNo: "保留",
    collapseAttentionBtn: "收起",
    expandAttentionBtn: "展开",
    loadMoreEventsBtn: "加载更多事件",
    loadingEventsLabel: "加载中...",
    approvedGoalToast: "已批准验证命令并启动执行",
    skippedVerifyToast: "已拒绝验证命令，任务照常启动（不执行命令）",
    cancelledGoalToast: "目标已取消（可在「全部」列表查看）",
    deleteBtn: "删除记录",
    confirmDeletePrompt: "确认删除该目标记录？",
    confirmDeleteYes: "确认删除",
    deletedGoalToast: "目标记录已删除",
    answerPlaceholder: "输入回答（点击「提交回答」或按 ⌘/Ctrl+Enter 提交）...",
    answerBtn: "提交回答",
    verifyHeading: "以下验证命令需你确认后才会启动执行",
    blockedByLabel: "前置依赖",
    lockLabel: "资源锁",
    attemptLabel: "尝试次数",
    retryLabel: "重试",
    leaseLabel: "租约到期",
    summaryLabel: "交付摘要",
    verifyOutputLabel: "验证输出",
    eventsHeading: "最近事件",
    roomBannerViewGoal: "查看目标",
    roomBannerProgress: "目标进度：{done}/{total} 已完成",
    dag: {
      heading: "任务依赖图",
      empty: "该目标暂无子任务。",
      hint: "选择任务查看依赖路径，拖动画布平移。",
      upstream: "上游",
      downstream: "下游",
      zoomIn: "放大",
      zoomOut: "缩小",
      reset: "重置为 100%",
      fit: "适应画布",
      expand: "专注视图",
      collapse: "退出专注视图",
      locate: "在图中定位",
      details: "任务详情",
      distribution: "任务状态分布",
      nextStatus: "{status}（共 {count} 个）· 定位下一个同状态任务",
      canvas: "任务依赖图，可用方向键滚动。",
      minimap: "任务小地图，点击跳转或拖动可视区域框平移。",
      issues: "有 {count} 个任务的依赖数据异常",
      invalid: "任务标识或依赖数据无效",
      duplicateKey: "任务标识重复",
      duplicateDependency: "重复依赖已合并",
      unresolved: "前置任务不存在或标识不唯一",
      cycle: "存在循环依赖，已隐藏环内连线",
      blockedByDependency: "等待 {tasks}",
      blockedByFailed: "被失败的上游任务阻塞：{tasks}",
      blockedByCancelled: "被取消的上游任务阻塞：{tasks}",
      blockedByLock: "等待资源锁，当前持有者：{holder}",
      blockedByInvalid: "依赖数据无效，无法调度",
      locateBlocker: "定位阻塞任务",
      search: "查找任务",
      searchPlaceholder: "搜索标识、标题或负责人",
      searchCount: "匹配 {matches}/{total}",
      searchAll: "共 {total} 个任务",
      clearSearch: "清空任务查找",
      nextMatch: "定位下一个匹配任务",
    },
    statuses: {
      pending_approval: "待审批启动",
      active: "执行中",
      paused: "已暂停",
      needs_attention: "待人工处理",
      completed: "已完成",
      failed: "已失败",
      cancelled: "已取消",
    },
    taskStatuses: {
      pending: "可调度",
      blocked: "等待前置任务",
      locked: "等待资源锁",
      paused: "目标已暂停",
      approval: "等待审批",
      unknown: "未知状态",
      running: "执行中",
      needs_input: "待回答",
      needs_review: "待验收",
      done: "已完成",
      failed: "已失败",
      cancelled: "已取消",
    },
    toastAction: "查看目标",
    toastPendingApproval: "包含验证命令，需你审批后启动执行",
    toastPendingApprovalWithDetail: "待审批验证命令：{detail}",
    toastNeedsInput: "等待回答：{detail}",
    toastNeedsReview: "需人工验收：{detail}",
    toastCompleted: "目标已完成（{detail}）",
    toastCompletedSimple: "目标已完成",
    toastFailed: "任务执行失败：{detail}",
  },
  logs: {
    tabCommands: "命令日志",
    tabDaemon: "守护进程日志",
    searchPlaceholder: "搜索 flock CLI / MCP 工具命令、输出、报错或工作目录...",
    daemonSearchPlaceholder: "过滤 flockd.log 日志行...",
    filterAll: "全部",
    filterCli: "CLI",
    filterMcp: "MCP",
    filterHook: "Hook",
    filterWorker: "Worker",
    filterFailed: "仅失败",
    filterOk: "仅成功",
    refresh: "刷新",
    loadMore: "加载更早记录（{shown}/{total}）",
    loadingMore: "加载中...",
    clearLogs: "清空",
    confirmClearPrompt: "确认清空命令日志？",
    confirmClearYes: "确认清空",
    cancel: "取消",
    clearedToast: "已清空命令日志。",
    liveBadge: "实时监听",
    offlineBadge: "已离线",
    retentionSummary: "{count} 条 · {size} · 保留 {days} 天（CLI/MCP ≤ {cliMax}，Hook ≤ {hookMax}）",
    emptyCommands: "当前筛选条件下暂无 flock 命令或工具日志。",
    emptyDaemon: "暂无守护进程日志。",
    selectHint: "点击左侧任意命令或工具调用查看参数与完整输出。",
    copyCommand: "复制命令",
    copyOutput: "复制输出",
    copyAll: "复制全部",
    copied: "已复制",
    labelSource: "调用来源",
    labelExitCode: "退出码",
    labelDuration: "耗时",
    labelPid: "进程 PID",
    labelCwd: "工作目录",
    labelTime: "时间",
    labelArguments: "工具参数",
    labelOutput: "标准输出",
    labelError: "错误信息",
    noOutput: "（无输出）",
    daemonPathLabel: "日志文件",
    daemonLinesLabel: "显示 {shown} 行（窗口共 {total} 行）",
    daemonMatchedLabel: "显示 {shown}/{matched} 条匹配（窗口共 {total} 行）",
    daemonNewestFirst: "最新在前",
    daemonOldestFirst: "正序",
    daemonTruncatedNote: "已截取尾部 2 MiB",
    daemonLevelAll: "全部",
    daemonCollapseDupes: "折叠重复",
    daemonCopyLine: "复制该行",
    daemonRepeatTooltip: "连续重复 {count} 次（{from} – {to}）",
  },
  federation: {
    tabComputers: "电脑互连",
    tabCloudAi: "云端 AI 接入",
    tabAdvanced: "高级设置",
    statusEnabledBadge: "互联已开启",
    statusDisabledBadge: "互联未开启",
    statusConnectedCount: "已连 {count} 台",
    inviteCreateTitle: "让另一台电脑连我",
    inviteCreateDesc: "点一下自动开启跨网直连，生成 10 分钟内有效、仅限一次的连接码，直接发给对方即可。",
    inviteLabelPlaceholder: "备注（可选，如 家里 Windows）",
    inviteGenerateBtn: "一键生成连接码",
    inviteGeneratingBtn: "生成中...",
    inviteCopyCodeBtn: "一键复制发给对方",
    inviteCreatedTitle: "一次性连接码已生成",
    inviteCreatedHint: "10 分钟有效 · 仅限一次，对方粘贴即可双向自动打通",
    inviteDefaultLabel: "一次性连接码",
    inviteActiveListTitle: "待使用的连接码 ({count})",
    inviteExpiresAt: "{time} 过期",
    inviteRevokeBtn: "撤回",
    inviteRevokedToast: "已撤回连接码",
    inviteNeedP2pHint: "先点一次下载内置 P2P 直连模块，之后两台电脑跨网就能直接互联，不用公网 IP 或 Tailscale。",
    inviteRedeemTitle: "连到另一台电脑",
    inviteRedeemDesc: "把对方发来的 flock-invite:// 连接码粘到这里，点一下自动双向打通。",
    inviteCodePlaceholder: "粘贴 flock-invite://v1/... 连接码",
    invitePrefixPlaceholder: "简称别名（可选，如 win / mac）",
    inviteConnectBtn: "一键连接",
    inviteConnectingBtn: "正在连接...",
    inviteConnectedToast: "已与 {name} 建立双向连接（同步 {count} 个节点）",
    inviteConnectedOneWayToast: "已连上 {name}（同步 {count} 个节点）；若需对方主动反连，请在本机开启 P2P 或填写外网地址。",
    moreComputersToggle: "更多：同 Wi-Fi 附近电脑与 P2P 直连模块",
    moreComputersDesc: "查看同局域网自动发现的电脑、6 位码配对，或升级/卸载内置 Iroh 模块。",
    genericCloudKit: "通用云端节点（Muse）",
    gptBotsTool: "GPTBots.ai → Flock · 自定义工具",
    gptBotsBridge: "Flock → GPTBots.ai · 本地桥接",
    gptBotsToolDesc: "将 OpenAPI 导入 GPTBots 私有工具，用生成的凭证设置 Bearer 认证。工具可查询节点和成员、派发任务、读取自己的任务房间。",
    gptBotsHttps: "请先保存公网 HTTPS 地址，不能含凭证、查询参数或片段。",
    copyOpenApi: "复制 OpenAPI 定义",
    copyBridge: "复制桥接命令",
    grokBridge: "Flock → Grok API · 本地桥接",
    gptBotsHint: "设置智能体的 GPTBOTS_API_KEY，将命令里的 sg 换成组织所在的数据中心（sg、jp 或 th）。",
    grokHint: "设置 XAI_API_KEY，把 MODEL_ID 换成可用的模型 ID。默认单轮，添加 --remember 将在 xAI 保存回复以支持多轮。",
    bridgeTokenHint: "仅在本地用此凭证设置 FLOCK_CLOUD_TOKEN，请勿写入提示词或云端智能体配置。",
    bridgeIntro: "桥接程序在 Flock 本机运行。请在高级设置启用联邦，无需公网地址。只转发已授权房间中发给该成员的文本。",
    bridgeDesc: "新增云端成员，成员 ID 和节点 ID 都填 {id}，允许被调用和主动调用，并在房间中单独授权。为桥接进程设置 FLOCK_CLOUD_TOKEN。",
    cloudIntroText: "只有接云端 AI（如 Muse）时才需要 HTTPS 地址（例如 Tailscale Serve / Cloudflare Tunnel），因为云端没有 P2P 直连协议。两台电脑互连直接用「电脑互连」页即可。",
    cloudUrlCardTitle: "1. 公网 / 隧道 HTTPS 地址",
    cloudUrlCardDesc: "填一次 HTTPS 域名并保存，系统会自动把域名加入允许列表，不用再手敲 Host 白名单。",
    cloudUrlPlaceholder: "https://your-mac.tailnet.ts.net",
    cloudUrlSaveBtn: "保存地址",
    cloudUrlSavedToast: "已保存 HTTPS 地址，并自动将该域名加入允许列表。",
    cloudUrlInvalidToast: "请输入有效的 http:// 或 https:// 地址。",
    cloudKitCardTitle: "2. 一键生成云端 AI 接入包",
    cloudAgentNamePlaceholder: "AI 名称（如 muse）",
    cloudKitCardDesc: "自动签发最小权限凭证并绑定节点名，同时附上协议引导地址。",
    cloudGenerateKitBtn: "生成最小权限接入包",
    cloudGeneratingKitBtn: "生成中...",
    cloudKitCreatedTitle: "云端接入包已生成（凭证仅完整展示一次）",
    cloudKitCreatedHint: "请把凭证存入云端连接器的保险箱或环境变量，切勿粘贴进群聊或房间。",
    cloudCopyFullKitBtn: "一键复制完整接入信息",
    cloudPeerAutoRegisteredToast: "已自动在节点名录注册云端节点 @{id}",
    cloudQuickFillPeerHint: "已有云端节点：",
    cloudTokensTitle: "已签发的云端凭证",
    cloudNoTokensHint: "暂未签发云端 AI 凭证。",
    refreshBtn: "刷新状态",
    localCardTitle: "本机节点暴露与内网穿透配置",
    localCardDesc:
      "配置远端机器如何通过内置 Iroh P2P 内网穿透、局域网直连或外部隧道（Tailscale / Cloudflare Tunnel / frp / SSH -L）连接本机 Flock。",
    enabledLabel: "开启跨机互联入站服务",
    enabledDesc: "允许已配对或持有授权 Token 的远端 Flock 节点连接并调用本机端。",
    displayNameLabel: "本机节点名称",
    listenModeLabel: "监听网卡模式",
    listenLoopback: "仅 127.0.0.1（推荐配合本地隧道 / SSH -L）",
    listenLan: "0.0.0.0 全网卡（允许局域网直接访问）",
    discoverableLabel: "同 Wi-Fi 自动发现附近的电脑",
    discoverableDesc: "类似 AirDrop，在同一个 Wi-Fi 下向附近电脑打招呼方便直接配对；跨网互连无需开启。",
    allowLanPairingLabel: "允许需要同意的配对请求（局域网 / Iroh）",
    allowLanPairingDesc: "接收其它机器经局域网或 iroh:// 发来的配对请求（必须经您核对 6 位验证码批准后才建立信任）。",
    externalUrlLabel: "外部穿透 / 公网回调 URL",
    externalUrlPlaceholder: "例如 https://mac-flock.trycloudflare.com（可选）",
    allowedHostsLabel: "允许的隧道 / 反向代理 Host 域名（逗号分隔，支持通配符）",
    allowedHostsPlaceholder: "例如 *.trycloudflare.com, my-frp.example.com:47200",
    allowAnyTunnelHostLabel: "允许任意反向代理 Host 头",
    allowAnyTunnelHostDesc: "放行所有携带有效 Bearer Token 的隧道 Host（浏览器 Origin 依然严格拦截防 CSRF）。",
    allowRemoteVerifyLabel: "允许远端 Goal 执行 verify_cmd",
    allowRemoteVerifyDesc: "安全门禁：默认关闭，防止远端下发的 Goal 在本机执行任意 shell 校验命令。",
    workspaceProjectionLabel: "允许跨机工作区投影",
    workspaceProjectionDesc: "接收显式授权对端推送的 BLAKE3 增量 manifest，并落地到本机独立沙箱目录。",
    workspaceProjectionWarning: "安全警示：目录隔离 ≠ OS 级沙箱！远端 Agent 仍以当前登录用户权限运行（若开启 skip_permissions，恶意构建脚本可能读取本机文件或凭证）。仅对完全可信的对端开启。",
    workspaceAutoApplyLabel: "无冲突自动回写主工作区（先备份）",
    workspaceAutoApplyDesc: "仅当所有改动文件仍等于 base_manifest 时才自动备份并回写本机；只要出现任一冲突，整批暂停转入预览，绝不静默覆盖。",
    workspaceMaxMbLabel: "单投影容量上限 (MB)",
    workspaceTotalMaxMbLabel: "总缓存+沙箱配额 (MB)",
    workspaceTtlHoursLabel: "沙箱闲置 TTL (小时)",
    workspaceTokenGrantScopesLabel: "同时显式授予工作区投影权限",
    workspaceTokenGrantScopesDesc: "授予 federation:workspace:seed / :fetch / :submit。存量全通配 (*) token 不会自动继承工作区投影权限。",
    workspaceStorageTitle: "工作区沙箱与磁盘存储",
    workspaceStorageDesc: "查看所有投影沙箱与 BLAKE3 共享缓存的真实存放路径与占用大小，支持一键清理孤儿缓存或物理删除指定沙箱。",
    workspaceSandboxRootLabel: "沙箱根目录",
    workspaceBlobCacheLabel: "Blob 缓存路径",
    workspaceTotalUsageLabel: "当前总占用",
    workspaceGcBtn: "清理过期沙箱与孤儿缓存",
    workspaceGcDoneToast: "清理完成：删除 {sandboxes} 个沙箱、{blobs} 个缓存块，释放 {size}。",
    workspaceNoProjectionsHint: "本机暂无任何工作区投影或沙箱文件。",
    workspaceDiffBtn: "Diff / 冲突",
    workspaceApplyBtn: "应用无冲突改动",
    workspaceRollbackBtn: "回滚备份",
    workspaceDeleteBtn: "删除",
    workspaceDeleteConfirmTitle: "删除工作区投影？",
    workspaceDeleteConfirmDesc: "将物理删除沙箱目录「{path}」（{size}）并回收未引用的缓存块，此操作不可撤销。",
    workspaceDeleteOriginConfirmDesc: "将删除投影「{id}」的跟踪记录并回收未引用缓存块，**不会**删除你的本机源码目录「{path}」。",
    workspaceGcConfirmTitle: "清理过期沙箱与孤儿缓存？",
    workspaceGcConfirmDesc: "将物理删除所有已过期且未加锁的远端沙箱目录及未引用的 BLAKE3 缓存块。",
    workspaceRollbackConfirmTitle: "回滚上次应用的投影？",
    workspaceRollbackConfirmDesc: "将从备份恢复「{id}」的文件，并把投影版本状态回退到回写前。",
    workspaceFilesUnit: "个文件",
    workspaceDeletedToast: "已删除投影「{id}」，释放 {size}。",
    workspaceAppliedToast: "已回写 {written} 个文件、删除 {deleted} 个文件。",
    workspaceRollbackToast: "已从备份回滚 {count} 个文件。",
    workspaceDiffTitle: "投影差异与冲突预览",
    workspaceConflictsBanner: "检测到 {count} 处冲突——已整批暂停，本机文件未被修改。",
    irohEnabledLabel: "内置 P2P 内网穿透网关（Iroh QUIC）",
    irohEnabledDesc: "零 TUN 虚拟网卡、零管理员权限，自动 UDP/QUIC 打洞直连并支持公共/自建中继兜底；关闭跨机互联时零后台外联。",
    irohRelayModeLabel: "Iroh 中继模式",
    irohRelayDefault: "默认公共中继（n0，零服务器开箱即用）",
    irohRelayCustom: "自定义自建 iroh-relay 中继",
    irohRelayDisabled: "仅直连（禁用中继服务器）",
    irohCustomRelayUrlLabel: "自定义 iroh-relay URL",
    irohCustomRelayUrlPlaceholder: "例如 https://relay.example.com",
    irohAddressLabel: "本机 Iroh 内网穿透地址",
    irohHomeRelayLabel: "当前中继",
    irohOnlineBadge: "Iroh 就绪",
    irohOfflineBadge: "Iroh 未启动",
    irohNotInstalledBadge: "模块未下载",
    irohNotInstalledHint:
      "Iroh P2P 内网穿透为可选独立模块，默认不随主安装包捆绑以保持极致轻巧；需要零配置跨公网打洞直连时，点击右侧按钮按需下载即可。",
    irohDownloadBtn: "下载 Iroh 穿透模块",
    irohDownloadingBtn: "下载中 {pct}%...",
    irohUninstallBtn: "卸载模块",
    irohUninstallingBtn: "卸载中...",
    irohDownloadStartedToast: "已开始后台下载 Iroh 穿透模块...",
    irohUninstalledToast: "已卸载可选 Iroh 穿透模块",
    irohUpdateBadge: "有可用更新",
    irohUpdateBtn: "一键更新模块",
    irohUpdatingBtn: "更新中 {pct}%...",
    irohUpdateStartedToast: "已开始后台更新 Iroh 穿透模块...",
    irohUpdateFailedToast: "Iroh 穿透模块更新失败：{error}",
    irohPostUpdateSyncToast: "Iroh 网关模块正在后台更新。",
    irohPostUpdateSyncToastVersion: "Iroh 网关模块正在后台更新（目标版本 v{version}）。",
    copyIrohUrlBtn: "复制 iroh:// 地址",
    transportIrohDirect: "Iroh 直连",
    transportIrohRelay: "Iroh 中继",
    transportWssRelay: "WSS 中继",
    transportWs: "WS",
    saveConfigBtn: "保存本机配置",
    savingConfigBtn: "保存中...",
    configSavedToast: "跨机互联配置已保存。",
    restartRequiredHint: "修改监听网卡模式后需重启 flockd 守护进程生效。",
    bindAddrLabel: "当前监听地址",
    lanUrlsLabel: "局域网地址",
    nodeIdLabel: "Node ID",
    tokensTitle: "入站连接凭证（用于手动添加远端连接）",
    tokenModalTitle: "生成入站连接凭证",
    tokenLabelLabel: "凭证备注名",
    tokenLabelPlaceholder: "凭证备注名（如 Windows 台式机）",
    tokenRemoteNodeLabel: "远端 Node ID（可选）",
    tokenRemoteNodePlaceholder: "将凭证绑定到指定远端 node_id",
    tokenQuickFillNodeHint: "快捷填入已配对节点：",
    tokenScopePresetLabel: "权限范围预设",
    tokenScopePresetFull: "完整联邦权限",
    tokenScopePresetFullDesc: "授予全部联邦端点访问权限（默认）",
    tokenScopePresetCloudPeer: "云端节点最小权限",
    tokenScopePresetCloudPeerDesc:
      "仅含 info、peers、dispatch、rooms:read、cloud:inbox、cloud:reply",
    tokenScopesLabel: "权限范围",
    tokenRemoteNodeBadgePrefix: "节点：{id}",
    createTokenBtn: "生成新凭证",
    tokenCreatedTitle: "新凭证已生成（仅完整展示一次）",
    tokenCreatedHint: "请立即复制凭证或一键添加命令，之后列表仅保留脱敏预览。",
    copyTokenBtn: "复制 Token",
    copyConnectSnippetBtn: "复制 CLI 添加命令",
    copyCloudGuideBtn: "复制云端接入引导",
    cloudGuidePromptTemplate:
      "请接入这个 Flock 节点（{url}）。先使用节点配置的鉴权请求头调用 GET {url}/api/v1/federation/skill（token 请存保险箱或环境变量，绝不要发进聊天或房间），按返回的协议规范执行，尤其是调 POST /api/v1/federation/reply 时务必带上 `reply_to: item.message_id`。",
    copiedToast: "已复制到剪贴板",
    revokeTokenBtn: "吊销",
    confirmRevokeTokenTitle: "吊销入站凭证",
    confirmRevokeTokenDesc:
      "确定吊销「{label}」（{preview}）吗？使用该凭证的远端节点或连接器将立即失效，此操作不可撤销。",
    noTokensHint: "暂未生成入站凭证。",
    lanTitle: "局域网自动发现与授权配对",
    lanDesc: "同局域网内开启跨机发现的节点会自动出现在下方；发起配对必须经对方人工批准。",
    lanEmpty: "暂未在局域网内发现其他 Flock 节点。",
    pairBtn: "请求配对（需对方同意）",
    pairingBtn: "请求中...",
    pairedBadge: "已配对",
    pairingDisabledBadge: "未开放配对",
    pairPromptPrefixLabel: "远端节点前缀（可选，如 win）",
    pairStartedToast: "配对请求已发送，请核对验证码：{code}",
    manualPairUrlPlaceholder: "输入对方局域网/隧道 URL 或 iroh://<EndpointId> 发起跨公网配对",
    manualPairBtn: "发起配对请求",
    incomingPairTitle: "待您审批的入站配对请求 ({count})",
    outgoingPairTitle: "已发起的配对状态",
    verifyCodeLabel: "核对验证码",
    approveBtn: "同意配对",
    rejectBtn: "拒绝",
    approvedToast: "已批准来自 {name} 的配对请求",
    rejectedToast: "已拒绝配对请求",
    remoteHubsTitle: "已连接的远端节点 ({count})",
    addManualHubBtn: "手动添加远端节点",
    editHubBtn: "编辑",
    testBtn: "测速探活",
    syncBtn: "同步节点",
    deleteBtn: "移除",
    remoteHubsEmpty: "暂无远端节点。可通过上方局域网自动配对，或点击「手动添加远端节点」填写隧道 URL 与 Token 直连（无需对方二次确认）。",
    hubOnline: "在线",
    hubOffline: "离线",
    hubDisabled: "已停用",
    hubLatency: "{ms}ms",
    hubPrefixLabel: "前缀",
    hubModePaired: "配对互联",
    hubModeManual: "手动直连",
    hubUrlLabel: "主连接 URL（支持 http://、https:// 与 iroh://）",
    hubFallbackUrlsLabel: "备用 URL（支持局域网、隧道与 iroh:// 混填，换行或逗号分隔）",
    hubFallbackUrlsPlaceholder: "iroh://<EndpointId>\nhttp://192.168.1.88:47200",
    hubTokenLabel: "对端 Flock 联邦 Token (flk_fed_...)",
    hubTokenKeepPlaceholder: "留空则保持原有凭证不变",
    hubAutoSyncLabel: "自动同步远端可用 AI 端到本地节点名录（如 prefix:claude）",
    hubNameLabel: "节点名称",
    hubModalAddTitle: "手动添加远端 Flock 节点",
    hubModalEditTitle: "编辑远端节点 — {name}",
    saveHubBtn: "保存远端节点",
    cancelBtn: "取消",
    testSuccessToast: "已连通 {url}，延迟 {ms}ms（发现 {count} 个端）",
    testFailedToast: "连接测试失败：{err}",
    hubDeletedToast: "已移除远端节点",
    hubSavedToast: "已保存远端节点",
    confirmDeleteHubTitle: "移除远端节点",
    confirmDeleteHubDesc: "确定移除「{name}」及其自动同步到本地名录的远端节点吗？",
    pairToastTitle: "收到来自 {name} 的配对请求",
    pairToastDesc: "验证码：{code}（IP: {ip}）",
    viewFederationBtn: "去审批",
    guideBtnShow: "使用说明",
    guideBtnHide: "收起说明",
    guideTitle: "跨机互联使用说明",
    guideSubtitle: "3～4 步把 Mac 与 Windows 上的 Flock 连起来，之后即可像本地节点一样跨机调用对方 AI 与检索历史。",
    guideModeIrohTab: "跨公网直连（Iroh P2P）",
    guideModeIrohBadge: "推荐 · 零服务器",
    guideModeIrohSummary: "适合家里 ↔ 公司、Mac ↔ Windows 等不同网络环境互联；无需 VPN、无需公网 IP、无需路由器端口映射，自动打洞直连并用中继兜底。",
    guideModeIrohSteps: [
      {
        title: "两台机器分别按需下载 Iroh 模块",
        detail: "在下方「本机 Iroh 内网穿透地址」卡片点击「下载 Iroh 模块」（仅首次使用时按需下载到 ~/.flock/bin，不增加主安装包体积）。",
      },
      {
        title: "开启入站服务与 Iroh，复制本机 iroh:// 地址",
        detail: "打开「开启跨机互联入站服务」与「内置 P2P 内网穿透网关 (Iroh QUIC)」，点击「保存本机配置」。等待状态变为「Iroh 就绪」后，点击「复制 iroh:// 地址」。",
      },
      {
        title: "建立双向信任（6 位码配对 或 手动 Token 二选一）",
        detail: "方式 A（推荐 · 6 位码配对）：在被连端开启「允许需要同意的配对请求」并保存；在发起端下方「局域网自动发现与授权配对」输入框粘贴对方的 iroh://... 地址发起配对，双方核对 6 位验证码后点「同意配对」即可自动换发凭证。方式 B（手动直连）：在被连端「入站连接凭证」生成 flk_fed_... Token，在发起端点右上角「手动添加远端节点」，填入对方的 iroh://... 地址与 Token 保存。",
      },
      {
        title: "确认链路就绪并同步远端节点",
        detail: "在最下方「已连接的远端节点」看到状态变为「在线」且显示「Iroh 直连」（或「Iroh 中继」），即可点击「测速探活 / 同步节点」验证。",
      },
    ],
    guideModeLanTab: "同局域网自动发现",
    guideModeLanBadge: "同 Wi-Fi 最快",
    guideModeLanSummary: "适合两台电脑连在同一个局域网 / Wi-Fi 下，自动扫描发现并走局域网直连。",
    guideModeLanSteps: [
      {
        title: "两台机器同时开启局域网入站与广播",
        detail: "在两端打开「开启跨机互联入站服务」、「局域网 UDP 自动发现广播」、「允许需要同意的配对请求」，将「监听网卡模式」切换为「0.0.0.0 全网卡」，点击「保存本机配置」。",
      },
      {
        title: "确认系统防火墙放行",
        detail: "确保 macOS / Windows 防火墙允许 Flock 监听 TCP 47200 端口及局域网 UDP 发现广播。",
      },
      {
        title: "在发现列表点击发起配对",
        detail: "等待数秒后，下方「局域网自动发现与授权配对」会自动列出对方机器。可填写简短前缀（如 win 或 mac），点击「发起配对」。",
      },
      {
        title: "核对 6 位验证码并批准",
        detail: "对方界面会弹出入站配对请求，确认两边显示的 6 位数字一致后点击「同意配对」，自动完成双向信任与远端 AI 名录同步。",
      },
    ],
    guideModeTunnelTab: "已有隧道 / 反向代理",
    guideModeTunnelBadge: "Tailscale · frp · Cloudflare",
    guideModeTunnelSummary: "适合你已经搭好 Tailscale、WireGuard、Cloudflare Tunnel、frp 或 SSH -L 的场景，也可与 iroh:// 混填作自动容灾备用。",
    guideModeTunnelSteps: [
      {
        title: "通过隧道暴露目标机器的 47200 端口",
        detail: "启动你的 Tailscale / frp / Cloudflare Tunnel，使其指向目标机器的 Flock 监听端口（默认 47200）。",
      },
      {
        title: "配置允许的 Host 并生成入站凭证",
        detail: "在目标机器开启「开启跨机互联入站服务」，在「允许的隧道 / 反向代理 Host 域名」填入域名（或开启「允许任意反向代理 Host 头」）后保存，并在「入站连接凭证」生成一条 flk_fed_... Token。",
      },
      {
        title: "手动添加远端节点（建议附带 iroh:// 备用）",
        detail: "在发起端点击「手动添加远端节点」，主连接 URL 填写 http://<Tailscale IP>:47200 或 https://<隧道域名>，填入 Token；推荐把对方的 iroh://... 填入「备用 URL」，主隧道断开时自动切换。",
      },
    ],
    guideUsageTitle: "连接成功后怎么用？",
    guideUsageItems: [
      {
        label: "实时房间 & 节点名录",
        detail: "远端 AI 会按设定前缀自动同步到本地（例如 win:claude、win:chatgpt、mac:antigravity），在房间里像本地节点一样直接 @win:claude 发任务即可。",
      },
      {
        label: "长期目标 (Goal DAG)",
        detail: "编排跨机多步骤任务时，把子任务分配给远端节点，并填写对端机器上的项目路径（如 C:\\Users\\...\\project）。",
      },
      {
        label: "跨端历史检索 (SessionGraph)",
        detail: "在「跨端历史检索」页面切换指定远端节点或选择全部节点，即可直接搜索另一台电脑上各个 AI 工具的历史会话。",
      },
    ],
    guideSecurityNote: "安全提示：「允许远端 Goal 执行 verify_cmd」默认关闭，防止远端下发任意 shell 校验命令；你随时可以在本页吊销单个入站凭证，或关闭跨机入站服务。",
  },
  onboarding: {
    dialogAria: "Flock 初始化引导",
    badge: "新手引导",
    stepCounter: "第 {current} / {total} 步",
    skipBtn: "跳过引导",
    prevBtn: "上一步",
    nextBtn: "下一步",
    finishBtn: "开始使用 Flock",
    livePeersHint: "当前 {online}/{total} 个节点在线",
    liveHarnessesHint: "已接入 {installed} 个 AI 工具",
    steps: [
      {
        navLabel: "认识 Flock",
        title: "欢迎使用 Flock —— 多端 AI 智能体通信总线",
        subtitle: "把 Antigravity、Claude Code、ChatGPT / Codex、DSH、Grok Build、CodeBuddy CN、ZCode、Qoder、Kimi Code、Pi 连到同一条本地总线上，让不同 AI 工具直接互相协作。",
        highlights: [
          {
            title: "多端协同对话",
            desc: "不同 AI 编码助手可以互相派发任务、评审代码、异步回传结果，告别手动复制粘贴。",
          },
          {
            title: "跨端历史与工具统一管",
            desc: "全文检索所有 AI 工具的历史会话与改过的文件，统一分发 MCP 服务与 Skills。",
          },
          {
            title: "Mac ↔ Windows 跨机互联",
            desc: "支持局域网自动发现配对，也支持按需下载 Iroh P2P 模块跨公网直连另一台电脑的 AI。",
          },
        ],
        zeroInterference: "零干扰红线：Flock 只负责通信与协作，绝不修改、覆盖或读取你各 AI 工具的模型、API Key、代理或预设配置。",
      },
      {
        navLabel: "接入工具",
        title: "第 1 步：一键接入本机 AI 工具与权限管理",
        subtitle: "先在「接入管理」为已安装的 AI 工具装上 Flock MCP 桥接与钩子，再到「节点名录」按需微调调用权限。",
        bullets: [
          {
            title: "自动扫描与一键接入（接入管理）",
            desc: "自动识别本机已安装的桌面端和 CLI 工具，一键写入 MCP 连接配置，随时可卸载还原。",
          },
          {
            title: "精细权限与防循环（节点名录）",
            desc: "可单独控制每个 AI 是否允许被调用、是否允许新建/复用会话、别名及最大自主跳数。",
          },
          {
            title: "忙碌感知队列（不丢消息）",
            desc: "目标 AI 正在干活时消息会自动排队，等对方进入空闲态再精准投递，不会打断当前输出。",
          },
        ],
        actionLabel: "去接入管理看看",
      },
      {
        navLabel: "房间与目标",
        title: "第 2 步：在实时房间协作，或用长期目标编排任务",
        subtitle: "日常小协作进「实时房间」，复杂多阶段工程交给「长期目标」自动按依赖推进。",
        bullets: [
          {
            title: "实时房间（Rooms）",
            desc: "实时查看各 AI 的思考过程、工具调用和回复流，你也可以直接以人类身份插话或 @ 多个 AI。",
          },
          {
            title: "长期目标（Goals DAG）",
            desc: "把大任务拆成带前后依赖（blocked_by）和并发锁的子任务，关键节点支持人工审批后继续。",
          },
          {
            title: "顶部熔断开关",
            desc: "随时点右上角「熔断：暂停投递」，一键刹停所有 AI 间的自主派发，安全可控。",
          },
        ],
        actionLabel: "去实时房间看看",
      },
      {
        navLabel: "历史与工具",
        title: "第 3 步：跨端历史检索、MCP 中心与 Skills",
        subtitle: "再也不用记「上次那个改动是在 Claude 还是 Codex 里聊的」，一处搜全端、一处管工具。",
        bullets: [
          {
            title: "跨端历史检索（SessionGraph）",
            desc: "支持中英文全文搜索、按文件定位修改记录与时间线回溯，覆盖所有已接入工具和房间。",
          },
          {
            title: "MCP 统一代理（MCP）",
            desc: "把常用 MCP 服务器集中配置在 Flock 中，按需勾选开放给哪些 AI 工具使用。",
          },
          {
            title: "Skills 管理（Skills）",
            desc: "统一浏览与同步各个 AI 工具目录下的技能文件，减少重复维护。",
          },
        ],
        actionLabel: "去跨端历史检索",
      },
      {
        navLabel: "跨机互联",
        title: "第 4 步：多机协作与跨公网内网穿透",
        subtitle: "家里 Mac 和公司 Windows 想互相调用对方的 AI？打开「跨机互联」即可快速组网。",
        bullets: [
          {
            title: "按需下载 Iroh P2P 模块",
            desc: "无需公网服务器或管理员权限，只在需要跨公网直连时在跨机互联页一键下载轻量网关模块。",
          },
          {
            title: "前缀路由，像本地一样调用",
            desc: "配对成功后远端 AI 自动映射为 win:claude、mac:chatgpt 等节点，房间/目标/历史检索全打通。",
          },
          {
            title: "内置详尽使用说明",
            desc: "「跨机互联」页面顶部自带图文分步使用说明，涵盖 Iroh 跨公网、局域网配对和隧道反代三种玩法。",
          },
        ],
        federationTip: "随时可以点击顶栏的「引导」按钮或在「设置」里重新打开本教程。",
        quickJumpHarnesses: "前往接入管理",
        quickJumpFederation: "前往跨机互联",
      },
    ],
  },
  webhooks: {
    tabOutbound: "出站推送",
    tabInbound: "入站触发",
    addOutbound: "新建出站 Webhook",
    addInbound: "新建入站 Webhook",
    editTitle: "编辑 Webhook",
    save: "保存",
    cancel: "取消",
    delete: "删除",
    testSend: "测试发送",
    testing: "发送中...",
    rotateToken: "轮换令牌",
    copyUrl: "复制 URL",
    copyToken: "复制令牌",
    copied: "已复制",
    enabled: "已启用",
    disabled: "已禁用",
    nameLabel: "名称",
    urlLabel: "目标 URL",
    secretLabel: "签名密钥 (HMAC-SHA256，可选)",
    secretKeepHint: "留空则保留现有密钥",
    eventsLabel: "订阅事件",
    allEventsHint: "全部不选表示订阅所有事件",
    headersLabel: "自定义请求头（每行一个 Key=Value）",
    headersHint: "X-Custom-Source=flock",
    retryLabel: "重试策略",
    maxRetries: "最大重试次数",
    backoffMs: "初始退避 (ms)",
    timeoutMs: "超时 (ms)",
    actionLabel: "触发动作",
    actionSendMessage: "发送消息",
    actionCreateGoal: "创建 Goal",
    defaultPeerLabel: "默认目标 Peer ID",
    defaultRoomLabel: "默认 Room ID",
    defaultCwdLabel: "默认工作目录",
    defaultModelLabel: "默认模型",
    allowModelOverrideLabel: "允许入站请求覆写 model",
    deliveriesHeading: "最近投递记录",
    deliveriesFilterAll: "全部 Webhook",
    deliveriesEmpty: "暂无投递记录。",
    emptyOutbound: "尚未配置出站 Webhook。",
    emptyInbound: "尚未配置入站 Webhook。",
    tokenOnceTitle: "请立即复制入站令牌",
    tokenOnceDesc: "Flock 仅在数据库保存 SHA-256 哈希，此明文令牌仅显示一次。",
    dismiss: "我知道了",
    refresh: "刷新",
    hmacBadge: "HMAC-SHA256",
    noHmacBadge: "未签名",
    modelOverrideBadge: "允许覆写 model",
    neverTriggered: "从未触发",
    lastTriggered: "最近触发",
    attempts: "次尝试",
  },
  roomStatus: {
    approval: "需批准",
    error: "报错",
    running: "运行中",
    idle: "运行结束",
    approvalTooltip: "有操作等待你的批准",
    errorTooltip: "最近一轮报错或需要处理",
    runningTooltip: "智能体正在运行",
    idleTooltip: "就绪 · 运行已结束",
  },
  workspaceSidebar: {
    workspacesHeading: "工作区目录",
    generalGroup: "通用",
    generalGroupUnbound: "通用（未绑定）",
    newChatInWorkspace: "在此工作区新建对话",
    newChatInWorkspaceLabel: "在 {name} 新建对话",
    expandGroup: "展开分组",
    collapseGroup: "折叠分组",
    pinRoom: "置顶",
    unpinRoom: "取消置顶",
    pinnedGroup: "已置顶",
    archivedGroup: "已归档",
    roomCount: "{count} 个对话",
    roomCountSingular: "{count} 个对话",
    settingsEntry: "设置",
    settingsTooltip: "打开设置中心",
    moreAgents: "+{count}",
    emptyGroup: "该工作区暂无对话",
  },
  roomApprovals: {
    pendingBadge: "待批准",
    approvedBadge: "已批准",
    deniedBadge: "已拒绝",
    expiredBadge: "已过期",
    sourceLabel: "来源",
    sources: {
      codex_rpc: "Codex 实时审批",
      mcp: "MCP",
      goal: "Goal",
      adapter_blocked: "被拦截",
    },
    kindLabel: "类型",
    kinds: {
      command: "命令",
      file_change: "修改文件",
      permission: "权限",
      permissions: "权限",
      question: "询问",
      elicitation: "询问",
      custom: "自定义",
    },
    approveOnce: "批准本次",
    approveSession: "本会话放行",
    deny: "拒绝",
    noteLabel: "审批备注",
    notePlaceholder: "可选：填写审批备注...",
    detailsToggleShow: "展开详情",
    detailsToggleHide: "收起详情",
    resolvedBy: "由 {actor} 处理",
    fromAgent: "来自 {agent}",
    submitting: "提交中...",
    submitFailed: "提交审批结果失败",
  },
  attachments: {
    uploadFile: "上传文件",
    pasteImage: "粘贴图片",
    dropHint: "拖拽文件到此上传",
    uploading: "上传中...",
    uploadFailed: "上传失败",
    retryUpload: "重新上传",
    removeAttachment: "移除附件",
    viewFullImage: "点击查看大图",
    closePreview: "关闭预览",
    imageAlt: "图片附件",
    fileFallbackName: "附件",
    downloadFile: "下载文件",
  },
  mentions: {
    pickerTitle: "选择 Agent 提及",
    pickerPlaceholder: "筛选 Agent...",
    noMatches: "无匹配 Agent",
    keyboardHint: "回车选择 · Esc 关闭",
  },
  roomOverview: {
    pinOverview: "固钉概览面板",
    unpinOverview: "取消固钉概览面板",
    title: "房间概览",
    workspaceReadOnly: "工作区（只读）",
    copyRoomId: "复制房间 ID",
    copiedRoomId: "已复制房间 ID",
    statusSummary: "状态",
    participants: "参与者",
    linkedGoals: "关联 Goal",
    noLinkedGoals: "暂无关联 Goal",
    noWorkspace: "未绑定工作区",
    close: "关闭概览",
  },
  settingsCenter: {
    title: "设置",
    searchPlaceholder: "搜索设置...",
    noMatches: "无匹配设置项",
    clearSearch: "清空搜索",
    backToChat: "返回对话",
    groups: {
      preferences: "偏好设置",
      work: "工作与协作",
      connections: "连接与节点",
      extensions: "能力扩展",
    },
    appearance: {
      label: "外观",
      light: "浅色",
      dark: "深色",
      system: "跟随系统",
    },
  },
  modules: {
    title: "可选模块",
    description: "安装、更新与启停 Flock 可选独立模块。",
    refresh: "刷新",
    offline: "请先连接 flockd 以管理可选模块。",
    loading: "正在加载模块状态...",
    empty: "当前 Hub 未上报可选模块。",
    summary: "已安装 {installed} / {total} · 运行中 {running}",
    installed: "已安装",
    notInstalled: "未安装",
    running: "运行中",
    stopped: "已停止",
    enabled: "已启用",
    disabled: "已禁用",
    standalone: "可独立运行",
    updateAvailable: "可更新 {version}",
    installing: "安装中 ({progress}%)",
    install: "安装 (npm)",
    installRelease: "Release 安装",
    update: "更新",
    uninstall: "卸载",
    uninstallConfirmTitle: "卸载 {name}？",
    uninstallConfirmDesc: "将移除由 Flock 托管的 {name} 可执行文件，现有本地数据不会被删除。",
    cancel: "取消",
    dependencies: "依赖",
    mcpTools: "MCP 工具",
    cliAliases: "CLI 别名",
    source: "来源",
    version: "版本",
    port: "端口",
    binaryPath: "路径",
    existingDataTitle: "检测到现有数据（{count} 条）",
    existingDataDesc: "安装 {name} 模块即可继续访问和管理现有本地数据。",
    installNow: "一键安装",
    cliHint: "CLI：flock module install {id}",
    gatingWorktreeHint: "Git Worktree 模块未安装或未启用。",
    gatingMemoryHint: "Memory v2 模块（Vault 与 Auto-Dream）未安装或未启用，SessionGraph 历史检索仍可正常使用。",
    openModulesSettings: "前往模块管理",
    installSuccess: "已安装 {name}。",
    updateSuccess: "已更新 {name}。",
    uninstallSuccess: "已卸载 {name}。",
    toggleSuccess: "已更新 {name} 状态。",
    actionError: "模块操作失败：{error}",
    worktreeBlocked: "工作树隔离暂不可用。请等待模块恢复，或取消隔离后再创建房间。",
    externallyManaged: "外部管理",
    actionAccepted: "{name}：请求已受理，正在检查状态…",
    actionTimeout: "{name}：等待操作完成超时，请刷新查看状态。",
    actionUnconfirmed: "{name}：无法确认操作已完成，请刷新查看状态。",
    uninstallChanged: "模块状态已变化，请刷新后再卸载。",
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
