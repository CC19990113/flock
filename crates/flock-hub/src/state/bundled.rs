//! In-process compatibility build for pre-plugin deployments and adapter integration tests.
use super::*;
use flock_adapter_claude::{
    ClaudeAssetProvider, ClaudeInstallerAdapter, ClaudeLayout, ClaudeRuntimeAdapter,
    ClaudeSessionScanner,
};
use flock_adapter_codebuddy::{
    CodeBuddyAssetProvider, CodeBuddyInstallerAdapter, CodeBuddyLayout, CodeBuddyRuntimeAdapter,
    CodeBuddySessionScanner, CodeBuddyVariant,
};
use flock_adapter_codex::{
    CodexAssetProvider, CodexInstallerAdapter, CodexLayout, CodexRuntimeAdapter,
    CodexSessionScanner,
};
use flock_adapter_dsh::{
    DshAssetProvider, DshInstallerAdapter, DshLayout, DshRuntimeAdapter, DshSessionScanner,
};
use flock_adapter_grok::{
    GrokAssetProvider, GrokInstallerAdapter, GrokLayout, GrokRuntimeAdapter, GrokSessionScanner,
};
use flock_adapter_kimi::{
    KimiAssetProvider, KimiInstallerAdapter, KimiLayout, KimiRuntimeAdapter, KimiSessionScanner,
};
use flock_adapter_pi::{
    PiAssetProvider, PiInstallerAdapter, PiLayout, PiRuntimeAdapter, PiSessionScanner,
};
use flock_adapter_qoder::{
    QoderAssetProvider, QoderInstallerAdapter, QoderLayout, QoderRuntimeAdapter,
    QoderSessionScanner,
};
use flock_adapter_zcode::{
    ZCodeAssetProvider, ZCodeInstallerAdapter, ZCodeLayout, ZCodeRuntimeAdapter,
    ZCodeSessionScanner,
};
use flock_assets::HarnessAssetProvider;
use flock_core::{DeliveryRecord, DeliveryStatus, SessionStrategy};

