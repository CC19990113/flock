use crate::modules::existing_data::detect_existing_data;
use crate::modules::installer::{
    binary_override, discover_binary, install_with_fallback_using, npm_executable,
    probe_binary_version, release_bin_path, uninstall_via_npm_with, verify_version,
};
use crate::modules::sidecar::{SidecarEndpoint, SidecarProcess, spawn_sidecar};
use crate::state::HubState;
use flock_core::{
    FlockError, ModuleActionRequest, ModuleActionResponse, ModuleId, ModuleInstallSource,
    ModuleRequiredPayload, ModuleStatusSnapshot, ModulesConfig, Result, WsUiEvent,
    load_modules_config, save_modules_config,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::SystemTime;
use tokio::sync::{Mutex as TokioMutex, RwLock, watch};

type CachedVersion = (PathBuf, Option<SystemTime>, Option<u64>, Option<String>);

enum InstallRequest {
    Managed(ModuleActionRequest),
    FederationRelease,
}

#[derive(Debug, Clone, Default)]
struct InstallState {
    installing: bool,
    progress: Option<u8>,
}

// One gate per module. The download runs outside the gate so disable/stop can
// invalidate it. Only the current generation may publish config or start a child.
#[derive(Default)]
struct Operation {
    generation: u64,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl Operation {
    fn require_idle(&self, id: ModuleId) -> Result<()> {
        if self.task.is_some() {
            return Err(FlockError::InvalidRequest(format!(
                "module '{id}' install/update is already in progress"
            )));
        }
        Ok(())
    }
}

/// Unified configuration, discovery, installation, and lifecycle manager for all
/// optional Flock modules (`worktree`, `memory`, `iroh`).
pub struct ModuleManager {
    flock_home: PathBuf,
    config_path: PathBuf,
    sessiongraph_db: PathBuf,
    http_client: reqwest::Client,
    npm: String,
    config: RwLock<ModulesConfig>,
    worktree_sidecar: RwLock<Option<SidecarProcess>>,
    worktree_started: watch::Sender<()>,
    tool_list_changed: watch::Sender<()>,
    memory_sidecar: RwLock<Option<SidecarProcess>>,
    operations: HashMap<ModuleId, TokioMutex<Operation>>,
    shutting_down: AtomicBool,
    iroh_state: OnceLock<Weak<HubState>>,
    install_states: RwLock<HashMap<ModuleId, InstallState>>,
    last_errors: RwLock<HashMap<ModuleId, String>>,
    cached_versions: RwLock<HashMap<ModuleId, CachedVersion>>,
}

impl ModuleManager {
    pub fn new(
        flock_home: PathBuf,
        sessiongraph_db: PathBuf,
        http_client: reqwest::Client,
    ) -> Self {
        let config_path = flock_home.join("modules.toml");
        let initial_cfg = load_modules_config(&config_path).unwrap_or_else(|err| {
            // Keep the hub available for repairs. Every mutation revalidates the file.
            tracing::error!(error = %err, "cannot load modules.toml; module changes blocked until repaired");
            ModulesConfig::default()
        });
        Self {
            flock_home,
            config_path,
            sessiongraph_db,
            http_client,
            npm: npm_executable(),
            config: RwLock::new(initial_cfg),
            worktree_sidecar: RwLock::new(None),
            worktree_started: watch::channel(()).0,
            tool_list_changed: watch::channel(()).0,
            memory_sidecar: RwLock::new(None),
            operations: ModuleId::ALL
                .into_iter()
                .map(|id| (id, TokioMutex::default()))
                .collect(),
            shutting_down: AtomicBool::new(false),
            iroh_state: OnceLock::new(),
            install_states: RwLock::new(HashMap::new()),
            last_errors: RwLock::new(HashMap::new()),
            cached_versions: RwLock::new(HashMap::new()),
        }
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn flock_home(&self) -> &Path {
        &self.flock_home
    }

    pub async fn config_snapshot(&self) -> ModulesConfig {
        self.config.read().await.clone()
    }

    pub async fn reload_config(&self) -> Result<ModulesConfig> {
        // Take gates in canonical order. No other action ever holds two.
        let mut guards = Vec::new();
        for id in ModuleId::ALL {
            guards.push((id, self.operations[&id].lock().await));
        }
        let loaded = load_modules_config(&self.config_path)?;
        let previous = std::mem::replace(&mut *self.config.write().await, loaded.clone());
        for (id, mut op) in guards {
            if !loaded.entry(id).enabled || previous.entry(id) != loaded.entry(id) {
                op.generation += 1;
            }
            if !loaded.entry(id).enabled {
                if id == ModuleId::Iroh {
                    if let Some(state) = self.iroh_state.get().and_then(Weak::upgrade) {
                        self.stop_module_locked(&state, id).await;
                    }
                } else {
                    self.stop_sidecar(id).await;
                }
            }
        }
        self.notify_tool_config_change(&previous, &loaded);
        Ok(loaded)
    }

    pub(crate) fn tool_list_changes(&self) -> watch::Receiver<()> {
        self.tool_list_changed.subscribe()
    }

    fn notify_tool_config_change(&self, old: &ModulesConfig, new: &ModulesConfig) {
        if [ModuleId::Memory, ModuleId::Worktree]
            .into_iter()
            .any(|id| old.entry(id).enabled != new.entry(id).enabled)
        {
            self.tool_list_changed.send_replace(());
        }
    }

    fn require_active(&self) -> Result<()> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(FlockError::InvalidRequest(
                "module manager is shutting down".into(),
            ));
        }
        Ok(())
    }

    // Always lock the module before Iroh's reconcile lock. Remember the owner
    // weakly so reload_config can also stop an on-demand federation process.
    pub(crate) async fn iroh_operation(&self, state: &Arc<HubState>) -> impl Drop + '_ {
        self.iroh_state.get_or_init(|| Arc::downgrade(state));
        self.operations[&ModuleId::Iroh].lock().await
    }

    pub(crate) fn iroh_allowed(&self) -> bool {
        // Pre-module federation installations have no modules.toml.
        !self.shutting_down.load(Ordering::Acquire)
            && match self.config_path.try_exists() {
                Ok(false) => true,
                Ok(true) => {
                    load_modules_config(&self.config_path).is_ok_and(|cfg| cfg.modules.iroh.enabled)
                }
                Err(_) => false,
            }
    }

    pub async fn is_module_enabled(&self, id: ModuleId) -> bool {
        self.config.read().await.entry(id).enabled
    }

    /// Clients can cache the tool list across sidecar startup and restarts.
    /// Check installation without probing or changing a running process.
    pub(crate) async fn is_module_discoverable(&self, id: ModuleId) -> bool {
        self.is_module_discoverable_with(id, discover_binary).await
    }

    async fn is_module_discoverable_with(
        &self,
        id: ModuleId,
        discover: impl FnOnce(
            ModuleId,
            &Path,
            &flock_core::ModuleEntryConfig,
        ) -> Option<super::installer::DiscoveredBinary>,
    ) -> bool {
        let entry = self.config.read().await.entry(id).clone();
        entry.enabled
            && !self.shutting_down.load(Ordering::Acquire)
            && discover(id, &self.flock_home, &entry).is_some()
    }

    pub async fn is_module_ready(&self, id: ModuleId) -> bool {
        match id {
            ModuleId::Worktree | ModuleId::Memory => self.sidecar_endpoint(id).await.is_some(),
            ModuleId::Iroh => match self.iroh_state.get().and_then(Weak::upgrade) {
                Some(state) => state.federation.iroh.is_running().await,
                None => false,
            },
        }
    }

    /// A start is a hint to check the live endpoint, never a cached health result.
    pub(crate) fn worktree_starts(&self) -> watch::Receiver<()> {
        self.worktree_started.subscribe()
    }

    pub async fn worktree_endpoint(&self) -> Option<SidecarEndpoint> {
        self.sidecar_endpoint(ModuleId::Worktree).await
    }

    pub async fn memory_endpoint(&self) -> Option<SidecarEndpoint> {
        self.sidecar_endpoint(ModuleId::Memory).await
    }

    fn sidecar_client(&self, id: ModuleId) -> Result<&reqwest::Client> {
        match id {
            ModuleId::Memory => crate::memory_v2::loopback_client(),
            _ => Ok(&self.http_client),
        }
    }

    pub async fn sidecar_endpoint(&self, id: ModuleId) -> Option<SidecarEndpoint> {
        let slot = match id {
            ModuleId::Worktree => &self.worktree_sidecar,
            ModuleId::Memory => &self.memory_sidecar,
            ModuleId::Iroh => return None,
        };
        let endpoint = slot.read().await.as_ref()?.endpoint.clone();
        // Never hold the process slot during network IO. A failed probe of the
        // old process must not evict a replacement that started in the meantime.
        let health = endpoint.check_health(self.sidecar_client(id).ok()?).await;
        let mut guard = slot.write().await;
        let proc = guard.as_mut()?;
        if proc.endpoint != endpoint {
            return None;
        }
        if proc.is_alive() && health.is_ok() {
            return Some(endpoint);
        }
        let failed = guard.take();
        drop(guard);
        self.tool_list_changed.send_replace(());
        let error = health
            .err()
            .map(|err| err.to_string())
            .unwrap_or_else(|| format!("{id} sidecar exited"));
        self.last_errors.write().await.insert(id, error);
        if let Some(proc) = failed {
            proc.stop().await;
        }
        None
    }

    /// Returns the live loopback sidecar endpoint or a structured HTTP 503 `ModuleRequired` error.
    pub async fn require_endpoint(&self, id: ModuleId) -> Result<SidecarEndpoint> {
        if let Some(ep) = self.sidecar_endpoint(id).await {
            return Ok(ep);
        }
        let cfg = self.config_snapshot().await;
        let entry = cfg.entry(id);
        let discovered = discover_binary(id, &self.flock_home, entry);
        let msg = if discovered.is_none() {
            format!("module '{}' is not installed", id.as_str())
        } else if !entry.enabled {
            format!("module '{}' is installed but disabled", id.as_str())
        } else {
            format!("module '{}' sidecar is not running", id.as_str())
        };
        Err(ModuleRequiredPayload::new(id, msg).into_error())
    }

    fn validated_config(&self, current: &ModulesConfig) -> Result<ModulesConfig> {
        let disk = load_modules_config(&self.config_path)?;
        if disk != *current {
            return Err(FlockError::InvalidRequest(
                "modules.toml changed; reload before editing".into(),
            ));
        }
        Ok(disk)
    }

    async fn save_entry_update(
        &self,
        id: ModuleId,
        f: impl FnOnce(&mut flock_core::ModuleEntryConfig),
    ) -> Result<ModulesConfig> {
        let mut cfg = self.config.write().await;
        // Re-read under the writer lock so a broken or externally edited file is
        // never replaced with startup defaults or a stale snapshot.
        let mut next = self.validated_config(&cfg)?;
        f(next.entry_mut(id));
        save_modules_config(&self.config_path, &next)?;
        self.notify_tool_config_change(&cfg, &next);
        *cfg = next.clone();
        Ok(next)
    }

    async fn cached_probe_version(&self, id: ModuleId, path: &Path) -> Option<String> {
        let (mtime, len) = match tokio::fs::metadata(path).await {
            Ok(m) => (m.modified().ok(), Some(m.len())),
            Err(_) => (None, None),
        };
        {
            let guard = self.cached_versions.read().await;
            if let Some((cp, cm, cl, cv)) = guard.get(&id)
                && cp == path
                && *cm == mtime
                && *cl == len
            {
                return cv.clone();
            }
        }
        let ver = probe_binary_version(path, &id.descriptor().binary_name).await;
        self.cached_versions
            .write()
            .await
            .insert(id, (path.to_path_buf(), mtime, len, ver.clone()));
        ver
    }

    /// Returns a live status snapshot for `id`.
    pub async fn status(&self, state: &HubState, id: ModuleId) -> ModuleStatusSnapshot {
        let install_state = self
            .install_states
            .read()
            .await
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let cfg = self.config_snapshot().await;
        let entry = cfg.entry(id);
        let discovered = discover_binary(id, &self.flock_home, entry);
        let existing = detect_existing_data(id, &self.flock_home, &state.store);

        if id == ModuleId::Iroh {
            let fed_cfg = state.federation.config_snapshot().await;
            let iroh_snap = state.federation.iroh.status_snapshot(&fed_cfg).await;
            let install_source = discovered
                .as_ref()
                .map(|d| d.source)
                .or(entry.install_source);
            return ModuleStatusSnapshot {
                id,
                descriptor: id.descriptor(),
                installed: iroh_snap.module_installed,
                enabled: entry.enabled,
                running: iroh_snap.online,
                install_source,
                binary_path: iroh_snap.module_path,
                version: iroh_snap.module_version,
                latest_version: iroh_snap.iroh_module_latest_version,
                update_available: iroh_snap.iroh_module_update_available,
                installing: iroh_snap.module_downloading,
                install_progress: iroh_snap.module_download_progress,
                last_error: iroh_snap.module_download_error.or(iroh_snap.error),
                existing_data_detected: existing.detected,
                existing_data_count: existing.detected.then_some(existing.count),
                port: None,
            };
        }

        let endpoint = self.sidecar_endpoint(id).await;
        let running = endpoint.is_some();
        let port = endpoint.as_ref().map(|e| e.port);
        let version = if let Some(v) = endpoint.as_ref().and_then(|e| e.version.clone()) {
            Some(v)
        } else if let Some(ref d) = discovered {
            self.cached_probe_version(id, &d.path).await
        } else {
            None
        };
        let last_error = self.last_errors.read().await.get(&id).cloned();

        ModuleStatusSnapshot {
            id,
            descriptor: id.descriptor(),
            installed: discovered.is_some(),
            enabled: entry.enabled,
            running,
            install_source: discovered
                .as_ref()
                .map(|d| d.source)
                .or(entry.install_source),
            binary_path: discovered.map(|d| d.path.to_string_lossy().to_string()),
            version,
            latest_version: None,
            update_available: false,
            installing: install_state.installing,
            install_progress: install_state.progress,
            last_error,
            existing_data_detected: existing.detected,
            existing_data_count: existing.detected.then_some(existing.count),
            port,
        }
    }

    /// Returns status snapshots for all known modules in canonical order.
    pub async fn list_statuses(&self, state: &HubState) -> Vec<ModuleStatusSnapshot> {
        let mut out = Vec::with_capacity(ModuleId::ALL.len());
        for id in ModuleId::ALL {
            out.push(self.status(state, id).await);
        }
        out
    }

    /// Starts `id` if installed and enabled (no-op if already running on the same binary).
    pub async fn start_module(&self, state: &Arc<HubState>, id: ModuleId) -> Result<()> {
        let op = self.operations[&id].lock().await;
        self.require_active()?;
        op.require_idle(id)?;
        let cfg = self.config_snapshot().await;
        if !cfg.entry(id).enabled {
            return Err(
                ModuleRequiredPayload::new(id, format!("module '{id}' is disabled")).into_error(),
            );
        }
        let discovered = discover_binary(id, &self.flock_home, cfg.entry(id)).ok_or_else(|| {
            ModuleRequiredPayload::new(id, format!("module '{id}' is not installed")).into_error()
        })?;
        self.start_module_locked(state, id, &discovered.path, None)
            .await
    }

    async fn start_module_locked(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        path: &Path,
        expected: Option<&str>,
    ) -> Result<()> {
        self.require_active()?;
        if id == ModuleId::Iroh {
            state.federation.notify_supervisor();
            return Ok(());
        }

        let client = self.sidecar_client(id)?;
        let slot = match id {
            ModuleId::Worktree => &self.worktree_sidecar,
            ModuleId::Memory => &self.memory_sidecar,
            ModuleId::Iroh => unreachable!(),
        };
        {
            let mut guard = slot.write().await;
            if let Some(proc) = guard.as_mut() {
                if proc.is_alive()
                    && proc.binary_path == path
                    && proc.endpoint.check_health(client).await.is_ok()
                {
                    return Ok(());
                }
                if let Some(old) = guard.take() {
                    self.tool_list_changed.send_replace(());
                    old.stop().await;
                }
            }
        }

        let sg_db = (id == ModuleId::Memory).then_some(self.sessiongraph_db.as_path());
        match spawn_sidecar(id, path, &self.flock_home, sg_db, client).await {
            Ok(proc) => {
                if let Some(expected) = expected
                    && proc.endpoint.version.as_deref() != Some(expected)
                {
                    proc.stop().await;
                    return Err(FlockError::Internal(format!(
                        "{id} sidecar did not report installed version {expected}"
                    )));
                }
                *slot.write().await = Some(proc);
                // list_tools also gates on readiness. A client may already have
                // refreshed while a newly enabled sidecar was still starting.
                self.tool_list_changed.send_replace(());
                if id == ModuleId::Worktree {
                    self.worktree_started.send_replace(());
                }
                self.last_errors.write().await.remove(&id);
                Ok(())
            }
            Err(err) => {
                self.last_errors.write().await.insert(id, err.to_string());
                Err(err)
            }
        }
    }

    /// Stops `id`'s sidecar process if running.
    pub async fn stop_module(&self, state: &Arc<HubState>, id: ModuleId) -> Result<()> {
        let mut op = self.operations[&id].lock().await;
        op.generation += 1;
        self.stop_module_locked(state, id).await;
        Ok(())
    }

    async fn stop_sidecar(&self, id: ModuleId) {
        let slot = match id {
            ModuleId::Worktree => &self.worktree_sidecar,
            ModuleId::Memory => &self.memory_sidecar,
            ModuleId::Iroh => return,
        };
        let proc = slot.write().await.take();
        if let Some(proc) = proc {
            if self.is_module_enabled(id).await {
                self.tool_list_changed.send_replace(());
            }
            proc.stop().await;
        }
    }

    async fn stop_module_locked(&self, state: &Arc<HubState>, id: ModuleId) {
        if id == ModuleId::Iroh {
            state
                .federation
                .iroh
                .shutdown_for_module_manager(state)
                .await;
        } else {
            self.stop_sidecar(id).await;
        }
    }

    /// Enables `id` in `modules.toml` and starts it if installed.
    pub async fn enable_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
    ) -> Result<ModuleStatusSnapshot> {
        self.enable_with_discovery(state, id, discover_binary).await
    }

    async fn enable_with_discovery(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        discover: impl FnOnce(
            ModuleId,
            &Path,
            &flock_core::ModuleEntryConfig,
        ) -> Option<super::installer::DiscoveredBinary>,
    ) -> Result<ModuleStatusSnapshot> {
        let op = self.operations[&id].lock().await;
        self.require_active()?;
        op.require_idle(id)?;
        let cfg = self.config_snapshot().await;
        let discovered = discover(id, &self.flock_home, cfg.entry(id)).ok_or_else(|| {
            ModuleRequiredPayload::new(
                id,
                format!("cannot enable module '{id}': binary is not installed"),
            )
            .into_error()
        })?;
        self.save_entry_update(id, |entry| {
            entry.enabled = true;
            entry.install_source.get_or_insert(discovered.source);
        })
        .await?;
        self.start_module_locked(state, id, &discovered.path, None)
            .await?;
        Ok(self.status(state, id).await)
    }

    /// Disables `id` in `modules.toml` and stops its running sidecar.
    pub async fn disable_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
    ) -> Result<ModuleStatusSnapshot> {
        let mut op = self.operations[&id].lock().await;
        self.save_entry_update(id, |entry| entry.enabled = false)
            .await?;
        op.generation += 1;
        self.stop_module_locked(state, id).await;
        Ok(self.status(state, id).await)
    }

    /// An already installed module keeps its explicit enablement.
    pub async fn install_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        req: ModuleActionRequest,
    ) -> Result<ModuleActionResponse> {
        self.spawn_install_or_update(state, id, InstallRequest::Managed(req), false)
            .await
    }

    /// An explicit request overrides the persisted managed source.
    pub async fn update_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        req: ModuleActionRequest,
    ) -> Result<ModuleActionResponse> {
        self.spawn_install_or_update(state, id, InstallRequest::Managed(req), true)
            .await
    }

    pub(crate) async fn install_iroh_release(
        &self,
        state: &Arc<HubState>,
        is_update: bool,
    ) -> Result<ModuleActionResponse> {
        self.spawn_install_or_update(
            state,
            ModuleId::Iroh,
            InstallRequest::FederationRelease,
            is_update,
        )
        .await
    }

    async fn spawn_install_or_update(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        request: InstallRequest,
        is_update: bool,
    ) -> Result<ModuleActionResponse> {
        let federation_release = matches!(request, InstallRequest::FederationRelease);
        let req = match request {
            InstallRequest::Managed(req) => req,
            InstallRequest::FederationRelease => ModuleActionRequest {
                source: Some(ModuleInstallSource::Release),
                version: None,
            },
        };
        if let Some(src) = req.source
            && !matches!(src, ModuleInstallSource::Npm | ModuleInstallSource::Release)
        {
            return Err(FlockError::InvalidRequest(format!(
                "unsupported install source '{src}' (expected 'npm' or 'release')"
            )));
        }

        let mut op = self.operations[&id].lock().await;
        self.require_active()?;
        op.require_idle(id)?;
        let cfg = self.validated_config(&*self.config.read().await)?;
        let entry = cfg.entry(id);
        let existing = discover_binary(id, &self.flock_home, entry);
        let installed = existing.is_some();
        let running = self.is_module_ready(id).await;
        let source = req.source.or(entry.install_source.filter(|source| {
            matches!(
                source,
                ModuleInstallSource::Release | ModuleInstallSource::Npm
            )
        }));
        if !is_update
            && let Some(binary) = existing.as_ref()
            && (source.is_none_or(|src| src == binary.source)
                || binary.source == ModuleInstallSource::Custom)
        {
            return Ok(ModuleActionResponse {
                id,
                installed,
                enabled: entry.enabled,
                running,
                installing: false,
                install_source: Some(binary.source),
                binary_path: Some(binary.path.to_string_lossy().into_owned()),
                version: self.cached_probe_version(id, &binary.path).await,
                message: format!("module '{id}' is already installed"),
            });
        }
        if entry
            .binary_path
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || binary_override(id).is_some()
        {
            return Err(FlockError::InvalidRequest(format!(
                "module '{id}' has a binary override; clear it before a managed install or update"
            )));
        }
        if federation_release
            && let Some(binary) = &existing
            && binary.path != state.federation.iroh.managed_binary_path()
        {
            return Err(FlockError::InvalidRequest(format!(
                "Iroh gateway at {} is not the managed release; it cannot be updated in place",
                binary.path.display()
            )));
        }
        let version = req.version.clone();
        let generation = op.generation;
        let previous_version = if federation_release && let Some(binary) = &existing {
            state
                .federation
                .iroh
                .probe_binary_version(&binary.path)
                .await
        } else {
            None
        };
        // Publish progress only after the last cancellable preparation. No
        // suspension between reserving the operation and handing it to the task.
        let preferred_tag = if id == ModuleId::Iroh {
            let tag = state.federation.iroh.begin_update().await?;
            state.broadcast_ui(WsUiEvent::FederationUpdated);
            tag
        } else {
            self.last_errors.write().await.remove(&id);
            self.install_states.write().await.insert(
                id,
                InstallState {
                    installing: true,
                    progress: Some(0),
                },
            );
            None
        };
        let st = Arc::clone(state);
        op.task = Some(tokio::spawn(async move {
            let mgr = &st.modules;
            let result = if federation_release {
                st.federation
                    .iroh
                    .install_release(&st, installed, preferred_tag.as_deref())
                    .await
                    .map(|path| (path, ModuleInstallSource::Release))
            } else {
                install_with_fallback_using(
                    &mgr.npm,
                    &mgr.http_client,
                    &mgr.flock_home,
                    id,
                    source,
                    version.as_deref(),
                    |pct| {
                        if id == ModuleId::Iroh {
                            st.federation.iroh.module_progress(pct);
                        } else if let Ok(mut states) = mgr.install_states.try_write()
                            && let Some(s) = states.get_mut(&id)
                        {
                            s.progress = Some(pct.min(99));
                        }
                    },
                )
                .await
            };

            let mut op = mgr.operations[&id].lock().await;
            let current = generation == op.generation && mgr.require_active().is_ok();
            mgr.cached_versions.write().await.remove(&id);
            if id == ModuleId::Iroh {
                st.federation.iroh.clear_cached_version().await;
            }
            let result = match result {
                Ok((path, source)) if current => {
                    mgr.finish_install(&st, id, &path, source, version.as_deref(), installed)
                        .await
                }
                Ok(_) => Ok(()),
                Err(err) => Err(err),
            };
            let progress = (current && result.is_ok()).then_some(100);
            if id == ModuleId::Iroh {
                st.federation
                    .iroh
                    .finish_module_action(&st, progress, result.err().map(|err| err.to_string()))
                    .await;
                if current {
                    st.federation.notify_supervisor();
                }
            } else {
                if let Err(err) = result {
                    tracing::warn!(module = %id, error = %err, "module install/update failed");
                    mgr.last_errors.write().await.insert(id, err.to_string());
                }
                mgr.install_states.write().await.insert(
                    id,
                    InstallState {
                        installing: false,
                        progress,
                    },
                );
            }
            op.task = None;
        }));

        let verb = if is_update { "updating" } else { "installing" };
        Ok(ModuleActionResponse {
            id,
            installed,
            enabled: entry.enabled,
            running,
            installing: true,
            install_source: source,
            binary_path: existing.map(|d| d.path.to_string_lossy().into_owned()),
            version: previous_version.or(req.version),
            message: format!("Started {verb} module '{id}'"),
        })
    }

    async fn finish_install(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        path: &Path,
        source: ModuleInstallSource,
        requested: Option<&str>,
        previously_installed: bool,
    ) -> Result<()> {
        let actual = verify_version(path, &id.descriptor().binary_name, requested).await?;
        let cfg = self
            .save_entry_update(id, |entry| {
                if !previously_installed {
                    entry.enabled = true;
                }
                entry.install_source = Some(source);
            })
            .await?;
        if id == ModuleId::Iroh {
            state.federation.iroh.clear_last_error().await;
        }
        self.stop_module_locked(state, id).await;
        if cfg.entry(id).enabled {
            self.start_module_locked(state, id, path, Some(&actual))
                .await?;
        }
        Ok(())
    }

    /// Stops `id`, removes Flock-managed npm and release artifacts, and disables it in `modules.toml`.
    pub async fn uninstall_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
    ) -> Result<ModuleActionResponse> {
        let op = self.operations[&id].lock().await;
        op.require_idle(id)?;
        self.validated_config(&*self.config.read().await)?;
        self.stop_module_locked(state, id).await;
        uninstall_via_npm_with(&self.npm, &self.flock_home, &id.descriptor().npm_package).await?;
        if id == ModuleId::Iroh {
            state.federation.iroh.clear_cached_version().await;
            state.federation.iroh.clear_last_error().await;
        }
        let release_bin = release_bin_path(&self.flock_home, id);
        if release_bin.is_file() {
            std::fs::remove_file(&release_bin).map_err(|e| {
                FlockError::Internal(format!(
                    "failed to remove module binary at {}: {e}",
                    release_bin.display()
                ))
            })?;
        }
        self.cached_versions.write().await.remove(&id);
        self.last_errors.write().await.remove(&id);
        if let Some(s) = self.install_states.write().await.get_mut(&id) {
            s.progress = None;
        }

        self.save_entry_update(id, |entry| {
            entry.enabled = false;
            entry.install_source = None;
        })
        .await?;

        let cfg = self.config_snapshot().await;
        if id == ModuleId::Iroh {
            state
                .federation
                .iroh
                .finish_module_action(state, None, None)
                .await;
        }
        let remaining = discover_binary(id, &self.flock_home, cfg.entry(id));
        Ok(ModuleActionResponse {
            id,
            installed: remaining.is_some(),
            enabled: false,
            running: false,
            installing: false,
            install_source: remaining.as_ref().map(|d| d.source),
            binary_path: remaining.map(|d| d.path.to_string_lossy().to_string()),
            version: None,
            message: format!("Uninstalled managed module '{}'", id.as_str()),
        })
    }

    /// Auto-starts all modules configured with `enabled = true` and `auto_start = true`.
    pub async fn reconcile_enabled(&self, state: &Arc<HubState>) {
        let cfg = self.config_snapshot().await;
        for id in ModuleId::ALL {
            let entry = cfg.entry(id);
            if entry.enabled
                && entry.auto_start
                && let Err(err) = self.start_module(state, id).await
            {
                tracing::warn!(module = %id, error = %err, "auto-start module failed");
            }
        }
    }

    /// Stops all managed sidecar processes (used during graceful shutdown or deep sleep).
    pub async fn shutdown_all(&self, state: &Arc<HubState>) {
        self.shutting_down.store(true, Ordering::Release);
        for id in ModuleId::ALL {
            let mut op = self.operations[&id].lock().await;
            op.generation += 1;
            if let Some(task) = op.task.take() {
                task.abort();
                let _ = task.await;
                self.install_states.write().await.remove(&id);
                if id == ModuleId::Iroh {
                    state
                        .federation
                        .iroh
                        .finish_module_action(state, None, None)
                        .await;
                }
            }
            self.stop_module_locked(state, id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::HubState;
    use flock_store::FlockStore;

    #[cfg(unix)]
    const WORKTREE_SIDECAR: &str = r#"#!/usr/bin/env python3
import http.server, json, pathlib, sys, threading, time

if "--version" in sys.argv:
    print("flock-worktree 0.4.0-beta.7")
    sys.exit(0)

token = sys.argv[sys.argv.index("--token") + 1]

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if pathlib.Path(__file__).with_name("hang").exists():
            time.sleep(20)
        if self.path == "/health" and self.headers.get("Authorization") == f"Bearer {token}":
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b'{"ok":true}')
        else:
            self.send_response(401)
            self.end_headers()
    def log_message(self, *a): pass

srv = http.server.HTTPServer(("127.0.0.1", 0), H)
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()
print(json.dumps({"type": "ready", "port": port, "version": "0.4.0-beta.7"}), flush=True)
sys.stdin.read()
srv.shutdown()
"#;

    #[cfg(unix)]
    impl ModuleManager {
        // Exercise the real spawn, health check and notification without config
        // changes or binary discovery on the developer's PATH.
        pub(crate) async fn start_mock_worktree(&self, state: &Arc<HubState>, dir: &Path) {
            use std::os::unix::fs::PermissionsExt;
            let bin = dir.join(ModuleId::Worktree.binary_filename());
            std::fs::write(&bin, WORKTREE_SIDECAR).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            self.start_module_locked(state, ModuleId::Worktree, &bin, None)
                .await
                .unwrap();
        }
    }

    #[cfg(unix)]
    fn npm_fixture() -> (tempfile::TempDir, Arc<HubState>) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let npm = dir.path().join("npm");
        std::fs::write(
            &npm,
            r#"#!/bin/sh
set -eu
[ "$1" = install ] || exit 7
cd "$3"
touch started
for n in $(seq 1000); do
  [ ! -e hold ] && break
  sleep 0.01
done
mkdir -p node_modules/@flock-hub/worktree/vendor
cp ../../candidate node_modules/@flock-hub/worktree/vendor/flock-worktree
"#,
        )
        .unwrap();
        std::fs::set_permissions(&npm, std::fs::Permissions::from_mode(0o755)).unwrap();
        let candidate = dir.path().join("candidate");
        std::fs::write(&candidate, "#!/bin/sh\necho flock-worktree 1.2.3\n").unwrap();
        std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old = release_bin_path(dir.path(), ModuleId::Worktree);
        std::fs::create_dir_all(old.parent().unwrap()).unwrap();
        std::fs::write(old, b"old").unwrap();
        let mut state = HubState::new(FlockStore::open_in_memory().unwrap());
        let mut mgr = ModuleManager::new(
            dir.path().into(),
            dir.path().join("sg.db"),
            reqwest::Client::new(),
        );
        mgr.npm = npm.to_string_lossy().into_owned();
        Arc::get_mut(&mut state).unwrap().modules = Arc::new(mgr);
        (dir, state)
    }

    #[cfg(unix)]
    async fn update_worktree(state: &Arc<HubState>) {
        state
            .modules
            .update_module(
                state,
                ModuleId::Worktree,
                ModuleActionRequest {
                    source: Some(ModuleInstallSource::Npm),
                    version: Some("1.2.3".into()),
                },
            )
            .await
            .unwrap();
    }

    #[cfg(unix)]
    async fn wait_for_update(state: &Arc<HubState>) -> ModuleStatusSnapshot {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let snap = state.modules.status(state, ModuleId::Worktree).await;
                if !snap.installing {
                    return snap;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_restarts_the_installed_binary_and_verifies_ready_version() {
        let (dir, state) = npm_fixture();
        std::fs::write(
            dir.path().join("candidate"),
            WORKTREE_SIDECAR.replace("0.4.0-beta.7", "1.2.3"),
        )
        .unwrap();
        let id = ModuleId::Worktree;
        state
            .modules
            .save_entry_update(id, |entry| {
                entry.enabled = true;
                entry.install_source = Some(ModuleInstallSource::Release);
            })
            .await
            .unwrap();
        update_worktree(&state).await;
        let snap = wait_for_update(&state).await;
        assert!(snap.enabled && snap.running, "{snap:?}");
        assert_eq!(snap.version.as_deref(), Some("1.2.3"));
        assert_eq!(snap.install_source, Some(ModuleInstallSource::Npm));
        let path = state
            .modules
            .worktree_sidecar
            .read()
            .await
            .as_ref()
            .unwrap()
            .binary_path
            .clone();
        assert_eq!(path.to_str(), snap.binary_path.as_deref());
        assert!(path.starts_with(crate::modules::npm_prefix_dir(dir.path())));
        state.modules.shutdown_all(&state).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn install_reports_config_failure_without_publishing_or_starting() {
        let (dir, state) = npm_fixture();
        let id = ModuleId::Worktree;
        std::fs::remove_file(release_bin_path(dir.path(), id)).unwrap();
        let prefix = crate::modules::npm_prefix_dir(dir.path());
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(prefix.join("hold"), "").unwrap();
        update_worktree(&state).await;
        let bad = "[modules.";
        std::fs::write(state.modules.config_path(), bad).unwrap();
        std::fs::remove_file(prefix.join("hold")).unwrap();
        let snap = wait_for_update(&state).await;
        assert!(!snap.enabled && !snap.running);
        assert_eq!(snap.install_progress, None);
        assert!(snap.last_error.unwrap().contains("failed to parse"));
        assert_eq!(
            std::fs::read_to_string(state.modules.config_path()).unwrap(),
            bad
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fresh_install_stops_a_child_reporting_the_wrong_version() {
        let (dir, state) = npm_fixture();
        std::fs::remove_file(release_bin_path(dir.path(), ModuleId::Worktree)).unwrap();
        let script = WORKTREE_SIDECAR.replacen("0.4.0-beta.7", "1.2.3", 1);
        std::fs::write(dir.path().join("candidate"), script).unwrap();
        update_worktree(&state).await;
        let snap = wait_for_update(&state).await;
        assert!(snap.enabled && !snap.running);
        assert_eq!(snap.install_progress, None);
        assert!(snap.last_error.unwrap().contains("installed version"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_preserves_disabled_and_reports_uninstall_failure() {
        let (_dir, state) = npm_fixture();
        update_worktree(&state).await;
        let snap = wait_for_update(&state).await;
        assert!(!snap.enabled && !snap.running, "{snap:?}");
        assert_eq!(snap.version.as_deref(), Some("1.2.3"));
        assert_eq!(snap.install_source, Some(ModuleInstallSource::Npm));
        assert_eq!(snap.last_error, None);
        let err = state
            .modules
            .uninstall_module(&state, ModuleId::Worktree)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("npm uninstall"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_cancels_pending_install_and_blocks_restart() {
        let (dir, state) = npm_fixture();
        let prefix = crate::modules::npm_prefix_dir(dir.path());
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(prefix.join("hold"), "").unwrap();
        update_worktree(&state).await;
        state.modules.shutdown_all(&state).await;
        let snap = wait_for_update(&state).await;
        assert!(!snap.enabled && !snap.running);
        assert!(!state.modules.config_path().exists());
        assert!(
            state
                .modules
                .enable_module(&state, ModuleId::Worktree)
                .await
                .is_err()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn disable_during_update_supersedes_completion() {
        let (dir, state) = npm_fixture();
        let mgr = &state.modules;
        let id = ModuleId::Worktree;
        mgr.save_entry_update(id, |entry| entry.enabled = true)
            .await
            .unwrap();
        let prefix = crate::modules::npm_prefix_dir(dir.path());
        std::fs::create_dir_all(&prefix).unwrap();
        std::fs::write(prefix.join("hold"), "").unwrap();
        update_worktree(&state).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !prefix.join("started").exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(mgr.uninstall_module(&state, id).await.is_err());
        mgr.disable_module(&state, id).await.unwrap();
        std::fs::remove_file(prefix.join("hold")).unwrap();
        let snap = wait_for_update(&state).await;
        assert!(!snap.enabled && !snap.running, "{snap:?}");
        assert!(
            !load_modules_config(mgr.config_path())
                .unwrap()
                .entry(id)
                .enabled
        );
    }

    #[tokio::test]
    async fn failed_module_save_does_not_publish_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = ModuleManager::new(
            dir.path().into(),
            dir.path().join("sg.db"),
            reqwest::Client::new(),
        );
        // The destination fits NAME_MAX but the atomic writer's sibling cannot.
        // This exercises a real write failure even for a privileged test runner.
        mgr.config_path = dir.path().join("x".repeat(250));
        assert!(load_modules_config(mgr.config_path()).is_ok());
        assert!(
            mgr.save_entry_update(ModuleId::Memory, |entry| entry.enabled = true)
                .await
                .is_err()
        );
        assert!(!mgr.is_module_enabled(ModuleId::Memory).await);
    }

    #[tokio::test]
    async fn malformed_module_config_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("modules.toml");
        let bad = "[modules.worktree";
        std::fs::write(&path, bad).unwrap();
        let mgr = ModuleManager::new(
            dir.path().into(),
            dir.path().join("sg.db"),
            reqwest::Client::new(),
        );
        assert!(
            mgr.save_entry_update(ModuleId::Memory, |entry| entry.enabled = true)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        assert!(!mgr.is_module_enabled(ModuleId::Memory).await);
    }

    #[tokio::test]
    async fn module_manager_defaults_disabled_and_requires_install_before_enable() {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let state = HubState::new(store);
        let mgr = ModuleManager::new(
            dir.path().to_path_buf(),
            dir.path().join("sessiongraph.db"),
            reqwest::Client::new(),
        );

        assert!(!mgr.is_module_enabled(ModuleId::Worktree).await);
        assert!(!mgr.is_module_ready(ModuleId::Worktree).await);
        let err = mgr.require_endpoint(ModuleId::Worktree).await.unwrap_err();
        assert!(
            matches!(err, FlockError::ModuleRequired { ref module, .. } if module == "worktree")
        );

        // Cargo adds target/debug to PATH, which may contain a real sidecar.
        let enable_err = mgr
            .enable_with_discovery(&state, ModuleId::Memory, |id, home, cfg| {
                crate::modules::installer::discover_binary_with_env(id, home, cfg, None, None, &[])
            })
            .await
            .unwrap_err();
        assert!(
            matches!(enable_err, FlockError::ModuleRequired { ref module, .. } if module == "memory")
        );

        let list = mgr.list_statuses(&state).await;
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, ModuleId::Worktree);
        assert_eq!(list[1].id, ModuleId::Memory);
        assert_eq!(list[2].id, ModuleId::Iroh);

        // A stale enabled flag alone cannot advertise an uninstalled module.
        let mut cfg = mgr.config_snapshot().await;
        cfg.modules.memory.enabled = true;
        save_modules_config(mgr.config_path(), &cfg).unwrap();
        mgr.reload_config().await.unwrap();
        assert!(
            !mgr.is_module_discoverable_with(ModuleId::Memory, |id, home, cfg| {
                crate::modules::installer::discover_binary_with_env(id, home, cfg, None, None, &[])
            })
            .await
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn module_manager_enable_start_disable_and_status_with_mock_sidecar() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let flock_home = dir.path().join("flock");
        let bin_dir = flock_home.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let mock_bin = bin_dir.join(ModuleId::Worktree.binary_filename());
        std::fs::write(&mock_bin, WORKTREE_SIDECAR).unwrap();
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = FlockStore::open_in_memory().unwrap();
        let mut asset_paths = flock_assets::AssetPaths::for_sandbox(
            dir.path().to_path_buf(),
            flock_home.clone(),
            dir.path().join(".dsh"),
            dir.path().join(".gemini"),
            dir.path().join("repo"),
        );
        let agy_adapter = crate::state::isolated_antigravity(&asset_paths);
        let state = HubState::with_all_options_and_adapter(
            store,
            None,
            crate::new_sessiongraph_engine(flock_sessiongraph::SessionGraphConfig::isolated(
                dir.path().join("sg.db"),
            )),
            dir.path().join("sg.json"),
            Arc::new(crate::LiveHarnessManager),
            std::mem::replace(
                &mut asset_paths,
                flock_assets::AssetPaths::for_sandbox(
                    dir.path().to_path_buf(),
                    flock_home.clone(),
                    dir.path().join(".dsh"),
                    dir.path().join(".gemini"),
                    dir.path().join("repo"),
                ),
            ),
            agy_adapter,
        );

        let snap = state
            .modules
            .enable_module(&state, ModuleId::Worktree)
            .await
            .unwrap();
        assert!(snap.installed);
        assert!(snap.enabled);
        assert!(snap.running);
        assert!(snap.port.is_some());
        assert_eq!(snap.version.as_deref(), Some("0.4.0-beta.7"));
        assert!(state.modules.is_module_enabled(ModuleId::Worktree).await);
        assert!(state.modules.is_module_ready(ModuleId::Worktree).await);
        assert!(state.modules.worktree_endpoint().await.is_some());

        let persisted = load_modules_config(state.modules.config_path()).unwrap();
        assert!(persisted.modules.worktree.enabled);

        let off = state
            .modules
            .disable_module(&state, ModuleId::Worktree)
            .await
            .unwrap();
        assert!(!off.enabled);
        assert!(!off.running);
        assert!(state.modules.worktree_endpoint().await.is_none());

        state
            .modules
            .enable_module(&state, ModuleId::Worktree)
            .await
            .unwrap();
        save_modules_config(state.modules.config_path(), &ModulesConfig::default()).unwrap();
        state.modules.reload_config().await.unwrap();
        assert!(state.modules.worktree_sidecar.read().await.is_none());

        state
            .modules
            .enable_module(&state, ModuleId::Worktree)
            .await
            .unwrap();
        std::fs::write(bin_dir.join("hang"), "").unwrap();
        let ready = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            state.modules.is_module_ready(ModuleId::Worktree),
        )
        .await
        .expect("health check must be bounded");
        assert!(!ready, "a hung child is not healthy");
        assert!(state.modules.worktree_sidecar.read().await.is_none());
    }

    #[tokio::test]
    async fn modules_http_routes_auth_and_503_contract() {
        use axum::http::StatusCode;
        use tokio::net::TcpListener;

        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let asset_paths = flock_assets::AssetPaths::for_sandbox(
            dir.path().to_path_buf(),
            dir.path().join("flock"),
            dir.path().join(".dsh"),
            dir.path().join(".gemini"),
            dir.path().join("repo"),
        );
        let agy_adapter = crate::state::isolated_antigravity(&asset_paths);
        let state = HubState::with_all_options_and_tokens(
            store,
            Some("test-peer".to_string()),
            Some("test-admin".to_string()),
            0,
            crate::new_sessiongraph_engine(flock_sessiongraph::SessionGraphConfig::isolated(
                dir.path().join("sg.db"),
            )),
            dir.path().join("sg.json"),
            Arc::new(crate::LiveHarnessManager),
            asset_paths,
            agy_adapter,
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::build_router(state);
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let client = reqwest::Client::new();
        // Normal auth can list and get module snapshots.
        let list_resp = client
            .get(format!("http://{addr}/api/v1/modules"))
            .bearer_auth("test-peer")
            .send()
            .await
            .unwrap();
        assert_eq!(list_resp.status(), StatusCode::OK);
        let list_json: serde_json::Value = list_resp.json().await.unwrap();
        assert_eq!(list_json.as_array().unwrap().len(), 3);

        let get_resp = client
            .get(format!("http://{addr}/api/v1/modules/worktree"))
            .bearer_auth("test-peer")
            .send()
            .await
            .unwrap();
        assert_eq!(get_resp.status(), StatusCode::OK);
        let get_json: serde_json::Value = get_resp.json().await.unwrap();
        assert_eq!(get_json["id"], "worktree");
        assert_eq!(get_json["installed"], false);

        // Unknown module returns 400.
        let bad_id = client
            .get(format!("http://{addr}/api/v1/modules/nope"))
            .bearer_auth("test-peer")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_id.status(), StatusCode::BAD_REQUEST);

        // Write endpoints require admin auth.
        for action in ["install", "uninstall", "update", "enable", "disable"] {
            let resp = client
                .post(format!("http://{addr}/api/v1/modules/worktree/{action}"))
                .bearer_auth("test-peer")
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for peer on /{action}"
            );
        }

        // Enabling an uninstalled module with admin auth returns structured HTTP 503.
        let enable_resp = client
            .post(format!("http://{addr}/api/v1/modules/worktree/enable"))
            .bearer_auth("test-admin")
            .send()
            .await
            .unwrap();
        assert_eq!(enable_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let err_json: serde_json::Value = enable_resp.json().await.unwrap();
        assert_eq!(err_json["error"], "module_required");
        assert_eq!(err_json["module"], "worktree");
        assert_eq!(
            err_json["install_hint"],
            "flock module install worktree (or npm i -g @flock-hub/worktree)"
        );

        // Disabling succeeds with admin auth.
        let disable_resp = client
            .post(format!("http://{addr}/api/v1/modules/worktree/disable"))
            .bearer_auth("test-admin")
            .send()
            .await
            .unwrap();
        assert_eq!(disable_resp.status(), StatusCode::OK);
    }
}
