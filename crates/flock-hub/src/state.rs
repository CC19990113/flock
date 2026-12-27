use crate::federation::FederationManager;
use crate::inbox::HubInbox;
use crate::mcp_hub::McpHubRuntime;
pub use crate::ws::{AdapterHandle, RpcResult, WsAdapterBus};
use flock_adapter_antigravity::{
    AntigravityAssetProvider, AntigravityInstallerAdapter, AntigravityLayout,
    AntigravityRuntimeAdapter, AntigravitySessionScanner,
};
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
use flock_adapter_qoder::{
    QoderAssetProvider, QoderInstallerAdapter, QoderLayout, QoderRuntimeAdapter,
    QoderSessionScanner,
};
use flock_adapter_zcode::{
    ZCodeAssetProvider, ZCodeInstallerAdapter, ZCodeLayout, ZCodeRuntimeAdapter,
    ZCodeSessionScanner,
};
use flock_assets::{AssetPaths, HarnessAssetProvider};
use flock_core::{
    command_log_db_path, daemon_log_path, now_unix_ms, now_unix_secs, sessiongraph_config_path,
    sessiongraph_db_path, ApplyResult, CommandLogEntry, DispatchPreference, DoctorReport,
    FlockError, HarnessDetection, HarnessKind, HarnessRuntimeAdapter, HarnessTarget, InboundMode,
    PeerEndpoint, PeerProfile, PeerStatusSummary, Result, RunState, SessionFilter,
    SessionGraphProgressPayload, SessionGraphSourceProgress, SessionGraphSyncRequest,
    SessionGraphUserConfig, SessionRef, SleepStatusPayload, WsAdapterTransport, WsUiEvent,
    DEFAULT_IDLE_SLEEP_MINUTES,
};
use flock_installer::{InstallerAdapterRegistry, InstallerPaths};
use flock_sessiongraph::{
    IndexProgress, IndexRequest, SessionGraphConfig, SessionGraphEngine, SessionGraphQuery,
};
use flock_store::{CommandLogStore, FlockStore};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{broadcast, Notify, RwLock};
use uuid::Uuid;

/// Maps a [`HarnessKind`] to its SessionGraph source ID, if indexed locally.
pub fn sessiongraph_source_for_harness(kind: HarnessKind) -> Option<&'static str> {
    match kind {
        HarnessKind::DshDesktop => Some("dsh"),
        HarnessKind::Antigravity => Some("antigravity"),
        HarnessKind::ChatGpt => Some("chatgpt"),
        HarnessKind::Claude => Some("claude"),
        HarnessKind::Grok => Some("grok"),
        HarnessKind::CodeBuddyCn => Some("codebuddy"),
        HarnessKind::ZCode => Some("zcode"),
        HarnessKind::Qoder => Some("qoder"),
        HarnessKind::Kimi => Some("kimi"),
        HarnessKind::Remote | HarnessKind::Cloud => None,
    }
}

/// Abstraction over `flock-installer` so hub routes are testable and clean.
pub trait HarnessManager: Send + Sync {
    fn detect(&self) -> Result<Vec<HarnessDetection>>;
    fn apply(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult>;
    fn rollback(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult>;
    fn doctor(&self) -> Result<DoctorReport>;
}

/// Builds the default [`InstallerAdapterRegistry`] with built-in adapters plus the
/// first-class Antigravity, DSH, Codex, Claude, Grok Build, CodeBuddy CN, ZCode, Qoder,
/// and Kimi Code installer adapters.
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
    registry
}

pub struct LiveHarnessManager;

impl HarnessManager for LiveHarnessManager {
    fn detect(&self) -> Result<Vec<HarnessDetection>> {
        default_installer_registry().detect_all(&InstallerPaths::from_env())
    }

    fn apply(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult> {
        default_installer_registry().apply_target(&InstallerPaths::from_env(), target, dry_run)
    }

    fn rollback(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult> {
        default_installer_registry().rollback_target(&InstallerPaths::from_env(), target, dry_run)
    }

    fn doctor(&self) -> Result<DoctorReport> {
        default_installer_registry().doctor(&InstallerPaths::from_env())
    }
}

pub struct ActiveGoalDispatch {
    pub abort_handle: tokio::task::AbortHandle,
    pub done_rx: tokio::sync::watch::Receiver<bool>,
}

pub struct HubState {
    pub store: FlockStore,
    pub started_at: Instant,
    pub http_client: reqwest::Client,
    pub ui_tx: broadcast::Sender<WsUiEvent>,
    pub ws_bus: Arc<WsAdapterBus>,
    pub runtime_adapters: HashMap<HarnessKind, Arc<dyn HarnessRuntimeAdapter>>,
    antigravity_adapter: Arc<AntigravityRuntimeAdapter>,
    dsh_adapter: Arc<DshRuntimeAdapter>,
    codex_adapter: Arc<CodexRuntimeAdapter>,
    claude_adapter: Arc<ClaudeRuntimeAdapter>,
    grok_adapter: Arc<GrokRuntimeAdapter>,
    codebuddy_adapters: HashMap<CodeBuddyVariant, Arc<CodeBuddyRuntimeAdapter>>,
    zcode_adapter: Arc<ZCodeRuntimeAdapter>,
    qoder_adapter: Arc<QoderRuntimeAdapter>,
    kimi_adapter: Arc<KimiRuntimeAdapter>,
    pub queue_notify: Arc<Notify>,
    pub goal_notify: Arc<Notify>,
    pub active_goal_dispatches: std::sync::Mutex<HashMap<String, ActiveGoalDispatch>>,
    pub active_room_peer_sessions: std::sync::Mutex<HashMap<(String, String), String>>,
    pub gui_turn_settle_ms: AtomicU64,
    pub hub_inbox: Arc<HubInbox>,
    pub harness_manager: Arc<dyn HarnessManager>,
    pub auth_token: Option<String>,
    pub admin_token: Option<String>,
    pub sessiongraph: Arc<SessionGraphEngine>,
    pub sessiongraph_config_path: PathBuf,
    pub sg_sync_state: Arc<RwLock<Option<SessionGraphProgressPayload>>>,
    pub sg_syncing: Arc<AtomicBool>,
    pub sg_bg_scheduled: Arc<AtomicBool>,
    pub asset_paths: AssetPaths,
    pub mcp_hub: Arc<McpHubRuntime>,
    pub command_log_store: CommandLogStore,
    pub daemon_log_path: PathBuf,
    pub command_log_last_seq: Arc<AtomicI64>,
    pub federation: Arc<FederationManager>,
    pub web_ui_sessions: Arc<crate::web_ui::WebUiSessionStore>,
    /// Cached `sessiongraph.db` timeline rows per source keyed by `(db, wal)` stamp.
    sg_timeline_cache: std::sync::Mutex<
        HashMap<String, ((Option<(SystemTime, u64)>, Option<(SystemTime, u64)>), Vec<SessionRef>)>,
    >,
    /// Short-TTL cache for remote federation `list_sessions` responses keyed by canonical `peer_id`.
    remote_sessions_cache: RwLock<HashMap<String, (Instant, Vec<SessionRef>)>>,
    /// Single-flight map coalescing concurrent `list_sessions` calls for the same `peer_id`.
    sessions_inflight: tokio::sync::Mutex<
        HashMap<String, tokio::sync::broadcast::Sender<std::result::Result<Vec<SessionRef>, String>>>,
    >,
    /// Deep-sleep state flags & coordination.
    pub sleeping: Arc<AtomicBool>,
    pub last_activity_ms: AtomicI64,
    pub sleeping_since_ms: AtomicI64,
    pub idle_sleep_minutes: AtomicU32,
    pub idle_sleep_test_override: std::sync::Mutex<Option<Duration>>,
    pub active_waiters: Arc<AtomicUsize>,
    pub sleep_wake_notify: Arc<Notify>,
    pub ui_sub_notify: Arc<Notify>,
    sleep_transition_lock: tokio::sync::Mutex<()>,
    agy_reply_rx: std::sync::Mutex<
        Option<tokio::sync::mpsc::UnboundedReceiver<flock_adapter_antigravity::AntigravityTurnReply>>,
    >,
}

/// Builds a [`SessionGraphEngine`] with first-class Antigravity, DSH, Codex, Claude, Grok Build,
/// CodeBuddy CN, ZCode, Qoder, and Kimi Code scanners registered.
///
/// When `cfg` has any built-in source disabled (e.g. `SessionGraphConfig::isolated`), external
/// adapter scanners are sandboxed to `<index_dir>/.{codex,claude,cursor,codebuddy,zcode,qoder,kimi-code}`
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
    ) = if is_full_env_cfg {
        (
            CodexSessionScanner::new(),
            ClaudeSessionScanner::new(),
            GrokSessionScanner::new(),
            CodeBuddySessionScanner::new(),
            ZCodeSessionScanner::new(),
            QoderSessionScanner::new(),
            KimiSessionScanner::new(),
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
    Arc::new(engine)
}

#[allow(clippy::too_many_arguments)]
fn new_sessiongraph_engine_with_layouts(
    cfg: SessionGraphConfig,
    dsh_layout: DshLayout,
    codex_layout: CodexLayout,
    claude_layout: ClaudeLayout,
    grok_layout: GrokLayout,
    codebuddy_layout: CodeBuddyLayout,
    zcode_layout: ZCodeLayout,
    qoder_layout: QoderLayout,
    kimi_layout: KimiLayout,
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
    Arc::new(engine)
}

fn isolated_test_sessiongraph() -> Arc<SessionGraphEngine> {
    let id = Uuid::new_v4();
    let path = std::env::temp_dir().join(format!("flock-sg-test-{id}.db"));
    let sandbox_home = std::env::temp_dir().join(format!("flock-sg-home-{id}"));
    let dsh_layout = DshLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".dsh"));
    let codex_layout = CodexLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".codex"));
    let claude_layout = ClaudeLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".claude"));
    let grok_layout = GrokLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".cursor"));
    let codebuddy_layout = CodeBuddyLayout::from_roots(
        sandbox_home.clone(),
        sandbox_home.join(".codebuddy"),
        sandbox_home.join(".codebuddycn"),
    );
    let zcode_layout = ZCodeLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".zcode"));
    let qoder_layout = QoderLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".qoder"));
    let kimi_layout = KimiLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".kimi-code"));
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
    )
}