/// Builds the default [`InstallerAdapterRegistry`] with built-in adapters plus the
/// first-class Antigravity, DSH, Codex, Claude, Grok Build, CodeBuddy CN, ZCode, Qoder,
/// Kimi Code, and Pi installer adapters.
pub fn default_installer_registry() -> InstallerAdapterRegistry {
    let mut registry = InstallerAdapterRegistry::with_builtins();
    registry.register(Box::new(AntigravityInstallerAdapter::new()));
    registry.register(Box::new(DshInstallerAdapter::new()));
    registry.register(Box::new(CodexInstallerAdapter::new()));
    registry.register(Box::new(ClaudeInstallerAdapter::new()));
    registry.register(Box::new(GrokInstallerAdapter::new()));
    for adapter in CodeBuddyInstallerAdapter::all() {
        registry.register(Box::new(adapter));
    }
    registry.register(Box::new(ZCodeInstallerAdapter::new()));
    registry.register(Box::new(QoderInstallerAdapter::new()));
    registry.register(Box::new(KimiInstallerAdapter::new()));
    registry.register(Box::new(PiInstallerAdapter::new()));
    registry
}
/// Builds a [`SessionGraphEngine`] with first-class Antigravity, DSH, Codex, Claude, Grok Build,
/// CodeBuddy CN, ZCode, Qoder, Kimi Code, and Pi scanners registered.
///
/// When `cfg` has any built-in source disabled (e.g. `SessionGraphConfig::isolated`), external
/// adapter scanners are sandboxed to `<index_dir>/.{codex,claude,cursor,codebuddy,zcode,qoder,kimi-code,pi/agent}`
/// so hermetic tests never scan the host's real home directories.
pub fn new_sessiongraph_engine(cfg: SessionGraphConfig) -> Arc<SessionGraphEngine> {
    let is_full_env_cfg = cfg.dsh_sessions_root.is_some()
        && cfg.antigravity_root.is_some()
        && cfg.flock_db_path.is_some();
    let (
        codex_scanner,
        claude_scanner,
        grok_scanner,
        codebuddy_scanner,
        zcode_scanner,
        qoder_scanner,
        kimi_scanner,
        pi_scanner,
    ) = if is_full_env_cfg {
        (
            CodexSessionScanner::new(),
            ClaudeSessionScanner::new(),
            GrokSessionScanner::new(),
            CodeBuddySessionScanner::new(),
            ZCodeSessionScanner::new(),
            QoderSessionScanner::new(),
            KimiSessionScanner::new(),
            PiSessionScanner::new(),
        )
    } else {
        let sandbox_root = cfg
            .index_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf();
        (
            CodexSessionScanner::with_layout(CodexLayout::from_roots(
                sandbox_root.clone(),
                sandbox_root.join(".codex"),
            )),
            ClaudeSessionScanner::with_layout(ClaudeLayout::from_roots(
                sandbox_root.clone(),
                sandbox_root.join(".claude"),
            )),
            GrokSessionScanner::with_layout(GrokLayout::from_roots(
                sandbox_root.clone(),
                sandbox_root.join(".cursor"),
            )),
            CodeBuddySessionScanner::with_layout(CodeBuddyLayout::from_roots(
                sandbox_root.clone(),
                sandbox_root.join(".codebuddy"),
                sandbox_root.join(".codebuddycn"),
            )),
            ZCodeSessionScanner::with_layout(ZCodeLayout::from_roots(
                sandbox_root.clone(),
                sandbox_root.join(".zcode"),
            )),
            QoderSessionScanner::with_layout(QoderLayout::from_roots(
                sandbox_root.clone(),
                sandbox_root.join(".qoder"),
            )),
            KimiSessionScanner::with_layout(KimiLayout::from_roots(
                sandbox_root.clone(),
                sandbox_root.join(".kimi-code"),
            )),
            PiSessionScanner::with_layout(PiLayout::from_roots(
                sandbox_root.clone(),
                sandbox_root.join(".pi").join("agent"),
            )),
        )
    };
    let mut engine = SessionGraphEngine::new(cfg);
    engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));
    engine.replace_scanner(Box::new(DshSessionScanner::new()));
    engine.replace_scanner(Box::new(codex_scanner));
    engine.replace_scanner(Box::new(claude_scanner));
    engine.replace_scanner(Box::new(grok_scanner));
    engine.replace_scanner(Box::new(codebuddy_scanner));
    engine.replace_scanner(Box::new(zcode_scanner));
    engine.replace_scanner(Box::new(qoder_scanner));
    engine.replace_scanner(Box::new(kimi_scanner));
    engine.replace_scanner(Box::new(pi_scanner));
    Arc::new(engine)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn new_sessiongraph_engine_with_layouts(
    cfg: SessionGraphConfig,
    dsh_layout: DshLayout,
    codex_layout: CodexLayout,
    claude_layout: ClaudeLayout,
    grok_layout: GrokLayout,
    codebuddy_layout: CodeBuddyLayout,
    zcode_layout: ZCodeLayout,
    qoder_layout: QoderLayout,
    kimi_layout: KimiLayout,
    pi_layout: PiLayout,
) -> Arc<SessionGraphEngine> {
    let mut engine = SessionGraphEngine::new(cfg);
    engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));
    engine.replace_scanner(Box::new(DshSessionScanner::with_layout(dsh_layout)));
    engine.replace_scanner(Box::new(CodexSessionScanner::with_layout(codex_layout)));
    engine.replace_scanner(Box::new(ClaudeSessionScanner::with_layout(claude_layout)));
    engine.replace_scanner(Box::new(GrokSessionScanner::with_layout(grok_layout)));
    engine.replace_scanner(Box::new(CodeBuddySessionScanner::with_layout(
        codebuddy_layout,
    )));
    engine.replace_scanner(Box::new(ZCodeSessionScanner::with_layout(zcode_layout)));
    engine.replace_scanner(Box::new(QoderSessionScanner::with_layout(qoder_layout)));
    engine.replace_scanner(Box::new(KimiSessionScanner::with_layout(kimi_layout)));
    engine.replace_scanner(Box::new(PiSessionScanner::with_layout(pi_layout)));
    Arc::new(engine)
}

