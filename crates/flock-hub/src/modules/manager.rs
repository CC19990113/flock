use crate::modules::existing_data::detect_existing_data;
use crate::modules::installer::{
    discover_binary, install_with_fallback, probe_binary_version, release_bin_path,
    uninstall_via_npm,
};
use crate::modules::sidecar::{SidecarEndpoint, SidecarProcess, spawn_sidecar};
use crate::state::HubState;
use flock_core::{
    FlockError, ModuleActionRequest, ModuleActionResponse, ModuleId, ModuleInstallSource,
    ModuleRequiredPayload, ModuleStatusSnapshot, ModulesConfig, Result, load_modules_config,
    save_modules_config,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::{Mutex as TokioMutex, RwLock};

type CachedVersion = (PathBuf, Option<SystemTime>, Option<u64>, Option<String>);

#[derive(Debug, Clone, Default)]
struct InstallState {
    installing: bool,
    progress: Option<u8>,
}

/// Unified configuration, discovery, installation, and lifecycle manager for all
/// optional Flock modules (`worktree`, `memory`, `iroh`).
pub struct ModuleManager {
    flock_home: PathBuf,
    config_path: PathBuf,
    sessiongraph_db: PathBuf,
    http_client: reqwest::Client,
    config: RwLock<ModulesConfig>,
    worktree_sidecar: RwLock<Option<SidecarProcess>>,
    memory_sidecar: RwLock<Option<SidecarProcess>>,
    lifecycle_lock: TokioMutex<()>,
    install_states: RwLock<HashMap<ModuleId, InstallState>>,
    last_errors: RwLock<HashMap<ModuleId, String>>,
    cached_versions: RwLock<HashMap<ModuleId, CachedVersion>>,
    iroh_running_hint: std::sync::atomic::AtomicBool,
}

impl ModuleManager {
    pub fn new(flock_home: PathBuf, sessiongraph_db: PathBuf, http_client: reqwest::Client) -> Self {
        let config_path = flock_home.join("modules.toml");
        let initial_cfg = load_modules_config(&config_path).unwrap_or_default();
        Self {
            flock_home,
            config_path,
            sessiongraph_db,
            http_client,
            config: RwLock::new(initial_cfg),
            worktree_sidecar: RwLock::new(None),
            memory_sidecar: RwLock::new(None),
            lifecycle_lock: TokioMutex::new(()),
            install_states: RwLock::new(HashMap::new()),
            last_errors: RwLock::new(HashMap::new()),
            cached_versions: RwLock::new(HashMap::new()),
            iroh_running_hint: std::sync::atomic::AtomicBool::new(false),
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
        let loaded = load_modules_config(&self.config_path)?;
        *self.config.write().await = loaded.clone();
        Ok(loaded)
    }

    pub async fn is_module_enabled(&self, id: ModuleId) -> bool {
        self.config.read().await.entry(id).enabled
    }

    pub async fn is_module_ready(&self, id: ModuleId) -> bool {
        match id {
            ModuleId::Worktree | ModuleId::Memory => self.sidecar_endpoint(id).await.is_some(),
            ModuleId::Iroh => self
                .iroh_running_hint
                .load(std::sync::atomic::Ordering::Acquire),
        }
    }

    pub async fn worktree_endpoint(&self) -> Option<SidecarEndpoint> {
        self.sidecar_endpoint(ModuleId::Worktree).await
    }

    pub async fn memory_endpoint(&self) -> Option<SidecarEndpoint> {
        self.sidecar_endpoint(ModuleId::Memory).await
    }

    pub async fn sidecar_endpoint(&self, id: ModuleId) -> Option<SidecarEndpoint> {
        let slot = match id {
            ModuleId::Worktree => &self.worktree_sidecar,
            ModuleId::Memory => &self.memory_sidecar,
            ModuleId::Iroh => return None,
        };
        let mut guard = slot.write().await;
        if let Some(proc) = guard.as_mut() {
            if proc.is_alive() {
                return Some(proc.endpoint.clone());
            }
            *guard = None;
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

    async fn save_entry_update(
        &self,
        id: ModuleId,
        f: impl FnOnce(&mut flock_core::ModuleEntryConfig),
    ) -> Result<ModulesConfig> {
        let mut cfg = self.config.write().await;
        f(cfg.entry_mut(id));
        save_modules_config(&self.config_path, &cfg)?;
        Ok(cfg.clone())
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
        let cfg = self.config_snapshot().await;
        let entry = cfg.entry(id);
        let discovered = discover_binary(id, &self.flock_home, entry);
        let install_state = self
            .install_states
            .read()
            .await
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let existing = detect_existing_data(id, &self.flock_home, &state.store);

        if id == ModuleId::Iroh {
            let fed_cfg = state.federation.config_snapshot().await;
            let iroh_snap = state.federation.iroh.status_snapshot(&fed_cfg).await;
            self.iroh_running_hint
                .store(iroh_snap.online, std::sync::atomic::Ordering::Release);
            let installed = discovered.is_some() || iroh_snap.module_installed;
            let binary_path = discovered
                .as_ref()
                .map(|d| d.path.to_string_lossy().to_string())
                .or(iroh_snap.module_path);
            let install_source = discovered
                .as_ref()
                .map(|d| d.source)
                .or(entry.install_source);
            let version = match discovered.as_ref() {
                Some(d) => state.federation.iroh.probe_binary_version(&d.path).await,
                None => iroh_snap.module_version,
            };
            let last_error = self
                .last_errors
                .read()
                .await
                .get(&id)
                .cloned()
                .or(iroh_snap.module_download_error)
                .or(iroh_snap.error);
            return ModuleStatusSnapshot {
                id,
                descriptor: id.descriptor(),
                installed,
                enabled: entry.enabled,
                running: iroh_snap.online,
                install_source,
                binary_path,
                version,
                latest_version: iroh_snap.iroh_module_latest_version,
                update_available: iroh_snap.iroh_module_update_available,
                installing: install_state.installing || iroh_snap.module_downloading,
                install_progress: install_state
                    .progress
                    .or(iroh_snap.module_download_progress),
                last_error,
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
            install_source: discovered.as_ref().map(|d| d.source).or(entry.install_source),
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
        let _guard = self.lifecycle_lock.lock().await;
        self.start_module_locked(state, id).await
    }

    async fn start_module_locked(&self, state: &Arc<HubState>, id: ModuleId) -> Result<()> {
        if id == ModuleId::Iroh {
            state.federation.notify_supervisor();
            let online = state.federation.iroh.is_running().await;
            self.iroh_running_hint
                .store(online, std::sync::atomic::Ordering::Release);
            return Ok(());
        }

        let cfg = self.config_snapshot().await;
        let entry = cfg.entry(id);
        let Some(discovered) = discover_binary(id, &self.flock_home, entry) else {
            return Err(ModuleRequiredPayload::new(
                id,
                format!("module '{}' is not installed", id.as_str()),
            )
            .into_error());
        };

        let slot = match id {
            ModuleId::Worktree => &self.worktree_sidecar,
            ModuleId::Memory => &self.memory_sidecar,
            ModuleId::Iroh => unreachable!(),
        };
        {
            let mut guard = slot.write().await;
            if let Some(proc) = guard.as_mut() {
                if proc.is_alive() && proc.binary_path == discovered.path {
                    return Ok(());
                }
                if let Some(old) = guard.take() {
                    old.stop().await;
                }
            }
        }

        let sg_db = (id == ModuleId::Memory).then_some(self.sessiongraph_db.as_path());
        match spawn_sidecar(
            id,
            &discovered.path,
            &self.flock_home,
            sg_db,
            &self.http_client,
        )
        .await
        {
            Ok(proc) => {
                *slot.write().await = Some(proc);
                self.last_errors.write().await.remove(&id);
                Ok(())
            }
            Err(err) => {
                self.last_errors
                    .write()
                    .await
                    .insert(id, err.to_string());
                Err(err)
            }
        }
    }

    /// Stops `id`'s sidecar process if running.
    pub async fn stop_module(&self, state: &Arc<HubState>, id: ModuleId) -> Result<()> {
        let _guard = self.lifecycle_lock.lock().await;
        self.stop_module_locked(state, id).await
    }

    async fn stop_module_locked(&self, state: &Arc<HubState>, id: ModuleId) -> Result<()> {
        match id {
            ModuleId::Worktree => {
                if let Some(proc) = self.worktree_sidecar.write().await.take() {
                    proc.stop().await;
                }
            }
            ModuleId::Memory => {
                if let Some(proc) = self.memory_sidecar.write().await.take() {
                    proc.stop().await;
                }
            }
            ModuleId::Iroh => {
                state.federation.iroh.shutdown_for_module_manager(state).await;
                self.iroh_running_hint
                    .store(false, std::sync::atomic::Ordering::Release);
            }
        }
        Ok(())
    }

    /// Enables `id` in `modules.toml` and starts it if installed.
    pub async fn enable_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
    ) -> Result<ModuleStatusSnapshot> {
        let cfg = self.config_snapshot().await;
        let discovered = discover_binary(id, &self.flock_home, cfg.entry(id));
        if discovered.is_none() {
            return Err(ModuleRequiredPayload::new(
                id,
                format!("cannot enable module '{}': binary is not installed", id.as_str()),
            )
            .into_error());
        }
        let discovered_source = discovered.as_ref().map(|d| d.source);
        self.save_entry_update(id, |entry| {
            entry.enabled = true;
            if entry.install_source.is_none() {
                entry.install_source = discovered_source;
            }
        })
        .await?;

        if let Err(err) = self.start_module(state, id).await {
            tracing::warn!(module = %id, error = %err, "enabled module failed to start");
        }
        Ok(self.status(state, id).await)
    }

    /// Disables `id` in `modules.toml` and stops its running sidecar.
    pub async fn disable_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
    ) -> Result<ModuleStatusSnapshot> {
        self.save_entry_update(id, |entry| {
            entry.enabled = false;
        })
        .await?;
        let _ = self.stop_module(state, id).await;
        Ok(self.status(state, id).await)
    }

    /// Installs `id` asynchronously (npm first, GitHub Release + SHA-256 fallback).
    /// After successful install, auto-enables in `modules.toml` and starts in background.
    pub async fn install_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        req: ModuleActionRequest,
    ) -> Result<ModuleActionResponse> {
        let cfg = self.config_snapshot().await;
        if let Some(existing) = discover_binary(id, &self.flock_home, cfg.entry(id)) {
            let version = self.cached_probe_version(id, &existing.path).await;
            let _ = self
                .save_entry_update(id, |entry| {
                    entry.enabled = true;
                    if entry.install_source.is_none() {
                        entry.install_source = Some(existing.source);
                    }
                })
                .await;
            let _ = self.start_module(state, id).await;
            let running = self.is_module_ready(id).await;
            return Ok(ModuleActionResponse {
                id,
                installed: true,
                enabled: true,
                running,
                installing: false,
                install_source: Some(existing.source),
                binary_path: Some(existing.path.to_string_lossy().to_string()),
                version,
                message: format!("module '{}' is already installed", id.as_str()),
            });
        }

        self.spawn_install_or_update(state, id, req, false).await
    }

    /// Updates `id` asynchronously (npm first, GitHub Release + SHA-256 fallback).
    pub async fn update_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        req: ModuleActionRequest,
    ) -> Result<ModuleActionResponse> {
        self.spawn_install_or_update(state, id, req, true).await
    }

    async fn spawn_install_or_update(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
        req: ModuleActionRequest,
        is_update: bool,
    ) -> Result<ModuleActionResponse> {
        if let Some(src) = req.source
            && !matches!(src, ModuleInstallSource::Npm | ModuleInstallSource::Release)
        {
            return Err(FlockError::InvalidRequest(format!(
                "unsupported install source '{src}' (expected 'npm' or 'release')"
            )));
        }

        {
            let mut states = self.install_states.write().await;
            let entry = states.entry(id).or_default();
            if entry.installing {
                return Err(FlockError::InvalidRequest(format!(
                    "module '{}' install/update is already in progress",
                    id.as_str()
                )));
            }
            entry.installing = true;
            entry.progress = Some(0);
        }
        self.last_errors.write().await.remove(&id);

        let st = Arc::clone(state);
        let source_req = req.source;
        let version_req = req.version.clone();
        let version_for_task = version_req.clone();
        tokio::spawn(async move {
            let mgr = &st.modules;
            let res = install_with_fallback(
                &mgr.http_client,
                &mgr.flock_home,
                id,
                source_req,
                version_for_task.as_deref(),
                |pct| {
                    if let Ok(mut guard) = mgr.install_states.try_write() {
                        let e = guard.entry(id).or_default();
                        e.progress = Some(pct);
                    }
                },
            )
            .await;

            match res {
                Ok((bin_path, installed_source)) => {
                    tracing::info!(
                        module = %id,
                        source = %installed_source,
                        path = %bin_path.display(),
                        is_update,
                        "module install/update completed"
                    );
                    mgr.cached_versions.write().await.remove(&id);
                    if id == ModuleId::Iroh {
                        st.federation.iroh.clear_cached_version().await;
                        st.federation.iroh.clear_last_error().await;
                    }
                    let _ = mgr
                        .save_entry_update(id, |entry| {
                            entry.enabled = true;
                            entry.install_source = Some(installed_source);
                        })
                        .await;
                    mgr.last_errors.write().await.remove(&id);
                    {
                        let mut states = mgr.install_states.write().await;
                        let e = states.entry(id).or_default();
                        e.installing = false;
                        e.progress = Some(100);
                    }
                    if is_update {
                        let _ = mgr.stop_module(&st, id).await;
                    }
                    if let Err(err) = mgr.start_module(&st, id).await {
                        tracing::warn!(
                            module = %id,
                            error = %err,
                            "auto-start after module install failed"
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(module = %id, error = %err, "module install/update failed");
                    mgr.last_errors.write().await.insert(id, err.to_string());
                    let mut states = mgr.install_states.write().await;
                    let e = states.entry(id).or_default();
                    e.installing = false;
                    e.progress = None;
                }
            }
        });

        let verb = if is_update { "updating" } else { "installing" };
        Ok(ModuleActionResponse {
            id,
            installed: is_update,
            enabled: self.is_module_enabled(id).await,
            running: self.is_module_ready(id).await,
            installing: true,
            install_source: source_req,
            binary_path: None,
            version: version_req,
            message: format!("Started {verb} module '{}'", id.as_str()),
        })
    }

    /// Stops `id`, removes Flock-managed npm and release artifacts, and disables it in `modules.toml`.
    pub async fn uninstall_module(
        &self,
        state: &Arc<HubState>,
        id: ModuleId,
    ) -> Result<ModuleActionResponse> {
        {
            let states = self.install_states.read().await;
            if states.get(&id).is_some_and(|s| s.installing) {
                return Err(FlockError::InvalidRequest(format!(
                    "cannot uninstall module '{}' while install/update is in progress",
                    id.as_str()
                )));
            }
        }

        self.stop_module(state, id).await?;

        if id == ModuleId::Iroh {
            let _ = state.federation.iroh.uninstall_module(state).await;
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
        let desc = id.descriptor();
        if let Err(err) = uninstall_via_npm(&self.flock_home, &desc.npm_package).await {
            tracing::debug!(module = %id, error = %err, "npm uninstall skipped or failed");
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
            if entry.enabled && entry.auto_start {
                if let Err(err) = self.start_module(state, id).await {
                    tracing::warn!(module = %id, error = %err, "auto-start module failed");
                }
            }
        }
    }

    /// Stops all managed sidecar processes (used during graceful shutdown or deep sleep).
    pub async fn shutdown_all(&self, state: &Arc<HubState>) {
        for id in ModuleId::ALL {
            let _ = self.stop_module(state, id).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::HubState;
    use flock_store::FlockStore;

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
        assert!(matches!(err, FlockError::ModuleRequired { ref module, .. } if module == "worktree"));

        let enable_err = mgr.enable_module(&state, ModuleId::Memory).await.unwrap_err();
        assert!(matches!(enable_err, FlockError::ModuleRequired { ref module, .. } if module == "memory"));

        let list = mgr.list_statuses(&state).await;
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].id, ModuleId::Worktree);
        assert_eq!(list[1].id, ModuleId::Memory);
        assert_eq!(list[2].id, ModuleId::Iroh);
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
        let py = r#"#!/usr/bin/env python3
import http.server, json, sys, threading

if "--version" in sys.argv:
    print("flock-worktree 0.4.0-beta.7")
    sys.exit(0)

token = sys.argv[sys.argv.index("--token") + 1]

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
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
        std::fs::write(&mock_bin, py).unwrap();
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let store = FlockStore::open_in_memory().unwrap();
        let mut asset_paths = flock_assets::AssetPaths::for_sandbox(
            dir.path().to_path_buf(),
            flock_home.clone(),
            dir.path().join(".dsh"),
            dir.path().join(".gemini"),
            dir.path().join("repo"),
        );
        let agy_layout = flock_adapter_antigravity::AntigravityLayout::from_installer_paths(
            &asset_paths.installer,
        );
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
            flock_adapter_antigravity::AntigravityRuntimeAdapter::with_layout(agy_layout)
                .without_system_agy_probe(),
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
        let agy_layout = flock_adapter_antigravity::AntigravityLayout::from_installer_paths(
            &asset_paths.installer,
        );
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
            flock_adapter_antigravity::AntigravityRuntimeAdapter::with_layout(agy_layout)
                .without_system_agy_probe(),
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