fn isolated_test_sg_config_path() -> PathBuf {
    std::env::temp_dir().join(format!("flock-sg-cfg-test-{}.json", Uuid::new_v4()))
}

fn isolated_test_asset_paths() -> AssetPaths {
    let root = std::env::temp_dir().join(format!("flock-assets-test-{}", Uuid::new_v4()));
    let home = root.join("home");
    let mut paths = AssetPaths::for_sandbox(
        home.clone(),
        home.join(".config").join("flock"),
        home.join(".dsh"),
        home.join(".gemini"),
        root.join("repo"),
    )
    .with_provider(Arc::new(AntigravityAssetProvider::new()))
    .with_provider(Arc::new(DshAssetProvider::new()))
    .with_provider(Arc::new(CodexAssetProvider::new()))
    .with_provider(Arc::new(ClaudeAssetProvider::new()))
    .with_provider(Arc::new(GrokAssetProvider::new()))
    .with_provider(Arc::new(ZCodeAssetProvider::new()))
    .with_provider(Arc::new(QoderAssetProvider::new()))
    .with_provider(Arc::new(KimiAssetProvider::new()));
    for provider in CodeBuddyAssetProvider::all() {
        paths.register_provider(Arc::new(provider));
    }
    paths
}

struct SyncingGuard(Arc<AtomicBool>);

impl Drop for SyncingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

fn redact_peer_profile(mut profile: PeerProfile) -> PeerProfile {
    if let PeerEndpoint::Remote { auth_ref, .. } = &mut profile.endpoint {
        let has_secret = auth_ref.as_deref().is_some_and(|v| !v.trim().is_empty());
        *auth_ref = has_secret.then(|| "***".to_string());
    }
    profile
}

impl HubState {
    /// Creates a [`HubState`] with no auth token and an isolated temporary SessionGraph engine (safe for tests).
    pub fn new(store: FlockStore) -> Arc<Self> {
        Self::with_options(
            store,
            None,
            isolated_test_sessiongraph(),
            isolated_test_sg_config_path(),
            Arc::new(LiveHarnessManager),
        )
    }

    pub fn with_harness_manager(
        store: FlockStore,
        harness_manager: Arc<dyn HarnessManager>,
    ) -> Arc<Self> {
        Self::with_options(
            store,
            None,
            isolated_test_sessiongraph(),
            isolated_test_sg_config_path(),
            harness_manager,
        )
    }

    /// Creates a [`HubState`] with an explicit Bearer peer auth token and isolated SessionGraph engine.
    pub fn with_auth_token(store: FlockStore, auth_token: Option<String>) -> Arc<Self> {
        Self::with_tokens(store, auth_token, None)
    }

    /// Creates a [`HubState`] with separate peer (`auth_token`) and human/admin (`admin_token`)
    /// Bearer tokens and an isolated SessionGraph engine.
    pub fn with_tokens(
        store: FlockStore,
        auth_token: Option<String>,
        admin_token: Option<String>,
    ) -> Arc<Self> {
        let asset_paths = isolated_test_asset_paths();
        let agy_layout = AntigravityLayout::from_installer_paths(&asset_paths.installer);
        let agy_adapter =
            AntigravityRuntimeAdapter::with_layout(agy_layout).without_system_agy_probe();
        Self::with_all_options_and_tokens(
            store,
            auth_token,
            admin_token,
            0,
            isolated_test_sessiongraph(),
            isolated_test_sg_config_path(),
            Arc::new(LiveHarnessManager),
            asset_paths,
            agy_adapter,
        )
    }

    /// Creates a [`HubState`] with a custom [`SessionGraphEngine`] (useful for tests).
    pub fn with_sessiongraph(
        store: FlockStore,
        sessiongraph: Arc<SessionGraphEngine>,
    ) -> Arc<Self> {
        Self::with_options(
            store,
            None,
            sessiongraph,
            isolated_test_sg_config_path(),
            Arc::new(LiveHarnessManager),
        )
    }

    /// Creates a [`HubState`] with a custom [`AntigravityRuntimeAdapter`] (useful for deterministic tests).
    pub fn with_antigravity_adapter(
        store: FlockStore,
        agy_adapter: AntigravityRuntimeAdapter,
    ) -> Arc<Self> {
        Self::with_all_options_and_adapter(
            store,
            None,
            isolated_test_sessiongraph(),
            isolated_test_sg_config_path(),
            Arc::new(LiveHarnessManager),
            isolated_test_asset_paths(),
            agy_adapter,
        )
    }

    /// Creates a production daemon [`HubState`] pointing SessionGraph at `sessiongraph_db_path()`
    /// and `sessiongraph_config_path()`.
    pub fn for_daemon(
        store: FlockStore,
        auth_token: Option<String>,
        admin_token: Option<String>,
    ) -> Arc<Self> {
        let mut cfg = SessionGraphConfig::with_index_path(sessiongraph_db_path());
        cfg.num_threads = 2;
        let dsh_layout = DshLayout::from_env();
        let codex_layout = CodexLayout::from_env();
        let claude_layout = ClaudeLayout::from_env();
        let grok_layout = GrokLayout::from_env();
        let codebuddy_layout = CodeBuddyLayout::from_env();
        let zcode_layout = ZCodeLayout::from_env();
        let qoder_layout = QoderLayout::from_env();
        let kimi_layout = KimiLayout::from_env();
        let mut asset_paths = AssetPaths::from_env()
            .with_provider(Arc::new(AntigravityAssetProvider::new()))
            .with_provider(Arc::new(DshAssetProvider::new()))
            .with_provider(Arc::new(CodexAssetProvider::new()))
            .with_provider(Arc::new(ClaudeAssetProvider::new()))
            .with_provider(Arc::new(GrokAssetProvider::new()))
            .with_provider(Arc::new(ZCodeAssetProvider::new()))
            .with_provider(Arc::new(QoderAssetProvider::new()))
            .with_provider(Arc::new(KimiAssetProvider::new()));
        for provider in CodeBuddyAssetProvider::all() {
            asset_paths.register_provider(Arc::new(provider));
        }
        Self::with_all_options_internal(
            store,
            auth_token,
            admin_token,
            3_000,
            new_sessiongraph_engine_with_layouts(
                cfg,
                dsh_layout,
                codex_layout,
                claude_layout,
                grok_layout,
                codebuddy_layout,
                zcode_layout,
                qoder_layout,
                kimi_layout,
            ),
            sessiongraph_config_path(),
            Arc::new(LiveHarnessManager),
            asset_paths,
            AntigravityRuntimeAdapter::new(),
            CommandLogStore::open_at_lazy(command_log_db_path()),
            daemon_log_path(),
        )
    }

