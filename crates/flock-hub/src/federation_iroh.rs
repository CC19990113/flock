use crate::federation::{cleanup_inbound_conn, FederationLinkConn};
use crate::federation_transport::{
    drive_federation_link, read_length_prefixed_json, write_length_prefixed_json,
    FederationFrameTransport, MAX_FED_FRAME_BYTES, MAX_PAIR_FRAME_BYTES,
};
use crate::state::HubState;
use flock_core::{
    format_iroh_url, is_iroh_url, normalize_federation_url, FederationConfig, FederationFrame,
    FlockError, IrohModuleActionResponse, IrohPairEnvelope, IrohPairResponse, IrohRelayMode,
    PairRequestAck, PairRequestPayload, PairStatusPollResponse, Result, WsUiEvent,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as TokioMutex, Notify, RwLock};
use uuid::Uuid;

/// ALPN for authenticated bidirectional Flock federation links over Iroh QUIC.
pub const ALPN_FEDERATION: &str = "flock/federation/1";

/// ALPN for 6-digit consent pairing requests & status polls over Iroh QUIC.
pub const ALPN_PAIRING: &str = "flock/pair/1";

const GITHUB_REPO: &str = "CC19990113/flock";
const MAX_CTRL_FRAME_BYTES: usize = 64 * 1024;
const SIDECAR_START_TIMEOUT: Duration = Duration::from_secs(10);
const IROH_CONNECT_TIMEOUT: Duration = Duration::from_secs(14);
const IROH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);
const IROH_PAIR_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, PartialEq, Eq)]
struct IrohEndpointFingerprint {
    binary_path: PathBuf,
    relay_mode: IrohRelayMode,
    custom_relay_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct IrohStatusSnapshot {
    pub endpoint_id: Option<String>,
    pub iroh_url: Option<String>,
    pub home_relay: Option<String>,
    pub online: bool,
    pub error: Option<String>,
    pub module_installed: bool,
    pub module_path: Option<String>,
    pub module_version: Option<String>,
    pub module_downloading: bool,
    pub module_download_progress: Option<u8>,
    pub module_download_error: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct DownloadState {
    downloading: bool,
    progress: Option<u8>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct OutboundDialCommand {
    token: String,
    conn_id: String,
    target_url: String,
    alpn: String,
}

#[derive(Debug, Deserialize)]
struct OutboundDialReply {
    ok: bool,
    #[serde(default)]
    transport_kind: Option<String>,
    #[serde(default)]
    rtt_ms: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InboundBridgeHeader {
    token: String,
    conn_id: String,
    alpn: String,
    remote_id: String,
    transport_kind: String,
    #[serde(default)]
    rtt_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum SidecarStdoutEvent {
    Ready {
        control_port: u16,
        endpoint_id: String,
        #[serde(default)]
        home_relay: Option<String>,
        #[serde(default)]
        direct_addrs: Vec<String>,
    },
    Status {
        #[serde(default)]
        home_relay: Option<String>,
        #[serde(default)]
        direct_addrs: Vec<String>,
    },
    PathUpdate {
        conn_id: String,
        transport_kind: String,
        #[serde(default)]
        rtt_ms: Option<u64>,
    },
}

struct ActiveSidecarRuntime {
    fingerprint: IrohEndpointFingerprint,
    control_port: u16,
    bridge_token: String,
    endpoint_id: String,
    home_relay: Option<String>,
    direct_addrs: Vec<String>,
    _stdin: ChildStdin,
    child: Child,
    stdout_abort: tokio::task::AbortHandle,
    inbound_abort: tokio::task::AbortHandle,
}

/// Manages Flock's optional, on-demand `flock-iroh-gateway` sidecar binary:
/// discovery, GitHub Release download with SHA-256 verification, process lifecycle,
/// loopback TCP bridge, and live path telemetry.
pub struct IrohGateway {
    flock_home: PathBuf,
    key_path: PathBuf,
    runtime: RwLock<Option<ActiveSidecarRuntime>>,
    reconcile_lock: TokioMutex<()>,
    last_error: RwLock<Option<String>>,
    download_state: RwLock<DownloadState>,
    cached_version: RwLock<Option<(PathBuf, Option<String>)>>,
    active_links: RwLock<HashMap<String, (Arc<FederationLinkConn>, Option<String>)>>,
    reconcile_notify: Arc<Notify>,
}

impl IrohGateway {
    pub fn new(config_path: &Path) -> Self {
        let flock_home = config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let key_path = flock_home.join("iroh.key");
        Self {
            flock_home,
            key_path,
            runtime: RwLock::new(None),
            reconcile_lock: TokioMutex::new(()),
            last_error: RwLock::new(None),
            download_state: RwLock::new(DownloadState::default()),
            cached_version: RwLock::new(None),
            active_links: RwLock::new(HashMap::new()),
            reconcile_notify: Arc::new(Notify::new()),
        }
    }

    pub fn notify_reconcile(&self) {
        self.reconcile_notify.notify_one();
    }

    pub fn reconcile_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.reconcile_notify)
    }

    /// Standard managed install location: `$FLOCK_HOME/bin/flock-iroh-gateway[.exe]`.
    pub fn managed_binary_path(&self) -> PathBuf {
        self.flock_home.join("bin").join(gateway_binary_filename())
    }

    /// Resolves the active `flock-iroh-gateway` executable if installed.
    pub fn resolve_binary_path(&self) -> Option<PathBuf> {
        if let Ok(override_path) = std::env::var("FLOCK_IROH_GATEWAY_BIN") {
            let p = PathBuf::from(override_path.trim());
            if p.is_file() {
                return Some(p);
            }
        }
        let managed = self.managed_binary_path();
        if managed.is_file() {
            return Some(managed);
        }
        let bin_name = gateway_binary_filename();
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return Some(sibling);
            }
            // Support `cargo test` binaries sitting in `target/debug/deps/`.
            if dir.file_name().and_then(|n| n.to_str()) == Some("deps")
                && let Some(parent) = dir.parent()
            {
                let dev_bin = parent.join(bin_name);
                if dev_bin.is_file() {
                    return Some(dev_bin);
                }
            }
        }
        None
    }

    async fn probe_binary_version(&self, path: &Path) -> Option<String> {
        {
            let guard = self.cached_version.read().await;
            if let Some((cached_path, cached_ver)) = guard.as_ref()
                && cached_path == path
            {
                return cached_ver.clone();
            }
        }
        let path_owned = path.to_path_buf();
        let ver = tokio::task::spawn_blocking(move || {
            let mut cmd = std::process::Command::new(&path_owned);
            cmd.arg("--version")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let out = cmd.output().ok()?;
            if !out.status.success() {
                return None;
            }
            let txt = String::from_utf8_lossy(&out.stdout);
            let trimmed = txt.trim();
            Some(
                trimmed
                    .strip_prefix("flock-iroh-gateway ")
                    .unwrap_or(trimmed)
                    .trim()
                    .to_string(),
            )
            .filter(|s| !s.is_empty())
        })
        .await
        .ok()
        .flatten();
        *self.cached_version.write().await = Some((path.to_path_buf(), ver.clone()));
        ver
    }

    pub async fn register_active_link(
        &self,
        bridge_conn_id: String,
        conn: Arc<FederationLinkConn>,
        outbound_hub_id: Option<String>,
    ) {
        self.active_links
            .write()
            .await
            .insert(bridge_conn_id, (conn, outbound_hub_id));
    }

    pub async fn unregister_active_link(&self, bridge_conn_id: &str) {
        self.active_links.write().await.remove(bridge_conn_id);
    }

    /// Returns a snapshot of module installation, download progress, and live endpoint state.
    pub async fn status_snapshot(&self, cfg: &FederationConfig) -> IrohStatusSnapshot {
        let dl = self.download_state.read().await.clone();
        let err = self.last_error.read().await.clone();
        let bin_path = self.resolve_binary_path();
        let module_installed = bin_path.is_some();
        let module_version = match bin_path.as_deref() {
            Some(p) => self.probe_binary_version(p).await,
            None => None,
        };
        let module_path = bin_path.map(|p| p.to_string_lossy().to_string());

        let hint_relay = if cfg.iroh_relay_mode == IrohRelayMode::Custom {
            cfg.iroh_custom_relay_url.as_deref()
        } else {
            None
        };

        let guard = self.runtime.read().await;
        if let Some(ref rt) = *guard {
            let iroh_url = format_iroh_url(&rt.endpoint_id, hint_relay);
            return IrohStatusSnapshot {
                endpoint_id: Some(rt.endpoint_id.clone()),
                iroh_url: Some(iroh_url),
                home_relay: rt.home_relay.clone(),
                online: true,
                error: err,
                module_installed,
                module_path,
                module_version,
                module_downloading: dl.downloading,
                module_download_progress: dl.progress,
                module_download_error: dl.error,
            };
        }

        IrohStatusSnapshot {
            endpoint_id: None,
            iroh_url: None,
            home_relay: None,
            online: false,
            error: err,
            module_installed,
            module_path,
            module_version,
            module_downloading: dl.downloading,
            module_download_progress: dl.progress,
            module_download_error: dl.error,
        }
    }

    /// Returns an `iroh://<EndpointId>?addr=<ip:port>` URL bound to local direct socket address(es).
    pub async fn local_direct_iroh_url(&self) -> Option<String> {
        let guard = self.runtime.read().await;
        let rt = guard.as_ref()?;
        let mut raw = format!("iroh://{}", rt.endpoint_id);
        let mut first = true;
        for ip in &rt.direct_addrs {
            raw.push(if first { '?' } else { '&' });
            first = false;
            raw.push_str(&format!("addr={ip}"));
        }
        Some(normalize_federation_url(&raw))
    }

    /// Starts an asynchronous download & SHA-256 verified installation of `flock-iroh-gateway`.
    pub async fn start_install_module(&self, state: &Arc<HubState>) -> Result<IrohModuleActionResponse> {
        if let Some(existing) = self.resolve_binary_path() {
            let version = self.probe_binary_version(&existing).await;
            self.notify_reconcile();
            return Ok(IrohModuleActionResponse {
                installed: true,
                downloading: false,
                path: Some(existing.to_string_lossy().to_string()),
                version,
                message: "Iroh gateway module is already installed".to_string(),
            });
        }

        {
            let mut dl = self.download_state.write().await;
            if dl.downloading {
                return Ok(IrohModuleActionResponse {
                    installed: false,
                    downloading: true,
                    path: None,
                    version: None,
                    message: "Iroh gateway module download is already in progress".to_string(),
                });
            }
            dl.downloading = true;
            dl.progress = Some(0);
            dl.error = None;
        }
        state.broadcast_ui(WsUiEvent::FederationUpdated);

        let st = Arc::clone(state);
        tokio::spawn(async move {
            let res = st.federation.iroh.download_and_install_inner(&st).await;
            match res {
                Ok(installed_path) => {
                    tracing::info!(
                        path = %installed_path.display(),
                        "installed optional flock-iroh-gateway module"
                    );
                    *st.federation.iroh.cached_version.write().await = None;
                    {
                        let mut dl = st.federation.iroh.download_state.write().await;
                        dl.downloading = false;
                        dl.progress = Some(100);
                        dl.error = None;
                    }
                    *st.federation.iroh.last_error.write().await = None;
                    st.federation.notify_supervisor();
                    st.broadcast_ui(WsUiEvent::FederationUpdated);
                }
                Err(err) => {
                    let msg = err.to_string();
                    tracing::warn!("flock-iroh-gateway download failed: {msg}");
                    {
                        let mut dl = st.federation.iroh.download_state.write().await;
                        dl.downloading = false;
                        dl.progress = None;
                        dl.error = Some(msg);
                    }
                    st.broadcast_ui(WsUiEvent::FederationUpdated);
                }
            }
        });

        Ok(IrohModuleActionResponse {
            installed: false,
            downloading: true,
            path: None,
            version: None,
            message: "Started downloading optional Iroh gateway module".to_string(),
        })
    }

    /// Stops any running sidecar and deletes the managed `$FLOCK_HOME/bin/flock-iroh-gateway[.exe]`.
    pub async fn uninstall_module(&self, state: &Arc<HubState>) -> Result<IrohModuleActionResponse> {
        {
            let dl = self.download_state.read().await;
            if dl.downloading {
                return Err(FlockError::InvalidRequest(
                    "cannot uninstall while Iroh module download is in progress".to_string(),
                ));
            }
        }
        let _guard = self.reconcile_lock.lock().await;
        self.shutdown_locked(state).await;

        let managed = self.managed_binary_path();
        if managed.is_file() {
            std::fs::remove_file(&managed).map_err(|e| {
                FlockError::Internal(format!(
                    "failed to remove Iroh module at {}: {e}",
                    managed.display()
                ))
            })?;
        }
        *self.cached_version.write().await = None;
        *self.last_error.write().await = None;
        {
            let mut dl = self.download_state.write().await;
            dl.progress = None;
            dl.error = None;
        }
        state.broadcast_ui(WsUiEvent::FederationUpdated);

        let still_present = self.resolve_binary_path();
        Ok(IrohModuleActionResponse {
            installed: still_present.is_some(),
            downloading: false,
            path: still_present.map(|p| p.to_string_lossy().to_string()),
            version: None,
            message: "Uninstalled managed Iroh gateway module".to_string(),
        })
    }

    async fn download_and_install_inner(&self, state: &Arc<HubState>) -> Result<PathBuf> {
        let asset_name = release_asset_name().ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "unsupported platform {}/{} for prebuilt flock-iroh-gateway",
                std::env::consts::OS,
                std::env::consts::ARCH
            ))
        })?;

        let ua = format!("flock/{}", env!("CARGO_PKG_VERSION"));
        let (mut resp, download_url, sha256_sums_url) = if let Ok(direct) =
            std::env::var("FLOCK_IROH_DOWNLOAD_URL")
            && !direct.trim().is_empty()
        {
            let url = direct.trim().to_string();
            let r = state
                .http_client
                .get(&url)
                .header("User-Agent", &ua)
                .timeout(Duration::from_secs(300))
                .send()
                .await
                .map_err(|e| FlockError::Internal(format!("download request failed: {e}")))?;
            (r, url, None)
        } else {
            open_github_release_download(&state.http_client, asset_name, &ua).await?
        };

        if !resp.status().is_success() {
            return Err(FlockError::Internal(format!(
                "download failed with HTTP {} from {download_url}",
                resp.status()
            )));
        }

        let expected_sha = match sha256_sums_url {
            Some(ref sums_url) => fetch_expected_sha256(&state.http_client, sums_url, asset_name)
                .await
                .ok()
                .flatten(),
            None => None,
        };

        let target_path = self.managed_binary_path();
        if let Some(parent) = target_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                FlockError::Internal(format!("create {} failed: {e}", parent.display()))
            })?;
        }
        let tmp_path = target_path.with_extension("part");
        let _ = std::fs::remove_file(&tmp_path);

        let total_bytes = resp.content_length();
        let mut downloaded: u64 = 0;
        let mut last_pct: u8 = 0;
        let mut hasher = Sha256::new();
        let mut file = tokio::fs::File::create(&tmp_path).await.map_err(|e| {
            FlockError::Internal(format!("create temp file {} failed: {e}", tmp_path.display()))
        })?;

        while let Some(chunk) = match resp.chunk().await {
            Ok(c) => c,
            Err(e) => {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(FlockError::Internal(format!(
                    "download stream interrupted: {e}"
                )));
            }
        } {
            hasher.update(&chunk);
            if let Err(e) = file.write_all(&chunk).await {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(FlockError::Internal(format!("write download chunk failed: {e}")));
            }
            downloaded += chunk.len() as u64;
            if let Some(total) = total_bytes
                && total > 0
            {
                let pct = ((downloaded.saturating_mul(100)) / total).min(99) as u8;
                if pct >= last_pct.saturating_add(5) {
                    last_pct = pct;
                    self.download_state.write().await.progress = Some(pct);
                    state.broadcast_ui(WsUiEvent::FederationUpdated);
                }
            }
        }
        file.flush().await.map_err(|e| {
            FlockError::Internal(format!("flush temp download file failed: {e}"))
        })?;
        drop(file);

        if downloaded < 1024 {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(FlockError::Internal(
                "downloaded Iroh module file is unexpectedly small".to_string(),
            ));
        }

        if let Some(expected) = expected_sha {
            let actual = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            if !actual.eq_ignore_ascii_case(&expected) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(FlockError::Internal(format!(
                    "SHA-256 checksum mismatch for {asset_name} (expected {expected}, got {actual})"
                )));
            }
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755));
        }

        if target_path.exists() {
            let _ = std::fs::remove_file(&target_path);
        }
        std::fs::rename(&tmp_path, &target_path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            FlockError::Internal(format!(
                "finalize Iroh module at {} failed: {e}",
                target_path.display()
            ))
        })?;

        Ok(target_path)
    }

    /// Reconciles the sidecar process with current federation config, remote hubs, and installation.
    pub async fn reconcile(&self, state: &Arc<HubState>) {
        let _guard = self.reconcile_lock.lock().await;
        let cfg = state.federation.config_snapshot().await;
        let has_enabled_iroh_hub = state
            .store
            .list_remote_hubs()
            .unwrap_or_default()
            .into_iter()
            .any(|h| {
                h.enabled
                    && (is_iroh_url(&h.url) || h.fallback_urls.iter().any(|u| is_iroh_url(u)))
            });

        let should_run = (cfg.enabled && cfg.iroh_enabled) || has_enabled_iroh_hub;
        if !should_run {
            self.shutdown_locked(state).await;
            *self.last_error.write().await = None;
            return;
        }

        let Some(binary_path) = self.resolve_binary_path() else {
            self.shutdown_locked(state).await;
            *self.last_error.write().await = None;
            return;
        };

        let desired_fp = IrohEndpointFingerprint {
            binary_path,
            relay_mode: cfg.iroh_relay_mode,
            custom_relay_url: cfg.iroh_custom_relay_url.clone(),
        };

        // Check if existing sidecar is still alive with the exact same config fingerprint.
        let still_alive_matching = {
            let mut rt_guard = self.runtime.write().await;
            if let Some(ref mut rt) = *rt_guard {
                let exited = rt.child.try_wait().ok().flatten().is_some();
                if exited {
                    rt.stdout_abort.abort();
                    rt.inbound_abort.abort();
                    *rt_guard = None;
                    false
                } else {
                    rt.fingerprint == desired_fp
                }
            } else {
                false
            }
        };
        if still_alive_matching {
            return;
        }

        self.shutdown_locked(state).await;
        match self.start_sidecar_locked(state, &desired_fp).await {
            Ok(()) => {
                *self.last_error.write().await = None;
                state.broadcast_ui(WsUiEvent::FederationUpdated);
            }
            Err(e) => {
                let msg = e.to_string();
                tracing::warn!("flock-iroh-gateway start failed: {msg}");
                *self.last_error.write().await = Some(msg);
                state.broadcast_ui(WsUiEvent::FederationUpdated);
            }
        }
    }

    /// Ensures the sidecar is started if installed (used before initiating outbound iroh pairing).
    pub async fn ensure_ready(&self, state: &Arc<HubState>) -> Result<()> {
        let _ = self.ensure_running(state).await?;
        Ok(())
    }

    async fn ensure_running(&self, state: &Arc<HubState>) -> Result<(u16, String)> {
        if let Some((port, tok)) = self
            .runtime
            .read()
            .await
            .as_ref()
            .map(|rt| (rt.control_port, rt.bridge_token.clone()))
        {
            return Ok((port, tok));
        }

        let _guard = self.reconcile_lock.lock().await;
        if let Some((port, tok)) = self
            .runtime
            .read()
            .await
            .as_ref()
            .map(|rt| (rt.control_port, rt.bridge_token.clone()))
        {
            return Ok((port, tok));
        }

        let Some(binary_path) = self.resolve_binary_path() else {
            return Err(FlockError::InvalidRequest(
                "Iroh NAT traversal module is not installed; download it in Federation settings or run 'flock federation iroh install'".to_string(),
            ));
        };
        let cfg = state.federation.config_snapshot().await;
        let fp = IrohEndpointFingerprint {
            binary_path,
            relay_mode: cfg.iroh_relay_mode,
            custom_relay_url: cfg.iroh_custom_relay_url.clone(),
        };
        self.start_sidecar_locked(state, &fp).await?;
        *self.last_error.write().await = None;
        state.broadcast_ui(WsUiEvent::FederationUpdated);
        self.runtime
            .read()
            .await
            .as_ref()
            .map(|rt| (rt.control_port, rt.bridge_token.clone()))
            .ok_or_else(|| FlockError::Internal("iroh sidecar unavailable after start".to_string()))
    }

    async fn shutdown_locked(&self, state: &Arc<HubState>) {
        let prev = self.runtime.write().await.take();
        if let Some(mut rt) = prev {
            rt.stdout_abort.abort();
            rt.inbound_abort.abort();
            drop(rt._stdin);
            let _ = rt.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), rt.child.wait()).await;
            state.broadcast_ui(WsUiEvent::FederationUpdated);
        }
    }

    async fn start_sidecar_locked(
        &self,
        state: &Arc<HubState>,
        fp: &IrohEndpointFingerprint,
    ) -> Result<()> {
        if fp.relay_mode == IrohRelayMode::Custom
            && fp
                .custom_relay_url
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err(FlockError::InvalidRequest(
                "iroh_relay_mode is 'custom' but iroh_custom_relay_url is empty".to_string(),
            ));
        }

        let inbound_listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
            FlockError::Internal(format!("bind iroh inbound loopback bridge failed: {e}"))
        })?;
        let inbound_port = inbound_listener.local_addr().unwrap().port();
        let bridge_token = format!(
            "{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );

        let mut cmd = Command::new(&fp.binary_path);
        cmd.arg("--key-path")
            .arg(&self.key_path)
            .arg("--relay-mode")
            .arg(fp.relay_mode.as_str())
            .arg("--inbound-port")
            .arg(inbound_port.to_string())
            .env("FLOCK_IROH_BRIDGE_TOKEN", &bridge_token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(ref relay) = fp.custom_relay_url
            && !relay.trim().is_empty()
        {
            cmd.arg("--custom-relay-url").arg(relay.trim());
        }
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }

        let mut child = cmd.spawn().map_err(|e| {
            FlockError::Internal(format!(
                "spawn flock-iroh-gateway ({}) failed: {e}",
                fp.binary_path.display()
            ))
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| FlockError::Internal("iroh sidecar stdin unavailable".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| FlockError::Internal("iroh sidecar stdout unavailable".to_string()))?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    tracing::warn!(target: "flock_iroh_gateway", "{line}");
                }
            });
        }

        let mut stdout_lines = BufReader::new(stdout).lines();
        let first_line = tokio::time::timeout(SIDECAR_START_TIMEOUT, stdout_lines.next_line())
            .await
            .map_err(|_| {
                let _ = child.start_kill();
                FlockError::Internal("timed out waiting for flock-iroh-gateway ready".to_string())
            })?
            .map_err(|e| {
                let _ = child.start_kill();
                FlockError::Internal(format!("read flock-iroh-gateway stdout failed: {e}"))
            })?
            .ok_or_else(|| {
                let _ = child.start_kill();
                FlockError::Internal("flock-iroh-gateway exited before signaling ready".to_string())
            })?;

        let ready_evt: SidecarStdoutEvent = serde_json::from_str(&first_line).map_err(|e| {
            let _ = child.start_kill();
            FlockError::Internal(format!(
                "invalid ready JSON from flock-iroh-gateway: {e} ({first_line})"
            ))
        })?;

        let (control_port, endpoint_id, home_relay, direct_addrs) = match ready_evt {
            SidecarStdoutEvent::Ready {
                control_port,
                endpoint_id,
                home_relay,
                direct_addrs,
            } => (control_port, endpoint_id, home_relay, direct_addrs),
            other => {
                let _ = child.start_kill();
                return Err(FlockError::Internal(format!(
                    "expected Ready event from flock-iroh-gateway, got {other:?}"
                )));
            }
        };

        tracing::info!(
            endpoint_id = %endpoint_id,
            relay_mode = %fp.relay_mode.as_str(),
            control_port = control_port,
            "iroh federation sidecar bound"
        );

        // Background stdout reader processes live home_relay updates and path_update telemetry.
        let st_stdout = Arc::clone(state);
        let stdout_task = tokio::spawn(async move {
            while let Ok(Some(line)) = stdout_lines.next_line().await {
                let Ok(evt) = serde_json::from_str::<SidecarStdoutEvent>(&line) else {
                    continue;
                };
                match evt {
                    SidecarStdoutEvent::Status {
                        home_relay,
                        direct_addrs,
                    } => {
                        let mut changed = false;
                        if let Some(ref mut rt) = *st_stdout.federation.iroh.runtime.write().await {
                            if rt.home_relay != home_relay || rt.direct_addrs != direct_addrs {
                                rt.home_relay = home_relay;
                                rt.direct_addrs = direct_addrs;
                                changed = true;
                            }
                        }
                        if changed {
                            st_stdout.broadcast_ui(WsUiEvent::FederationUpdated);
                        }
                    }
                    SidecarStdoutEvent::PathUpdate {
                        conn_id,
                        transport_kind,
                        rtt_ms,
                    } => {
                        let target = st_stdout
                            .federation
                            .iroh
                            .active_links
                            .read()
                            .await
                            .get(&conn_id)
                            .cloned();
                        if let Some((link, hub_id_opt)) = target {
                            if let Some(rtt) = rtt_ms {
                                link.latency_ms.store(rtt, Ordering::Relaxed);
                            }
                            let changed = link.set_transport_kind(&transport_kind).await;
                            let resolved_hid = match hub_id_opt {
                                Some(hid) => Some(hid),
                                None => {
                                    let nid = link.remote_node_id.read().await.clone();
                                    nid.and_then(|n| {
                                        st_stdout
                                            .store
                                            .get_remote_hub_by_node_id(&n)
                                            .ok()
                                            .flatten()
                                            .map(|h| h.id)
                                    })
                                }
                            };
                            if let Some(hid) = resolved_hid {
                                let mut rt = st_stdout.federation.hub_runtime.write().await;
                                if let Some(entry) = rt.get_mut(&hid) {
                                    entry.transport_kind = Some(transport_kind);
                                    if rtt_ms.is_some() {
                                        entry.latency_ms = rtt_ms;
                                    }
                                }
                            }
                            if changed {
                                st_stdout.broadcast_ui(WsUiEvent::FederationUpdated);
                            }
                        }
                    }
                    SidecarStdoutEvent::Ready { .. } => {}
                }
            }
            // Sidecar exited; notify reconciler to respawn if still desired.
            st_stdout.federation.iroh.notify_reconcile();
        });

        // Inbound loopback bridge listener receives QUIC connections accepted by the sidecar.
        let st_inbound = Arc::clone(state);
        let expected_tok = bridge_token.clone();
        let inbound_task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = inbound_listener.accept().await {
                let _ = stream.set_nodelay(true);
                let st = Arc::clone(&st_inbound);
                let tok = expected_tok.clone();
                tokio::spawn(async move {
                    let header: InboundBridgeHeader = match tokio::time::timeout(
                        IROH_HANDSHAKE_TIMEOUT,
                        read_length_prefixed_json(&mut stream, MAX_CTRL_FRAME_BYTES),
                    )
                    .await
                    {
                        Ok(Ok(Some(h))) => h,
                        _ => return,
                    };
                    if !crate::auth::constant_time_eq(&header.token, &tok) {
                        return;
                    }
                    if header.alpn == ALPN_FEDERATION {
                        handle_inbound_iroh_federation(stream, header, st).await;
                    } else if header.alpn == ALPN_PAIRING {
                        handle_inbound_iroh_pairing(stream, header, st).await;
                    }
                });
            }
        });

        *self.runtime.write().await = Some(ActiveSidecarRuntime {
            fingerprint: fp.clone(),
            control_port,
            bridge_token,
            endpoint_id,
            home_relay,
            direct_addrs,
            _stdin: stdin,
            child,
            stdout_abort: stdout_task.abort_handle(),
            inbound_abort: inbound_task.abort_handle(),
        });
        Ok(())
    }

    async fn open_sidecar_stream(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        alpn: &str,
        conn_id: String,
        timeout: Duration,
    ) -> Result<(TcpStream, OutboundDialReply)> {
        let (control_port, bridge_token) = self.ensure_running(state).await?;
        let mut stream = tokio::time::timeout(
            Duration::from_secs(4),
            TcpStream::connect(("127.0.0.1", control_port)),
        )
        .await
        .map_err(|_| FlockError::Internal("connect to local iroh sidecar timed out".to_string()))?
        .map_err(|e| FlockError::Internal(format!("connect to local iroh sidecar failed: {e}")))?;
        let _ = stream.set_nodelay(true);

        write_length_prefixed_json(
            &mut stream,
            &OutboundDialCommand {
                token: bridge_token,
                conn_id,
                target_url: target_url.to_string(),
                alpn: alpn.to_string(),
            },
            MAX_CTRL_FRAME_BYTES,
        )
        .await?;

        let reply: OutboundDialReply = tokio::time::timeout(
            timeout,
            read_length_prefixed_json(&mut stream, MAX_CTRL_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal(format!("iroh dial timeout to {target_url}")))??
        .ok_or_else(|| {
            FlockError::Internal("iroh sidecar closed control stream unexpectedly".to_string())
        })?;

        if !reply.ok {
            return Err(FlockError::Internal(
                reply
                    .error
                    .unwrap_or_else(|| format!("iroh dial to {target_url} failed")),
            ));
        }
        Ok((stream, reply))
    }

    /// Dials a remote `iroh://<EndpointId>[?relay=...&addr=...]` hub via the sidecar,
    /// performs the mandatory bearer-token first-frame Auth handshake, and returns a transport.
    pub async fn dial_federation_link(
        &self,
        state: &Arc<HubState>,
        raw_url: &str,
        auth_token: &str,
    ) -> Result<(String, FederationFrameTransport)> {
        let normalized = normalize_federation_url(raw_url);
        let bridge_conn_id = Uuid::new_v4().to_string();
        let (mut stream, reply) = self
            .open_sidecar_stream(
                state,
                &normalized,
                ALPN_FEDERATION,
                bridge_conn_id.clone(),
                IROH_CONNECT_TIMEOUT,
            )
            .await?;

        tokio::time::timeout(
            IROH_HANDSHAKE_TIMEOUT,
            write_length_prefixed_json(
                &mut stream,
                &FederationFrame::Auth {
                    token: auth_token.trim().to_string(),
                },
                MAX_FED_FRAME_BYTES,
            ),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh auth write timeout".to_string()))??;

        let auth_resp: FederationFrame = tokio::time::timeout(
            IROH_HANDSHAKE_TIMEOUT,
            read_length_prefixed_json(&mut stream, MAX_FED_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh auth response timeout".to_string()))??
        .ok_or_else(|| {
            FlockError::PermissionDenied("remote closed iroh stream before auth reply".to_string())
        })?;

        match auth_resp {
            FederationFrame::AuthResult { ok: true, .. } => Ok((
                normalized,
                FederationFrameTransport::IrohBridge {
                    stream,
                    bridge_conn_id,
                    initial_kind: reply
                        .transport_kind
                        .unwrap_or_else(|| "iroh_relay".to_string()),
                    initial_rtt: reply.rtt_ms,
                },
            )),
            FederationFrame::AuthResult { ok: false, error } => {
                let _ = stream.shutdown().await;
                Err(FlockError::PermissionDenied(error.unwrap_or_else(|| {
                    "remote iroh node rejected auth token".to_string()
                })))
            }
            _ => {
                let _ = stream.shutdown().await;
                Err(FlockError::Internal(
                    "unexpected first frame from remote iroh node".to_string(),
                ))
            }
        }
    }

    /// Performs a one-shot authenticated `info` + `get_peers` probe against an `iroh://` hub.
    pub async fn probe_over_iroh(
        &self,
        state: &Arc<HubState>,
        raw_url: &str,
        auth_token: &str,
    ) -> Result<(String, String, Value, Value)> {
        let (conn_url, transport) = self
            .dial_federation_link(state, raw_url, auth_token)
            .await?;
        let FederationFrameTransport::IrohBridge {
            mut stream,
            initial_kind,
            ..
        } = transport
        else {
            unreachable!();
        };

        let cfg = state.federation.config_snapshot().await;
        let hello = FederationFrame::Hello {
            node_id: cfg.node_id.clone(),
            display_name: cfg.display_name.clone(),
            os: std::env::consts::OS.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            callback_url: state.federation.preferred_callback_url(&cfg).await,
            local_peers: Vec::new(),
        };
        write_length_prefixed_json(&mut stream, &hello, MAX_FED_FRAME_BYTES).await?;

        let info_val = iroh_oneshot_rpc(&mut stream, "info", json!({})).await?;
        let peers_val = iroh_oneshot_rpc(&mut stream, "get_peers", json!({})).await?;

        let _ = stream.shutdown().await;
        Ok((conn_url, initial_kind, info_val, peers_val))
    }

    /// Sends a 6-digit consent pairing request over `b"flock/pair/1"` to an `iroh://` peer.
    pub async fn pair_request_over_iroh(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        payload: PairRequestPayload,
    ) -> Result<PairRequestAck> {
        let resp = self
            .send_pair_envelope(state, target_url, IrohPairEnvelope::Request { payload })
            .await?;
        match resp {
            IrohPairResponse::Ack { ack } => Ok(ack),
            IrohPairResponse::Error { message } => Err(FlockError::PermissionDenied(message)),
            other => Err(FlockError::Internal(format!(
                "unexpected iroh pair response: {other:?}"
            ))),
        }
    }

    /// Polls pairing approval status over `b"flock/pair/1"` from an `iroh://` peer.
    pub async fn pair_poll_over_iroh(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        request_id: String,
        poll_secret: String,
    ) -> Result<PairStatusPollResponse> {
        let resp = self
            .send_pair_envelope(
                state,
                target_url,
                IrohPairEnvelope::Poll {
                    request_id,
                    poll_secret,
                },
            )
            .await?;
        match resp {
            IrohPairResponse::Status { status } => Ok(status),
            IrohPairResponse::Error { message } => Err(FlockError::NotFound(message)),
            other => Err(FlockError::Internal(format!(
                "unexpected iroh pair poll response: {other:?}"
            ))),
        }
    }

    async fn send_pair_envelope(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        envelope: IrohPairEnvelope,
    ) -> Result<IrohPairResponse> {
        let (mut stream, _) = self
            .open_sidecar_stream(
                state,
                target_url,
                ALPN_PAIRING,
                Uuid::new_v4().to_string(),
                IROH_PAIR_TIMEOUT,
            )
            .await?;

        tokio::time::timeout(
            IROH_HANDSHAKE_TIMEOUT,
            write_length_prefixed_json(&mut stream, &envelope, MAX_PAIR_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh pair write timeout".to_string()))??;
        let _ = stream.shutdown().await;

        let resp: IrohPairResponse = tokio::time::timeout(
            IROH_PAIR_TIMEOUT,
            read_length_prefixed_json(&mut stream, MAX_PAIR_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh pair read timeout".to_string()))??
        .ok_or_else(|| {
            FlockError::Internal("remote closed iroh pair stream without response".to_string())
        })?;
        Ok(resp)
    }
}

async fn iroh_oneshot_rpc(stream: &mut TcpStream, method: &str, params: Value) -> Result<Value> {
    let rpc_id = Uuid::new_v4().to_string();
    write_length_prefixed_json(
        stream,
        &FederationFrame::RpcRequest {
            rpc_id: rpc_id.clone(),
            method: method.to_string(),
            params,
        },
        MAX_FED_FRAME_BYTES,
    )
    .await?;

    let deadline = tokio::time::Instant::now() + IROH_HANDSHAKE_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(FlockError::Internal(format!(
                "iroh probe RPC '{method}' timed out"
            )));
        }
        let frame: FederationFrame = tokio::time::timeout(
            remaining,
            read_length_prefixed_json(stream, MAX_FED_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal(format!("iroh probe RPC '{method}' timed out")))??
        .ok_or_else(|| {
            FlockError::Internal(format!(
                "remote closed iroh stream during probe RPC '{method}'"
            ))
        })?;
        match frame {
            FederationFrame::RpcResponse {
                rpc_id: rid,
                ok,
                result,
                error,
            } if rid == rpc_id => {
                if ok {
                    return Ok(result.unwrap_or(Value::Null));
                }
                return Err(FlockError::Internal(
                    error.unwrap_or_else(|| format!("remote iroh RPC '{method}' failed")),
                ));
            }
            FederationFrame::Hello { .. }
            | FederationFrame::Ping { .. }
            | FederationFrame::Pong { .. }
            | FederationFrame::Event { .. } => continue,
            _ => continue,
        }
    }
}

async fn handle_inbound_iroh_federation(
    mut stream: TcpStream,
    header: InboundBridgeHeader,
    state: Arc<HubState>,
) {
    let first_frame = match tokio::time::timeout(
        IROH_HANDSHAKE_TIMEOUT,
        read_length_prefixed_json::<_, FederationFrame>(&mut stream, MAX_FED_FRAME_BYTES),
    )
    .await
    {
        Ok(Ok(Some(f))) => f,
        _ => return,
    };

    let provided_token = match first_frame {
        FederationFrame::Auth { token } => token,
        _ => {
            let _ = write_length_prefixed_json(
                &mut stream,
                &FederationFrame::AuthResult {
                    ok: false,
                    error: Some("first frame must be Auth".to_string()),
                },
                MAX_FED_FRAME_BYTES,
            )
            .await;
            let _ = stream.shutdown().await;
            return;
        }
    };

    let caller = match state
        .federation
        .verify_inbound_federation_token(&provided_token)
        .await
    {
        Ok(identity) => identity,
        Err(err) => {
            let _ = write_length_prefixed_json(
                &mut stream,
                &FederationFrame::AuthResult {
                    ok: false,
                    error: Some(err.to_string()),
                },
                MAX_FED_FRAME_BYTES,
            )
            .await;
            let _ = stream.shutdown().await;
            return;
        }
    };

    if write_length_prefixed_json(
        &mut stream,
        &FederationFrame::AuthResult {
            ok: true,
            error: None,
        },
        MAX_FED_FRAME_BYTES,
    )
    .await
    .is_err()
    {
        return;
    }

    let (conn_raw, rx) = FederationLinkConn::new(
        Some(format!("iroh://{}", header.remote_id)),
        Some(caller.token_id.clone()),
        caller.remote_node_id.clone(),
    );
    let link = Arc::new(conn_raw);
    if let Some(ref nid) = caller.remote_node_id {
        *link.remote_node_id.write().await = Some(nid.clone());
        let old = state
            .federation
            .inbound_conns
            .write()
            .await
            .insert(nid.clone(), Arc::clone(&link));
        if let Some(prev) = old {
            prev.fail_all_pending();
            prev.close_notify.notify_one();
        }
    }

    drive_federation_link(
        Arc::clone(&state),
        Arc::clone(&link),
        rx,
        None,
        true,
        FederationFrameTransport::IrohBridge {
            stream,
            bridge_conn_id: header.conn_id,
            initial_kind: header.transport_kind,
            initial_rtt: header.rtt_ms,
        },
    )
    .await;

    cleanup_inbound_conn(&state, &link).await;
}

async fn handle_inbound_iroh_pairing(
    mut stream: TcpStream,
    header: InboundBridgeHeader,
    state: Arc<HubState>,
) {
    let req = match tokio::time::timeout(
        IROH_HANDSHAKE_TIMEOUT,
        read_length_prefixed_json::<_, IrohPairEnvelope>(&mut stream, MAX_PAIR_FRAME_BYTES),
    )
    .await
    {
        Ok(Ok(Some(env))) => env,
        _ => return,
    };

    let resp = match req {
        IrohPairEnvelope::Request { mut payload } => {
            if payload.from_url.trim().is_empty() {
                payload.from_url = format!("iroh://{}", header.remote_id);
            }
            match state
                .federation
                .handle_incoming_pair_request_with_origin(
                    &state,
                    payload,
                    None,
                    Some(format!("iroh:{}", header.remote_id)),
                )
                .await
            {
                Ok(ack) => IrohPairResponse::Ack { ack },
                Err(e) => IrohPairResponse::Error {
                    message: e.to_string(),
                },
            }
        }
        IrohPairEnvelope::Poll {
            request_id,
            poll_secret,
        } => match state
            .federation
            .poll_incoming_pair_status(&state, &request_id, &poll_secret)
            .await
        {
            Ok(status) => IrohPairResponse::Status { status },
            Err(e) => IrohPairResponse::Error {
                message: e.to_string(),
            },
        },
    };

    let _ = write_length_prefixed_json(&mut stream, &resp, MAX_PAIR_FRAME_BYTES).await;
    let _ = stream.shutdown().await;
}

fn gateway_binary_filename() -> &'static str {
    if cfg!(windows) {
        "flock-iroh-gateway.exe"
    } else {
        "flock-iroh-gateway"
    }
}

pub fn release_asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("flock-iroh-gateway-aarch64-apple-darwin"),
        ("macos", "x86_64") => Some("flock-iroh-gateway-x86_64-apple-darwin"),
        ("windows", "x86_64") => Some("flock-iroh-gateway-x86_64-pc-windows-msvc.exe"),
        ("linux", "x86_64") => Some("flock-iroh-gateway-x86_64-unknown-linux-gnu"),
        _ => None,
    }
}

fn direct_tag_release_urls(tag: &str, asset_name: &str) -> (String, String) {
    (
        format!("https://github.com/{GITHUB_REPO}/releases/download/{tag}/{asset_name}"),
        format!("https://github.com/{GITHUB_REPO}/releases/download/{tag}/SHA256SUMS.txt"),
    )
}

fn direct_latest_release_urls(asset_name: &str) -> (String, String) {
    (
        format!("https://github.com/{GITHUB_REPO}/releases/latest/download/{asset_name}"),
        format!("https://github.com/{GITHUB_REPO}/releases/latest/download/SHA256SUMS.txt"),
    )
}

/// Opens the download stream for `asset_name`, preferring direct `github.com/releases/download`
/// URLs (which bypass `api.github.com`'s 60 req/hr unauthenticated IP rate limit) and falling back
/// to the GitHub Releases API only when both direct tag and `/latest/` return 404.
async fn open_github_release_download(
    client: &reqwest::Client,
    asset_name: &str,
    ua: &str,
) -> Result<(reqwest::Response, String, Option<String>)> {
    let exact_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let direct_candidates = [
        direct_tag_release_urls(&exact_tag, asset_name),
        direct_latest_release_urls(asset_name),
    ];

    for (dl_url, sums_url) in direct_candidates {
        match client
            .get(&dl_url)
            .header("User-Agent", ua)
            .timeout(Duration::from_secs(300))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                return Ok((resp, dl_url, Some(sums_url)));
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                continue;
            }
            Ok(resp) => {
                return Err(FlockError::Internal(format!(
                    "download failed with HTTP {} from {dl_url}",
                    resp.status()
                )));
            }
            Err(_) => {
                continue;
            }
        }
    }

    let (api_dl_url, api_sums_url) = resolve_github_release_asset(client, asset_name).await?;
    let resp = client
        .get(&api_dl_url)
        .header("User-Agent", ua)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("download request failed: {e}")))?;
    Ok((resp, api_dl_url, api_sums_url))
}