pub(super) fn isolated_test_sessiongraph() -> Arc<SessionGraphEngine> {
    let id = Uuid::new_v4();
    let path = std::env::temp_dir().join(format!("flock-sg-test-{id}.db"));
    let sandbox_home = std::env::temp_dir().join(format!("flock-sg-home-{id}"));
    let dsh_layout = DshLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".dsh"));
    let codex_layout = CodexLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".codex"));
    let claude_layout =
        ClaudeLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".claude"));
    let grok_layout = GrokLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".cursor"));
    let codebuddy_layout = CodeBuddyLayout::from_roots(
        sandbox_home.clone(),
        sandbox_home.join(".codebuddy"),
        sandbox_home.join(".codebuddycn"),
    );
    let zcode_layout = ZCodeLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".zcode"));
    let qoder_layout = QoderLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".qoder"));
    let kimi_layout = KimiLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".kimi-code"));
    let pi_layout =
        PiLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".pi").join("agent"));
    new_sessiongraph_engine_with_layouts(
        SessionGraphConfig::isolated(path),
        dsh_layout,
        codex_layout,
        claude_layout,
        grok_layout,
        codebuddy_layout,
        zcode_layout,
        qoder_layout,
        kimi_layout,
        pi_layout,
    )
}

pub(super) fn assets(asset_paths: &mut AssetPaths) {
    if asset_paths.provider_for("antigravity").is_none() {
        asset_paths.register_provider(Arc::new(AntigravityAssetProvider::new()));
    }
    if asset_paths.provider_for("dsh").is_none() {
        asset_paths.register_provider(Arc::new(DshAssetProvider::new()));
    }
    if asset_paths.provider_for("chatgpt").is_none() {
        asset_paths.register_provider(Arc::new(CodexAssetProvider::new()));
    }
    if asset_paths.provider_for("claude").is_none() {
        asset_paths.register_provider(Arc::new(ClaudeAssetProvider::new()));
    }
    if asset_paths.provider_for("grok").is_none() {
        asset_paths.register_provider(Arc::new(GrokAssetProvider::new()));
    }
    if asset_paths.provider_for("zcode").is_none() {
        asset_paths.register_provider(Arc::new(ZCodeAssetProvider::new()));
    }
    if asset_paths.provider_for("qoder").is_none() {
        asset_paths.register_provider(Arc::new(QoderAssetProvider::new()));
    }
    if asset_paths.provider_for("kimi").is_none() {
        asset_paths.register_provider(Arc::new(KimiAssetProvider::new()));
    }
    if asset_paths.provider_for("pi").is_none() {
        asset_paths.register_provider(Arc::new(PiAssetProvider::new()));
    }
    for provider in CodeBuddyAssetProvider::all() {
        if asset_paths.provider_for(provider.peer_id()).is_none() {
            asset_paths.register_provider(Arc::new(provider));
        }
    }
}

