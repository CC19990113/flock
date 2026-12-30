use crate::federation::{cleanup_inbound_conn, FederationLinkConn};
use crate::federation_transport::{
    drive_federation_link, read_length_prefixed_json, write_length_prefixed_json,
    FederationFrameTransport, MAX_FED_FRAME_BYTES, MAX_PAIR_FRAME_BYTES,
};
use crate::state::HubState;
use flock_core::{
    format_iroh_url, is_iroh_url, is_semver_newer, normalize_federation_url, FederationConfig,
    FederationFrame, FlockError, InviteRedeemWireRequest, InviteRedeemWireResponse,
    IrohModuleActionResponse, IrohPairEnvelope, IrohPairResponse, IrohRelayMode, PairRequestAck,
    PairRequestPayload, PairStatusPollResponse, Result, WsUiEvent,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
// Cover 12 s to connect, 6 s to open the stream and 2 s for loopback overhead.
const IROH_DIAL_TIMEOUT: Duration = Duration::from_secs(12 + 6 + 2);
const IROH_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);
const IROH_PAIR_TIMEOUT: Duration = Duration::from_secs(12);
/// How long a resolved "latest release" answer is trusted before a background re-check.
const LATEST_RELEASE_TTL: Duration = Duration::from_secs(30 * 60);
/// Retry delay after a failed release check (so offline machines do not hammer GitHub).
const LATEST_RELEASE_RETRY_AFTER: Duration = Duration::from_secs(2 * 60);
/// Per-request timeout for the release-detection `HEAD` probes.
const RELEASE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CHECKSUM_MANIFEST_BYTES: usize = 64 * 1024;
const SWAP_MAX_ATTEMPTS: u32 = 5;

struct GithubReleases {
    web: String,
    api: String,
}

impl GithubReleases {
    fn official() -> Self {
        Self {
            web: format!("https://github.com/{GITHUB_REPO}/releases"),
            api: format!("https://api.github.com/repos/{GITHUB_REPO}/releases"),
        }
    }

    fn direct_tag_release_urls(&self, tag: &str, asset_name: &str) -> (String, String) {
        let base = format!("{}/download/{tag}", self.web);
        (
            format!("{base}/{asset_name}"),
            format!("{base}/SHA256SUMS.txt"),
        )
    }

    fn direct_latest_release_urls(&self, asset_name: &str) -> (String, String) {
        let base = format!("{}/latest/download", self.web);
        (
            format!("{base}/{asset_name}"),
            format!("{base}/SHA256SUMS.txt"),
        )
    }
}

/// `(binary path, mtime, length, probed version)` so that an in-place binary replacement at the
/// same path invalidates the cached `--version` probe immediately.
type CachedBinaryVersion = (PathBuf, Option<SystemTime>, Option<u64>, Option<String>);

#[derive(Debug, Clone, PartialEq, Eq)]
struct IrohEndpointFingerprint {
    binary_path: PathBuf,
    /// Version reported by the module binary, so an in-place upgrade restarts the sidecar.
    binary_version: Option<String>,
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
    pub iroh_module_update_available: bool,
    pub iroh_module_latest_version: Option<String>,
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

type ActiveLink = (Arc<FederationLinkConn>, Option<String>);

/// Manages Flock's optional, on-demand `flock-iroh-gateway` sidecar binary:
/// discovery, GitHub Release download with SHA-256 verification, process lifecycle,
/// loopback TCP bridge, and live path telemetry.
pub struct IrohGateway {
    flock_home: PathBuf,
    key_path: PathBuf,
    releases: GithubReleases,
    runtime: RwLock<Option<ActiveSidecarRuntime>>,
    reconcile_lock: TokioMutex<()>,
    last_error: RwLock<Option<String>>,
    download_state: RwLock<DownloadState>,
    cached_version: RwLock<Option<CachedBinaryVersion>>,
    cached_latest_release: RwLock<Option<(Instant, Option<String>)>>,
    release_check_in_flight: AtomicBool,
    // Synchronous so a cancelled driver can unregister in Drop. Never held across await.
    active_links: std::sync::Mutex<HashMap<String, ActiveLink>>,
    reconcile_notify: Arc<Notify>,
}

async fn kill_and_reap(child: &mut Child) {
    if let Err(e) = child.start_kill() {
        tracing::warn!("failed to terminate Iroh child: {e}");
    }
    match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!("failed to reap Iroh child: {e}"),
        Err(_) => tracing::warn!("timed out reaping Iroh child"),
    }
}

async fn probe_version(mut cmd: Command, deadline: Duration) -> Option<String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let mut child = cmd.spawn().ok()?;
    let mut output = Vec::new();
    let read = async {
        // Bound output as well as elapsed time for unexpected executables.
        child
            .stdout
            .take()?
            .take(4097)
            .read_to_end(&mut output)
            .await
            .ok()?;
        if output.len() > 4096 {
            return None;
        }
        child.wait().await.ok()
    };
    let Ok(Some(status)) = tokio::time::timeout(deadline, read).await else {
        kill_and_reap(&mut child).await;
        return None;
    };
    if !status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output).ok()?.trim();
    let version = text
        .strip_prefix("flock-iroh-gateway ")
        .unwrap_or(text)
        .trim();
    (!version.is_empty()).then(|| version.to_owned())
}

