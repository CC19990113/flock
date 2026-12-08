use crate::cli_runner::{is_cli_harness, sessiongraph_source_for_harness, CliRunner};
use crate::mcp_hub::McpHubRuntime;
pub use crate::ws::{AdapterHandle, RpcResult, WsAdapterBus};
use flock_adapter_antigravity::{
    AntigravityAssetProvider, AntigravityInstallerAdapter, AntigravityLayout,
    AntigravityRuntimeAdapter, AntigravitySessionScanner,
};
use flock_adapter_dsh::{
    DshAssetProvider, DshInstallerAdapter, DshLayout, DshRuntimeAdapter, DshSessionScanner,
};
use flock_assets::AssetPaths;
use flock_core::{
    now_unix_secs, sessiongraph_config_path, sessiongraph_db_path, ApplyResult,
    DispatchPreference, DoctorReport, FlockError, HarnessDetection, HarnessKind,
    HarnessRuntimeAdapter, HarnessTarget, PeerProfile, PeerStatusSummary, Result, RunState,
    SessionFilter, SessionGraphProgressPayload, SessionGraphSourceProgress,
    SessionGraphSyncRequest, SessionGraphUserConfig, SessionRef, WsAdapterTransport, WsUiEvent,
};
use flock_installer::{InstallerAdapterRegistry, InstallerPaths};
use flock_sessiongraph::{
    IndexProgress, IndexRequest, SessionGraphConfig, SessionGraphEngine, SessionGraphQuery,
};
use flock_store::FlockStore;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, Notify, RwLock};
use uuid::Uuid;

/// Abstraction over `flock-installer` so hub routes are testable and clean.
pub trait HarnessManager: Send + Sync {
    fn detect(&self) -> Result<Vec<HarnessDetection>>;
    fn apply(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult>;
    fn rollback(&self, target: HarnessTarget, dry_run: bool) -> Result<ApplyResult>;
    fn doctor(&self) -> Result<DoctorReport>;
}

/// Builds the default [`InstallerAdapterRegistry`] with built-in adapters plus the
/// first-class Antigravity and DSH installer adapters.
pub fn default_installer_registry() -> InstallerAdapterRegistry {
    let mut registry = InstallerAdapterRegistry::with_builtins();
    registry.register(Box::new(AntigravityInstallerAdapter::new()));
    registry.register(Box::new(DshInstallerAdapter::new()));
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

pub struct HubState {
    pub store: FlockStore,
    pub started_at: Instant,
    pub http_client: reqwest::Client,
    pub ui_tx: broadcast::Sender<WsUiEvent>,
    pub ws_bus: Arc<WsAdapterBus>,
    pub runtime_adapters: HashMap<HarnessKind, Arc<dyn HarnessRuntimeAdapter>>,
    antigravity_adapter: Arc<AntigravityRuntimeAdapter>,
    dsh_adapter: Arc<DshRuntimeAdapter>,
    pub cli_runner: Arc<CliRunner>,
    pub queue_notify: Arc<Notify>,
    pub harness_manager: Arc<dyn HarnessManager>,
    pub auth_token: Option<String>,
    pub sessiongraph: Arc<SessionGraphEngine>,
    pub sessiongraph_config_path: PathBuf,
    pub sg_sync_state: Arc<RwLock<Option<SessionGraphProgressPayload>>>,
    pub sg_syncing: Arc<AtomicBool>,
    pub asset_paths: AssetPaths,
    pub mcp_hub: Arc<McpHubRuntime>,
}

/// Builds a [`SessionGraphEngine`] with first-class Antigravity and DSH scanners registered.
pub fn new_sessiongraph_engine(cfg: SessionGraphConfig) -> Arc<SessionGraphEngine> {
    let mut engine = SessionGraphEngine::new(cfg);
    engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));
    engine.replace_scanner(Box::new(DshSessionScanner::new()));
    Arc::new(engine)
}

fn new_sessiongraph_engine_with_dsh_layout(
    cfg: SessionGraphConfig,
    dsh_layout: DshLayout,
) -> Arc<SessionGraphEngine> {
    let mut engine = SessionGraphEngine::new(cfg);
    engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));
    engine.replace_scanner(Box::new(DshSessionScanner::with_layout(dsh_layout)));
    Arc::new(engine)
}