pub(super) struct Bundled {
    pub(super) dsh_adapter: Arc<DshRuntimeAdapter>,
    pub(super) codex_adapter: Arc<CodexRuntimeAdapter>,
    pub(super) claude_adapter: Arc<ClaudeRuntimeAdapter>,
    pub(super) grok_adapter: Arc<GrokRuntimeAdapter>,
    pub(super) codebuddy_adapters: HashMap<CodeBuddyVariant, Arc<CodeBuddyRuntimeAdapter>>,
    pub(super) zcode_adapter: Arc<ZCodeRuntimeAdapter>,
    pub(super) qoder_adapter: Arc<QoderRuntimeAdapter>,
    pub(super) kimi_adapter: Arc<KimiRuntimeAdapter>,
    pub(super) pi_adapter: Arc<PiRuntimeAdapter>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn runtimes(
    asset_paths: &AssetPaths,
    store: &FlockStore,
    ws_bus: &Arc<WsAdapterBus>,
    ui_tx: &broadcast::Sender<WsUiEvent>,
    queue_notify: &Arc<Notify>,
    hub_inbox: &Arc<HubInbox>,
    approval_broker: &Arc<crate::approvals::ApprovalBroker>,
    runtime_adapters: &mut HashMap<HarnessKind, Arc<dyn HarnessRuntimeAdapter>>,
) -> Bundled {
    let dsh_layout = DshLayout::from_roots(
        asset_paths.installer.home_dir.clone(),
        asset_paths.installer.dsh_home.clone(),
    );
    let dsh_adapter = Arc::new(
        DshRuntimeAdapter::new(
            dsh_layout,
            Arc::clone(ws_bus) as Arc<dyn WsAdapterTransport>,
        )
        .with_store(store.clone())
        .with_ui_tx(ui_tx.clone())
        .with_queue_notify(Arc::clone(queue_notify))
        .with_channel_notify({
            let inbox = Arc::clone(hub_inbox);
            move |room_id, channel_id| {
                let inbox = Arc::clone(&inbox);
                async move { inbox.notify_channel(&room_id, &channel_id).await }
            }
        }),
    );
    let codex_layout = CodexLayout::from_installer_paths(&asset_paths.installer);
    let mut codex_builder = CodexRuntimeAdapter::new()
        .with_layout(codex_layout)
        .with_store(store.clone())
        .with_ui_tx(ui_tx.clone())
        .with_queue_notify(Arc::clone(queue_notify))
        .with_interactive_approval(crate::approvals::build_codex_interactive_callback(
            Arc::clone(approval_broker),
            store.clone(),
            ui_tx.clone(),
        ));
    if asset_paths.installer.path_env.is_none() {
        codex_builder = codex_builder.with_binary_override(None, false);
    }
    let codex_adapter = Arc::new(codex_builder);
    let claude_layout = ClaudeLayout::from_installer_paths(&asset_paths.installer);
    let mut claude_builder = ClaudeRuntimeAdapter::new()
        .with_layout(claude_layout)
        .with_store(store.clone())
        .with_ui_tx(ui_tx.clone())
        .with_queue_notify(Arc::clone(queue_notify));
    if asset_paths.installer.path_env.is_none() {
        claude_builder = claude_builder.with_binary_override(None, false);
    }
    let claude_adapter = Arc::new(claude_builder);
    let grok_layout = GrokLayout::from_installer_paths(&asset_paths.installer);
    let mut grok_builder = GrokRuntimeAdapter::new()
        .with_layout(grok_layout)
        .with_store(store.clone())
        .with_ui_tx(ui_tx.clone())
        .with_queue_notify(Arc::clone(queue_notify));
    if asset_paths.installer.path_env.is_none() {
        grok_builder = grok_builder.with_binary_override(None, false);
    }
    let grok_adapter = Arc::new(grok_builder);
    runtime_adapters.insert(
        dsh_adapter.kind(),
        Arc::clone(&dsh_adapter) as Arc<dyn HarnessRuntimeAdapter>,
    );
    runtime_adapters.insert(
        codex_adapter.kind(),
        Arc::clone(&codex_adapter) as Arc<dyn HarnessRuntimeAdapter>,
    );
    runtime_adapters.insert(
        claude_adapter.kind(),
        Arc::clone(&claude_adapter) as Arc<dyn HarnessRuntimeAdapter>,
    );
    runtime_adapters.insert(
        grok_adapter.kind(),
        Arc::clone(&grok_adapter) as Arc<dyn HarnessRuntimeAdapter>,
    );
    let mut codebuddy_adapters: HashMap<CodeBuddyVariant, Arc<CodeBuddyRuntimeAdapter>> =
        HashMap::new();
    for variant in CodeBuddyVariant::ALL {
        let cb_layout = CodeBuddyLayout::from_installer_paths(&asset_paths.installer);
        let mut cb_builder = CodeBuddyRuntimeAdapter::new(variant)
            .with_layout(cb_layout)
            .with_flock_home(asset_paths.installer.flock_home.clone())
            .with_store(store.clone())
            .with_ui_tx(ui_tx.clone())
            .with_queue_notify(Arc::clone(queue_notify));
        if asset_paths.installer.path_env.is_none() {
            cb_builder = cb_builder.with_binary_override(None, false);
        }
        let cb_adapter = Arc::new(cb_builder);
        runtime_adapters.insert(
            cb_adapter.kind(),
            Arc::clone(&cb_adapter) as Arc<dyn HarnessRuntimeAdapter>,
        );
        codebuddy_adapters.insert(variant, cb_adapter);
    }
    let zcode_layout = ZCodeLayout::from_installer_paths(&asset_paths.installer);
    let mut zcode_builder = ZCodeRuntimeAdapter::new()
        .with_layout(zcode_layout)
        .with_store(store.clone())
        .with_ui_tx(ui_tx.clone())
        .with_queue_notify(Arc::clone(queue_notify));
    if asset_paths.installer.path_env.is_none() {
        zcode_builder = zcode_builder.with_binary_override(None, false);
    }
    let zcode_adapter = Arc::new(zcode_builder);
    runtime_adapters.insert(
        zcode_adapter.kind(),
        Arc::clone(&zcode_adapter) as Arc<dyn HarnessRuntimeAdapter>,
    );
    let qoder_layout = QoderLayout::from_installer_paths(&asset_paths.installer);
    let mut qoder_builder = QoderRuntimeAdapter::new()
        .with_layout(qoder_layout)
        .with_store(store.clone())
        .with_ui_tx(ui_tx.clone())
        .with_queue_notify(Arc::clone(queue_notify));
    if asset_paths.installer.path_env.is_none() {
        qoder_builder = qoder_builder.with_binary_override(None, false);
    }
    let qoder_adapter = Arc::new(qoder_builder);
    runtime_adapters.insert(
        qoder_adapter.kind(),
        Arc::clone(&qoder_adapter) as Arc<dyn HarnessRuntimeAdapter>,
    );
    let kimi_layout = KimiLayout::from_installer_paths(&asset_paths.installer);
    let mut kimi_builder = KimiRuntimeAdapter::new()
        .with_layout(kimi_layout)
        .with_store(store.clone())
        .with_ui_tx(ui_tx.clone())
        .with_queue_notify(Arc::clone(queue_notify));
    if asset_paths.installer.path_env.is_none() {
        kimi_builder = kimi_builder.with_binary_override(None, false);
    }
    let kimi_adapter = Arc::new(kimi_builder);
    runtime_adapters.insert(
        kimi_adapter.kind(),
        Arc::clone(&kimi_adapter) as Arc<dyn HarnessRuntimeAdapter>,
    );
    let pi_layout = PiLayout::from_installer_paths(&asset_paths.installer);
    let mut pi_builder = PiRuntimeAdapter::new()
        .with_layout(pi_layout)
        .with_store(store.clone())
        .with_ui_tx(ui_tx.clone())
        .with_queue_notify(Arc::clone(queue_notify));
    if asset_paths.installer.path_env.is_none() {
        pi_builder = pi_builder.with_binary_override(None, false);
    }
    let pi_adapter = Arc::new(pi_builder);
    runtime_adapters.insert(
        pi_adapter.kind(),
        Arc::clone(&pi_adapter) as Arc<dyn HarnessRuntimeAdapter>,
    );
    Bundled {
        dsh_adapter,
        codex_adapter,
        claude_adapter,
        grok_adapter,
        codebuddy_adapters,
        zcode_adapter,
        qoder_adapter,
        kimi_adapter,
        pi_adapter,
    }
}
impl HubState {
    pub(crate) async fn with_cli_session_discovery<F: std::future::Future>(
        self: &Arc<Self>,
        peer: &PeerProfile,
        session_key: &str,
        batch: &[DeliveryRecord],
        dispatch: F,
    ) -> F::Output {
        if !matches!(peer.endpoint, PeerEndpoint::Local)
            || !(session_key == "__new__" || session_key.starts_with("__new__:"))
            || batch.iter().any(|claim| {
                claim.target_peer != peer.id
                    || claim.target_session.as_deref().is_some_and(|s| s != session_key)
            })
        {
            return dispatch.await;
        }

        let discovery = match peer.harness_kind {
            HarnessKind::Claude => &flock_adapter_claude::runtime::SESSION_DISCOVERED,
            HarnessKind::ChatGpt => &flock_adapter_codex::runtime::SESSION_DISCOVERED,
            HarnessKind::Grok => &flock_adapter_grok::runtime::SESSION_DISCOVERED,
            HarnessKind::ZCode => &flock_adapter_zcode::runtime::SESSION_DISCOVERED,
            HarnessKind::Qoder => &flock_adapter_qoder::runtime::SESSION_DISCOVERED,
            HarnessKind::CodeBuddyCn => &flock_adapter_codebuddy::runtime::SESSION_DISCOVERED,
            HarnessKind::Pi => &flock_adapter_pi::runtime::SESSION_DISCOVERED,
            HarnessKind::Kimi => &flock_adapter_kimi::runtime::SESSION_DISCOVERED,
            HarnessKind::DshDesktop => &flock_adapter_dsh::runtime::SESSION_DISCOVERED,
            _ => return dispatch.await,
        };
        // Capture the actual claims. Looking up a recent delivery by peer or room
        // could attach this process to another simultaneous creation or retry.
        let claims = batch.to_vec();
        let state = Arc::clone(self);
        let report = move |sid: &str| {
            for claim in &claims {
                if let Err(error) = state.bind_discovered_session(claim, sid.trim()) {
                    tracing::warn!(delivery_id = %claim.id, %error, "failed to bind CLI session");
                }
            }
        };
        discovery.scope(Arc::new(report), dispatch).await
    }