async fn resolve_github_release_asset(
    client: &reqwest::Client,
    asset_name: &str,
) -> Result<(String, Option<String>)> {
    let ua = format!("flock/{}", env!("CARGO_PKG_VERSION"));
    let exact_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let exact_url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/tags/{exact_tag}");

    if let Ok(resp) = client
        .get(&exact_url)
        .header("User-Agent", &ua)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(rel) = resp.json::<Value>().await
        && let Some(found) = extract_asset_pair(&rel, asset_name)
    {
        return Ok(found);
    }

    let list_url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases?per_page=15");
    let resp = client
        .get(&list_url)
        .header("User-Agent", &ua)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("query GitHub releases failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(FlockError::Internal(format!(
            "GitHub releases API returned HTTP {}",
            resp.status()
        )));
    }
    let releases: Vec<Value> = resp
        .json()
        .await
        .map_err(|e| FlockError::Internal(format!("parse GitHub releases JSON failed: {e}")))?;
    for rel in releases {
        if let Some(found) = extract_asset_pair(&rel, asset_name) {
            return Ok(found);
        }
    }

    Err(FlockError::NotFound(format!(
        "no GitHub release currently publishes '{asset_name}'"
    )))
}

fn extract_asset_pair(release: &Value, asset_name: &str) -> Option<(String, Option<String>)> {
    let assets = release.get("assets")?.as_array()?;
    let mut main_url: Option<String> = None;
    let mut sums_url: Option<String> = None;
    for a in assets {
        let name = a.get("name").and_then(Value::as_str)?;
        let dl = a.get("browser_download_url").and_then(Value::as_str)?;
        if name == asset_name {
            main_url = Some(dl.to_string());
        } else if name == "SHA256SUMS.txt" {
            sums_url = Some(dl.to_string());
        }
    }
    main_url.map(|u| (u, sums_url))
}