fn isolated_test_sessiongraph() -> Arc<SessionGraphEngine> {
    let id = Uuid::new_v4();
    let path = std::env::temp_dir().join(format!("flock-sg-test-{id}.db"));
    let sandbox_home = std::env::temp_dir().join(format!("flock-sg-home-{id}"));
    let dsh_layout = DshLayout::from_roots(sandbox_home.clone(), sandbox_home.join(".dsh"));
    new_sessiongraph_engine_with_dsh_layout(SessionGraphConfig::isolated(path), dsh_layout)
}

fn isolated_test_sg_config_path() -> PathBuf {
    std::env::temp_dir().join(format!("flock-sg-cfg-test-{}.json", Uuid::new_v4()))
}

fn isolated_test_asset_paths() -> AssetPaths {
    let root = std::env::temp_dir().join(format!("flock-assets-test-{}", Uuid::new_v4()));
    let home = root.join("home");
    AssetPaths::for_sandbox(
        home.clone(),
        home.join(".config").join("flock"),
        home.join(".dsh"),
        home.join(".gemini"),
        root.join("repo"),
    )
    .with_provider(Arc::new(AntigravityAssetProvider::new()))
    .with_provider(Arc::new(DshAssetProvider::new()))
}

struct SyncingGuard(Arc<AtomicBool>);