    fn bind_discovered_session(&self, claim: &DeliveryRecord, sid: &str) -> Result<()> {
        let guard = self.lock_delivery_updates();
        let Some(row) = self.store.get_delivery(&claim.id)? else {
            return Ok(());
        };
        if row.status != DeliveryStatus::Dispatched
            || row.attempts != claim.attempts
            || row.wait_reason != claim.wait_reason
            || row.updated_at != claim.updated_at
            || row.room_id != claim.room_id
            || row.target_peer != claim.target_peer
            || row.message_id != claim.message_id
            || row.session_strategy != claim.session_strategy
            || matches!(row.session_strategy, SessionStrategy::Existing { .. })
            || row.target_session != claim.target_session
            || !crate::queue::auto_session_is_available(
                &self.store,
                &self.active_room_peer_sessions,
                &row.room_id,
                &row.target_peer,
                sid,
            )
        {
            return Ok(());
        }

        // Update the binding before Busy becomes observable. Only the normal
        // completion path can mark this attempt delivered.
        let mut next = row.clone();
        next.target_session = Some(sid.to_owned());
        if let Some(updated) = self.store.update_delivery_if_current(&row, &next, false)? {
            self.record_active_room_peer_session(&row.room_id, &row.target_peer, sid);
            drop(guard);
            self.broadcast_ui(WsUiEvent::DeliveryUpdated(updated));
        }
        Ok(())
    }