async fn fetch_expected_sha256(
    client: &reqwest::Client,
    sums_url: &str,
    asset_name: &str,
) -> Result<Option<String>> {
    let resp = client
        .get(sums_url)
        .header("User-Agent", format!("flock/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("fetch SHA256SUMS.txt failed: {e}")))?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let text = resp.text().await.unwrap_or_default();
    for line in text.lines() {
        let trimmed = line.trim();
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(file) = parts.next() else { continue };
        let clean_file = file.trim_start_matches('*');
        if clean_file == asset_name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Ok(Some(hash.to_ascii_lowercase()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_release_urls_target_github_download_without_api_host() {
        let (dl, sums) =
            direct_tag_release_urls("v0.3.0", "flock-iroh-gateway-aarch64-apple-darwin");
        assert_eq!(
            dl,
            "https://github.com/CC19990113/flock/releases/download/v0.3.0/flock-iroh-gateway-aarch64-apple-darwin"
        );
        assert_eq!(
            sums,
            "https://github.com/CC19990113/flock/releases/download/v0.3.0/SHA256SUMS.txt"
        );
        assert!(!dl.contains("api.github.com"));

        let (latest_dl, latest_sums) =
            direct_latest_release_urls("flock-iroh-gateway-x86_64-pc-windows-msvc.exe");
        assert_eq!(
            latest_dl,
            "https://github.com/CC19990113/flock/releases/latest/download/flock-iroh-gateway-x86_64-pc-windows-msvc.exe"
        );
        assert_eq!(
            latest_sums,
            "https://github.com/CC19990113/flock/releases/latest/download/SHA256SUMS.txt"
        );
    }
}