async fn accept_with_retry<T, F: Future<Output = std::io::Result<T>>>(
    mut accept: impl FnMut() -> F,
) -> T {
    loop {
        match accept().await {
            Ok(connection) => return connection,
            Err(e) => {
                tracing::warn!("Iroh inbound accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

fn child_running(status: std::io::Result<Option<std::process::ExitStatus>>) -> Result<bool> {
    status
        .map(|exit| exit.is_none())
        .map_err(|e| FlockError::Internal(format!("check Iroh gateway process failed: {e}")))
}

fn require_awake(sleeping: bool) -> Result<()> {
    if sleeping {
        Err(FlockError::Internal(
            "Iroh gateway unavailable during sleep".into(),
        ))
    } else {
        Ok(())
    }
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
            releases: GithubReleases::official(),
            runtime: RwLock::new(None),
            reconcile_lock: TokioMutex::new(()),
            last_error: RwLock::new(None),
            download_state: RwLock::new(DownloadState::default()),
            cached_version: RwLock::new(None),
            cached_latest_release: RwLock::new(None),
            release_check_in_flight: AtomicBool::new(false),
            active_links: std::sync::Mutex::new(HashMap::new()),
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

    /// Standard Flock-managed npm binary location.
    pub fn npm_managed_binary_path(&self) -> PathBuf {
        crate::modules::installer::npm_bin_path(&self.flock_home, "flock-iroh-gateway")
    }

    /// Resolves the active `flock-iroh-gateway` executable if installed.
    pub fn resolve_binary_path(&self) -> Option<PathBuf> {
        for env_key in ["FLOCK_MODULE_IROH_BIN", "FLOCK_IROH_GATEWAY_BIN"] {
            if let Ok(override_path) = std::env::var(env_key) {
                let p = PathBuf::from(override_path.trim());
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        let npm_managed = self.npm_managed_binary_path();
        if npm_managed.is_file() {
            return Some(npm_managed);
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

    pub async fn clear_cached_version(&self) {
        *self.cached_version.write().await = None;
    }

    pub async fn clear_last_error(&self) {
        *self.last_error.write().await = None;
    }

    pub async fn last_error_snapshot(&self) -> Option<String> {
        self.last_error.read().await.clone()
    }

    pub async fn is_running(&self) -> bool {
        self.live_runtime()
            .await
            .map(|guard| guard.is_some())
            .unwrap_or(false)
    }

    pub async fn shutdown_for_module_manager(&self, state: &Arc<HubState>) {
        let _guard = self.reconcile_lock.lock().await;
        self.shutdown_locked(state).await;
    }

    pub(crate) async fn probe_binary_version(&self, path: &Path) -> Option<String> {
        let (mtime, len) = match tokio::fs::metadata(path).await {
            Ok(m) => (m.modified().ok(), Some(m.len())),
            Err(_) => (None, None),
        };
        {
            let guard = self.cached_version.read().await;
            if let Some((cached_path, cached_mtime, cached_len, cached_ver)) = guard.as_ref()
                && cached_path == path
                && *cached_mtime == mtime
                && *cached_len == len
            {
                return cached_ver.clone();
            }
        }
        let mut cmd = Command::new(path);
        cmd.arg("--version");
        let ver = probe_version(cmd, VERSION_PROBE_TIMEOUT).await;
        *self.cached_version.write().await = Some((path.to_path_buf(), mtime, len, ver.clone()));
        ver
    }

    pub(crate) fn register_active_link(
        &self,
        bridge_conn_id: String,
        conn: Arc<FederationLinkConn>,
        outbound_hub_id: Option<String>,
    ) {
        self.active_links
            .lock()
            .unwrap()
            .insert(bridge_conn_id, (conn, outbound_hub_id));
    }

    pub(crate) fn unregister_active_link(&self, id: &str, conn: &Arc<FederationLinkConn>) {
        let mut links = self.active_links.lock().unwrap();
        if links
            .get(id)
            .is_some_and(|(link, _)| Arc::ptr_eq(link, conn))
        {
            links.remove(id);
        }
    }

    /// Returns a snapshot of module installation, download progress, and live endpoint state.
    pub async fn status_snapshot(&self, cfg: &FederationConfig) -> IrohStatusSnapshot {
        let dl = self.download_state.read().await.clone();
        let mut err = self.last_error.read().await.clone();
        let bin_path = self.resolve_binary_path();
        let module_installed = bin_path.is_some();
        let module_version = match bin_path.as_deref() {
            Some(p) => self.probe_binary_version(p).await,
            None => None,
        };
        let module_path = bin_path.map(|p| p.to_string_lossy().to_string());
        // Strictly local: only reads the cache populated by `maybe_refresh_latest_release`.
        let latest_version = self
            .cached_latest_release
            .read()
            .await
            .as_ref()
            .and_then(|(_, v)| v.clone());
        let update_available = module_installed
            && match (latest_version.as_deref(), module_version.as_deref()) {
                (Some(latest), Some(installed)) => is_semver_newer(latest, installed),
                _ => false,
            };

        let hint_relay = if cfg.iroh_relay_mode == IrohRelayMode::Custom {
            cfg.iroh_custom_relay_url.as_deref()
        } else {
            None
        };

        let runtime = self.live_runtime().await;
        let live = match &runtime {
            Ok(guard) => guard.as_ref(),
            Err(e) => {
                err = Some(e.to_string());
                None
            }
        };
        if let Some(rt) = live {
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
                iroh_module_update_available: update_available,
                iroh_module_latest_version: latest_version,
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
            iroh_module_update_available: update_available,
            iroh_module_latest_version: latest_version,
        }
    }

    /// Returns an `iroh://<EndpointId>?addr=<ip:port>` URL bound to local direct socket address(es).
    pub async fn local_direct_iroh_url(&self) -> Option<String> {
        let guard = self.live_runtime().await.ok()?;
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

    /// Installs the optional gateway. GitHub releases require a matching SHA-256 digest.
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

    /// Records the resolved latest release version, broadcasting a UI refresh when it changed.
    async fn store_latest_release(
        &self,
        state: &Arc<HubState>,
        latest: Option<String>,
        stamp: Instant,
    ) {
        let changed = {
            let mut guard = self.cached_latest_release.write().await;
            let prev = guard.as_ref().and_then(|(_, v)| v.clone());
            let changed = prev != latest;
            *guard = Some((stamp, latest));
            changed
        };
        if changed {
            state.broadcast_ui(WsUiEvent::FederationUpdated);
        }
    }

    /// Refreshes the cached latest published Iroh module version (never blocks `status_snapshot`).
    ///
    /// Uses only `github.com` redirect `HEAD` probes (no `api.github.com`, so no 60 req/hr limit).
    /// Honours `FLOCK_IROH_DISABLE_UPDATE_CHECK` and `FLOCK_IROH_LATEST_VERSION` (offline override).
    pub async fn maybe_refresh_latest_release(&self, state: &Arc<HubState>, force: bool) {
        if env_flag("FLOCK_IROH_DISABLE_UPDATE_CHECK") {
            return;
        }
        if let Ok(v) = std::env::var("FLOCK_IROH_LATEST_VERSION") {
            let v = normalize_version_tag(&v);
            if !v.is_empty() {
                self.store_latest_release(state, Some(v), Instant::now())
                    .await;
                return;
            }
        }
        if !force
            && let Some((at, _)) = self.cached_latest_release.read().await.as_ref()
            && at.elapsed() < LATEST_RELEASE_TTL
        {
            return;
        }
        if self
            .release_check_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let _guard = InFlightGuard(&self.release_check_in_flight);

        let Some(asset_name) = release_asset_name() else {
            return;
        };
        let pkg_version = env!("CARGO_PKG_VERSION");
        let latest_url = format!("{}/latest", self.releases.web);
        let (pkg_asset_url, _) = self
            .releases
            .direct_tag_release_urls(&format!("v{pkg_version}"), asset_name);
        let client = match release_probe_client() {
            Ok(c) => c,
            Err(_) => return,
        };
        let resolved =
            resolve_latest_release_with_urls(&client, &latest_url, pkg_version, &pkg_asset_url)
                .await;
        match resolved {
            Some(v) => {
                self.store_latest_release(state, Some(v), Instant::now())
                    .await
            }
            None => {
                // Keep any previously known version; retry sooner than the full TTL.
                let prev = self
                    .cached_latest_release
                    .read()
                    .await
                    .as_ref()
                    .and_then(|(_, v)| v.clone());
                let stamp = Instant::now()
                    .checked_sub(LATEST_RELEASE_TTL - LATEST_RELEASE_RETRY_AFTER)
                    .unwrap_or_else(Instant::now);
                self.store_latest_release(state, prev, stamp).await;
            }
        }
    }

    async fn begin_update(&self) -> Result<Option<String>> {
        let preferred_tag = self
            .cached_latest_release
            .read()
            .await
            .as_ref()
            .and_then(|(_, v)| v.clone());
        // Do not suspend between setting the flag and spawning the updater.
        {
            let mut dl = self.download_state.write().await;
            if dl.downloading {
                return Err(FlockError::InvalidRequest(
                    "Iroh gateway module download is already in progress".to_string(),
                ));
            }
            dl.downloading = true;
            dl.progress = Some(0);
            dl.error = None;
        }
        Ok(preferred_tag)
    }

    /// Starts an asynchronous in-place upgrade of the managed `flock-iroh-gateway`.
    ///
    /// The running sidecar keeps serving during download and release verification.
    /// Only then is it stopped, the binary swapped (with `.bak` rollback), and
    /// the supervisor notified to restart it on the new version.
    pub async fn start_update_module(
        &self,
        state: &Arc<HubState>,
    ) -> Result<IrohModuleActionResponse> {
        let managed = self.managed_binary_path();
        if let Ok(over) = std::env::var("FLOCK_IROH_GATEWAY_BIN") {
            let over = over.trim();
            if !over.is_empty() {
                let over_path = PathBuf::from(over);
                let same = over_path == managed
                    || matches!(
                        (std::fs::canonicalize(&over_path), std::fs::canonicalize(&managed)),
                        (Ok(a), Ok(b)) if a == b
                    );
                if !same {
                    return Err(FlockError::InvalidRequest(
                        "FLOCK_IROH_GATEWAY_BIN overrides the managed Iroh gateway binary; unset it before running in-place update".to_string(),
                    ));
                }
            }
        }

        if !managed.is_file() {
            if let Some(other) = self.resolve_binary_path() {
                return Err(FlockError::InvalidRequest(format!(
                    "Iroh gateway at {} is not the managed copy; it cannot be updated in place",
                    other.display()
                )));
            }
            // Nothing installed yet: an update degenerates into a fresh install.
            return self.start_install_module(state).await;
        }

        let current_version = self.probe_binary_version(&managed).await;
        let preferred_tag = self.begin_update().await?;
        state.broadcast_ui(WsUiEvent::FederationUpdated);

        let st = Arc::clone(state);
        tokio::spawn(async move {
            let gw = &st.federation.iroh;
            let res = gw
                .download_and_swap_inner(&st, preferred_tag.as_deref())
                .await;
            match res {
                Ok(path) => {
                    tracing::info!(
                        path = %path.display(),
                        "updated optional flock-iroh-gateway module"
                    );
                    {
                        let mut dl = gw.download_state.write().await;
                        dl.downloading = false;
                        dl.progress = Some(100);
                        dl.error = None;
                    }
                    *gw.last_error.write().await = None;
                }
                Err(err) => {
                    let msg = err.to_string();
                    tracing::warn!("flock-iroh-gateway update failed: {msg}");
                    let mut dl = gw.download_state.write().await;
                    dl.downloading = false;
                    dl.progress = None;
                    dl.error = Some(msg);
                }
            }
            st.federation.notify_supervisor();
            st.broadcast_ui(WsUiEvent::FederationUpdated);
        });

        Ok(IrohModuleActionResponse {
            installed: true,
            downloading: true,
            path: Some(managed.to_string_lossy().to_string()),
            version: current_version,
            message: "Started updating Iroh gateway module".to_string(),
        })
    }

    async fn download_and_swap_inner(
        &self,
        state: &Arc<HubState>,
        preferred_tag: Option<&str>,
    ) -> Result<PathBuf> {
        let (target, part) = self.download_verified_part(state, preferred_tag).await?;
        let _guard = self.reconcile_lock.lock().await;
        self.shutdown_locked(state).await;
        let swapped = swap_binary_atomically(&target, &part).await;
        *self.cached_version.write().await = None;
        swapped?;
        Ok(target)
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
        let (target_path, tmp_path) = self.download_verified_part(state, None).await?;
        // Another installer may have finished while we were downloading.
        tmp_path.persist_noclobber(&target_path).map_err(|e| {
            FlockError::Internal(format!(
                "finalize Iroh module at {} failed: {e}",
                target_path.display()
            ))
        })?;
        Ok(target_path)
    }

    /// Stage on the target volume. Only an explicit URL override can omit the release manifest.
    async fn download_verified_part(
        &self,
        state: &Arc<HubState>,
        preferred_tag: Option<&str>,
    ) -> Result<(PathBuf, tempfile::TempPath)> {
        let asset_name = release_asset_name().ok_or_else(|| {
            FlockError::InvalidRequest(format!(
                "unsupported platform {}/{} for prebuilt flock-iroh-gateway",
                std::env::consts::OS,
                std::env::consts::ARCH
            ))
        })?;

        let ua = format!("flock/{}", env!("CARGO_PKG_VERSION"));
        let (mut resp, expected_sha) = if let Ok(direct) = std::env::var("FLOCK_IROH_DOWNLOAD_URL")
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
            if !r.status().is_success() {
                return Err(FlockError::Internal(format!(
                    "download failed with HTTP {} from {url}",
                    r.status()
                )));
            }
            // A user-supplied standalone binary has no release manifest contract.
            (r, None)
        } else {
            let (response, sums_url) = open_github_release_download(
                &self.releases,
                &state.http_client,
                asset_name,
                &ua,
                preferred_tag,
            )
            .await?;
            let digest = fetch_expected_sha256(&state.http_client, &sums_url, asset_name).await?;
            (response, Some(digest))
        };

        let target_path = self.managed_binary_path();
        let parent = target_path.parent().expect("managed gateway is under bin");
        std::fs::create_dir_all(parent).map_err(|e| {
            FlockError::Internal(format!("create {} failed: {e}", parent.display()))
        })?;
        // Own a unique file until the final rename. A failed download, flush or
        // verification drops only this attempt's partial file.
        let (file, tmp_path) = tempfile::Builder::new()
            .prefix(".flock-iroh-")
            .suffix(".part")
            .tempfile_in(parent)
            .map_err(|e| FlockError::Internal(format!("create Iroh download file failed: {e}")))?
            .into_parts();
        let mut file = tokio::fs::File::from_std(file);

        let total_bytes = resp.content_length();
        let mut downloaded: u64 = 0;
        let mut last_pct: u8 = 0;
        let mut hasher = Sha256::new();

        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| FlockError::Internal(format!("download stream interrupted: {e}")))?
        {
            hasher.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|e| FlockError::Internal(format!("write download chunk failed: {e}")))?;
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
        file.flush()
            .await
            .map_err(|e| FlockError::Internal(format!("flush temp download file failed: {e}")))?;
        drop(file);

        if downloaded < 1024 {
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
            if actual != expected {
                return Err(FlockError::Internal(format!(
                    "SHA-256 checksum mismatch for {asset_name} (expected {expected}, got {actual})"
                )));
            }
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755)).map_err(
                |e| FlockError::Internal(format!("set Iroh executable mode failed: {e}")),
            )?;
        }

        Ok((target_path, tmp_path))
    }

    // Inbound service does not depend on the remote hub list. Otherwise
    // an unknown store state must not turn a live gateway off.
    async fn run_decision(
        &self,
        incoming: bool,
        outgoing: std::result::Result<bool, impl std::fmt::Display>,
    ) -> Option<bool> {
        match outgoing {
            Ok(has_hub) => Some(incoming || has_hub),
            Err(error) => {
                let msg = format!("list remote hubs for Iroh failed: {error}");
                tracing::warn!("{msg}");
                *self.last_error.write().await = Some(msg);
                incoming.then_some(true)
            }
        }
    }

    async fn live_runtime(
        &self,
    ) -> Result<tokio::sync::RwLockWriteGuard<'_, Option<ActiveSidecarRuntime>>> {
        let mut guard = self.runtime.write().await;
        if let Some(rt) = guard.as_mut()
            && !child_running(rt.child.try_wait())?
        {
            rt.stdout_abort.abort();
            rt.inbound_abort.abort();
            *guard = None;
            self.notify_reconcile();
        }
        Ok(guard)
    }

    async fn control_endpoint(&self, state: &HubState) -> Result<Option<(u16, String)>> {
        let runtime = self.live_runtime().await?;
        require_awake(state.is_sleeping())?;
        Ok(runtime
            .as_ref()
            .map(|rt| (rt.control_port, rt.bridge_token.clone())))
    }

    /// Reconciles the sidecar process with current federation config, remote hubs, and installation.
    pub async fn reconcile(&self, state: &Arc<HubState>) {
        let _guard = self.reconcile_lock.lock().await;
        if state.is_sleeping() {
            self.shutdown_locked(state).await;
            return;
        }
        let cfg = state.federation.config_snapshot().await;
        let has_enabled_iroh_hub = state.store.list_remote_hubs().map(|hubs| {
            hubs.into_iter().any(|h| {
                h.enabled && (is_iroh_url(&h.url) || h.fallback_urls.iter().any(|u| is_iroh_url(u)))
            })
        });
        let store_failed = has_enabled_iroh_hub.is_err();
        let Some(should_run) = self
            .run_decision(cfg.enabled && cfg.iroh_enabled, has_enabled_iroh_hub)
            .await
        else {
            state.broadcast_ui(WsUiEvent::FederationUpdated);
            return;
        };
        if !should_run {
            self.shutdown_locked(state).await;
            *self.last_error.write().await = None;
            return;
        }

        let Some(binary_path) = self.resolve_binary_path() else {
            if store_failed {
                state.broadcast_ui(WsUiEvent::FederationUpdated);
                return;
            }
            self.shutdown_locked(state).await;
            *self.last_error.write().await = None;
            return;
        };

        let binary_version = self.probe_binary_version(&binary_path).await;
        let desired_fp = IrohEndpointFingerprint {
            binary_path,
            binary_version,
            relay_mode: cfg.iroh_relay_mode,
            custom_relay_url: cfg.iroh_custom_relay_url.clone(),
        };

        let still_alive_matching = match self.live_runtime().await {
            Ok(runtime) => runtime
                .as_ref()
                .is_some_and(|rt| rt.fingerprint == desired_fp),
            Err(e) => {
                *self.last_error.write().await = Some(e.to_string());
                state.broadcast_ui(WsUiEvent::FederationUpdated);
                return;
            }
        };
        if still_alive_matching {
            if store_failed || self.last_error.write().await.take().is_some() {
                state.broadcast_ui(WsUiEvent::FederationUpdated);
            }
            return;
        }

        self.shutdown_locked(state).await;
        match self.start_sidecar_locked(state, &desired_fp).await {
            Ok(()) => {
                if !store_failed {
                    *self.last_error.write().await = None;
                }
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
        if let Some(endpoint) = self.control_endpoint(state).await? {
            return Ok(endpoint);
        }

        let _guard = self.reconcile_lock.lock().await;
        if let Some(endpoint) = self.control_endpoint(state).await? {
            return Ok(endpoint);
        }

        let Some(binary_path) = self.resolve_binary_path() else {
            return Err(FlockError::InvalidRequest(
                "Iroh NAT traversal module is not installed; download it in Federation settings or run 'flock federation iroh install'".to_string(),
            ));
        };
        let cfg = state.federation.config_snapshot().await;
        let binary_version = self.probe_binary_version(&binary_path).await;
        let fp = IrohEndpointFingerprint {
            binary_path,
            binary_version,
            relay_mode: cfg.iroh_relay_mode,
            custom_relay_url: cfg.iroh_custom_relay_url.clone(),
        };
        self.start_sidecar_locked(state, &fp).await?;
        *self.last_error.write().await = None;
        state.broadcast_ui(WsUiEvent::FederationUpdated);
        self.control_endpoint(state)
            .await?
            .ok_or_else(|| FlockError::Internal("iroh sidecar unavailable after start".to_string()))
    }

    /// Immediately shuts down the `flock-iroh-gateway` sidecar when entering deep sleep.
    pub async fn shutdown_for_sleep(&self, state: &Arc<HubState>) {
        let _guard = self.reconcile_lock.lock().await;
        self.shutdown_locked(state).await;
    }

    async fn shutdown_locked(&self, state: &Arc<HubState>) {
        let prev = self.runtime.write().await.take();
        if let Some(mut rt) = prev {
            rt.stdout_abort.abort();
            rt.inbound_abort.abort();
            drop(rt._stdin);
            kill_and_reap(&mut rt.child).await;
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

        require_awake(state.is_sleeping())?;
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
        let ready = async {
            let first_line = tokio::time::timeout(SIDECAR_START_TIMEOUT, stdout_lines.next_line())
                .await
                .map_err(|_| {
                    FlockError::Internal("timed out waiting for Iroh gateway ready".into())
                })?
                .map_err(|e| FlockError::Internal(format!("read Iroh gateway stdout failed: {e}")))?
                .ok_or_else(|| FlockError::Internal("Iroh gateway exited before ready".into()))?;
            match serde_json::from_str::<SidecarStdoutEvent>(&first_line) {
                Ok(SidecarStdoutEvent::Ready {
                    control_port,
                    endpoint_id,
                    home_relay,
                    direct_addrs,
                }) => Ok((control_port, endpoint_id, home_relay, direct_addrs)),
                Ok(_) => Err(FlockError::Internal(
                    "expected Iroh gateway Ready event".into(),
                )),
                Err(e) => Err(FlockError::Internal(format!(
                    "invalid Iroh gateway Ready event at column {}",
                    e.column()
                ))),
            }
        };
        let (control_port, endpoint_id, home_relay, direct_addrs) = match ready.await {
            Ok(ready) => ready,
            Err(e) => {
                kill_and_reap(&mut child).await;
                return Err(e);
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
                        if let Some(ref mut rt) = *st_stdout.federation.iroh.runtime.write().await
                            && (rt.home_relay != home_relay || rt.direct_addrs != direct_addrs)
                        {
                            rt.home_relay = home_relay;
                            rt.direct_addrs = direct_addrs;
                            changed = true;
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
                            .lock()
                            .unwrap()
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
            loop {
                let (mut stream, _) = accept_with_retry(|| inbound_listener.accept()).await;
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
            IROH_DIAL_TIMEOUT,
            read_length_prefixed_json(&mut stream, MAX_CTRL_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh dial timed out".into()))??
        .ok_or_else(|| {
            FlockError::Internal("iroh sidecar closed control stream unexpectedly".to_string())
        })?;

        if !reply.ok {
            return Err(FlockError::Internal(
                reply.error.unwrap_or_else(|| "iroh dial failed".into()),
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
            .open_sidecar_stream(state, &normalized, ALPN_FEDERATION, bridge_conn_id.clone())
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

        let reply_frame = tokio::time::timeout(
            IROH_HANDSHAKE_TIMEOUT,
            read_length_prefixed_json(&mut stream, MAX_FED_FRAME_BYTES),
        )
        .await
        .map_err(|_| FlockError::Internal("iroh auth response timeout".to_string()))??;
        check_auth_reply(reply_frame)?;
        Ok((
            normalized,
            FederationFrameTransport::IrohBridge {
                stream,
                bridge_conn_id,
                initial_kind: reply
                    .transport_kind
                    .unwrap_or_else(|| "iroh_relay".to_string()),
                initial_rtt: reply.rtt_ms,
            },
        ))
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
            _ => Err(FlockError::Internal("unexpected iroh pair response".into())),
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
            _ => Err(FlockError::Internal(
                "unexpected iroh pair poll response".into(),
            )),
        }
    }

    /// Redeems a one-time `flock-invite://` code over `b"flock/pair/1"` to an `iroh://` peer.
    pub async fn redeem_invite_over_iroh(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        payload: InviteRedeemWireRequest,
    ) -> Result<InviteRedeemWireResponse> {
        let resp = self
            .send_pair_envelope(state, target_url, IrohPairEnvelope::RedeemInvite { payload })
            .await?;
        match resp {
            IrohPairResponse::InviteRedeemed { response } => Ok(response),
            IrohPairResponse::Error { message } => Err(FlockError::PermissionDenied(message)),
            _ => Err(FlockError::Internal(
                "unexpected iroh invite redeem response".into(),
            )),
        }
    }

    async fn send_pair_envelope(
        &self,
        state: &Arc<HubState>,
        target_url: &str,
        envelope: IrohPairEnvelope,
    ) -> Result<IrohPairResponse> {
        let (mut stream, _) = self
            .open_sidecar_stream(state, target_url, ALPN_PAIRING, Uuid::new_v4().to_string())
            .await?;

        exchange_pair_frame(&mut stream, &envelope).await
    }
}

fn check_auth_reply(reply: Option<FederationFrame>) -> Result<()> {
    match reply {
        Some(FederationFrame::AuthResult { ok: true, .. }) => Ok(()),
        Some(FederationFrame::AuthResult { ok: false, .. }) => Err(FlockError::PermissionDenied(
            "Iroh authentication rejected".into(),
        )),
        None => Err(FlockError::Internal(
            "Iroh stream closed before auth reply".into(),
        )),
        Some(_) => Err(FlockError::Internal(
            "unexpected first frame from remote iroh node".into(),
        )),
    }
}

async fn exchange_pair_frame(
    stream: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin),
    envelope: &impl Serialize,
) -> Result<IrohPairResponse> {
    tokio::time::timeout(
        IROH_HANDSHAKE_TIMEOUT,
        write_length_prefixed_json(stream, envelope, MAX_PAIR_FRAME_BYTES),
    )
    .await
    .map_err(|_| FlockError::Internal("iroh pair write timeout".to_string()))??;
    // The length prefix delimits the request. EOF would start both bridges'
    // half-close timers before the peer has replied.
    tokio::time::timeout(
        IROH_PAIR_TIMEOUT,
        read_length_prefixed_json(stream, MAX_PAIR_FRAME_BYTES),
    )
    .await
    .map_err(|_| FlockError::Internal("iroh pair read timeout".to_string()))??
    .ok_or_else(|| {
        FlockError::Internal("remote closed iroh pair stream without response".to_string())
    })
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

    let (mut conn_raw, rx) = FederationLinkConn::new(
        Some(format!("iroh://{}", header.remote_id)),
        Some(caller.token_id.clone()),
        caller.remote_node_id.clone(),
    );
    conn_raw.scopes = Some(caller.scopes.clone());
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
        IrohPairEnvelope::RedeemInvite { mut payload } => {
            if payload.from_url.trim().is_empty() {
                payload.from_url = format!("iroh://{}", header.remote_id);
            }
            match state
                .federation
                .handle_incoming_invite_redeem(&state, payload, None)
                .await
            {
                Ok(response) => IrohPairResponse::InviteRedeemed { response },
                Err(e) => IrohPairResponse::Error {
                    message: e.to_string(),
                },
            }
        }
    };

    let _ = write_length_prefixed_json(&mut stream, &resp, MAX_PAIR_FRAME_BYTES).await;
    let _ = stream.shutdown().await;
}

pub(crate) fn gateway_binary_filename() -> &'static str {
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

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

fn normalize_version_tag(raw: &str) -> String {
    raw.trim().trim_start_matches(['v', 'V']).to_string()
}

/// Clears an `AtomicBool` in-flight flag on drop (including early returns and panics).
struct InFlightGuard<'a>(&'a AtomicBool);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn release_probe_client() -> std::result::Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(RELEASE_CHECK_TIMEOUT)
        .build()
}

/// Extracts the version from a `Location: .../releases/tag/vX.Y.Z` redirect target.
fn version_from_release_location(location: &str) -> Option<String> {
    let tag = location.split("/releases/tag/").nth(1)?;
    let tag = tag.split(['?', '#']).next()?.trim_end_matches('/');
    let v = normalize_version_tag(tag);
    if v.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        Some(v)
    } else {
        None
    }
}

/// Resolves the latest published release version via redirect-only `HEAD` probes.
///
/// 1. `HEAD latest_url` (no redirect follow) -> `Location: .../tag/vX.Y.Z`.
/// 2. Anti-loop guard for unreleased dev builds: only when `pkg_version` is newer than that tag,
///    `HEAD pkg_asset_url`; promote to `pkg_version` solely on `200`/`302`, so a build whose
///    release assets are not published never advertises (and loops on) its own version.
async fn resolve_latest_release_with_urls(
    client: &reqwest::Client,
    latest_url: &str,
    pkg_version: &str,
    pkg_asset_url: &str,
) -> Option<String> {
    let ua = format!("flock/{pkg_version}");
    let resp = client
        .head(latest_url)
        .header("User-Agent", &ua)
        .send()
        .await
        .ok()?;
    if !resp.status().is_redirection() {
        return None;
    }
    let location = resp
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()?;
    let github_latest = version_from_release_location(location)?;

    if is_semver_newer(pkg_version, &github_latest)
        && let Ok(asset_resp) = client
            .head(pkg_asset_url)
            .header("User-Agent", &ua)
            .send()
            .await
        && matches!(asset_resp.status().as_u16(), 200 | 302)
    {
        return Some(pkg_version.to_string());
    }
    Some(github_latest)
}

fn backup_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".bak");
    PathBuf::from(name)
}

fn swap_binary_once<F>(target: &Path, part: &Path, rename_part: F) -> std::io::Result<()>
where
    F: Fn(&Path, &Path) -> std::io::Result<()>,
{
    let bak = backup_path(target);
    let had_target = target.exists();
    if had_target {
        let _ = std::fs::remove_file(&bak);
        std::fs::rename(target, &bak)?;
    }
    match rename_part(part, target) {
        Ok(()) => {
            let _ = std::fs::remove_file(&bak);
            Ok(())
        }
        Err(e) => {
            if had_target && let Err(restore_err) = std::fs::rename(&bak, target) {
                tracing::error!(
                    "failed to restore {} from backup after swap failure: {restore_err}",
                    target.display()
                );
            }
            Err(e)
        }
    }
}

async fn swap_binary_with<F>(target: &Path, part: &Path, rename_part: F) -> Result<()>
where
    F: Fn(&Path, &Path) -> std::io::Result<()>,
{
    if !part.is_file() {
        return Err(FlockError::Internal(format!(
            "verified Iroh module download {} is missing",
            part.display()
        )));
    }
    let mut last_err = None;
    for attempt in 0..SWAP_MAX_ATTEMPTS {
        match swap_binary_once(target, part, &rename_part) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                // Windows may briefly hold the old `.exe` handle after the process exits.
                tokio::time::sleep(Duration::from_millis(100 * u64::from(attempt + 1))).await;
            }
        }
    }
    Err(FlockError::Internal(format!(
        "swap Iroh module at {} failed after {SWAP_MAX_ATTEMPTS} attempts: {}",
        target.display(),
        last_err.map(|e| e.to_string()).unwrap_or_default()
    )))
}

/// Atomically replaces `target` with `part`, keeping `target.bak` for rollback if the final
/// rename fails. On success the backup is removed.
pub(crate) async fn swap_binary_atomically(target: &Path, part: &Path) -> Result<()> {
    swap_binary_with(target, part, |from, to| std::fs::rename(from, to)).await
}

/// Prefer direct URLs to avoid the GitHub API rate limit. Once an asset is
/// selected, its own manifest is mandatory. Never retry a different release
/// after a verification error.
async fn open_github_release_download(
    releases: &GithubReleases,
    client: &reqwest::Client,
    asset_name: &str,
    ua: &str,
    preferred_tag: Option<&str>,
) -> Result<(reqwest::Response, String)> {
    let exact_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let mut direct_candidates = Vec::with_capacity(3);
    if let Some(tag) = preferred_tag.map(str::trim).filter(|t| !t.is_empty()) {
        let tag = format!("v{}", tag.trim_start_matches(['v', 'V']));
        if tag != exact_tag && valid_release_component(&tag) {
            direct_candidates.push(releases.direct_tag_release_urls(&tag, asset_name));
        }
    }
    direct_candidates.push(releases.direct_tag_release_urls(&exact_tag, asset_name));
    direct_candidates.push(releases.direct_latest_release_urls(asset_name));

    for (dl_url, sums_url) in direct_candidates {
        match client
            .get(&dl_url)
            .header("User-Agent", ua)
            .timeout(Duration::from_secs(300))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                return Ok((resp, sums_url));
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

    let (api_dl_url, api_sums_url) =
        resolve_github_release_asset(releases, client, asset_name).await?;
    let resp = client
        .get(&api_dl_url)
        .header("User-Agent", ua)
        .timeout(Duration::from_secs(300))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("download request failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(FlockError::Internal(format!(
            "download failed with HTTP {} from {api_dl_url}",
            resp.status()
        )));
    }
    Ok((resp, api_sums_url))
}

async fn resolve_github_release_asset(
    releases: &GithubReleases,
    client: &reqwest::Client,
    asset_name: &str,
) -> Result<(String, String)> {
    let ua = format!("flock/{}", env!("CARGO_PKG_VERSION"));
    let exact_tag = format!("v{}", env!("CARGO_PKG_VERSION"));
    let exact_url = format!("{}/tags/{exact_tag}", releases.api);

    if let Ok(resp) = client
        .get(&exact_url)
        .header("User-Agent", &ua)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(rel) = resp.json::<Value>().await
        && let Some(found) = extract_asset_pair(releases, &rel, asset_name)?
    {
        return Ok(found);
    }

    let list_url = format!("{}?per_page=15", releases.api);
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
    let results: Vec<Value> = resp
        .json()
        .await
        .map_err(|e| FlockError::Internal(format!("parse GitHub releases JSON failed: {e}")))?;
    for rel in results {
        if let Some(found) = extract_asset_pair(releases, &rel, asset_name)? {
            return Ok(found);
        }
    }

    Err(FlockError::NotFound(format!(
        "no GitHub release currently publishes '{asset_name}'"
    )))
}

pub(crate) fn valid_release_component(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
}

/// Only releases without this platform's gateway can be skipped. An incomplete
/// pair is an error, even if an older release has both files.
fn extract_asset_pair(
    releases: &GithubReleases,
    release: &Value,
    asset_name: &str,
) -> Result<Option<(String, String)>> {
    let Some(assets) = release.get("assets").and_then(Value::as_array) else {
        return Ok(None);
    };
    if !assets.iter().any(|a| a["name"] == asset_name) {
        return Ok(None);
    }
    let tag = release["tag_name"]
        .as_str()
        .filter(|tag| valid_release_component(tag))
        .ok_or_else(|| FlockError::Internal("invalid GitHub release tag".into()))?;
    let (download, sums) = releases.direct_tag_release_urls(tag, asset_name);
    for (name, expected) in [(asset_name, &download), ("SHA256SUMS.txt", &sums)] {
        let mut matches = assets.iter().filter(|a| a["name"] == name);
        let url = matches
            .next()
            .and_then(|a| a["browser_download_url"].as_str())
            .ok_or_else(|| {
                FlockError::Internal(format!("GitHub release {tag} is missing {name}"))
            })?;
        if matches.next().is_some() || url.replace("%2B", "+").replace("%2b", "+") != *expected {
            return Err(FlockError::Internal(format!(
                "duplicate or invalid {name} URL in GitHub release {tag}"
            )));
        }
    }
    Ok(Some((download, sums)))
}

pub(crate) async fn fetch_expected_sha256(
    client: &reqwest::Client,
    sums_url: &str,
    asset_name: &str,
) -> Result<String> {
    let mut resp = client
        .get(sums_url)
        .header("User-Agent", format!("flock/{}", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| FlockError::Internal(format!("fetch SHA256SUMS.txt failed: {e}")))?;
    // Partial content could hide a later conflicting row.
    if resp.status() != reqwest::StatusCode::OK {
        return Err(FlockError::Internal(format!(
            "fetch SHA256SUMS.txt failed with HTTP {}",
            resp.status()
        )));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| FlockError::Internal(format!("read SHA256SUMS.txt failed: {e}")))?
    {
        if chunk.len() > MAX_CHECKSUM_MANIFEST_BYTES - bytes.len() {
            return Err(FlockError::Internal("SHA256SUMS.txt is too large".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| FlockError::Internal("invalid UTF-8 in SHA256SUMS.txt".into()))?;
    parse_expected_sha256(text, asset_name)
}

pub(crate) fn parse_expected_sha256(text: &str, asset_name: &str) -> Result<String> {
    let mut digest = None;
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_ascii_whitespace();
        let hash = fields.next().unwrap_or_default();
        let file = fields.next().unwrap_or_default();
        let file = file.strip_prefix('*').unwrap_or(file);
        let file = file.strip_prefix("./").unwrap_or(file);
        if hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
            || !valid_release_component(file)
            || fields.next().is_some()
        {
            return Err(FlockError::Internal(format!(
                "invalid SHA256SUMS.txt entry at line {}",
                index + 1
            )));
        }
        if file == asset_name {
            if digest.is_some() {
                return Err(FlockError::Internal(format!(
                    "duplicate SHA256SUMS.txt entry for {asset_name}"
                )));
            }
            digest = Some(hash);
        }
    }
    digest
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| FlockError::Internal(format!("SHA256SUMS.txt missing {asset_name}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn iroh_relay_audit_cancel_version_probe_reaps_child() {
        use std::os::unix::fs::PermissionsExt;

        async fn pid_exists(pid: u32) -> bool {
            Command::new("/bin/kill")
                .arg("-0")
                .arg(pid.to_string())
                .stderr(Stdio::null())
                .status()
                .await
                .unwrap()
                .success()
        }

        let dir = tempfile::tempdir().unwrap();
        let gateway = IrohGateway::new(&dir.path().join("config"));
        let binary = dir.path().join("gateway");
        let marker = dir.path().join("gateway.pid");
        // exec keeps the reported PID and leaves no grandchild behind.
        std::fs::write(
            &binary,
            "#!/bin/sh\necho $$ > \"$0.pid\"\nexec /bin/sleep 30\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();

        let mut probe = Box::pin(gateway.probe_binary_version(&binary));
        let pid = tokio::select! {
            _ = &mut probe => panic!("probe returned before cancellation"),
            pid = async {
                loop {
                    if let Ok(text) = tokio::fs::read_to_string(&marker).await
                        && let Ok(pid) = text.trim().parse::<u32>()
                    {
                        break pid;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => pid,
        };
        assert!(pid_exists(pid).await);
        drop(probe);
        tokio::time::timeout(Duration::from_secs(3), async {
            while pid_exists(pid).await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("cancelled probe left a live or unreaped child");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn iroh_relay_audit_version_probe_times_out_and_rejects_failure() {
        let mut slow = Command::new("/bin/sleep");
        slow.arg("30");
        let result = tokio::time::timeout(
            Duration::from_secs(4),
            probe_version(slow, Duration::from_millis(20)),
        )
        .await
        .expect("version probe did not stop the child");
        assert_eq!(result, None);

        let mut failed = Command::new("/bin/sh");
        failed.args(["-c", "echo 1.2.3; exit 1"]);
        assert_eq!(probe_version(failed, Duration::from_secs(2)).await, None);
    }

    #[tokio::test]
    async fn iroh_relay_audit_pair_write_half_stays_open_until_reply() {
        let (mut local, mut peer) = tokio::io::duplex(256);
        let respond = async {
            let request = read_length_prefixed_json::<_, ()>(&mut peer, MAX_PAIR_FRAME_BYTES)
                .await
                .unwrap();
            assert_eq!(request, Some(()));
            let mut buf = [0];
            tokio::select! {
                biased;
                _ = peer.read(&mut buf) => panic!("request stream closed before reply"),
                _ = tokio::task::yield_now() => {}
            }
            let reply = IrohPairResponse::Error {
                message: String::new(),
            };
            write_length_prefixed_json(&mut peer, &reply, MAX_PAIR_FRAME_BYTES)
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(exchange_pair_frame(&mut local, &()), respond);
        assert!(matches!(result, Ok(IrohPairResponse::Error { .. })));
    }

    #[tokio::test]
    async fn iroh_relay_audit_accept_backs_off_and_recovers() {
        let mut attempts = 0;
        let accept = accept_with_retry(|| {
            attempts += 1;
            std::future::ready(if attempts == 1 {
                Err(std::io::ErrorKind::ConnectionAborted.into())
            } else {
                Ok(attempts)
            })
        });
        tokio::pin!(accept);
        tokio::select! {
            biased;
            _ = &mut accept => panic!("retried without waiting"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(accept.await, 2);
    }

    #[test]
    fn iroh_relay_audit_dial_timeout_covers_both_gateway_stages() {
        let connect = Duration::from_secs(12);
        let open_bi = Duration::from_secs(6);
        assert_eq!(IROH_DIAL_TIMEOUT, Duration::from_secs(20));
        let margin = IROH_DIAL_TIMEOUT - (connect + open_bi);
        assert_eq!(margin, Duration::from_secs(2));
    }

    #[test]
    fn iroh_relay_audit_child_status_and_sleep_gate() {
        assert!(child_running(Ok(None)).unwrap());
        assert!(!child_running(Ok(Some(std::process::ExitStatus::default()))).unwrap());
        assert!(child_running(Err(std::io::ErrorKind::Other.into())).is_err());
        assert!(require_awake(true).is_err());
        assert!(require_awake(false).is_ok());
    }

    #[tokio::test]
    async fn iroh_relay_audit_inbound_starts_despite_store_failure() {
        let gateway = IrohGateway::new(Path::new(""));
        let failure = Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        assert_eq!(gateway.run_decision(true, failure).await, Some(true));
        let diagnostic = gateway.last_error.read().await;
        assert!(
            diagnostic
                .as_deref()
                .is_some_and(|msg| msg.contains("list remote hubs"))
        );
    }

    #[tokio::test]
    async fn iroh_relay_audit_store_failure_preserves_run_decision() {
        let gateway = IrohGateway::new(Path::new(""));
        let failure = Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
        assert_eq!(gateway.run_decision(false, failure).await, None);
        assert!(gateway.last_error.read().await.is_some());
        assert_eq!(
            gateway
                .run_decision(false, Ok::<_, std::io::Error>(false))
                .await,
            Some(false)
        );
        assert_eq!(
            gateway
                .run_decision(false, Ok::<_, std::io::Error>(true))
                .await,
            Some(true)
        );
    }

    #[test]
    fn iroh_relay_audit_auth_eof_is_not_a_rejection() {
        assert!(matches!(
            check_auth_reply(None),
            Err(FlockError::Internal(_))
        ));
        let denied = FederationFrame::AuthResult {
            ok: false,
            error: None,
        };
        assert!(matches!(
            check_auth_reply(Some(denied)),
            Err(FlockError::PermissionDenied(_))
        ));
        let accepted = FederationFrame::AuthResult {
            ok: true,
            error: None,
        };
        assert!(check_auth_reply(Some(accepted)).is_ok());
    }

    #[tokio::test]
    async fn iroh_relay_audit_cancel_update_before_handoff() {
        let gateway = IrohGateway::new(Path::new(""));
        let lock = gateway.cached_latest_release.write().await;
        tokio::select! {
            biased;
            _ = gateway.begin_update() => panic!("expected a pending release lookup"),
            _ = std::future::ready(()) => {}
        }
        drop(lock);
        let dl = gateway.download_state.read().await;
        assert!(!dl.downloading);
        assert_eq!(dl.progress, None);
    }

    #[test]
    fn direct_release_urls_target_github_download_without_api_host() {
        let releases = GithubReleases::official();
        let (dl, sums) =
            releases.direct_tag_release_urls("v0.3.0", "flock-iroh-gateway-aarch64-apple-darwin");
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
            releases.direct_latest_release_urls("flock-iroh-gateway-x86_64-pc-windows-msvc.exe");
        assert_eq!(
            latest_dl,
            "https://github.com/CC19990113/flock/releases/latest/download/flock-iroh-gateway-x86_64-pc-windows-msvc.exe"
        );
        assert_eq!(
            latest_sums,
            "https://github.com/CC19990113/flock/releases/latest/download/SHA256SUMS.txt"
        );
    }

    use axum::{Router, http::StatusCode, routing::get};
    use flock_core::FederationConfig;
    use flock_store::FlockStore;

    /// Serializes tests that mutate process-wide environment variables.
    static ENV_LOCK: TokioMutex<()> = TokioMutex::const_new(());

    fn set_env(k: &str, v: &str) {
        // SAFETY: all env-mutating tests hold `ENV_LOCK`.
        unsafe { std::env::set_var(k, v) };
    }

    fn clear_env(k: &str) {
        // SAFETY: all env-mutating tests hold `ENV_LOCK`.
        unsafe { std::env::remove_var(k) };
    }

    fn clear_iroh_env() {
        for k in [
            "FLOCK_IROH_DISABLE_UPDATE_CHECK",
            "FLOCK_IROH_LATEST_VERSION",
            "FLOCK_IROH_GATEWAY_BIN",
            "FLOCK_IROH_DOWNLOAD_URL",
        ] {
            clear_env(k);
        }
    }

    fn test_state() -> (tempfile::TempDir, Arc<HubState>) {
        test_state_with_releases(GithubReleases::official())
    }

    fn test_state_with_releases(releases: GithubReleases) -> (tempfile::TempDir, Arc<HubState>) {
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        let mut state = HubState::new(store);
        let hub = Arc::get_mut(&mut state).unwrap();
        hub.http_client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut gateway = IrohGateway::new(&dir.path().join("federation.json"));
        gateway.releases = releases;
        Arc::get_mut(&mut hub.federation).unwrap().iroh = Arc::new(gateway);
        (dir, state)
    }

    // Exercise the real GitHub selection and verification paths over loopback,
    // without opting into FLOCK_IROH_DOWNLOAD_URL or changing process-wide URLs.
    async fn mock_release_state(
        routes: impl FnOnce(&GithubReleases) -> Router,
    ) -> (tempfile::TempDir, Arc<HubState>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let releases = GithubReleases {
            web: format!("{base}/releases"),
            api: format!("{base}/api/releases"),
        };
        let app = routes(&releases);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        test_state_with_releases(releases)
    }

    async fn wait_for_download(gw: &IrohGateway) -> DownloadState {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let dl = gw.download_state.read().await.clone();
                if !dl.downloading {
                    return dl;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("Iroh download did not finish")
    }

    // Seed the version cache so status and update tests need no executable fixture on Windows.
    async fn seed_managed_gateway(gw: &IrohGateway, version: &str) {
        let path = gw.managed_binary_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"old-binary").unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        *gw.cached_version.write().await = Some((
            path,
            meta.modified().ok(),
            Some(meta.len()),
            Some(version.to_string()),
        ));
    }

    #[cfg(unix)]
    fn write_fake_gateway(path: &Path, version: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let tmp = path.with_extension("tmpwrite");
        std::fs::write(
            &tmp,
            format!("#!/bin/sh\necho \"flock-iroh-gateway {version}\"\n"),
        )
        .unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&tmp, path).unwrap();
    }

    // Independent SHA-256 fixtures for these two simulated gateway payloads.
    const FIRST: &[u8] = &[b'A'; 2048];
    const FIRST_SHA: &str = "3a34c8dc4aec1554c04e0d0e61179d08362b329029db4632f5f086c37be74caa";
    const NEXT: &[u8] = &[b'B'; 4096];
    const NEXT_SHA: &str = "725bcd6c66d02acf6ebeab9c92410e010ea22e336876256aaf05a211f4ce1902";

    fn release_files(path: &str, body: &'static [u8], status: StatusCode, sums: Vec<u8>) -> Router {
        let name = release_asset_name().unwrap();
        Router::new()
            .route(&format!("{path}/{name}"), get(move || async move { body }))
            .route(
                &format!("{path}/SHA256SUMS.txt"),
                get(move || async move { (status, sums) }),
            )
    }

    #[tokio::test]
    async fn github_install_and_update_require_a_valid_manifest() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let Some(name) = release_asset_name() else {
            return;
        };
        let row = format!("{FIRST_SHA}  {name}\n");
        let path = format!("/releases/download/v{}", env!("CARGO_PKG_VERSION"));
        let bad = |text: String, error| (StatusCode::OK, text.into_bytes(), error);
        for (status, sums, error) in [
            (StatusCode::NOT_FOUND, vec![], "404"),
            (StatusCode::INTERNAL_SERVER_ERROR, vec![], "500"),
            (StatusCode::PARTIAL_CONTENT, row.as_bytes().to_vec(), "206"),
            (StatusCode::OK, [row.as_bytes(), &[0xff]].concat(), "UTF-8"),
            bad(String::new(), "missing"),
            bad(" ".repeat(MAX_CHECKSUM_MANIFEST_BYTES + 1), "too large"),
            bad(format!("{FIRST_SHA}  {name}.zip"), "missing"),
            bad(format!("bad  {name}\n{row}"), "invalid"),
            bad(format!("{row}{row}"), "duplicate"),
            bad(format!("{row}{NEXT_SHA}  {name}"), "duplicate"),
            bad(format!("{row}{FIRST_SHA} *./{name}"), "duplicate"),
            bad(format!("{FIRST_SHA}  {name} trailing"), "invalid"),
            bad(format!("{NEXT_SHA}  {name}"), "mismatch"),
        ] {
            let (_dir, state) =
                mock_release_state(|_| release_files(&path, FIRST, status, sums)).await;
            let gw = &state.federation.iroh;
            let managed = gw.managed_binary_path();
            let err = gw
                .download_and_install_inner(&state)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(error), "expected {error}, got {err}");
            assert!(!managed.exists());

            seed_managed_gateway(gw, "0.2.0").await;
            let backup = backup_path(&managed);
            std::fs::write(&backup, b"previous-backup").unwrap();
            // An error must surface without even entering the shutdown/swap section.
            let _guard = gw.reconcile_lock.lock().await;
            assert!(gw.start_update_module(&state).await.unwrap().downloading);
            let dl = wait_for_download(gw).await;
            assert_eq!(dl.progress, None);
            assert_eq!(dl.error.as_deref(), Some(err.as_str()));
            assert_eq!(std::fs::read(&managed).unwrap(), b"old-binary");
            assert_eq!(std::fs::read(&backup).unwrap(), b"previous-backup");
            assert_eq!(
                std::fs::read_dir(managed.parent().unwrap())
                    .unwrap()
                    .count(),
                2
            );
        }
    }

    #[tokio::test]
    async fn github_install_and_preferred_tag_update_verify_matching_assets() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let Some(name) = release_asset_name() else {
            return;
        };
        let path = format!("/releases/download/v{}", env!("CARGO_PKG_VERSION"));
        let package = |path: &str, body: &'static [u8], hash: &str| {
            let hash = hash.to_ascii_uppercase();
            let sums = format!("\u{feff}# release\r\n{hash}  flock.exe\r\n{hash} *./{name}\r\n");
            release_files(path, body, StatusCode::OK, sums.into_bytes())
        };
        let (_dir, state) = mock_release_state(|_| {
            package(&path, FIRST, FIRST_SHA).merge(package(
                "/releases/download/v9.8.7",
                NEXT,
                NEXT_SHA,
            ))
        })
        .await;
        let gw = &state.federation.iroh;
        let target = gw.download_and_install_inner(&state).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), FIRST);
        gw.store_latest_release(&state, Some("9.8.7".into()), Instant::now())
            .await;
        assert!(gw.start_update_module(&state).await.unwrap().downloading);
        let dl = wait_for_download(gw).await;
        assert_eq!(dl.error, None);
        assert_eq!(dl.progress, Some(100));
        assert_eq!(std::fs::read(&target).unwrap(), NEXT);
        assert!(!backup_path(&target).exists());

        // A racing fresh install must not unlink or overwrite a newer managed copy.
        assert!(gw.download_and_install_inner(&state).await.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), NEXT);
        assert_eq!(
            std::fs::read_dir(target.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn checksum_rows_require_exact_safe_names_and_hex_digests() {
        let name = "flock-iroh-gateway-aarch64-apple-darwin";
        for prefix in ["", "*", "./", "*./"] {
            let sums = format!("{FIRST_SHA}  {prefix}{name}\n");
            assert_eq!(parse_expected_sha256(&sums, name).unwrap(), FIRST_SHA);
        }
        for bad in [
            format!("{}  {name}", "g".repeat(64)),
            format!("{}  {name}", "a".repeat(63)),
            format!("{FIRST_SHA}  **{name}"),
            format!("{FIRST_SHA}  subdir/{name}"),
            format!("{FIRST_SHA}  ..\\{name}"),
            format!("{FIRST_SHA}  {name}\ninvalid  {name}"),
        ] {
            assert!(parse_expected_sha256(&bad, name).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn github_manifest_request_and_truncated_body_errors_are_fatal() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let Some(name) = release_asset_name() else {
            return;
        };
        let path = "/releases/latest/download";
        let (_dir, state) = mock_release_state(|_| {
            Router::new()
                .route(&format!("{path}/{name}"), get(|| async { FIRST }))
                .route(
                    &format!("{path}/SHA256SUMS.txt"),
                    get(|| async { axum::response::Redirect::temporary("SHA256SUMS.txt") }),
                )
        })
        .await;
        let gw = &state.federation.iroh;
        let err = gw.download_and_install_inner(&state).await.unwrap_err();
        assert!(
            err.to_string().contains("fetch SHA256SUMS.txt failed"),
            "{err}"
        );
        assert!(!gw.managed_binary_path().exists());

        // Even a matching first row cannot be trusted until the entire body arrives.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/SHA256SUMS.txt", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0; 2048];
            let _ = socket.read(&mut buf).await.unwrap();
            let row = format!("{FIRST_SHA}  {name}\n");
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{row}",
                row.len() + 10
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        let err = fetch_expected_sha256(&state.http_client, &url, name)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("read SHA256SUMS.txt failed"),
            "{err}"
        );
        server.await.unwrap();
    }

    fn api_release(releases: &GithubReleases, tag: &str, name: &str) -> Value {
        let (file, sums) = releases.direct_tag_release_urls(tag, name);
        json!({"tag_name": tag, "assets": [
            {"name": name, "browser_download_url": file},
            {"name": "SHA256SUMS.txt", "browser_download_url": sums}
        ]})
    }

    #[test]
    fn github_api_requires_an_unambiguous_pair_from_one_release() {
        let releases = GithubReleases::official();
        let name = "flock-iroh-gateway-x86_64-pc-windows-msvc.exe";
        let extract = |rel: &Value| extract_asset_pair(&releases, rel, name);
        let release = api_release(&releases, "v1.2.3", name);
        assert!(extract(&release).unwrap().is_some());
        assert!(extract(&json!({"assets": []})).unwrap().is_none());
        for index in [0, 1] {
            let mut duplicate = release.clone();
            duplicate["assets"]
                .as_array_mut()
                .unwrap()
                .push(release["assets"][index].clone());
            assert!(extract(&duplicate).is_err());
            for url in [
                "",
                "https://example.invalid/file",
                "https://github.com/CC19990113/flock/releases/download/v9.0.0/SHA256SUMS.txt",
            ] {
                let mut bad = release.clone();
                bad["assets"][index]["browser_download_url"] = json!(url);
                assert!(extract(&bad).is_err());
            }
        }
        assert!(extract(&api_release(&releases, "../other", name)).is_err());
    }

    #[tokio::test]
    async fn github_api_fallback_never_skips_a_gateway_missing_its_manifest() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let Some(name) = release_asset_name() else {
            return;
        };
        for missing_manifest in [true, false] {
            let (_dir, state) = mock_release_state(|releases| {
                let tag = format!("v{}", env!("CARGO_PKG_VERSION"));
                let exact = if missing_manifest {
                    let mut release = api_release(releases, &tag, name);
                    release["assets"].as_array_mut().unwrap().pop();
                    release
                } else {
                    // A release without our platform may use the list fallback.
                    json!({"tag_name": tag, "assets": []})
                };
                let list = vec![api_release(releases, "v1.0.0", name)];
                let sums = format!("{FIRST_SHA}  {name}\n");
                release_files(
                    "/releases/download/v1.0.0",
                    FIRST,
                    StatusCode::OK,
                    sums.into_bytes(),
                )
                .route(
                    &format!("/api/releases/tags/{tag}"),
                    get(move || async move { axum::Json(exact) }),
                )
                .route(
                    "/api/releases",
                    get(move || async move { axum::Json(list) }),
                )
            })
            .await;
            let gw = &state.federation.iroh;
            let result = gw.download_and_install_inner(&state).await;
            if missing_manifest {
                let err = result.unwrap_err();
                assert!(err.to_string().contains("missing SHA256SUMS.txt"), "{err}");
                assert!(!gw.managed_binary_path().exists());
            } else {
                assert_eq!(std::fs::read(result.unwrap()).unwrap(), FIRST);
            }
        }
    }

    /// Minimal HTTP mock: `routes` maps request path -> (status, optional Location header).
    async fn spawn_mock_http(
        routes: Vec<(&'static str, u16, Option<String>)>,
        body: Vec<u8>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let routes = routes.clone();
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).to_string();
                    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let (status, loc) = routes
                        .iter()
                        .find(|(p, _, _)| *p == path)
                        .map(|(_, s, l)| (*s, l.clone()))
                        .unwrap_or((404, None));
                    let payload = if method == "GET" && status == 200 {
                        body.clone()
                    } else {
                        Vec::new()
                    };
                    let mut resp = format!(
                        "HTTP/1.1 {status} X\r\nConnection: close\r\nContent-Length: {}\r\n",
                        payload.len()
                    );
                    if let Some(l) = loc {
                        resp.push_str(&format!("Location: {l}\r\n"));
                    }
                    resp.push_str("\r\n");
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.write_all(&payload).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn release_location_parsing() {
        assert_eq!(
            version_from_release_location(
                "https://github.com/CC19990113/flock/releases/tag/v0.3.0"
            ),
            Some("0.3.0".to_string())
        );
        assert_eq!(
            version_from_release_location("/CC19990113/flock/releases/tag/v1.2.3-rc.1/"),
            Some("1.2.3-rc.1".to_string())
        );
        assert_eq!(
            version_from_release_location("https://github.com/CC19990113/flock/releases"),
            None
        );
    }

    #[tokio::test]
    async fn latest_version_env_override_detects_update_up_to_date_and_downgrade() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let (dir, state) = test_state();
        let gw = IrohGateway::new(&dir.path().join("federation.json"));
        let cfg = FederationConfig::default();
        seed_managed_gateway(&gw, "0.2.0").await;

        let snap = gw.status_snapshot(&cfg).await;
        assert!(snap.module_installed);
        assert_eq!(snap.module_version.as_deref(), Some("0.2.0"));
        assert!(!snap.iroh_module_update_available);
        assert_eq!(snap.iroh_module_latest_version, None);

        set_env("FLOCK_IROH_LATEST_VERSION", "v0.3.0");
        gw.maybe_refresh_latest_release(&state, false).await;
        let snap = gw.status_snapshot(&cfg).await;
        assert_eq!(snap.iroh_module_latest_version.as_deref(), Some("0.3.0"));
        assert!(snap.iroh_module_update_available);

        set_env("FLOCK_IROH_LATEST_VERSION", "0.2.0");
        gw.maybe_refresh_latest_release(&state, false).await;
        let snap = gw.status_snapshot(&cfg).await;
        assert_eq!(snap.iroh_module_latest_version.as_deref(), Some("0.2.0"));
        assert!(!snap.iroh_module_update_available);

        set_env("FLOCK_IROH_LATEST_VERSION", "0.1.0");
        gw.maybe_refresh_latest_release(&state, true).await;
        let snap = gw.status_snapshot(&cfg).await;
        assert_eq!(snap.iroh_module_latest_version.as_deref(), Some("0.1.0"));
        assert!(
            !snap.iroh_module_update_available,
            "downgrade must not be offered"
        );

        // Disable switch short-circuits before the override or any network access.
        set_env("FLOCK_IROH_DISABLE_UPDATE_CHECK", "1");
        set_env("FLOCK_IROH_LATEST_VERSION", "9.9.9");
        gw.maybe_refresh_latest_release(&state, true).await;
        let snap = gw.status_snapshot(&cfg).await;
        assert_eq!(snap.iroh_module_latest_version.as_deref(), Some("0.1.0"));
        clear_iroh_env();
    }

    #[tokio::test]
    async fn not_installed_never_reports_update_available() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let (dir, state) = test_state();
        let gw = IrohGateway::new(&dir.path().join("federation.json"));
        set_env("FLOCK_IROH_LATEST_VERSION", "99.0.0");
        gw.maybe_refresh_latest_release(&state, false).await;
        clear_iroh_env();
        let snap = gw.status_snapshot(&FederationConfig::default()).await;
        if !snap.module_installed {
            assert!(!snap.iroh_module_update_available);
        }
        assert_eq!(snap.iroh_module_latest_version.as_deref(), Some("99.0.0"));
    }

    #[tokio::test]
    async fn dev_build_asset_404_keeps_published_latest_and_302_promotes() {
        let loc = Some("https://github.com/CC19990113/flock/releases/tag/v0.3.0".to_string());
        let base = spawn_mock_http(
            vec![
                ("/releases/latest", 302, loc),
                ("/dev-asset-404", 404, None),
                (
                    "/dev-asset-302",
                    302,
                    Some("https://objects.example/x".to_string()),
                ),
                ("/dev-asset-200", 200, None),
            ],
            Vec::new(),
        )
        .await;
        let client = release_probe_client().unwrap();
        let latest = format!("{base}/releases/latest");

        // Dev build 0.4.0 whose release assets are not published: stay on 0.3.0 (no update loop).
        let v = resolve_latest_release_with_urls(
            &client,
            &latest,
            "0.4.0",
            &format!("{base}/dev-asset-404"),
        )
        .await;
        assert_eq!(v.as_deref(), Some("0.3.0"));
        let v = resolve_latest_release_with_urls(
            &client,
            &latest,
            "0.4.0",
            &format!("{base}/dev-asset-302"),
        )
        .await;
        assert_eq!(v.as_deref(), Some("0.4.0"));
        let v = resolve_latest_release_with_urls(
            &client,
            &latest,
            "0.4.0",
            &format!("{base}/dev-asset-200"),
        )
        .await;
        assert_eq!(v.as_deref(), Some("0.4.0"));
        // Unreachable asset probe target errors fail closed to the published tag.
        let v = resolve_latest_release_with_urls(&client, &latest, "0.4.0", "http://127.0.0.1:1/x")
            .await;
        assert_eq!(v.as_deref(), Some("0.3.0"));
        // Released/older builds never probe the asset (404 route would be irrelevant).
        let v = resolve_latest_release_with_urls(
            &client,
            &latest,
            "0.3.0",
            &format!("{base}/dev-asset-302"),
        )
        .await;
        assert_eq!(v.as_deref(), Some("0.3.0"));
        let v = resolve_latest_release_with_urls(
            &client,
            &latest,
            "0.2.0",
            &format!("{base}/dev-asset-302"),
        )
        .await;
        assert_eq!(v.as_deref(), Some("0.3.0"));
        // Non-redirect or unreachable latest endpoint => unknown.
        let v = resolve_latest_release_with_urls(
            &client,
            &format!("{base}/dev-asset-200"),
            "0.4.0",
            "http://127.0.0.1:1/x",
        )
        .await;
        assert_eq!(v, None);
    }

    #[tokio::test]
    async fn update_rejects_gateway_bin_override() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let (_dir, state) = test_state();
        set_env(
            "FLOCK_IROH_GATEWAY_BIN",
            "/definitely/elsewhere/flock-iroh-gateway",
        );
        let res = state.federation.iroh.start_update_module(&state).await;
        clear_iroh_env();
        match res {
            Err(FlockError::InvalidRequest(msg)) => {
                assert!(msg.contains("FLOCK_IROH_GATEWAY_BIN overrides"), "{msg}");
            }
            other => panic!("expected InvalidRequest, got {other:?}"),
        }
        assert!(
            !state
                .federation
                .iroh
                .download_state
                .read()
                .await
                .downloading
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cached_version_invalidates_when_binary_replaced_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let gw = IrohGateway::new(&dir.path().join("federation.json"));
        let bin = gw.managed_binary_path();
        write_fake_gateway(&bin, "0.1.0");
        assert_eq!(
            gw.probe_binary_version(&bin).await.as_deref(),
            Some("0.1.0")
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        write_fake_gateway(&bin, "0.10.0");
        assert_eq!(
            gw.probe_binary_version(&bin).await.as_deref(),
            Some("0.10.0")
        );
    }

    #[tokio::test]
    async fn swap_binary_atomically_replaces_and_removes_backup() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("flock-iroh-gateway");
        let part = dir.path().join("flock-iroh-gateway.part");
        std::fs::write(&target, b"old-binary").unwrap();
        std::fs::write(&part, b"new-binary").unwrap();
        std::fs::write(backup_path(&target), b"stale-backup").unwrap();

        swap_binary_atomically(&target, &part).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new-binary");
        assert!(!part.exists());
        assert!(!backup_path(&target).exists());

        // Fresh install (no existing target) also works.
        let target2 = dir.path().join("fresh");
        let part2 = dir.path().join("fresh.part");
        std::fs::write(&part2, b"x").unwrap();
        swap_binary_atomically(&target2, &part2).await.unwrap();
        assert_eq!(std::fs::read(&target2).unwrap(), b"x");
    }

    #[tokio::test]
    async fn swap_binary_failure_restores_old_binary() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("flock-iroh-gateway");
        let part = dir.path().join("flock-iroh-gateway.part");
        std::fs::write(&target, b"old-binary").unwrap();
        std::fs::write(&part, b"new-binary").unwrap();

        // Injected failure of the final `part -> target` rename must roll back from `.bak`.
        let err = swap_binary_with(&target, &part, |_, _| {
            Err(std::io::Error::other("injected rename failure"))
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("injected rename failure"), "{err}");
        assert_eq!(std::fs::read(&target).unwrap(), b"old-binary");
        assert!(!backup_path(&target).exists());
        assert!(part.exists());

        // Missing part fails fast and leaves the old binary untouched.
        let missing = dir.path().join("missing.part");
        assert!(swap_binary_atomically(&target, &missing).await.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"old-binary");
        assert!(!backup_path(&target).exists());
    }

    #[tokio::test]
    async fn explicit_download_url_updates_without_a_release_manifest() {
        if release_asset_name().is_none() {
            return;
        }
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let (_dir, state) = test_state();
        let gw = &state.federation.iroh;
        let managed = gw.managed_binary_path();
        seed_managed_gateway(gw, "0.1.0").await;
        let new_body = format!(
            "#!/bin/sh\necho \"flock-iroh-gateway 0.9.0\"\n# {}\n",
            "x".repeat(2048)
        )
        .into_bytes();
        let base = spawn_mock_http(vec![("/gw", 200, None)], new_body.clone()).await;
        set_env("FLOCK_IROH_DOWNLOAD_URL", &format!("{base}/gw"));

        let res = gw.start_update_module(&state).await.unwrap();
        assert!(
            res.downloading,
            "downloading must flip true before returning"
        );
        assert!(gw.download_state.read().await.downloading);

        let dl = wait_for_download(gw).await;
        clear_iroh_env();
        assert_eq!(dl.error, None);
        assert_eq!(std::fs::read(&managed).unwrap(), new_body);
        assert!(!backup_path(&managed).exists());
        #[cfg(unix)]
        assert_eq!(
            gw.probe_binary_version(&managed).await.as_deref(),
            Some("0.9.0")
        );
    }

    #[tokio::test]
    async fn update_module_download_failure_keeps_old_binary_and_reports_error() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let (_dir, state) = test_state();
        let gw = &state.federation.iroh;
        let managed = gw.managed_binary_path();
        seed_managed_gateway(gw, "0.1.0").await;
        let base = spawn_mock_http(vec![], Vec::new()).await;
        set_env("FLOCK_IROH_DOWNLOAD_URL", &format!("{base}/missing"));
        gw.start_update_module(&state).await.unwrap();
        let dl = wait_for_download(gw).await;
        clear_iroh_env();
        assert!(dl.error.is_some());
        assert_eq!(std::fs::read(&managed).unwrap(), b"old-binary");
    }

    #[tokio::test]
    async fn http_routes_update_and_status_check_update() {
        let _env = ENV_LOCK.lock().await;
        clear_iroh_env();
        let dir = tempfile::tempdir().unwrap();
        let store = FlockStore::open(dir.path()).unwrap();
        let state = HubState::with_tokens(store, Some("peer".into()), Some("admin".into()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            let _ = crate::serve(listener, st).await;
        });
        let client = reqwest::Client::new();

        set_env("FLOCK_IROH_LATEST_VERSION", "v7.7.7");
        let status: Value = client
            .get(format!("{base}/api/v1/federation/status?check_update=1"))
            .bearer_auth("admin")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["iroh_module_latest_version"], "7.7.7");

        // Update with a foreign gateway override is a client error, not a 5xx.
        set_env("FLOCK_IROH_GATEWAY_BIN", "/elsewhere/flock-iroh-gateway");
        let resp = client
            .post(format!("{base}/api/v1/federation/iroh/update"))
            .bearer_auth("admin")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_client_error(), "{}", resp.status());
        clear_iroh_env();

        // Unauthenticated callers are rejected.
        let resp = client
            .post(format!("{base}/api/v1/federation/iroh/update"))
            .send()
            .await
            .unwrap();
        assert!(resp.status().is_client_error());
    }
}