    pub fn with_options(
        store: FlockStore,
        auth_token: Option<String>,
        sessiongraph: Arc<SessionGraphEngine>,
        sessiongraph_config_path: PathBuf,
        harness_manager: Arc<dyn HarnessManager>,
    ) -> Arc<Self> {
        Self::with_all_options_and_assets(
            store,
            auth_token,
            sessiongraph,
            sessiongraph_config_path,
            harness_manager,
            isolated_test_asset_paths(),
        )
    }

    pub fn with_all_options_and_assets(
        store: FlockStore,
        auth_token: Option<String>,
        sessiongraph: Arc<SessionGraphEngine>,
        sessiongraph_config_path: PathBuf,
        harness_manager: Arc<dyn HarnessManager>,
        asset_paths: AssetPaths,
    ) -> Arc<Self> {
        let agy_layout = AntigravityLayout::from_installer_paths(&asset_paths.installer);
        let agy_adapter =
            AntigravityRuntimeAdapter::with_layout(agy_layout).without_system_agy_probe();
        Self::with_all_options_and_adapter(
            store,
            auth_token,
            sessiongraph,
            sessiongraph_config_path,
            harness_manager,
            asset_paths,
            agy_adapter,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_all_options_and_adapter(
        store: FlockStore,
        auth_token: Option<String>,
        sessiongraph: Arc<SessionGraphEngine>,
        sessiongraph_config_path: PathBuf,
        harness_manager: Arc<dyn HarnessManager>,
        asset_paths: AssetPaths,
        agy_adapter: AntigravityRuntimeAdapter,
    ) -> Arc<Self> {
        Self::with_all_options_and_tokens(
            store,
            auth_token,
            None,
            0,
            sessiongraph,
            sessiongraph_config_path,
            harness_manager,
            asset_paths,
            agy_adapter,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_all_options_and_tokens(
        store: FlockStore,
        auth_token: Option<String>,
        admin_token: Option<String>,
        gui_turn_settle_ms: u64,
        sessiongraph: Arc<SessionGraphEngine>,
        sessiongraph_config_path: PathBuf,
        harness_manager: Arc<dyn HarnessManager>,
        asset_paths: AssetPaths,
        agy_adapter: AntigravityRuntimeAdapter,
    ) -> Arc<Self> {
        let test_logs_dir =
            std::env::temp_dir().join(format!("flock-logs-test-{}", Uuid::new_v4()));
        Self::with_all_options_internal(
            store,
            auth_token,
            admin_token,
            gui_turn_settle_ms,
            sessiongraph,
            sessiongraph_config_path,
            harness_manager,
            asset_paths,
            agy_adapter,
            CommandLogStore::open_at_lazy(test_logs_dir.join("logs.db")),
            test_logs_dir.join("flockd.log"),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_all_options_internal(
        store: FlockStore,
        auth_token: Option<String>,
        admin_token: Option<String>,
        gui_turn_settle_ms: u64,
        sessiongraph: Arc<SessionGraphEngine>,
        sessiongraph_config_path: PathBuf,
        harness_manager: Arc<dyn HarnessManager>,
        mut asset_paths: AssetPaths,
        agy_adapter: AntigravityRuntimeAdapter,
        command_log_store: CommandLogStore,
        daemon_log_path: PathBuf,
    ) -> Arc<Self> {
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
        for provider in CodeBuddyAssetProvider::all() {
            if asset_paths.provider_for(provider.peer_id()).is_none() {
                asset_paths.register_provider(Arc::new(provider));
            }
        }
        let (ui_tx, _) = broadcast::channel(512);
        let http_client = reqwest::Client::new();
        let queue_notify = Arc::new(Notify::new());
        let goal_notify = Arc::new(Notify::new());
        let hub_inbox = Arc::new(HubInbox::new());
        let ws_bus = Arc::new(WsAdapterBus::new());
        let (agy_reply_tx, agy_reply_rx) = tokio::sync::mpsc::unbounded_channel();
        let antigravity_adapter = Arc::new(
            agy_adapter
                .with_store(store.clone())
                .with_ui_tx(ui_tx.clone())
                .with_turn_reply_tx(agy_reply_tx)
                .with_queue_notify(Arc::clone(&queue_notify))
                .with_http_client(http_client.clone()),
        );
        let dsh_layout = DshLayout::from_roots(
            asset_paths.installer.home_dir.clone(),
            asset_paths.installer.dsh_home.clone(),
        );
        let dsh_adapter = Arc::new(
            DshRuntimeAdapter::new(
                dsh_layout,
                Arc::clone(&ws_bus) as Arc<dyn WsAdapterTransport>,
            )
            .with_store(store.clone())
            .with_ui_tx(ui_tx.clone())
            .with_queue_notify(Arc::clone(&queue_notify)),
        );
        let codex_layout = CodexLayout::from_installer_paths(&asset_paths.installer);
        let mut codex_builder = CodexRuntimeAdapter::new()
            .with_layout(codex_layout)
            .with_store(store.clone())
            .with_ui_tx(ui_tx.clone())
            .with_queue_notify(Arc::clone(&queue_notify));
        if asset_paths.installer.path_env.is_none() {
            codex_builder = codex_builder.with_binary_override(None, false);
        }
        let codex_adapter = Arc::new(codex_builder);
        let claude_layout = ClaudeLayout::from_installer_paths(&asset_paths.installer);
        let mut claude_builder = ClaudeRuntimeAdapter::new()
            .with_layout(claude_layout)
            .with_store(store.clone())
            .with_ui_tx(ui_tx.clone())
            .with_queue_notify(Arc::clone(&queue_notify));
        if asset_paths.installer.path_env.is_none() {
            claude_builder = claude_builder.with_binary_override(None, false);
        }
        let claude_adapter = Arc::new(claude_builder);
        let grok_layout = GrokLayout::from_installer_paths(&asset_paths.installer);
        let mut grok_builder = GrokRuntimeAdapter::new()
            .with_layout(grok_layout)
            .with_store(store.clone())
            .with_ui_tx(ui_tx.clone())
            .with_queue_notify(Arc::clone(&queue_notify));
        if asset_paths.installer.path_env.is_none() {
            grok_builder = grok_builder.with_binary_override(None, false);
        }
        let grok_adapter = Arc::new(grok_builder);
        let mut runtime_adapters: HashMap<HarnessKind, Arc<dyn HarnessRuntimeAdapter>> =
            HashMap::new();
        runtime_adapters.insert(
            antigravity_adapter.kind(),
            Arc::clone(&antigravity_adapter) as Arc<dyn HarnessRuntimeAdapter>,
        );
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
                .with_queue_notify(Arc::clone(&queue_notify));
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
            .with_queue_notify(Arc::clone(&queue_notify));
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
            .with_queue_notify(Arc::clone(&queue_notify));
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
            .with_queue_notify(Arc::clone(&queue_notify));
        if asset_paths.installer.path_env.is_none() {
            kimi_builder = kimi_builder.with_binary_override(None, false);
        }
        let kimi_adapter = Arc::new(kimi_builder);
        runtime_adapters.insert(
            kimi_adapter.kind(),
            Arc::clone(&kimi_adapter) as Arc<dyn HarnessRuntimeAdapter>,
        );
        let mcp_hub = McpHubRuntime::new(asset_paths.clone(), http_client.clone());
        let federation =
            FederationManager::new(asset_paths.installer.flock_home.join("federation.json"));
        let initial_idle_sleep_minutes = store
            .get_idle_sleep_minutes()
            .unwrap_or(DEFAULT_IDLE_SLEEP_MINUTES);
        Arc::new(Self {
            store,
            started_at: Instant::now(),
            http_client,
            ui_tx,
            ws_bus,
            runtime_adapters,
            antigravity_adapter,
            dsh_adapter,
            codex_adapter,
            claude_adapter,
            grok_adapter,
            codebuddy_adapters,
            zcode_adapter,
            qoder_adapter,
            kimi_adapter,
            queue_notify,
            goal_notify,
            active_goal_dispatches: std::sync::Mutex::new(HashMap::new()),
            active_room_peer_sessions: std::sync::Mutex::new(HashMap::new()),
            gui_turn_settle_ms: AtomicU64::new(gui_turn_settle_ms),
            hub_inbox,
            harness_manager,
            auth_token,
            admin_token,
            sessiongraph,
            sessiongraph_config_path,
            sg_sync_state: Arc::new(RwLock::new(None)),
            sg_syncing: Arc::new(AtomicBool::new(false)),
            sg_bg_scheduled: Arc::new(AtomicBool::new(false)),
            asset_paths,
            mcp_hub,
            command_log_store,
            daemon_log_path,
            command_log_last_seq: Arc::new(AtomicI64::new(0)),
            federation,
            web_ui_sessions: Arc::new(crate::web_ui::WebUiSessionStore::new()),
            sg_timeline_cache: std::sync::Mutex::new(HashMap::new()),
            remote_sessions_cache: RwLock::new(HashMap::new()),
            sessions_inflight: tokio::sync::Mutex::new(HashMap::new()),
            sleeping: Arc::new(AtomicBool::new(false)),
            last_activity_ms: AtomicI64::new(now_unix_ms()),
            sleeping_since_ms: AtomicI64::new(0),
            idle_sleep_minutes: AtomicU32::new(initial_idle_sleep_minutes),
            idle_sleep_test_override: std::sync::Mutex::new(None),
            active_waiters: Arc::new(AtomicUsize::new(0)),
            sleep_wake_notify: Arc::new(Notify::new()),
            ui_sub_notify: Arc::new(Notify::new()),
            sleep_transition_lock: tokio::sync::Mutex::new(()),
            agy_reply_rx: std::sync::Mutex::new(Some(agy_reply_rx)),
        })
    }

    /// Spawns the fallback Antigravity GUI reply consumer once when the hub starts serving.
    /// Deferred out of `with_all_options_internal` so callers/tests can still use `Arc::get_mut`
    /// before starting `serve()`.
    pub fn spawn_antigravity_reply_worker(self: &Arc<Self>) {
        let Ok(mut guard) = self.agy_reply_rx.lock() else {
            return;
        };
        let Some(mut agy_reply_rx) = guard.take() else {
            return;
        };
        drop(guard);
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak_state = Arc::downgrade(self);
        handle.spawn(async move {
            while let Some(reply) = agy_reply_rx.recv().await {
                let Some(st) = weak_state.upgrade() else {
                    break;
                };
                if let Err(err) = crate::queue::post_direct_reply_if_missing(
                    &st,
                    &reply.peer_id,
                    Some(reply.session_id),
                    &reply.room_id,
                    &reply.reply_to,
                    &reply.source_from_peer,
                    reply.source_hop_count,
                    reply.dispatch_started_at,
                    &reply.content,
                )
                .await
                {
                    tracing::warn!(
                        room_id = %reply.room_id,
                        error = %err,
                        "failed to post fallback Antigravity GUI reply"
                    );
                }
            }
        });
    }

    /// Best-effort asynchronous command/tool log persistence and live UI broadcast.
    /// Never blocks or fails the caller if SQLite is temporarily busy.
    pub fn record_command_log(self: &Arc<Self>, mut entry: CommandLogEntry) {
        let store = self.command_log_store.clone();
        let state = Arc::clone(self);
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                let seq = store.append_with_options(&entry, 500, true)?;
                entry.seq = seq;
                Ok::<CommandLogEntry, FlockError>(entry)
            })
            .await;
            if let Ok(Ok(saved)) = res {
                state
                    .command_log_last_seq
                    .fetch_max(saved.seq, Ordering::SeqCst);
                state.broadcast_ui(WsUiEvent::CommandLogged(saved));
            }
        });
    }

    /// Returns the registered [`HarnessRuntimeAdapter`] for `kind`, if any.
    pub fn runtime_adapter(&self, kind: HarnessKind) -> Option<Arc<dyn HarnessRuntimeAdapter>> {
        self.runtime_adapters.get(&kind).cloned()
    }

    /// Direct accessor for mounting `/api/v1/adapters/antigravity` routes and `flock_wait_inbox`.
    pub fn antigravity_adapter(&self) -> Arc<AntigravityRuntimeAdapter> {
        Arc::clone(&self.antigravity_adapter)
    }

    /// Direct accessor for the daemon-wide pull-inbox & room long-poll [`HubInbox`].
    pub fn hub_inbox(&self) -> Arc<HubInbox> {
        Arc::clone(&self.hub_inbox)
    }

    /// Direct accessor for the registered [`DshRuntimeAdapter`].
    pub fn dsh_adapter(&self) -> Arc<DshRuntimeAdapter> {
        Arc::clone(&self.dsh_adapter)
    }

    /// Direct accessor for the registered [`CodexRuntimeAdapter`].
    pub fn codex_adapter(&self) -> Arc<CodexRuntimeAdapter> {
        Arc::clone(&self.codex_adapter)
    }

    /// Direct accessor for the registered [`ClaudeRuntimeAdapter`].
    pub fn claude_adapter(&self) -> Arc<ClaudeRuntimeAdapter> {
        Arc::clone(&self.claude_adapter)
    }

    /// Direct accessor for the registered [`GrokRuntimeAdapter`].
    pub fn grok_adapter(&self) -> Arc<GrokRuntimeAdapter> {
        Arc::clone(&self.grok_adapter)
    }

    /// Direct accessor for a registered [`CodeBuddyRuntimeAdapter`] variant.
    pub fn codebuddy_adapter(
        &self,
        variant: CodeBuddyVariant,
    ) -> Option<Arc<CodeBuddyRuntimeAdapter>> {
        self.codebuddy_adapters.get(&variant).cloned()
    }

    /// Direct accessor for the registered [`ZCodeRuntimeAdapter`].
    pub fn zcode_adapter(&self) -> Arc<ZCodeRuntimeAdapter> {
        Arc::clone(&self.zcode_adapter)
    }

    /// Direct accessor for the registered [`QoderRuntimeAdapter`].
    pub fn qoder_adapter(&self) -> Arc<QoderRuntimeAdapter> {
        Arc::clone(&self.qoder_adapter)
    }

    /// Direct accessor for the registered [`KimiRuntimeAdapter`].
    pub fn kimi_adapter(&self) -> Arc<KimiRuntimeAdapter> {
        Arc::clone(&self.kimi_adapter)
    }

    fn registered_sessiongraph_sources(&self) -> HashSet<&'static str> {
        self.sessiongraph
            .scanners()
            .iter()
            .map(|s| s.source_id())
            .collect()
    }

    pub fn load_sessiongraph_user_config(&self) -> SessionGraphUserConfig {
        let Ok(raw) = std::fs::read_to_string(&self.sessiongraph_config_path) else {
            return SessionGraphUserConfig::default();
        };
        let mut cfg = serde_json::from_str::<SessionGraphUserConfig>(&raw).unwrap_or_default();
        let registered = self.registered_sessiongraph_sources();
        cfg.enabled_sources
            .retain(|s| registered.contains(s.as_str()));
        cfg
    }

    pub fn save_sessiongraph_user_config(&self, cfg: &SessionGraphUserConfig) -> Result<()> {
        if let Some(parent) = self.sessiongraph_config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut bytes = serde_json::to_vec_pretty(cfg)?;
        bytes.push(b'\n');
        let tmp = self
            .sessiongraph_config_path
            .with_extension(format!("json.tmp.{}", Uuid::new_v4()));
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &self.sessiongraph_config_path)?;
        Ok(())
    }