impl Drop for SyncingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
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

    /// Creates a [`HubState`] with an explicit Bearer auth token and isolated SessionGraph engine.
    pub fn with_auth_token(store: FlockStore, auth_token: Option<String>) -> Arc<Self> {
        Self::with_options(
            store,
            auth_token,
            isolated_test_sessiongraph(),
            isolated_test_sg_config_path(),
            Arc::new(LiveHarnessManager),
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

    /// Creates a [`HubState`] with a custom [`CliRunner`] (useful for deterministic tests).
    pub fn with_cli_runner(store: FlockStore, cli_runner: Arc<CliRunner>) -> Arc<Self> {
        Self::with_all_options(
            store,
            None,
            isolated_test_sessiongraph(),
            isolated_test_sg_config_path(),
            Arc::new(LiveHarnessManager),
            cli_runner,
        )
    }

    /// Creates a [`HubState`] with custom [`SessionGraphEngine`] and [`CliRunner`] (useful for tests).
    pub fn with_sessiongraph_and_cli_runner(
        store: FlockStore,
        sessiongraph: Arc<SessionGraphEngine>,
        cli_runner: Arc<CliRunner>,
    ) -> Arc<Self> {
        Self::with_all_options(
            store,
            None,
            sessiongraph,
            isolated_test_sg_config_path(),
            Arc::new(LiveHarnessManager),
            cli_runner,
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
            Arc::new(CliRunner::new()),
            isolated_test_asset_paths(),
            agy_adapter,
        )
    }

    /// Creates a production daemon [`HubState`] pointing SessionGraph at `sessiongraph_db_path()`
    /// and `sessiongraph_config_path()`.
    pub fn for_daemon(store: FlockStore, auth_token: Option<String>) -> Arc<Self> {
        let mut cfg = SessionGraphConfig::with_index_path(sessiongraph_db_path());
        cfg.num_threads = 2;
        let dsh_layout = DshLayout::from_env();
        Self::with_all_options_and_adapter(
            store,
            auth_token,
            new_sessiongraph_engine_with_dsh_layout(cfg, dsh_layout),
            sessiongraph_config_path(),
            Arc::new(LiveHarnessManager),
            Arc::new(CliRunner::new()),
            AssetPaths::from_env()
                .with_provider(Arc::new(AntigravityAssetProvider::new()))
                .with_provider(Arc::new(DshAssetProvider::new())),
            AntigravityRuntimeAdapter::new(),
        )
    }

    pub fn with_options(
        store: FlockStore,
        auth_token: Option<String>,
        sessiongraph: Arc<SessionGraphEngine>,
        sessiongraph_config_path: PathBuf,
        harness_manager: Arc<dyn HarnessManager>,
    ) -> Arc<Self> {
        Self::with_all_options(
            store,
            auth_token,
            sessiongraph,
            sessiongraph_config_path,
            harness_manager,
            Arc::new(CliRunner::new()),
        )
    }

    pub fn with_all_options(
        store: FlockStore,
        auth_token: Option<String>,
        sessiongraph: Arc<SessionGraphEngine>,
        sessiongraph_config_path: PathBuf,
        harness_manager: Arc<dyn HarnessManager>,
        cli_runner: Arc<CliRunner>,
    ) -> Arc<Self> {
        Self::with_all_options_and_assets(
            store,
            auth_token,
            sessiongraph,
            sessiongraph_config_path,
            harness_manager,
            cli_runner,
            isolated_test_asset_paths(),
        )
    }

    pub fn with_all_options_and_assets(
        store: FlockStore,
        auth_token: Option<String>,
        sessiongraph: Arc<SessionGraphEngine>,
        sessiongraph_config_path: PathBuf,
        harness_manager: Arc<dyn HarnessManager>,
        cli_runner: Arc<CliRunner>,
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
            cli_runner,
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
        cli_runner: Arc<CliRunner>,
        mut asset_paths: AssetPaths,
        agy_adapter: AntigravityRuntimeAdapter,
    ) -> Arc<Self> {
        if asset_paths.provider_for("antigravity").is_none() {
            asset_paths.register_provider(Arc::new(AntigravityAssetProvider::new()));
        }
        if asset_paths.provider_for("dsh").is_none() {
            asset_paths.register_provider(Arc::new(DshAssetProvider::new()));
        }
        let (ui_tx, _) = broadcast::channel(512);
        let http_client = reqwest::Client::new();
        let queue_notify = Arc::new(Notify::new());
        let ws_bus = Arc::new(WsAdapterBus::new());
        let antigravity_adapter = Arc::new(
            agy_adapter
                .with_store(store.clone())
                .with_ui_tx(ui_tx.clone())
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
        let mcp_hub = McpHubRuntime::new(asset_paths.clone(), http_client.clone());
        Arc::new(Self {
            store,
            started_at: Instant::now(),
            http_client,
            ui_tx,
            ws_bus,
            runtime_adapters,
            antigravity_adapter,
            dsh_adapter,
            cli_runner,
            queue_notify,
            harness_manager,
            auth_token,
            sessiongraph,
            sessiongraph_config_path,
            sg_sync_state: Arc::new(RwLock::new(None)),
            sg_syncing: Arc::new(AtomicBool::new(false)),
            asset_paths,
            mcp_hub,
        })
    }

    /// Returns the registered [`HarnessRuntimeAdapter`] for `kind`, if any.
    pub fn runtime_adapter(&self, kind: HarnessKind) -> Option<Arc<dyn HarnessRuntimeAdapter>> {
        self.runtime_adapters.get(&kind).cloned()
    }

    /// Direct accessor for mounting `/api/v1/adapters/antigravity` routes and `flock_wait_inbox`.
    pub fn antigravity_adapter(&self) -> Arc<AntigravityRuntimeAdapter> {
        Arc::clone(&self.antigravity_adapter)
    }

    /// Direct accessor for the registered [`DshRuntimeAdapter`].
    pub fn dsh_adapter(&self) -> Arc<DshRuntimeAdapter> {
        Arc::clone(&self.dsh_adapter)
    }

    pub fn load_sessiongraph_user_config(&self) -> SessionGraphUserConfig {
        let Ok(raw) = std::fs::read_to_string(&self.sessiongraph_config_path) else {
            return SessionGraphUserConfig::default();
        };
        serde_json::from_str::<SessionGraphUserConfig>(&raw).unwrap_or_default()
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
        let sources: Vec<String> = req
            .sources
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if sources.is_empty() {
            return Err(FlockError::InvalidRequest(
                "at least one source must be selected".to_string(),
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

    pub fn broadcast_ui(&self, event: WsUiEvent) {
        let _ = self.ui_tx.send(event);
    }

    pub async fn is_peer_online(&self, peer: &PeerProfile) -> bool {
        if peer.harness_kind == HarnessKind::Remote {
            return true;
        }
        if let Some(adapter) = self.runtime_adapter(peer.harness_kind) {
            return adapter.is_online(peer).await;
        }
        let app_live = self.ws_bus.is_connected(&peer.id).await;
        let cli_avail = self.cli_runner.is_available(peer.harness_kind);
        match peer.permissions.dispatch_preference {
            DispatchPreference::AppFirst => app_live || cli_avail,
            DispatchPreference::AppOnly => app_live,
            DispatchPreference::CliOnly => cli_avail,
        }
    }

    pub async fn build_peer_summaries(&self) -> Result<Vec<PeerStatusSummary>> {
        let peers = self.store.list_peers()?;
        let mut out = Vec::with_capacity(peers.len());
        for profile in peers {
            let online = self.is_peer_online(&profile).await;
            let sessions = self.store.list_sessions(Some(&profile.id))?;
            let active_sessions = sessions
                .iter()
                .filter(|s| s.run_state != RunState::Offline)
                .count();
            let queued_deliveries = self.store.count_queued_deliveries(Some(&profile.id))?;
            out.push(PeerStatusSummary {
                profile,
                online,
                active_sessions,
                queued_deliveries,
            });
        }
        Ok(out)
    }

    pub async fn broadcast_peer_update(&self, peer_id: &str) {
        if let Ok(Some(profile)) = self.store.get_peer(peer_id) {
            let online = self.is_peer_online(&profile).await;
            let sessions = self
                .store
                .list_sessions(Some(&profile.id))
                .unwrap_or_default();
            let active_sessions = sessions
                .iter()
                .filter(|s| s.run_state != RunState::Offline)
                .count();
            let queued_deliveries = self
                .store
                .count_queued_deliveries(Some(&profile.id))
                .unwrap_or(0);
            self.broadcast_ui(WsUiEvent::PeerUpdated(PeerStatusSummary {
                profile,
                online,
                active_sessions,
                queued_deliveries,
            }));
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

    /// Lists sessions for `peer_id` applying `filter`. Delegates to a registered
    /// [`HarnessRuntimeAdapter`] when present (enriched with SessionGraph history), or merges
    /// live/stored sessions with SessionGraph history for CLI harnesses.
    pub async fn list_sessions_filtered_for_peer(
        &self,
        peer_id: &str,
        filter: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        let peer = self
            .store
            .get_peer(peer_id)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown peer '{peer_id}'")))?;

        if let Some(adapter) = self.runtime_adapter(peer.harness_kind) {
            let live_sessions = adapter
                .list_sessions(&peer, &SessionFilter::default())
                .await?;
            let merged = self
                .enrich_sessions_with_sessiongraph(peer_id, peer.harness_kind, live_sessions)
                .await;
            return Ok(apply_session_filter(merged, filter));
        }

        if !is_cli_harness(peer.harness_kind) {
            return self.store.list_sessions_filtered(Some(peer_id), filter);
        }

        let merged = self.merge_cli_sessions(peer_id, peer.harness_kind).await?;
        Ok(apply_session_filter(merged, filter))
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

            if let Ok(Ok(val)) = sg_rows {
                if let Some(arr) = val.get("sessions").and_then(Value::as_array) {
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

                        if let Some(existing) = by_id.get_mut(sid) {
                            if existing.title.is_none() {
                                existing.title = title;
                            }
                            if existing.workspace_path.is_none() {
                                existing.workspace_path = workspace;
                            }
                            if updated_at > existing.updated_at {
                                existing.updated_at = updated_at;
                            }
                        } else {
                            by_id.insert(
                                sid.to_string(),
                                SessionRef {
                                    peer_id: peer_id.to_string(),
                                    session_id: sid.to_string(),
                                    title,
                                    workspace_path: workspace,
                                    run_state: RunState::Offline,
                                    updated_at,
                                    summary: None,
                                },
                            );
                        }
                    }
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

    /// Selects a preferred existing CLI session for `SessionStrategy::Auto` when no room-local
    /// session affinity exists yet. For Codex, prefers threads matching `caller_workspace` first,
    /// then interactive / Desktop sessions over headless `codex_exec` runs so replies route back
    /// into visible Codex App threads without jumping across repositories.
    pub async fn find_preferred_cli_auto_session(
        &self,
        peer_id: &str,
        harness_kind: HarnessKind,
        caller_workspace: Option<&str>,
    ) -> Option<String> {
        if harness_kind != HarnessKind::Codex || !self.cli_runner.is_available(harness_kind) {
            return None;
        }

        let sg = Arc::clone(&self.sessiongraph);
        let sg_rows = tokio::task::spawn_blocking(move || {
            sg.query(SessionGraphQuery {
                operation: Some("timeline".to_string()),
                source: Some("codex".to_string()),
                limit: Some(50),
                ..Default::default()
            })
        })
        .await
        .ok()?
        .ok()?;

        let arr = sg_rows.get("sessions").and_then(Value::as_array)?;
        let mut candidates: Vec<CodexSessionCandidate> = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(sid) = item
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let origin = item
                .get("origin")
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
            let raw_last_at = item.get("lastAt").and_then(Value::as_i64).unwrap_or(0);
            let updated_at = normalize_timestamp_secs(raw_last_at);
            candidates.push(CodexSessionCandidate {
                session_id: sid.to_string(),
                origin,
                workspace,
                updated_at,
            });
        }

        let busy_ids = self.cli_runner.busy_sessions_for_peer(peer_id);
        pick_preferred_codex_session(&candidates, &busy_ids, caller_workspace)
    }

    async fn merge_cli_sessions(
        &self,
        peer_id: &str,
        harness_kind: HarnessKind,
    ) -> Result<Vec<SessionRef>> {
        let stored = self.store.list_sessions(Some(peer_id))?;
        let cli_available = self.cli_runner.is_available(harness_kind);
        let busy_ids = self.cli_runner.busy_sessions_for_peer(peer_id);

        let mut by_id: HashMap<String, SessionRef> = HashMap::with_capacity(stored.len());
        for mut s in stored {
            if busy_ids.contains(&s.session_id) {
                s.run_state = RunState::Busy;
            }
            by_id.insert(s.session_id.clone(), s);
        }

        if let Some(sg_source) = sessiongraph_source_for_harness(harness_kind) {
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

            if let Ok(Ok(val)) = sg_rows {
                if let Some(arr) = val.get("sessions").and_then(Value::as_array) {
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
                        let raw_last_at = item
                            .get("lastAt")
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        let updated_at = normalize_timestamp_secs(raw_last_at);

                        if let Some(existing) = by_id.get_mut(sid) {
                            if existing.title.is_none() {
                                existing.title = title;
                            }
                            if existing.workspace_path.is_none() {
                                existing.workspace_path = workspace;
                            }
                            if updated_at > existing.updated_at {
                                existing.updated_at = updated_at;
                            }
                            if busy_ids.contains(sid) {
                                existing.run_state = RunState::Busy;
                            }
                        } else {
                            let run_state = if busy_ids.contains(sid) {
                                RunState::Busy
                            } else if cli_available {
                                RunState::Idle
                            } else {
                                RunState::Offline
                            };
                            by_id.insert(
                                sid.to_string(),
                                SessionRef {
                                    peer_id: peer_id.to_string(),
                                    session_id: sid.to_string(),
                                    title,
                                    workspace_path: workspace,
                                    run_state,
                                    updated_at,
                                    summary: None,
                                },
                            );
                        }
                    }
                }
            }
        }

        let mut merged: Vec<SessionRef> = by_id.into_values().collect();
        merged.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        Ok(merged)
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

pub(crate) fn normalize_workspace_for_compare(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    #[cfg(windows)]
    {
        let mut s = trimmed.replace('/', "\\");
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            s = rest.to_string();
        }
        while s.len() > 3 && s.ends_with('\\') {
            s.pop();
        }
        if s.len() == 2 && s.as_bytes()[1] == b':' {
            s.push('\\');
        }
        Some(s.to_lowercase())
    }
    #[cfg(not(windows))]
    {
        let mut s = trimmed.to_string();
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        Some(s)
    }
}

pub(crate) fn workspaces_match(a: &str, b: &str) -> bool {
    match (
        normalize_workspace_for_compare(a),
        normalize_workspace_for_compare(b),
    ) {
        (Some(na), Some(nb)) => na == nb,
        _ => false,
    }
}

#[derive(Debug, Clone)]
struct CodexSessionCandidate {
    session_id: String,
    origin: Option<String>,
    workspace: Option<String>,
    updated_at: i64,
}

fn is_interactive_codex_origin(origin: Option<&str>) -> bool {
    !origin.is_some_and(|o| o.trim().eq_ignore_ascii_case("codex_exec"))
}

fn pick_preferred_codex_session(
    candidates: &[CodexSessionCandidate],
    busy_ids: &HashSet<String>,
    caller_workspace: Option<&str>,
) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    let mut sorted = candidates.to_vec();
    sorted.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    if let Some(cw) = caller_workspace.map(str::trim).filter(|s| !s.is_empty()) {
        let same_ws = |c: &&CodexSessionCandidate| {
            c.workspace
                .as_deref()
                .is_some_and(|wp| workspaces_match(wp, cw))
        };
        if let Some(matched) = sorted
            .iter()
            .find(|c| {
                same_ws(c)
                    && is_interactive_codex_origin(c.origin.as_deref())
                    && !busy_ids.contains(&c.session_id)
            })
            .or_else(|| {
                sorted
                    .iter()
                    .find(|c| same_ws(c) && is_interactive_codex_origin(c.origin.as_deref()))
            })
            .or_else(|| {
                sorted
                    .iter()
                    .find(|c| same_ws(c) && !busy_ids.contains(&c.session_id))
            })
            .or_else(|| sorted.iter().find(|c| same_ws(c)))
        {
            return Some(matched.session_id.clone());
        }
    }

    sorted
        .iter()
        .find(|c| is_interactive_codex_origin(c.origin.as_deref()) && !busy_ids.contains(&c.session_id))
        .or_else(|| {
            sorted
                .iter()
                .find(|c| is_interactive_codex_origin(c.origin.as_deref()))
        })
        .or_else(|| sorted.iter().find(|c| !busy_ids.contains(&c.session_id)))
        .or_else(|| sorted.first())
        .map(|c| c.session_id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_codex_candidate(
        session_id: &str,
        origin: Option<&str>,
        workspace: Option<&str>,
        updated_at: i64,
    ) -> CodexSessionCandidate {
        CodexSessionCandidate {
            session_id: session_id.to_string(),
            origin: origin.map(str::to_string),
            workspace: workspace.map(str::to_string),
            updated_at,
        }
    }

    #[test]
    fn test_pick_preferred_codex_session_prefers_interactive_over_exec() {
        let empty_busy = HashSet::new();
        assert_eq!(pick_preferred_codex_session(&[], &empty_busy, None), None);

        // Even if a headless codex_exec session is newer, an interactive Desktop session wins.
        let candidates = vec![
            mk_codex_candidate("ses-exec-newer", Some("codex_exec"), None, 200),
            mk_codex_candidate("ses-desktop", Some("Codex Desktop"), None, 150),
        ];
        assert_eq!(
            pick_preferred_codex_session(&candidates, &empty_busy, None).as_deref(),
            Some("ses-desktop")
        );

        // Busy interactive session is skipped in favor of another idle interactive session.
        let candidates2 = vec![
            mk_codex_candidate("ses-desktop-busy", Some("Codex Desktop"), None, 300),
            mk_codex_candidate("ses-desktop-idle", Some("Codex Desktop"), None, 250),
            mk_codex_candidate("ses-exec-newest", Some("codex_exec"), None, 400),
        ];
        let mut busy = HashSet::new();
        busy.insert("ses-desktop-busy".to_string());
        assert_eq!(
            pick_preferred_codex_session(&candidates2, &busy, None).as_deref(),
            Some("ses-desktop-idle")
        );

        // Falls back to headless exec session if no interactive sessions exist.
        let exec_only = vec![
            mk_codex_candidate("ses-exec-1", Some("codex_exec"), None, 100),
            mk_codex_candidate("ses-exec-2", Some("codex_exec"), None, 200),
        ];
        assert_eq!(
            pick_preferred_codex_session(&exec_only, &empty_busy, None).as_deref(),
            Some("ses-exec-2")
        );
    }

    #[test]
    fn test_pick_preferred_codex_session_prefers_caller_workspace() {
        let mut busy = HashSet::new();
        busy.insert("ses-repo-a-busy".to_string());

        // 1. Same-workspace interactive session beats newer interactive session in another repo.
        let candidates = vec![
            mk_codex_candidate(
                "ses-repo-b-newer",
                Some("Codex Desktop"),
                Some("/tmp/repo-b"),
                500,
            ),
            mk_codex_candidate(
                "ses-repo-a-idle",
                Some("Codex Desktop"),
                Some("/tmp/repo-a"),
                200,
            ),
            mk_codex_candidate(
                "ses-repo-a-busy",
                Some("Codex Desktop"),
                Some("/tmp/repo-a"),
                300,
            ),
        ];
        assert_eq!(
            pick_preferred_codex_session(&candidates, &busy, Some("/tmp/repo-a/")).as_deref(),
            Some("ses-repo-a-idle")
        );

        // 2. When caller workspace has no match, fall back to global interactive session.
        assert_eq!(
            pick_preferred_codex_session(&candidates, &busy, Some("/tmp/repo-c")).as_deref(),
            Some("ses-repo-b-newer")
        );
    }
}