    /// Direct accessor for the registered [`DshRuntimeAdapter`].
    pub fn dsh_adapter(&self) -> Arc<DshRuntimeAdapter> {
        Arc::clone(&self.bundled.dsh_adapter)
    }

    /// Direct accessor for the registered [`CodexRuntimeAdapter`].
    pub fn codex_adapter(&self) -> Arc<CodexRuntimeAdapter> {
        Arc::clone(&self.bundled.codex_adapter)
    }

    /// Direct accessor for the registered [`ClaudeRuntimeAdapter`].
    pub fn claude_adapter(&self) -> Arc<ClaudeRuntimeAdapter> {
        Arc::clone(&self.bundled.claude_adapter)
    }

    /// Direct accessor for the registered [`GrokRuntimeAdapter`].
    pub fn grok_adapter(&self) -> Arc<GrokRuntimeAdapter> {
        Arc::clone(&self.bundled.grok_adapter)
    }

    /// Direct accessor for a registered [`CodeBuddyRuntimeAdapter`] variant.
    pub fn codebuddy_adapter(
        &self,
        variant: CodeBuddyVariant,
    ) -> Option<Arc<CodeBuddyRuntimeAdapter>> {
        self.bundled.codebuddy_adapters.get(&variant).cloned()
    }

    /// Direct accessor for the registered [`ZCodeRuntimeAdapter`].
    pub fn zcode_adapter(&self) -> Arc<ZCodeRuntimeAdapter> {
        Arc::clone(&self.bundled.zcode_adapter)
    }