    /// Schedules a debounced (3s) single-flight incremental SessionGraph index run if initialized.
    pub fn schedule_background_index(self: &Arc<Self>) {
        self.schedule_background_index_with_delay(std::time::Duration::from_secs(3));
    }

    /// Schedules a debounced single-flight incremental SessionGraph index run with an explicit delay.
    pub fn schedule_background_index_with_delay(self: &Arc<Self>, delay: std::time::Duration) {
        if self.is_sleeping() || self.store.is_paused().unwrap_or(false) {
            return;
        }
        let cfg = self.load_sessiongraph_user_config();
        if !cfg.initialized || cfg.enabled_sources.is_empty() {
            return;
        }
        if self
            .sg_bg_scheduled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let state = Arc::clone(self);
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            state.sg_bg_scheduled.store(false, Ordering::SeqCst);
            if state.sg_syncing.load(Ordering::SeqCst)
                || state.is_sleeping()
                || state.store.is_paused().unwrap_or(false)
            {
                return;
            }
            state.spawn_background_index();
        });
    }

    /// Spawns a lightweight background loop (every 180s) that keeps SessionGraph incrementally
    /// fresh when initialized, awake, not paused, and idle.
    pub fn spawn_sessiongraph_freshness_loop(self: &Arc<Self>) {
        let state = Arc::clone(self);
        tokio::spawn(async move {
            const FRESHNESS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(180);
            let mut ticker = tokio::time::interval(FRESHNESS_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate boot tick to avoid startup I/O spike.
            ticker.tick().await;
            loop {
                if state.is_sleeping() {
                    state.sleep_wake_notify.notified().await;
                    continue;
                }
                tokio::select! {
                    _ = ticker.tick() => {}
                    _ = state.sleep_wake_notify.notified() => {
                        continue;
                    }
                }
                if state.is_sleeping()
                    || state.store.is_paused().unwrap_or(false)
                    || state.sg_syncing.load(Ordering::SeqCst)
                {
                    continue;
                }
                let cfg = state.load_sessiongraph_user_config();
                if !cfg.initialized || cfg.enabled_sources.is_empty() {
                    continue;
                }
                state.schedule_background_index_with_delay(std::time::Duration::ZERO);
            }
        });
    }

    /// Triggers a non-blocking incremental SessionGraph index run in the background ONLY if
    /// SessionGraph has been initialized by the first-run setup wizard (`sessiongraph.json`).
    pub fn spawn_background_index(self: &Arc<Self>) {
        let cfg = self.load_sessiongraph_user_config();
        if !cfg.initialized || cfg.enabled_sources.is_empty() {
            tracing::info!("sessiongraph not initialized yet; waiting for first-run setup wizard");
            return;
        }
        let sg = Arc::clone(&self.sessiongraph);
        let sources = cfg.enabled_sources;
        tokio::task::spawn_blocking(move || {
            match sg.index(IndexRequest {
                sources: Some(sources),
                ..Default::default()
            }) {
                Ok(report) => {
                    tracing::info!(
                        added = report.added,
                        updated = report.updated,
                        skipped = report.skipped,
                        removed = report.removed,
                        sessions = report.sessions,
                        entries = report.entries,
                        elapsed_ms = report.elapsed_ms,
                        "sessiongraph background index complete"
                    );
                }
                Err(e) => {
                    tracing::warn!("sessiongraph background index failed: {e}");
                }
            }
        });
    }

    /// Starts an asynchronous SessionGraph sync/index job with streaming WebSocket progress.
    pub fn start_sessiongraph_sync(self: &Arc<Self>, req: SessionGraphSyncRequest) -> Result<String> {
        let registered = self.registered_sessiongraph_sources();
        let sources: Vec<String> = req
            .sources
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && registered.contains(s.as_str()))
            .collect();
        if sources.is_empty() {
            return Err(FlockError::InvalidRequest(
                "at least one supported source must be selected".to_string(),
            ));
        }

        if req.save_setup {
            let cfg = SessionGraphUserConfig {
                initialized: true,
                enabled_sources: sources.clone(),
                updated_at: now_unix_secs(),
            };
            self.save_sessiongraph_user_config(&cfg)?;
        }

        if self
            .sg_syncing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            for _ in 0..8 {
                if let Ok(guard) = self.sg_sync_state.try_read() {
                    if let Some(ref payload) = *guard {
                        return Ok(payload.run_id.clone());
                    }
                }
                std::thread::yield_now();
            }
            return Ok("sg-active".to_string());
        }

        let run_id = format!("sg-{}", Uuid::new_v4());
        let initial_payload = SessionGraphProgressPayload {
            run_id: run_id.clone(),
            phase: "discovering".to_string(),
            phase_progress: None,
            current_source: None,
            current_workspace: None,
            current_session_id: None,
            total_sessions: 0,
            processed_sessions: 0,
            entries_indexed: 0,
            elapsed_ms: 0,
            per_source: sources
                .iter()
                .map(|s| SessionGraphSourceProgress {
                    source: s.clone(),
                    discovered: 0,
                    processed: 0,
                    entries: 0,
                    status: "pending".to_string(),
                })
                .collect(),
            recent_items: Vec::new(),
            report: None,
            error: None,
        };
        if let Ok(mut guard) = self.sg_sync_state.try_write() {
            *guard = Some(initial_payload);
        }

        let state = Arc::clone(self);
        let run_id_clone = run_id.clone();
        let force = req.force;

        tokio::task::spawn_blocking(move || {
            let _guard = SyncingGuard(Arc::clone(&state.sg_syncing));
            let progress_buf = std::sync::Mutex::new((
                VecDeque::<String>::with_capacity(32),
                Option::<SessionGraphProgressPayload>::None,
            ));

            let result = state.sessiongraph.index_with_progress(
                IndexRequest {
                    force,
                    sources: Some(sources),
                    ..Default::default()
                },
                |prog: IndexProgress| {
                    let payload = {
                        let mut buf = progress_buf.lock().expect("progress_buf mutex");
                        let (recent_items, last_payload) = &mut *buf;
                        if let Some(item) = prog.recent_item {
                            if recent_items.back() != Some(&item) {
                                if recent_items.len() >= 32 {
                                    recent_items.pop_front();
                                }
                                recent_items.push_back(item);
                            }
                        }

                        let payload = SessionGraphProgressPayload {
                            run_id: run_id_clone.clone(),
                            phase: prog.phase,
                            phase_progress: prog.phase_progress,
                            current_source: prog.current_source,
                            current_workspace: prog.current_workspace,
                            current_session_id: prog.current_session_id,
                            total_sessions: prog.total_sessions,
                            processed_sessions: prog.processed_sessions,
                            entries_indexed: prog.entries_indexed,
                            elapsed_ms: prog.elapsed_ms,
                            per_source: prog
                                .per_source
                                .into_iter()
                                .map(|sp| SessionGraphSourceProgress {
                                    source: sp.source,
                                    discovered: sp.discovered,
                                    processed: sp.processed,
                                    entries: sp.entries,
                                    status: sp.status,
                                })
                                .collect(),
                            recent_items: recent_items.iter().cloned().collect(),
                            report: None,
                            error: None,
                        };
                        *last_payload = Some(payload.clone());
                        payload
                    };
                    if payload.phase != "done" {
                        *state.sg_sync_state.blocking_write() = Some(payload.clone());
                        state.broadcast_ui(WsUiEvent::SessionGraphProgress(payload));
                    }
                },
            );

            let (recent_items, last_payload) = progress_buf
                .into_inner()
                .unwrap_or_else(|e| e.into_inner());

            match result {
                Ok(report) => {
                    let mut done_payload = last_payload.unwrap_or_else(|| SessionGraphProgressPayload {
                        run_id: run_id_clone.clone(),
                        phase: "done".to_string(),
                        phase_progress: Some(100),
                        current_source: None,
                        current_workspace: None,
                        current_session_id: None,
                        total_sessions: report.discovered as usize,
                        processed_sessions: report.sessions as usize,
                        entries_indexed: report.entries as usize,
                        elapsed_ms: report.elapsed_ms,
                        per_source: Vec::new(),
                        recent_items: recent_items.into_iter().collect(),
                        report: None,
                        error: None,
                    });
                    done_payload.phase = "done".to_string();
                    done_payload.phase_progress = Some(100);
                    done_payload.current_source = None;
                    done_payload.current_workspace = None;
                    done_payload.current_session_id = None;
                    done_payload.elapsed_ms = report.elapsed_ms;
                    done_payload.report = serde_json::to_value(&report).ok();
                    done_payload.error = None;

                    *state.sg_sync_state.blocking_write() = Some(done_payload.clone());
                    state.sg_syncing.store(false, Ordering::SeqCst);
                    state.broadcast_ui(WsUiEvent::SessionGraphProgress(done_payload));
                }
                Err(err) => {
                    let mut err_payload = last_payload.unwrap_or_else(|| SessionGraphProgressPayload {
                        run_id: run_id_clone.clone(),
                        phase: "error".to_string(),
                        phase_progress: None,
                        current_source: None,
                        current_workspace: None,
                        current_session_id: None,
                        total_sessions: 0,
                        processed_sessions: 0,
                        entries_indexed: 0,
                        elapsed_ms: 0,
                        per_source: Vec::new(),
                        recent_items: recent_items.into_iter().collect(),
                        report: None,
                        error: None,
                    });
                    err_payload.phase = "error".to_string();
                    err_payload.report = None;
                    err_payload.error = Some(err.to_string());

                    *state.sg_sync_state.blocking_write() = Some(err_payload.clone());
                    state.sg_syncing.store(false, Ordering::SeqCst);
                    state.broadcast_ui(WsUiEvent::SessionGraphProgress(err_payload));
                }
            }
        });

        Ok(run_id)
    }

    pub fn record_active_room_peer_session(&self, room_id: &str, peer_id: &str, session_id: &str) {
        let rid = room_id.trim();
        let pid = peer_id.trim();
        let sid = session_id.trim();
        if rid.is_empty() || pid.is_empty() || sid.is_empty() || sid.starts_with("__new__:") {
            return;
        }
        let mut map = self
            .active_room_peer_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if map.len() > 512 && !map.contains_key(&(rid.to_string(), pid.to_string())) {
            if let Some(first_key) = map.keys().next().cloned() {
                map.remove(&first_key);
            }
        }
        map.insert((rid.to_string(), pid.to_string()), sid.to_string());
    }

    pub fn latest_active_room_peer_session(&self, room_id: &str, peer_id: &str) -> Option<String> {
        let map = self
            .active_room_peer_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(&(room_id.trim().to_string(), peer_id.trim().to_string()))
            .cloned()
    }

    pub fn broadcast_ui(&self, event: WsUiEvent) {
        if let WsUiEvent::StreamDelta(ref delta) = event
            && let Some(ref rid) = delta.room_id
        {
            self.record_active_room_peer_session(rid, &delta.peer_id, &delta.session_id);
        }
        let _ = self.ui_tx.send(event);
    }

    pub async fn is_peer_online(&self, peer: &PeerProfile) -> bool {
        if matches!(peer.endpoint, PeerEndpoint::CloudPull { .. }) {
            return self.federation.is_cloud_peer_online(&peer.id).await;
        }
        if matches!(peer.endpoint, PeerEndpoint::Remote { .. })
            || peer.harness_kind == HarnessKind::Remote
        {
            return self.federation.is_remote_peer_online(peer).await;
        }
        if let Some(adapter) = self.runtime_adapter(peer.harness_kind) {
            return adapter.is_online(peer).await;
        }
        self.ws_bus.is_connected(&peer.id).await
    }

    /// Returns `true` when `peer` currently supports active inbound push delivery (GUI hooks/WS or headless CLI).
    pub async fn can_peer_push_inbound(&self, peer: &PeerProfile) -> bool {
        if matches!(peer.endpoint, PeerEndpoint::CloudPull { .. }) {
            return false;
        }
        if matches!(peer.endpoint, PeerEndpoint::Remote { .. })
            || peer.harness_kind == HarnessKind::Remote
        {
            return self.federation.remote_peer_capabilities(peer).await.1;
        }
        if let Some(adapter) = self.runtime_adapter(peer.harness_kind) {
            return adapter.can_push_inbound(peer).await;
        }
        self.ws_bus.is_connected(&peer.id).await
    }

    pub(crate) async fn peer_inbound_capabilities(
        &self,
        peer: &PeerProfile,
    ) -> (InboundMode, bool, bool) {
        if matches!(peer.endpoint, PeerEndpoint::CloudPull { .. }) {
            return (InboundMode::PullInbox, false, true);
        }
        if matches!(peer.endpoint, PeerEndpoint::Remote { .. })
            || peer.harness_kind == HarnessKind::Remote
        {
            let (mode, can_push, supports_pull, _) =
                self.federation.remote_peer_capabilities(peer).await;
            return (mode, can_push, supports_pull);
        }
        let can_push = self.can_peer_push_inbound(peer).await;
        let supports_pull_inbox = self
            .runtime_adapter(peer.harness_kind)
            .map(|a| a.capabilities().supports_pull_inbox)
            .unwrap_or(true);
        let inbound_mode = if !can_push {
            InboundMode::PullInbox
        } else if peer.harness_kind == HarnessKind::DshDesktop {
            InboundMode::PushGui
        } else if peer.harness_kind == HarnessKind::Antigravity {
            let gui_live = peer.permissions.dispatch_preference == DispatchPreference::AppOnly
                || self.antigravity_adapter.registry().has_ls_entry().await
                || self.antigravity_adapter.registry().has_live_sessions().await
                || self.antigravity_adapter.sidecar().is_connected()
                || !self
                    .antigravity_adapter
                    .inbox()
                    .waiter_session_ids()
                    .await
                    .is_empty();
            if gui_live && peer.permissions.dispatch_preference != DispatchPreference::CliOnly {
                InboundMode::PushGui
            } else {
                InboundMode::PushCli
            }
        } else {
            InboundMode::PushCli
        };
        (inbound_mode, can_push, supports_pull_inbox)
    }

    async fn build_peer_summary(&self, profile: PeerProfile) -> Result<PeerStatusSummary> {
        let is_cloud = matches!(profile.endpoint, PeerEndpoint::CloudPull { .. });
        let is_remote = matches!(profile.endpoint, PeerEndpoint::Remote { .. });
        let online = self.is_peer_online(&profile).await;
        let (inbound_mode, can_push_inbound, supports_pull_inbox) =
            self.peer_inbound_capabilities(&profile).await;
        let (active_sessions, busy, busy_sessions, stalled_sessions, unacked_deliveries, last_poll_at) =
            if is_remote {
                let active = self.federation.remote_peer_capabilities(&profile).await.3;
                (active, false, 0, 0, 0, None)
            } else if is_cloud {
                let unacked = self.store.count_unacked_deliveries(Some(&profile.id))?;
                let last_poll = self.federation.cloud_peer_last_poll_at(&profile.id).await;
                (0, unacked > 0, 0, 0, unacked, last_poll)
            } else {
                let sessions = self.store.list_sessions(Some(&profile.id))?;
                let active = sessions
                    .iter()
                    .filter(|s| s.run_state != RunState::Offline)
                    .count();
                let busy_count = sessions
                    .iter()
                    .filter(|s| s.run_state == RunState::Busy)
                    .count();
                let stalled_count = sessions.iter().filter(|s| s.stalled).count();
                (active, busy_count > 0, busy_count, stalled_count, 0, None)
            };
        let queued_deliveries = self.store.count_queued_deliveries(Some(&profile.id))?;
        let remote_waiting_deliveries = self
            .store
            .count_remote_waiting_deliveries(Some(&profile.id))?;
        Ok(PeerStatusSummary {
            profile: redact_peer_profile(profile),
            online,
            active_sessions,
            queued_deliveries,
            inbound_mode,
            can_push_inbound,
            supports_pull_inbox,
            busy,
            unacked_deliveries,
            last_poll_at,
            busy_sessions,
            stalled_sessions,
            remote_waiting_deliveries,
        })
    }

    pub async fn build_peer_summaries(&self) -> Result<Vec<PeerStatusSummary>> {
        let peers = self.store.list_peers()?;
        let mut out = Vec::with_capacity(peers.len());
        for profile in peers {
            out.push(self.build_peer_summary(profile).await?);
        }
        Ok(out)
    }

    pub async fn broadcast_peer_update(&self, peer_id: &str) {
        if let Ok(Some(profile)) = self.store.get_peer(peer_id) {
            let is_remote = matches!(profile.endpoint, PeerEndpoint::Remote { .. });
            if let Ok(summary) = self.build_peer_summary(profile).await {
                self.broadcast_ui(WsUiEvent::PeerUpdated(summary));
                if !is_remote {
                    self.federation.notify_local_peers_changed();
                }
            }
        }
    }

    pub async fn send_rpc(
        &self,
        peer_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.ws_bus.send_rpc(peer_id, method, params, timeout).await
    }

    pub fn is_sleeping(&self) -> bool {
        self.sleeping.load(Ordering::Acquire)
    }

    pub fn idle_sleep_minutes(&self) -> u32 {
        self.idle_sleep_minutes.load(Ordering::Acquire)
    }

    pub fn set_idle_sleep_minutes(&self, minutes: u32) -> Result<SleepStatusPayload> {
        self.store.set_idle_sleep_minutes(minutes)?;
        self.idle_sleep_minutes.store(minutes, Ordering::Release);
        self.sleep_wake_notify.notify_waiters();
        let status = self.sleep_status();
        self.broadcast_ui(WsUiEvent::SleepChanged(status.clone()));
        Ok(status)
    }

    pub fn collect_sleep_blockers(&self) -> Vec<String> {
        let mut blockers = Vec::new();
        if self.active_waiters.load(Ordering::Acquire) > 0 {
            blockers.push("active_waiters".to_string());
        }
        let has_active_dispatch = self
            .active_goal_dispatches
            .lock()
            .map(|g| !g.is_empty())
            .unwrap_or(false);
        if has_active_dispatch || self.store.has_active_goals_or_tasks().unwrap_or(false) {
            blockers.push("running_goals".to_string());
        }
        let has_pending_deliveries = self.store.count_queued_deliveries(None).unwrap_or(0) > 0
            || self
                .store
                .earliest_active_cloud_lease_until()
                .ok()
                .flatten()
                .is_some();
        if has_pending_deliveries {
            blockers.push("pending_deliveries".to_string());
        }
        let has_busy_session = self
            .store
            .list_sessions(None)
            .map(|list| list.into_iter().any(|s| s.run_state == RunState::Busy))
            .unwrap_or(false);
        if has_busy_session {
            blockers.push("busy_sessions".to_string());
        }
        blockers
    }

    pub fn sleep_status(&self) -> SleepStatusPayload {
        let sleeping = self.is_sleeping();
        let since = self.sleeping_since_ms.load(Ordering::Acquire);
        SleepStatusPayload {
            sleeping,
            idle_sleep_minutes: self.idle_sleep_minutes(),
            last_activity_at: self.last_activity_ms.load(Ordering::Acquire),
            sleeping_since: (sleeping && since > 0).then_some(since),
            active_blockers: self.collect_sleep_blockers(),
        }
    }

    /// Updates last-activity timestamp and transparently wakes the daemon if sleeping.
    pub async fn touch_activity(self: &Arc<Self>) {
        self.last_activity_ms.store(now_unix_ms(), Ordering::Release);
        if !self.sleeping.load(Ordering::Acquire) {
            return;
        }
        let _ = self.wake_from_sleep().await;
    }

    /// Enters deep sleep: stops `flock-iroh-gateway`, drops federation links, disconnects all
    /// managed MCP servers, parks background workers, and truncates SQLite WAL files.
    pub async fn enter_sleep(self: &Arc<Self>, force: bool) -> Result<SleepStatusPayload> {
        let _guard = self.sleep_transition_lock.lock().await;
        if self.is_sleeping() {
            return Ok(self.sleep_status());
        }
        if !force {
            let blockers = self.collect_sleep_blockers();
            if !blockers.is_empty() {
                return Err(FlockError::InvalidRequest(format!(
                    "cannot sleep while active: {}",
                    blockers.join(", ")
                )));
            }
        }
        let now = now_unix_ms();
        self.sleeping_since_ms.store(now, Ordering::Release);
        self.sleeping.store(true, Ordering::Release);
        self.sleep_wake_notify.notify_waiters();
        let status = self.sleep_status();
        self.broadcast_ui(WsUiEvent::SleepChanged(status.clone()));

        self.federation.suspend_for_sleep(self).await;
        self.mcp_hub.disconnect_all().await;

        let store = self.store.clone();
        let cmd_store = self.command_log_store.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = store.checkpoint_wal_truncate();
            cmd_store.checkpoint_wal_truncate();
        })
        .await;

        tracing::info!(force, "flockd entered deep sleep");
        Ok(status)
    }

    /// Wakes the daemon from deep sleep and notifies all suspended workers and sidecars.
    pub async fn wake_from_sleep(self: &Arc<Self>) -> SleepStatusPayload {
        let _guard = self.sleep_transition_lock.lock().await;
        self.last_activity_ms.store(now_unix_ms(), Ordering::Release);
        if self.sleeping.swap(false, Ordering::AcqRel) {
            self.sleeping_since_ms.store(0, Ordering::Release);
            self.sleep_wake_notify.notify_waiters();
            self.federation.iroh.reconcile_notifier().notify_one();
            self.federation.notify_supervisor();
            self.queue_notify.notify_one();
            self.goal_notify.notify_one();
            let status = self.sleep_status();
            self.broadcast_ui(WsUiEvent::SleepChanged(status.clone()));
            tracing::info!("flockd woke from deep sleep");
            return status;
        }
        self.sleep_status()
    }

    /// Builds peer summaries purely from SQLite without probing live adapters or sidecars.
    pub fn build_peer_summaries_passive(&self) -> Result<Vec<PeerStatusSummary>> {
        let peers = self.store.list_peers()?;
        let mut out = Vec::with_capacity(peers.len());
        for profile in peers {
            let is_cloud = matches!(profile.endpoint, PeerEndpoint::CloudPull { .. });
            let is_remote = matches!(profile.endpoint, PeerEndpoint::Remote { .. });
            let (inbound_mode, can_push_inbound, supports_pull_inbox) = if is_cloud {
                (InboundMode::PullInbox, false, true)
            } else if is_remote {
                (InboundMode::PushCli, false, false)
            } else {
                (InboundMode::PushCli, false, true)
            };
            let (active_sessions, busy, busy_sessions, stalled_sessions, unacked_deliveries) =
                if is_cloud {
                    let unacked = self.store.count_unacked_deliveries(Some(&profile.id))?;
                    (0, unacked > 0, 0, 0, unacked)
                } else if is_remote {
                    (0, false, 0, 0, 0)
                } else {
                    let sessions = self.store.list_sessions(Some(&profile.id))?;
                    let active = sessions
                        .iter()
                        .filter(|s| s.run_state != RunState::Offline)
                        .count();
                    let busy_count = sessions
                        .iter()
                        .filter(|s| s.run_state == RunState::Busy)
                        .count();
                    let stalled_count = sessions.iter().filter(|s| s.stalled).count();
                    (active, busy_count > 0, busy_count, stalled_count, 0)
                };
            let queued_deliveries = self.store.count_queued_deliveries(Some(&profile.id))?;
            let remote_waiting_deliveries = self
                .store
                .count_remote_waiting_deliveries(Some(&profile.id))?;
            out.push(PeerStatusSummary {
                profile: redact_peer_profile(profile),
                online: false,
                active_sessions,
                queued_deliveries,
                inbound_mode,
                can_push_inbound,
                supports_pull_inbox,
                busy,
                unacked_deliveries,
                last_poll_at: None,
                busy_sessions,
                stalled_sessions,
                remote_waiting_deliveries,
            });
        }
        Ok(out)
    }

    /// Lists sessions for `peer_id` applying `filter`. Delegates to a registered
    /// [`HarnessRuntimeAdapter`] when present (enriched with cached SessionGraph history).
    /// Coalesces concurrent requests per peer via single-flight and caches remote results for 15s.
    pub async fn list_sessions_filtered_for_peer(
        &self,
        peer_id: &str,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        let peer = self
            .store
            .resolve_peer(peer_id)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown peer '{peer_id}'")))?;
        let canonical_id = peer.id.clone();
        let is_remote = matches!(peer.endpoint, PeerEndpoint::Remote { .. });

        if is_remote
            && let Some(cached) = self.remote_sessions_cache.read().await.get(&canonical_id)
            && cached.0.elapsed() < Duration::from_secs(15)
        {
            return Ok(apply_session_filter(cached.1.clone(), filter));
        }

        let (tx, rx, is_leader) = {
            let mut inflight = self.sessions_inflight.lock().await;
            if let Some(existing_tx) = inflight.get(&canonical_id) {
                (None, Some(existing_tx.subscribe()), false)
            } else {
                let (tx, _rx) = tokio::sync::broadcast::channel(16);
                inflight.insert(canonical_id.clone(), tx.clone());
                (Some(tx), None, true)
            }
        };

        if !is_leader {
            let mut rx = rx.expect("follower has rx");
            match rx.recv().await {
                Ok(Ok(all)) => return Ok(apply_session_filter(all, filter)),
                Ok(Err(msg)) => return Err(FlockError::Internal(msg)),
                Err(_) => return Err(FlockError::Internal("session fetch cancelled".to_string())),
            }
        }

        let fetch_res: Result<Vec<SessionRef>> = if is_remote {
            let res = self
                .federation
                .list_remote_sessions(self, &peer, &SessionFilter::default())
                .await;
            if let Ok(ref rows) = res {
                self.remote_sessions_cache
                    .write()
                    .await
                    .insert(canonical_id.clone(), (Instant::now(), rows.clone()));
            }
            res
        } else if let Some(adapter) = self.runtime_adapter(peer.harness_kind) {
            match adapter
                .list_sessions(&peer, &SessionFilter::default())
                .await
            {
                Ok(live_sessions) => Ok(self
                    .enrich_sessions_with_sessiongraph(
                        &canonical_id,
                        peer.harness_kind,
                        live_sessions,
                    )
                    .await),
                Err(e) => Err(e),
            }
        } else {
            self.store
                .list_sessions_filtered(Some(&canonical_id), &SessionFilter::default())
        };

        {
            let mut inflight = self.sessions_inflight.lock().await;
            inflight.remove(&canonical_id);
        }
        if let Some(tx) = tx {
            match &fetch_res {
                Ok(rows) => {
                    let _ = tx.send(Ok(rows.clone()));
                }
                Err(err) => {
                    let _ = tx.send(Err(err.to_string()));
                }
            }
        }

        fetch_res.map(|rows| apply_session_filter(rows, filter))
    }

    fn sessiongraph_db_stamp(&self) -> (Option<(SystemTime, u64)>, Option<(SystemTime, u64)>) {
        let db = self.sessiongraph.index_path();
        let wal = PathBuf::from(format!("{}-wal", db.display()));
        let meta = |p: &std::path::Path| {
            std::fs::metadata(p)
                .ok()
                .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()))
        };
        (meta(db), meta(&wal))
    }

    async fn enrich_sessions_with_sessiongraph(
        &self,
        peer_id: &str,
        harness_kind: HarnessKind,
        primary_sessions: Vec<SessionRef>,
    ) -> Vec<SessionRef> {
        let mut by_id: HashMap<String, SessionRef> =
            HashMap::with_capacity(primary_sessions.len());
        for s in primary_sessions {
            by_id.insert(s.session_id.clone(), s);
        }

        if let Some(sg_source) = sessiongraph_source_for_harness(harness_kind) {
            let stamp = self.sessiongraph_db_stamp();
            let cached_rows = self.sg_timeline_cache.lock().ok().and_then(|guard| {
                let (c_stamp, rows) = guard.get(sg_source)?;
                (*c_stamp == stamp).then(|| rows.clone())
            });

            let rows = if let Some(hit) = cached_rows {
                hit
            } else {
                let sg = Arc::clone(&self.sessiongraph);
                let source_owned = sg_source.to_string();
                let sg_rows = tokio::task::spawn_blocking(move || {
                    sg.query(SessionGraphQuery {
                        operation: Some("timeline".to_string()),
                        source: Some(source_owned),
                        limit: Some(200),
                        ..Default::default()
                    })
                })
                .await;

                let mut parsed_rows = Vec::new();
                if let Ok(Ok(val)) = sg_rows
                    && let Some(arr) = val.get("sessions").and_then(Value::as_array)
                {
                    for item in arr {
                        let Some(sid) = item
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let title = item
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let workspace = item
                            .get("workspace")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let raw_last_at =
                            item.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
                        let updated_at = normalize_timestamp_secs(raw_last_at);
                        parsed_rows.push(SessionRef {
                            peer_id: String::new(),
                            session_id: sid.to_string(),
                            title,
                            workspace_path: workspace,
                            run_state: RunState::Offline,
                            updated_at,
                            summary: None,
                        
                            stalled: false,
                            busy_since: None,
                        });
                    }
                }
                if let Ok(mut guard) = self.sg_timeline_cache.lock() {
                    guard.insert(sg_source.to_string(), (stamp, parsed_rows.clone()));
                }
                parsed_rows
            };

            for item in rows {
                if let Some(existing) = by_id.get_mut(&item.session_id) {
                    if existing.title.is_none() {
                        existing.title = item.title;
                    }
                    if existing.workspace_path.is_none() {
                        existing.workspace_path = item.workspace_path;
                    }
                    if item.updated_at > existing.updated_at {
                        existing.updated_at = item.updated_at;
                    }
                } else {
                    by_id.insert(
                        item.session_id.clone(),
                        SessionRef {
                            peer_id: peer_id.to_string(),
                            session_id: item.session_id,
                            title: item.title,
                            workspace_path: item.workspace_path,
                            run_state: RunState::Offline,
                            updated_at: item.updated_at,
                            summary: None,
                        
                            stalled: false,
                            busy_since: None,
                        },
                    );
                }
            }
        }

        let mut merged: Vec<SessionRef> = by_id.into_values().collect();
        merged.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        merged
    }

    /// Lists known non-scratch workspaces for `peer_id` by combining `sessions` and
    /// SessionGraph's `workspaces` operation (which includes registered IDE projects).
    pub async fn list_known_workspaces_for_peer(
        &self,
        peer_id: &str,
        sessions: &[SessionRef],
        limit: usize,
    ) -> Vec<Value> {
        let mut by_key: HashMap<String, Value> = HashMap::new();
        let norm_key = |p: &str| {
            let t = p.trim().replace('\\', "/");
            let t = t.trim_end_matches('/');
            if cfg!(windows) {
                t.to_ascii_lowercase()
            } else {
                t.to_owned()
            }
        };

        let sg_source = self
            .store
            .get_peer(peer_id)
            .ok()
            .flatten()
            .and_then(|p| sessiongraph_source_for_harness(p.harness_kind));

        if let Some(source) = sg_source {
            let sg = Arc::clone(&self.sessiongraph);
            let src = source.to_string();
            let res = tokio::task::spawn_blocking(move || {
                sg.query(SessionGraphQuery {
                    operation: Some("workspaces".to_string()),
                    source: Some(src),
                    limit: Some(limit.max(1)),
                    ..SessionGraphQuery::default()
                })
            })
            .await;
            if let Ok(Ok(val)) = res
                && let Some(arr) = val.get("workspaces").and_then(Value::as_array)
            {
                for item in arr {
                    if let Some(ws) = item.get("workspace").and_then(Value::as_str) {
                        let trimmed = ws.trim();
                        if !trimmed.is_empty()
                            && !crate::queue::is_scratch_or_sentinel_workspace(trimmed)
                        {
                            by_key.insert(norm_key(trimmed), item.clone());
                        }
                    }
                }
            }
        }

        for s in sessions {
            if let Some(ws) = s.workspace_path.as_deref() {
                let trimmed = ws.trim();
                if !trimmed.is_empty() && !crate::queue::is_scratch_or_sentinel_workspace(trimmed) {
                    let key = norm_key(trimmed);
                    by_key.entry(key).or_insert_with(|| {
                        serde_json::json!({
                            "workspace": trimmed,
                            "sessions": 1,
                            "lastAt": s.updated_at.saturating_mul(1000),
                            "registered": false,
                        })
                    });
                }
            }
        }

        let mut out: Vec<Value> = by_key.into_values().collect();
        out.sort_by(|a, b| {
            let tb = b.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
            let ta = a.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
            tb.cmp(&ta)
        });
        out.truncate(limit);
        out
    }

    /// Resolves a session's working directory (`cwd`) from `flock-store` first,
    /// falling back to `SessionGraphEngine` metadata when available.
    pub async fn resolve_session_workspace(
        &self,
        peer_id: &str,
        session_id: &str,
    ) -> Option<String> {
        if let Ok(Some(stored)) = self.store.get_session(peer_id, session_id) {
            if let Some(wp) = stored
                .workspace_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(wp.to_string());
            }
        }

        let sg = Arc::clone(&self.sessiongraph);
        let sid = session_id.to_string();
        let res = tokio::task::spawn_blocking(move || {
            sg.query(SessionGraphQuery {
                operation: Some("session".to_string()),
                session_id: Some(sid),
                limit: Some(0),
                ..Default::default()
            })
        })
        .await
        .ok()?
        .ok()?;

        res.pointer("/session/workspace")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }
}

fn normalize_timestamp_secs(ts: i64) -> i64 {
    if ts > 10_000_000_000 {
        ts / 1000
    } else {
        ts
    }
}

fn apply_session_filter(sessions: Vec<SessionRef>, filter: &SessionFilter) -> Vec<SessionRef> {
    let wp_needle = filter
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase());
    let q_needle = filter
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let offset = filter.offset.unwrap_or(0);
    let limit = filter.limit.unwrap_or(25).clamp(1, 200);

    sessions
        .into_iter()
        .filter(|s| {
            if let Some(rs) = filter.run_state {
                if s.run_state != rs {
                    return false;
                }
            }
            if let Some(ref wp) = wp_needle {
                let matches_wp = s.workspace_path.as_deref().is_some_and(|w| {
                    let norm = w.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
                    norm.contains(wp)
                });
                if !matches_wp {
                    return false;
                }
            }
            if let Some(ref q) = q_needle {
                let matches_q = s.session_id.to_ascii_lowercase().contains(q)
                    || s.title
                        .as_deref()
                        .is_some_and(|t| t.to_ascii_lowercase().contains(q))
                    || s.summary
                        .as_deref()
                        .is_some_and(|m| m.to_ascii_lowercase().contains(q))
                    || s.workspace_path
                        .as_deref()
                        .is_some_and(|w| w.to_ascii_lowercase().contains(q));
                if !matches_q {
                    return false;
                }
            }
            true
        })
        .skip(offset)
        .take(limit)
        .collect()
}