    /// Direct accessor for the registered [`QoderRuntimeAdapter`].
    pub fn qoder_adapter(&self) -> Arc<QoderRuntimeAdapter> {
        Arc::clone(&self.bundled.qoder_adapter)
    }

    /// Direct accessor for the registered [`KimiRuntimeAdapter`].
    pub fn kimi_adapter(&self) -> Arc<KimiRuntimeAdapter> {
        Arc::clone(&self.bundled.kimi_adapter)
    }

    /// Direct accessor for the registered [`PiRuntimeAdapter`].
    pub fn pi_adapter(&self) -> Arc<PiRuntimeAdapter> {
        Arc::clone(&self.bundled.pi_adapter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_core::{SendMessageRequest, TargetRoute};

    async fn dispatched() -> (Arc<HubState>, DeliveryRecord) {
        let state = HubState::new(FlockStore::open_in_memory().unwrap());
        let sent = crate::queue::validate_and_enqueue(
            &state,
            SendMessageRequest {
                from_peer: Some("human".into()),
                from_session: None,
                room_id: Some("discovery".into()),
                room_title: None,
                targets: vec![TargetRoute {
                    peer_id: "claude".into(),
                    session_strategy: SessionStrategy::New {
                        title: None,
                        cwd: None,
                    },
                    model: None,
                }],
                content: "Review".into(),
                reply_to: None,
                attachments: None,
            },
        )
        .await
        .unwrap();
        let claim = state
            .store
            .update_delivery(
                &sent.deliveries[0].id,
                DeliveryStatus::Dispatched,
                None,
                Some(1),
                None,
                None,
                None,
            )
            .unwrap()
            .unwrap();
        (state, claim)
    }

    #[tokio::test]
    async fn rc04_discovery_binds_once_before_dispatch_returns() {
        let (state, claim) = dispatched().await;
        let peer = state.store.get_peer(&claim.target_peer).unwrap().unwrap();
        let key = format!("__new__:{}:{}", claim.room_id, claim.id);
        let mut events = state.ui_tx.subscribe();
        let dispatch = async {
            for sid in ["", "__new__", &key, "native", "native", "conflict"] {
                flock_adapter_claude::runtime::SESSION_DISCOVERED.with(|report| report(sid));
            }
            let row = state.store.get_delivery(&claim.id).unwrap().unwrap();
            assert_eq!(row.target_session.as_deref(), Some("native"));
            assert_eq!(row.status, DeliveryStatus::Dispatched);
            assert_eq!(row.attempts, claim.attempts);
            assert_eq!(row.delivered_at, None);
            let active = state.latest_active_room_peer_session("discovery", "claude");
            assert_eq!(active.as_deref(), Some("native"));
            assert_eq!(state.latest_active_room_peer_session("other", "claude"), None);
            assert!(matches!(events.try_recv(), Ok(WsUiEvent::DeliveryUpdated(d)) if d == row));
            assert!(events.try_recv().is_err());
        };
        state
            .with_cli_session_discovery(&peer, &key, std::slice::from_ref(&claim), dispatch)
            .await;
        assert!(
            flock_adapter_claude::runtime::SESSION_DISCOVERED
                .try_with(|_| ())
                .is_err()
        );
    }

    #[tokio::test]
    async fn rc04_stale_and_cancelled_discoveries_leave_no_binding() {
        let (state, claim) = dispatched().await;
        let mut snapshot = claim;
        for status in [DeliveryStatus::Dispatched, DeliveryStatus::Cancelled] {
            let current = state
                .store
                .update_delivery(&snapshot.id, status, None, Some(2), None, None, None)
                .unwrap()
                .unwrap();
            state.bind_discovered_session(&snapshot, "late").unwrap();
            let row = state.store.get_delivery(&snapshot.id).unwrap().unwrap();
            assert_eq!(row, current);
            assert_eq!(state.latest_active_room_peer_session("discovery", "claude"), None);
            snapshot = current;
        }
    }
}
