use std::fs::OpenOptions;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

#[cfg(test)]
static LAST_SYNC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static POST_UPDATE_SYNC_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static UPDATE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/CC19990113/flock/releases/latest";
const GITHUB_RELEASES_LIST_URL: &str =
    "https://api.github.com/repos/CC19990113/flock/releases?per_page=15";
const GITHUB_REPO_WEB_BASE_URL: &str = "https://github.com/CC19990113/flock";
const GITHUB_WEB_LATEST_RELEASE_URL: &str = "https://github.com/CC19990113/flock/releases/latest";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

fn update_stage_in(parent: &Path) -> Result<tempfile::TempDir, String> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("flock-update-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder
        .tempdir_in(parent)
        .map_err(|e| format!("Failed to create update staging directory ({:?})", e.kind()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_url: String,
    pub published_at: Option<String>,
    pub notes: Option<String>,
    pub asset_name: Option<String>,
    pub asset_size: Option<u64>,
    pub download_url: Option<String>,
    pub sha256_url: Option<String>,
    pub can_install_in_app: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgressPayload {
    pub stage: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub percent: Option<u8>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallUpdateResult {
    pub action: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PostUpdateSyncResult {
    pub ran: bool,
    pub previous_version: Option<String>,
    pub current_version: String,
    pub daemon_restarted: bool,
    pub apply_ok: bool,
    pub apply_changed: bool,
    pub apply_error: Option<String>,
    pub doctor_ok: bool,
    pub failed_checks: Vec<String>,
    pub iroh_update_triggered: bool,
    pub iroh_update_target_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PostUpdateSyncDecision {
    AlreadySynced,
    FirstInstallNeedsStamp,
    NeedsSync { previous_version: Option<String> },
}

fn default_health_ok() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct DaemonHealthPayload {
    #[serde(default = "default_health_ok")]
    ok: bool,
    #[serde(default)]
    version: String,
    #[serde(default)]
    pid: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct ApplySummaryPayload {
    #[serde(default)]
    changed: bool,
}

#[derive(Debug, Deserialize)]
struct DoctorCheckPayload {
    #[serde(default)]
    name: serde_json::Value,
    ok: bool,
}

#[derive(Debug, Deserialize)]
struct DoctorSummaryPayload {
    checks: Vec<DoctorCheckPayload>,
}

fn safe_doctor_check_name(name: &str) -> Option<&str> {
    (!name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then_some(name)
}

impl DoctorSummaryPayload {
    fn failed_checks(self) -> Vec<String> {
        self.checks
            .into_iter()
            .enumerate()
            .filter(|(_, check)| !check.ok)
            .map(
                |(index, check)| match check.name.as_str().and_then(safe_doctor_check_name) {
                    Some(name) => format!("{name}: failed"),
                    None => format!("doctor_check_{}: failed", index + 1),
                },
            )
            .collect()
    }
}

fn evaluate_post_update_sync_action(
    flock_home: &Path,
    current_version: &str,
) -> PostUpdateSyncDecision {
    let marker_path = flock_home.join("last-synced-version");
    match crate::read_bounded(&marker_path, 256)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
    {
        Some(raw) => {
            let prev = raw.trim().to_string();
            if prev == current_version {
                PostUpdateSyncDecision::AlreadySynced
            } else if prev.is_empty() {
                if flock_home.join("stash.json").is_file() {
                    PostUpdateSyncDecision::NeedsSync {
                        previous_version: None,
                    }
                } else {
                    PostUpdateSyncDecision::FirstInstallNeedsStamp
                }
            } else {
                PostUpdateSyncDecision::NeedsSync {
                    previous_version: parse_semver(&prev).map(|_| prev.clone()),
                }
            }
        }
        None => {
            if flock_home.join("stash.json").is_file() {
                PostUpdateSyncDecision::NeedsSync {
                    previous_version: None,
                }
            } else {
                PostUpdateSyncDecision::FirstInstallNeedsStamp
            }
        }
    }
}

fn write_last_synced_version(flock_home: &Path, version: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(flock_home)?;
    let dest = flock_home.join("last-synced-version");
    let mut tmp = tempfile::NamedTempFile::new_in(flock_home)?;
    writeln!(tmp, "{}", version.trim())?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest).map_err(|e| e.error)?;
    Ok(())
}

fn health_matches_expected_version(payload: &DaemonHealthPayload, expected_version: &str) -> bool {
    if !payload.ok {
        return false;
    }
    let reported = strip_v_prefix(&payload.version);
    let expected = strip_v_prefix(expected_version);
    !reported.is_empty() && reported == expected
}

// Parsing a response alone does not establish who owns the listening socket.
async fn read_health(client: &reqwest::Client, addr: SocketAddr) -> Option<DaemonHealthPayload> {
    if !addr.ip().is_loopback() || addr.port() == 0 {
        return None;
    }
    let mut resp = client
        .get(format!("http://{addr}/healthz"))
        .timeout(Duration::from_millis(900))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if body.len() + chunk.len() > 64 * 1024 {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let payload: DaemonHealthPayload = serde_json::from_slice(&body).ok()?;
    if !payload.ok || payload.version.len() > 128 || parse_semver(&payload.version).is_none() {
        return None;
    }
    (payload.pid != Some(0)).then_some(payload)
}

#[cfg(windows)]
async fn windows_listener_pid(addr: SocketAddr, reported: Option<u32>, bin: &Path) -> Option<u32> {
    let mut check = tokio::process::Command::new(windows_powershell());
    check
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            concat!(
                "& {\n",
                include_str!("stop-windows-daemon.ps1"),
                "\n} -CheckOnly"
            ),
        ])
        .env("FLOCK_DAEMON_BIN", bin)
        .env("FLOCK_DAEMON_IP", addr.ip().to_string())
        .env("FLOCK_DAEMON_PORT", addr.port().to_string())
        .env_remove("FLOCK_DAEMON_PID")
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true);
    if let Some(pid) = reported {
        check.env("FLOCK_DAEMON_PID", pid.to_string());
    }
    let output = tokio::time::timeout(Duration::from_secs(4), check.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let pid = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    (pid > 0 && reported.is_none_or(|expected| expected == pid)).then_some(pid)
}

pub(crate) async fn probe_daemon(
    state: &crate::DaemonChild,
    client: &reqwest::Client,
    addr: SocketAddr,
) -> Option<(String, u32)> {
    let owned = state.running_pid();
    let health = read_health(client, addr).await?;
    let pid = match (owned, health.pid) {
        (Some(expected), Some(reported)) if expected == reported => expected,
        (Some(_), Some(_)) => return None,
        _ => {
            // A different local service can also return a version and PID.
            // Legacy responses without a PID need independent OS confirmation.
            let bin = crate::resolve_flock_binary()?;
            #[cfg(windows)]
            {
                windows_listener_pid(addr, health.pid, &bin).await?
            }
            #[cfg(not(windows))]
            {
                let pid = health.pid?;
                if !matches_daemon_image(pid, &bin).await {
                    return None;
                }
                pid
            }
        }
    };
    if state.is_exiting() || state.running_pid() != owned || owned.is_some_and(|id| id != pid) {
        return None;
    }
    Some((health.version, pid))
}

fn outdated_daemon_pid(payload: &DaemonHealthPayload, expected_version: &str) -> Option<u32> {
    if !payload.ok || !is_newer_version(&payload.version, expected_version) {
        return None;
    }
    payload.pid.filter(|&pid| pid > 0)
}

#[cfg(any(not(windows), test))]
async fn wait_for_daemon_health(
    client: &reqwest::Client,
    addr: SocketAddr,
    expected_version: &str,
    deadline: Instant,
) -> bool {
    tokio::time::timeout_at(deadline.into(), async {
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            if let Some(payload) = read_health(client, addr).await {
                if health_matches_expected_version(&payload, expected_version) {
                    return;
                }
            }
        }
    })
    .await
    .is_ok()
}

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
pub(crate) fn windows_powershell() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|root| crate::local_absolute(root))
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

// Caller holds the startup mutex, so an upgrade and initial launch cannot
// both replace the same daemon. Recheck health after acquiring that mutex.
pub(crate) async fn restart_daemon_service_and_wait(
    state: &crate::DaemonChild,
    client: &reqwest::Client,
    addr: SocketAddr,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    let Some(running) = read_health(client, addr).await else {
        return false;
    };
    if state
        .running_pid()
        .is_some_and(|owned| Some(owned) != running.pid)
    {
        return false;
    }
    if health_matches_expected_version(&running, CURRENT_VERSION) {
        return true;
    }
    let Some(pid) = outdated_daemon_pid(&running, CURRENT_VERSION) else {
        return false;
    };
    let Some(bin) = crate::resolve_flock_binary() else {
        return false;
    };
    if state.is_exiting() {
        return false;
    }
    if state.owns(pid) {
        state.stop_owned(Some(pid));
    } else {
        #[cfg(windows)]
        {
            let mut stop = tokio::process::Command::new(windows_powershell());
            stop.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("stop-windows-daemon.ps1"),
            ])
            .env("FLOCK_DAEMON_BIN", &bin)
            .env("FLOCK_DAEMON_PID", pid.to_string())
            .env("FLOCK_DAEMON_IP", addr.ip().to_string())
            .env("FLOCK_DAEMON_PORT", addr.port().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .kill_on_drop(true);
            let stopped =
                tokio::time::timeout(timeout.min(Duration::from_secs(5)), stop.status()).await;
            if !matches!(stopped, Ok(Ok(st)) if st.success()) {
                return false;
            }
            // Termination can precede release of the listening socket.
            let stop_deadline = deadline.min(Instant::now() + Duration::from_secs(2));
            while std::net::TcpListener::bind(addr).is_err() {
                if state.is_exiting() || Instant::now() >= stop_deadline {
                    return false;
                }
                if let Some(payload) = read_health(client, addr).await {
                    return health_matches_expected_version(&payload, CURRENT_VERSION);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        #[cfg(not(windows))]
        {
            if !matches_daemon_image(pid, &bin).await || state.is_exiting() {
                return false;
            }
            let Ok(mut log) = crate::open_log("update-sync.log") else {
                return false;
            };
            let _ = writeln!(log, "[version-mismatch] invoking flock service restart");
            let Ok(stderr) = log.try_clone() else {
                return false;
            };
            let mut restart = tokio::process::Command::new(&bin);
            restart
                .args(["service", "restart"])
                .stdin(Stdio::null())
                .stdout(log)
                .stderr(stderr)
                .kill_on_drop(true);
            let Ok(mut child) = restart.spawn() else {
                crate::diagnostics::native(crate::LogLevel::Error, "updater", "service restart spawn failed");
                return false;
            };
            let child_pid = child.id().unwrap_or_default();
            flock_store::record_diagnostic(flock_store::Diagnostic::process(
                "service restart", child_pid, crate::LogLevel::Info, "spawned",
            ));
            let result = tokio::time::timeout_at(deadline.into(), child.wait()).await;
            flock_store::record_diagnostic(match &result {
                Ok(Ok(status)) => flock_store::Diagnostic::exited("service restart", child_pid, *status),
                _ => flock_store::Diagnostic::process(
                    "service restart", child_pid, crate::LogLevel::Error, "wait failed or timed out",
                ),
            });
            return matches!(result, Ok(Ok(st)) if st.success())
                && wait_for_daemon_health(client, addr, CURRENT_VERSION, deadline).await;
        }
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() || state.is_exiting() {
        return false;
    }
    crate::start_daemon(state, &bin, addr, client, remaining, Some(CURRENT_VERSION))
        .await
        .is_some()
}

#[cfg(not(windows))]
async fn matches_daemon_image(pid: u32, bin: &Path) -> bool {
    #[cfg(target_os = "macos")]
    let image = {
        let Ok(Ok(output)) = tokio::time::timeout(
            Duration::from_secs(1),
            tokio::process::Command::new("/bin/ps")
                .args(["-p", &pid.to_string(), "-o", "comm="])
                .kill_on_drop(true)
                .output(),
        )
        .await
        else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
    };
    #[cfg(not(target_os = "macos"))]
    let image = PathBuf::from(format!("/proc/{pid}/exe"));
    matches!((image.canonicalize(), bin.canonicalize()), (Ok(actual), Ok(expected)) if actual == expected)
}

#[derive(Debug, Default, Deserialize)]
struct IrohUpdateStatusPayload {
    #[serde(default)]
    iroh_module_installed: bool,
    #[serde(default)]
    iroh_module_update_available: bool,
    #[serde(default)]
    iroh_module_latest_version: Option<String>,
}

/// Returns the target version when the status payload says an installed Iroh module can be upgraded.
fn iroh_update_target(status: &IrohUpdateStatusPayload) -> Option<Option<String>> {
    if status.iroh_module_installed && status.iroh_module_update_available {
        Some(status.iroh_module_latest_version.clone())
    } else {
        None
    }
}

/// Best-effort, fail-open: kicks off a background Iroh module upgrade when one is available.
/// Never returns an error; failures are only logged.
async fn trigger_iroh_module_update_if_available(
    client: &reqwest::Client,
    state: &crate::DaemonChild,
    addr: SocketAddr,
    pid: u32,
) -> (bool, Option<String>) {
    if crate::ready_pid(state, client, addr).await != Some(pid) {
        return (false, None);
    }
    let base_url = format!("http://{addr}");
    let status_url = format!("{base_url}/api/v1/federation/status?check_update=1");
    let status = match crate::with_auth(client.get(&status_url))
        .timeout(Duration::from_secs(8))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            match resp.json::<IrohUpdateStatusPayload>().await {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("[updater] iroh update check parse failed: {err}");
                    return (false, None);
                }
            }
        }
        Ok(resp) => {
            eprintln!("[updater] iroh update check HTTP {}", resp.status());
            return (false, None);
        }
        Err(err) => {
            eprintln!("[updater] iroh update check failed: {err}");
            return (false, None);
        }
    };
    let Some(target) = iroh_update_target(&status) else {
        return (false, None);
    };
    if crate::ready_pid(state, client, addr).await != Some(pid) {
        return (false, None);
    }
    let update_url = format!("{base_url}/api/v1/federation/iroh/update");
    match crate::with_auth(client.post(&update_url))
        .json(&serde_json::json!({}))
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => (true, target),
        Ok(resp) => {
            eprintln!("[updater] iroh update trigger HTTP {}", resp.status());
            (false, None)
        }
        Err(err) => {
            eprintln!("[updater] iroh update trigger failed: {err}");
            (false, None)
        }
    }
}

#[tauri::command]
pub async fn run_post_update_sync(app: AppHandle) -> Result<PostUpdateSyncResult, String> {
    let lock = POST_UPDATE_SYNC_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;

    let flock_home = crate::flock_home_dir();
    #[cfg(windows)]
    if let Some(failure) = windows_update_failure(&flock_home).await {
        // A failed installer may leave the old, already synced version in place.
        return Ok(failure);
    }
    let previous_version = match evaluate_post_update_sync_action(&flock_home, CURRENT_VERSION) {
        PostUpdateSyncDecision::AlreadySynced => {
            return Ok(PostUpdateSyncResult {
                ran: false,
                previous_version: Some(CURRENT_VERSION.to_string()),
                current_version: CURRENT_VERSION.to_string(),
                daemon_restarted: false,
                apply_ok: true,
                apply_changed: false,
                apply_error: None,
                doctor_ok: true,
                failed_checks: Vec::new(),
                iroh_update_triggered: false,
                iroh_update_target_version: None,
            });
        }
        PostUpdateSyncDecision::FirstInstallNeedsStamp => {
            write_last_synced_version(&flock_home, CURRENT_VERSION)
                .map_err(|_| "Post-update sync failed [version marker]")?;
            return Ok(PostUpdateSyncResult {
                ran: false,
                previous_version: None,
                current_version: CURRENT_VERSION.to_string(),
                daemon_restarted: false,
                apply_ok: true,
                apply_changed: false,
                apply_error: None,
                doctor_ok: true,
                failed_checks: Vec::new(),
                iroh_update_triggered: false,
                iroh_update_target_version: None,
            });
        }
        PostUpdateSyncDecision::NeedsSync { previous_version } => previous_version,
    };

    let addr = crate::daemon_addr()?;
    let base_url = format!("http://{addr}");
    let client = crate::daemon_client(Duration::from_secs(30))
        .map_err(|_| "Failed to initialize daemon client")?;
    let state = app.state::<crate::DaemonChild>();
    let Ok((daemon_ver, mut pid)) = crate::wait_for_endpoint(&state, &client, addr).await else {
        return Ok(PostUpdateSyncResult {
            ran: false,
            previous_version,
            current_version: CURRENT_VERSION.to_string(),
            daemon_restarted: false,
            apply_ok: false,
            apply_changed: false,
            apply_error: Some("flockd is not reachable yet".to_string()),
            doctor_ok: false,
            failed_checks: Vec::new(),
            iroh_update_triggered: false,
            iroh_update_target_version: None,
        });
    };

    let needs_restart = is_newer_version(&daemon_ver, CURRENT_VERSION);
    let mut daemon_restarted = false;
    if needs_restart {
        let _startup = state.startup.lock().await;
        daemon_restarted =
            restart_daemon_service_and_wait(&state, &client, addr, Duration::from_secs(8)).await;
        if daemon_restarted {
            pid = crate::ready_pid(&state, &client, addr)
                .await
                .ok_or("Post-update sync deferred [daemon verification]")?;
        }
    }
    if state.is_exiting() || (needs_restart && !daemon_restarted) {
        return Err("Post-update sync deferred [daemon restart]".into());
    }

    let apply_url = format!("{base_url}/api/v1/harnesses/apply");
    let mut apply_ok = false;
    let mut apply_changed = false;
    let mut apply_error: Option<String> = None;

    match crate::with_auth(client.post(&apply_url))
        .json(&serde_json::json!({ "target": "all", "dry_run": false }))
        .timeout(Duration::from_secs(30))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(summary) = resp.json::<ApplySummaryPayload>().await {
                apply_ok = true;
                apply_changed = summary.changed;
            } else {
                apply_error = Some("apply_parse: invalid response".into());
            }
        }
        Ok(resp) => apply_error = Some(format!("apply_http: HTTP {}", resp.status().as_u16())),
        Err(err) => apply_error = Some(format!("apply_request: {}", request_error(err))),
    }

    if crate::ready_pid(&state, &client, addr).await != Some(pid) {
        return Err("Post-update sync deferred [daemon changed]".into());
    }
    let doctor_url = format!("{base_url}/api/v1/harnesses/doctor");
    let mut failed_checks = Vec::new();
    match crate::with_auth(client.get(&doctor_url))
        .timeout(Duration::from_secs(20))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.json::<DoctorSummaryPayload>().await {
            Ok(report) => failed_checks = report.failed_checks(),
            Err(_) => failed_checks.push("doctor_parse: invalid response".into()),
        },
        Ok(resp) => failed_checks.push(format!("doctor_http: HTTP {}", resp.status().as_u16())),
        Err(err) => failed_checks.push(format!("doctor_request: {}", request_error(err))),
    }

    let doctor_ok = failed_checks.is_empty();
    crate::diagnostics::native(
        if apply_ok && doctor_ok { crate::LogLevel::Info } else { crate::LogLevel::Error },
        "updater",
        &format!("post-update sync apply={apply_ok} doctor={doctor_ok} restarted={daemon_restarted}"),
    );
    if apply_ok {
        write_last_synced_version(&flock_home, CURRENT_VERSION)
            .map_err(|_| "Post-update sync failed [version marker]")?;
    }

    let (iroh_update_triggered, iroh_update_target_version) =
        trigger_iroh_module_update_if_available(&client, &state, addr, pid).await;

    Ok(PostUpdateSyncResult {
        ran: true,
        previous_version,
        current_version: CURRENT_VERSION.to_string(),
        daemon_restarted,
        apply_ok,
        apply_changed,
        apply_error,
        doctor_ok,
        failed_checks,
        iroh_update_triggered,
        iroh_update_target_version: iroh_update_target_version
            .filter(|s| s.len() <= 128 && parse_semver(s).is_some()),
    })
}

#[derive(Debug, Clone, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    published_at: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubAsset {
    name: String,
    size: u64,
    browser_download_url: String,
}

fn strip_v_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreReleaseId<'a> {
    Numeric(u64),
    AlphaNum(&'a str),
}

impl Ord for PreReleaseId<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::AlphaNum(_)) => Ordering::Less,
            (Self::AlphaNum(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNum(a), Self::AlphaNum(b)) => a.as_bytes().cmp(b.as_bytes()),
        }
    }
}

impl PartialOrd for PreReleaseId<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemVer<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Vec<PreReleaseId<'a>>,
}

impl Ord for ParsedSemVer<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        let core_cmp =
            (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if core_cmp != Ordering::Equal {
            return core_cmp;
        }
        match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                for (a, b) in self.prerelease.iter().zip(other.prerelease.iter()) {
                    let ord = a.cmp(b);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                }
                self.prerelease.len().cmp(&other.prerelease.len())
            }
        }
    }
}

impl PartialOrd for ParsedSemVer<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_semver_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return None;
    }
    raw.parse::<u64>().ok()
}

fn parse_semver(raw: &str) -> Option<ParsedSemVer<'_>> {
    let without_v = strip_v_prefix(raw);
    let without_build = if let Some((core, build)) = without_v.split_once('+') {
        if build.split('.').any(|part| {
            part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            return None;
        }
        core
    } else {
        without_v
    };
    let (core, pre_opt) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parse_semver_u64(parts.next()?)?;
    let minor = parse_semver_u64(parts.next()?)?;
    let patch = parse_semver_u64(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }

    let mut prerelease = Vec::new();
    if let Some(pre) = pre_opt {
        if pre.is_empty() {
            return None;
        }
        for id in pre.split('.') {
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return None;
            }
            if id.bytes().all(|b| b.is_ascii_digit()) {
                prerelease.push(PreReleaseId::Numeric(parse_semver_u64(id)?));
            } else {
                prerelease.push(PreReleaseId::AlphaNum(id));
            }
        }
    }

    Some(ParsedSemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

pub(crate) fn is_prerelease_version(raw: &str) -> bool {
    parse_semver(raw).is_some_and(|v| !v.prerelease.is_empty())
}

pub(crate) fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateChannel {
    Stable,
    All,
}

impl UpdateChannel {
    // Existing clients omit the channel. Beta builds follow all releases,
    // while stable builds require an explicit opt-in to prereleases.
    fn for_version(current: &str, requested: Option<&str>) -> Self {
        match requested
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("all" | "beta" | "prerelease") => Self::All,
            None | Some("" | "auto") if is_prerelease_version(current) => Self::All,
            _ => Self::Stable,
        }
    }

    fn configured(channel: Option<String>) -> Result<Self, String> {
        if let Some(raw) = channel.as_deref() {
            if raw.len() > 16
                || !matches!(
                    raw.to_ascii_lowercase().as_str(),
                    "" | "auto" | "stable" | "all" | "beta" | "prerelease"
                )
            {
                return Err("Invalid update channel".into());
            }
        }
        let requested = channel.or_else(|| std::env::var("FLOCK_UPDATE_CHANNEL").ok());
        Ok(Self::for_version(CURRENT_VERSION, requested.as_deref()))
    }

    fn allows(self, tag: &str) -> bool {
        self == Self::All || !is_prerelease_version(tag)
    }

    fn allows_release(self, release: &GithubRelease) -> bool {
        !release.draft
            && (self == Self::All || !release.prerelease)
            && self.allows(&release.tag_name)
    }
}

pub(crate) fn expected_asset_name(version: &str, os: &str, arch: &str) -> Option<String> {
    let ver = strip_v_prefix(version);
    if ver.is_empty() {
        return None;
    }
    match (os, arch) {
        ("macos", "aarch64") => Some(format!("Flock_{ver}_arm64.dmg")),
        ("macos", "x86_64") => Some(format!("Flock_{ver}_x86_64.dmg")),
        ("windows", "x86_64") => Some(format!("Flock_{ver}_x64-setup.exe")),
        _ => None,
    }
}

pub(crate) fn parse_sha256_for_asset(sums_text: &str, filename: &str) -> Option<String> {
    if !is_safe_asset_name(filename) {
        return None;
    }
    let mut digest = None;
    let mut names = std::collections::HashSet::new();
    for line in sums_text.trim_start_matches('\u{feff}').lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next().unwrap_or("").trim();
        let rest = parts.next().unwrap_or("").trim();
        let rest = rest.strip_prefix('*').unwrap_or(rest);
        // Reject corrupt or ambiguous manifests even if the requested row
        // appeared first. Keep the portable sha256sum binary and ./ forms.
        let name = rest.strip_prefix("./").unwrap_or(rest);
        if !is_safe_asset_name(name)
            || !names.insert(name)
            || hash.len() != 64
            || !hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        if name == filename {
            digest = Some(hash.to_ascii_lowercase());
        }
    }
    digest
}

pub(crate) fn is_safe_asset_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && !name.ends_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
}

// Only GitHub may redirect a repository download to its asset CDN. A direct
// CDN URL supplied by the webview cannot establish repository or tag identity.
fn trusted_redirect(url: &reqwest::Url) -> bool {
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    match url.host_str() {
        Some("github.com") => url.path().starts_with("/CC19990113/flock/releases/"),
        Some("api.github.com") => {
            url.path() == "/repos/CC19990113/flock/releases"
                || url.path().starts_with("/repos/CC19990113/flock/releases/")
        }
        Some("objects.githubusercontent.com" | "release-assets.githubusercontent.com") => true,
        _ => false,
    }
}

fn release_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if trusted_redirect(attempt.url()) {
            reqwest::redirect::Policy::default().redirect(attempt)
        } else {
            attempt.error("Unexpected GitHub release redirect")
        }
    })
}

fn request_error(err: reqwest::Error) -> &'static str {
    if err.is_timeout() {
        "request timed out"
    } else if err.is_connect() {
        "connection failed"
    } else if err.is_redirect() {
        "redirect rejected"
    } else if err.is_decode() {
        "invalid response"
    } else {
        "request failed"
    }
}

fn validate_release_download(
    current: &str,
    channel: UpdateChannel,
    os: &str,
    arch: &str,
    download_url: &str,
    asset_name: &str,
    sum_url: &str,
) -> Result<(), String> {
    if download_url.len() > 2048 || sum_url.len() > 2048 || asset_name.len() > 255 {
        return Err("Update argument too long".into());
    }
    let (tag, file) = download_url
        .strip_prefix(GITHUB_REPO_WEB_BASE_URL)
        .and_then(|path| path.strip_prefix("/releases/download/"))
        .and_then(|path| path.split_once('/'))
        .ok_or("Expected a Flock release download URL")?;
    let decode_plus = |s: &str| s.replace("%2B", "+").replace("%2b", "+");
    let version = decode_plus(tag);
    if !is_safe_asset_name(&version)
        || !is_newer_version(current, &version)
        || !channel.allows(&version)
    {
        return Err("Update is not a newer release for this channel".into());
    }
    if !is_safe_asset_name(asset_name)
        || expected_asset_name(&version, os, arch).as_deref() != Some(asset_name)
        || decode_plus(file) != asset_name
    {
        return Err("Update asset does not match this version and platform".into());
    }
    if sum_url != format!("{GITHUB_REPO_WEB_BASE_URL}/releases/download/{tag}/SHA256SUMS.txt") {
        return Err("SHA256SUMS.txt must come from the same Flock release".into());
    }
    Ok(())
}

fn verify_download_digest(
    asset_name: &str,
    expected_sha256: &str,
    actual_sha: &str,
) -> Result<(), String> {
    if actual_sha != expected_sha256 {
        return Err(format!(
            "SHA-256 checksum mismatch for {asset_name}: expected {expected_sha256}, got {actual_sha}"
        ));
    }
    Ok(())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn emit_progress(
    app: &AppHandle,
    stage: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    message: impl Into<String>,
) {
    let percent = total_bytes
        .filter(|t| *t > 0)
        .map(|t| ((downloaded_bytes.saturating_mul(100)) / t).min(100) as u8);
    let _ = app.emit(
        "app-update-progress",
        UpdateProgressPayload {
            stage: stage.to_string(),
            downloaded_bytes,
            total_bytes,
            percent,
            message: message.into(),
        },
    );
}

fn select_best_release(
    channel: UpdateChannel,
    releases: &[GithubRelease],
) -> Option<&GithubRelease> {
    let mut best: Option<(ParsedSemVer<'_>, &GithubRelease)> = None;
    for release in releases {
        if !channel.allows_release(release) {
            continue;
        }
        let Some(ver) = parse_semver(&release.tag_name) else {
            continue;
        };
        let is_better = match best.as_ref() {
            None => true,
            Some((best_ver, _)) => ver > *best_ver,
        };
        if is_better {
            best = Some((ver, release));
        }
    }
    best.map(|(_, release)| release)
}

fn build_update_check_result(
    current_version: &str,
    channel: UpdateChannel,
    release: &GithubRelease,
    os: &str,
    arch: &str,
) -> UpdateCheckResult {
    let latest_version = strip_v_prefix(&release.tag_name).to_string();
    let has_update = is_newer_version(current_version, &latest_version);

    let desired_name = expected_asset_name(&latest_version, os, arch);
    let matched_asset = desired_name
        .as_ref()
        .and_then(|target| release.assets.iter().find(|a| a.name == *target));
    let sha256_url = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS.txt")
        .map(|a| a.browser_download_url.clone());

    let can_install_in_app =
        matched_asset
            .zip(sha256_url.as_deref())
            .is_some_and(|(asset, sums)| {
                validate_release_download(
                    current_version,
                    channel,
                    os,
                    arch,
                    &asset.browser_download_url,
                    &asset.name,
                    sums,
                )
                .is_ok()
            });

    UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version,
        has_update,
        release_url: release.html_url.clone(),
        published_at: release.published_at.clone(),
        notes: release.body.clone(),
        asset_name: matched_asset.map(|a| a.name.clone()),
        asset_size: matched_asset.map(|a| a.size),
        download_url: matched_asset.map(|a| a.browser_download_url.clone()),
        sha256_url,
        can_install_in_app,
    }
}

fn extract_tag_from_release_redirect(location: &str) -> Option<String> {
    let without_fragment = location.split('#').next().unwrap_or(location);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let (_, after) = without_query.split_once("/releases/tag/")?;
    let tag = after.trim().trim_end_matches('/');
    if tag.is_empty()
        || tag.contains('/')
        || tag.contains('\\')
        || tag.contains("..")
        || tag.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    parse_semver(tag)?;
    Some(tag.to_string())
}

async fn fetch_release_from_api(
    client: &reqwest::Client,
    current_version: &str,
    channel: UpdateChannel,
) -> Result<GithubRelease, String> {
    let user_agent = format!("Flock-Desktop/{current_version}");

    if channel == UpdateChannel::All {
        if let Ok(resp) = client
            .get(GITHUB_RELEASES_LIST_URL)
            .header("User-Agent", &user_agent)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(releases) = resp.json::<Vec<GithubRelease>>().await {
                    if let Some(selected) = select_best_release(channel, &releases) {
                        return Ok(selected.clone());
                    }
                }
            }
        }
    }

    let resp = client
        .get(GITHUB_LATEST_RELEASE_URL)
        .header("User-Agent", &user_agent)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("Failed to check updates ({})", request_error(e)))?;

    if !resp.status().is_success() {
        return Err(format!(
            "GitHub Releases API returned HTTP {}",
            resp.status()
        ));
    }

    let release: GithubRelease = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse release metadata ({})", request_error(e)))?;

    if !channel.allows_release(&release) {
        return Err("Latest GitHub release is not eligible for this update channel".to_string());
    }

    Ok(release)
}

async fn check_update_via_web_fallback(
    follow_client: &reqwest::Client,
    current_version: &str,
    channel: UpdateChannel,
    latest_url: &str,
    repo_web_base_url: &str,
    os: &str,
    arch: &str,
) -> Result<UpdateCheckResult, String> {
    let no_redirect_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| "Failed to initialize fallback HTTP client")?;
    let user_agent = format!("Flock-Desktop/{current_version}");

    let mut location = no_redirect_client
        .head(latest_url)
        .header("User-Agent", &user_agent)
        .send()
        .await
        .ok()
        .filter(|r| r.status().is_redirection())
        .and_then(|r| {
            r.headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned)
        });

    if location.is_none() {
        let resp = no_redirect_client
            .get(latest_url)
            .header("User-Agent", &user_agent)
            .send()
            .await
            .map_err(|e| format!("Fallback redirect probe failed ({})", request_error(e)))?;
        if !resp.status().is_redirection() {
            return Err(format!(
                "Fallback redirect probe returned HTTP {}",
                resp.status()
            ));
        }
        location = resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
    }

    let loc = location.ok_or_else(|| "Fallback redirect missing Location header".to_string())?;
    let tag = extract_tag_from_release_redirect(&loc).ok_or_else(|| {
        "Fallback redirect did not contain a valid SemVer release tag".to_string()
    })?;
    if !channel.allows(&tag) {
        return Err("Fallback release is not eligible for the stable channel".into());
    }

    let latest_version = strip_v_prefix(&tag).to_string();
    let has_update = is_newer_version(current_version, &latest_version);
    let base = repo_web_base_url.trim_end_matches('/');
    let release_url = format!("{base}/releases/tag/{tag}");

    let mut asset_name = None;
    let mut download_url = None;
    let mut sha256_url = None;
    let mut can_install_in_app = false;

    if has_update {
        if let Some(desired_asset) = expected_asset_name(&latest_version, os, arch) {
            let candidate_sha_url = format!("{base}/releases/download/{tag}/SHA256SUMS.txt");
            let candidate_dl_url = format!("{base}/releases/download/{tag}/{desired_asset}");
            if let Ok(sum_resp) = follow_client
                .get(&candidate_sha_url)
                .header("User-Agent", &user_agent)
                .send()
                .await
            {
                if sum_resp.status().is_success() {
                    if let Ok(sums_text) = sum_resp.text().await {
                        if parse_sha256_for_asset(&sums_text, &desired_asset).is_some() {
                            asset_name = Some(desired_asset);
                            download_url = Some(candidate_dl_url);
                            sha256_url = Some(candidate_sha_url);
                            can_install_in_app = matches!(os, "macos" | "windows");
                        }
                    }
                }
            }
        }
    }

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version,
        has_update,
        release_url,
        published_at: None,
        notes: None,
        asset_name,
        asset_size: None,
        download_url,
        sha256_url,
        can_install_in_app,
    })
}

#[tauri::command]
pub async fn check_app_update(channel: Option<String>) -> Result<UpdateCheckResult, String> {
    let channel = UpdateChannel::configured(channel)?;
    let client = reqwest::Client::builder()
        .redirect(release_redirect_policy())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| "Failed to initialize HTTP client")?;

    match fetch_release_from_api(&client, CURRENT_VERSION, channel).await {
        Ok(release) => Ok(build_update_check_result(
            CURRENT_VERSION,
            channel,
            &release,
            std::env::consts::OS,
            std::env::consts::ARCH,
        )),
        Err(api_err) => check_update_via_web_fallback(
            &client,
            CURRENT_VERSION,
            channel,
            GITHUB_WEB_LATEST_RELEASE_URL,
            GITHUB_REPO_WEB_BASE_URL,
            std::env::consts::OS,
            std::env::consts::ARCH,
        )
        .await
        .map_err(|fallback_err| format!("{api_err} (fallback failed: {fallback_err})")),
    }
}

#[tauri::command]
pub async fn download_and_install_update(
    app: AppHandle,
    download_url: String,
    asset_name: String,
    sha256_url: Option<String>,
    channel: Option<String>,
) -> Result<InstallUpdateResult, String> {
    let sum_url = sha256_url
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Release is missing SHA256SUMS.txt; refusing unverified installation".to_string()
        })?;
    validate_release_download(
        CURRENT_VERSION,
        UpdateChannel::configured(channel)?,
        std::env::consts::OS,
        std::env::consts::ARCH,
        &download_url,
        &asset_name,
        sum_url,
    )?;
    let slot = UPDATE_SLOT
        .try_acquire()
        .map_err(|_| "An update is already in progress")?;

    let client = reqwest::Client::builder()
        .redirect(release_redirect_policy())
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|_| "Failed to initialize HTTP client")?;

    emit_progress(&app, "downloading", 0, None, "Fetching SHA256SUMS.txt...");
    let sum_resp = client
        .get(sum_url)
        .header("User-Agent", format!("Flock-Desktop/{CURRENT_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("Failed to fetch SHA256SUMS.txt ({})", request_error(e)))?;
    if !sum_resp.status().is_success() {
        return Err(format!(
            "Failed to fetch SHA256SUMS.txt: HTTP {}",
            sum_resp.status()
        ));
    }
    let sum_text = sum_resp
        .text()
        .await
        .map_err(|e| format!("Failed to read SHA256SUMS.txt ({})", request_error(e)))?;
    let expected_sha256 = parse_sha256_for_asset(&sum_text, &asset_name).ok_or_else(|| {
        format!(
            "SHA256SUMS.txt does not contain a valid SHA-256 entry for {asset_name}; refusing unverified installation"
        )
    })?;

    let stage = update_stage_in(&std::env::temp_dir())?;
    let download_path = stage.path().join(&asset_name);

    let mut resp = client
        .get(download_url)
        .header("User-Agent", format!("Flock-Desktop/{CURRENT_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("Failed to download update ({})", request_error(e)))?;
    if !resp.status().is_success() {
        return Err(format!("Download failed: HTTP {}", resp.status()));
    }

    let total_bytes = resp.content_length();
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&download_path)
        .map_err(|e| format!("Failed to create update file ({:?})", e.kind()))?;

    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now();
    emit_progress(
        &app,
        "downloading",
        0,
        total_bytes,
        format!("Downloading {asset_name}..."),
    );

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Download interrupted ({})", request_error(e)))?
    {
        file.write_all(&chunk)
            .map_err(|e| format!("Failed to write update file ({:?})", e.kind()))?;
        hasher.update(&chunk);
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        if last_emit.elapsed() >= Duration::from_millis(150) {
            emit_progress(
                &app,
                "downloading",
                downloaded,
                total_bytes,
                format!("Downloading {asset_name}..."),
            );
            last_emit = Instant::now();
        }
    }
    file.flush()
        .map_err(|e| format!("Failed to flush update file ({:?})", e.kind()))?;
    drop(file);

    emit_progress(
        &app,
        "verifying",
        downloaded,
        total_bytes.or(Some(downloaded)),
        "Verifying SHA-256 checksum...",
    );

    let actual_sha = hex_encode(&hasher.finalize());
    verify_download_digest(&asset_name, &expected_sha256, &actual_sha)?;

    emit_progress(
        &app,
        "installing",
        downloaded,
        total_bytes.or(Some(downloaded)),
        "Installing update...",
    );

    let info =
        install_platform_package(app, stage.path().to_owned(), download_path, expected_sha256)
            .await
            .map_err(|error| {
                #[cfg(target_os = "macos")]
                if let Ok(mut log) = crate::open_log("update-sync.log") {
                    let _ = writeln!(log, "[macos-update] {error}");
                }
                install_error(&error)
            })?;
    if matches!(info.action.as_str(), "restarting" | "opened_installer") {
        let _ = stage.keep();
    }
    if info.action == "restarting" {
        // The helper owns this installation until this process exits.
        slot.forget();
    }
    Ok(info)
}

// Keep paths and native diagnostics in local logs. Only known categories
// cross the IPC boundary, even if a platform helper returns arbitrary text.
fn install_error(detail: &str) -> &'static str {
    if detail.starts_with("Windows update signature verification failed")
        || detail.starts_with("macOS signature verification failed")
        || detail.starts_with("Unexpected signature")
        || detail.starts_with("Gatekeeper")
        || detail.starts_with("No Apple team identity")
    {
        "Update failed [signature verification]"
    } else if detail.starts_with("Failed to launch")
        || detail.starts_with("Cannot prepare update helper")
    {
        "Update failed [helper startup]"
    } else if detail.starts_with("Failed to open") || detail.starts_with("Unable to open") {
        "Update failed [installer launch]"
    } else {
        "Update failed [package preparation]"
    }
}
// The desktop exits before the helper finishes. Open both streams before
// spawning, outside the primary log directory and both cleanup directories.
#[cfg(any(windows, target_os = "macos", test))]
fn capture_update_output(command: &mut Command, dir: &Path) -> Result<PathBuf, String> {
    let prepare = || -> std::io::Result<_> {
        let mut log = tempfile::Builder::new()
            .prefix("flock-update-helper-")
            .suffix(".log")
            .tempfile_in(dir)?;
        writeln!(log, "[update-helper] desktop PID {}", std::process::id())?;
        log.as_file().sync_data()?;
        let stderr = log.as_file().try_clone()?;
        let (stdout, path) = log.keep()?;
        Ok((stdout, stderr, path))
    };
    let (stdout, stderr, path) = prepare().map_err(|e| {
        format!(
            "Cannot prepare update helper diagnostics in {}: {e}",
            dir.display()
        )
    })?;
    command.stdout(stdout).stderr(stderr);
    Ok(path)
}

#[cfg(target_os = "macos")]
fn resolve_target_app_bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(macos_signature_error)?;
    exe.ancestors()
        .find(|p| {
            p.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
                && p.join("Contents/MacOS/flock-desktop") == exe
        })
        .map(Path::to_owned)
        .ok_or_else(|| macos_signature_error("Cannot locate running app"))
}

#[cfg(target_os = "macos")]
fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".flock-write-probe-{}", std::process::id()));
    match OpenOptions::new().create_new(true).write(true).open(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
enum MacSigningState {
    Team(String),
    AdHoc,
    Invalid,
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MacPayload {
    Dmg,
    App,
    Cli,
}

#[cfg(any(target_os = "macos", test))]
impl MacPayload {
    fn identifier(self) -> &'static str {
        match self {
            Self::Dmg => "ai.flock.desktop.dmg",
            Self::App => "ai.flock.desktop",
            Self::Cli => "ai.flock.cli",
        }
    }

    fn accepts_adhoc_identifier(self, id: &str) -> bool {
        id == self.identifier()
            || (self == Self::Cli
                && id.strip_prefix("flock-").is_some_and(|suffix| {
                    (16..=64).contains(&suffix.len())
                        && suffix
                            .bytes()
                            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                }))
    }
}

#[cfg(any(target_os = "macos", test))]
fn apple_team_id(value: &str) -> bool {
    value.len() == 10
        && value
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

#[cfg(any(target_os = "macos", test))]
fn parse_macos_signature(details: &str, kind: MacPayload) -> MacSigningState {
    use MacSigningState::{AdHoc, Invalid, Team};
    let (mut id, mut team, mut signature, mut size) = (None, None, None, None);
    let mut authority = false;
    for line in details.lines() {
        if line.chars().any(char::is_control) {
            return Invalid;
        }
        let duplicate = if let Some(value) = line.strip_prefix("Identifier=") {
            id.replace(value).is_some()
        } else if let Some(value) = line.strip_prefix("TeamIdentifier=") {
            team.replace(value).is_some()
        } else if let Some(value) = line.strip_prefix("Signature=") {
            signature.replace(value).is_some()
        } else if let Some(value) = line.strip_prefix("Signature size=") {
            if value.parse::<usize>().unwrap_or(0) == 0 {
                return Invalid;
            }
            size.replace(value).is_some()
        } else if line.starts_with("Authority=") {
            authority = true;
            false
        } else {
            ["Identifier", "TeamIdentifier", "Signature"]
                .iter()
                .any(|key| line.trim_start().starts_with(key))
        };
        if duplicate {
            return Invalid;
        }
    }
    let Some(id) = id.filter(|s| !s.trim().is_empty()) else {
        return Invalid;
    };
    match (team, signature) {
        (Some("not set"), Some("adhoc"))
            if !authority && size.is_none() && kind.accepts_adhoc_identifier(id) =>
        {
            AdHoc
        }
        (Some(value), None) if apple_team_id(value) && id == kind.identifier() => {
            Team(value.into())
        }
        _ => Invalid,
    }
}

// Only the exact diagnostic for this DMG means an unsigned container.
// A failed display of an app, CLI or damaged image must never select ad hoc.
#[cfg(any(target_os = "macos", test))]
fn macos_display_result(
    kind: MacPayload,
    path: &Path,
    status: Option<i32>,
    stderr: &[u8],
) -> Result<Option<MacSigningState>, String> {
    let details = std::str::from_utf8(stderr).map_err(|_| "Invalid signing metadata")?;
    if status == Some(1)
        && kind == MacPayload::Dmg
        && details.strip_suffix('\n').unwrap_or(details)
            == format!("{}: code object is not signed at all", path.display())
    {
        return Ok(None);
    }
    if status != Some(0) {
        return Err("Cannot read signing identity".into());
    }
    if kind == MacPayload::App {
        let mut paths = details
            .lines()
            .filter_map(|line| line.strip_prefix("Executable="));
        if !paths
            .next()
            .is_some_and(|exe| exe.ends_with("/Contents/MacOS/flock-desktop"))
            || paths.next().is_some()
        {
            return Err("Unexpected app executable".into());
        }
    }
    let state = parse_macos_signature(details, kind);
    if state == MacSigningState::Invalid {
        return Err("Invalid signing identity".into());
    }
    Ok(Some(state))
}

#[cfg(any(target_os = "macos", test))]
#[derive(Debug)]
struct MacUpdatePlan {
    current: MacSigningState,
    existing: Option<MacSigningState>,
    incoming: MacSigningState,
}

#[cfg(any(target_os = "macos", test))]
impl MacUpdatePlan {
    fn new(
        current: MacSigningState,
        existing: Option<MacSigningState>,
        dmg: Option<MacSigningState>,
    ) -> Result<Self, String> {
        use MacSigningState::{AdHoc, Team};
        let incoming = match dmg {
            Some(team @ Team(_)) => team,
            None => AdHoc,
            _ => return Err("Unsupported disk image signature".into()),
        };
        for installed in std::iter::once(&current).chain(existing.as_ref()) {
            if *installed != AdHoc && *installed != incoming {
                return Err("Update would change the installed signing team".into());
            }
        }
        Ok(Self {
            current,
            existing,
            incoming,
        })
    }

    fn check_incoming(&self, actual: &MacSigningState) -> Result<(), String> {
        if actual != &self.incoming {
            return Err("Disk image and application identities differ".into());
        }
        Ok(())
    }
}

#[cfg(any(target_os = "macos", test))]
impl MacSigningState {
    fn helper_value(&self) -> Result<String, String> {
        match self {
            Self::Team(team) if apple_team_id(team) => Ok(format!("team:{team}")),
            Self::AdHoc => Ok("adhoc".into()),
            _ => Err("Invalid signing state".into()),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn macos_signature_error(reason: impl std::fmt::Display) -> String {
    format!("macOS signature verification failed: {reason}")
}

#[cfg(any(target_os = "macos", test))]
fn macos_file_digest(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut input = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut sha = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = input.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
    }
    Ok(hex_encode(&sha.finalize()))
}

#[cfg(any(target_os = "macos", test))]
fn check_macos_dmg_digest(dmg: &Path, expected: &str) -> Result<(), String> {
    if dmg.is_symlink() || !dmg.is_file() || macos_file_digest(dmg)? != expected {
        return Err("Downloaded disk image changed".into());
    }
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
fn macos_executables(app: &Path) -> Result<[PathBuf; 2], String> {
    let contents = app.join("Contents");
    let macos = contents.join("MacOS");
    for dir in [app, &contents, &macos] {
        if dir.is_symlink() || !dir.is_dir() {
            return Err("Invalid application bundle path".into());
        }
    }
    let files = [macos.join("flock-desktop"), macos.join("flock")];
    for path in &files {
        let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("Invalid application executable".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return Err("Missing execute permission".into());
            }
        }
    }
    Ok(files)
}

#[cfg(any(target_os = "macos", test))]
fn macos_verify_command(
    path: &Path,
    kind: MacPayload,
    state: &MacSigningState,
) -> Result<Command, String> {
    let mut verify = Command::new("/usr/bin/codesign");
    verify.args(["--verify", "--strict"]);
    if kind != MacPayload::Dmg {
        verify.args(["--deep", "--all-architectures"]);
    }
    match state {
        MacSigningState::Team(team) if apple_team_id(team) => {
            let identifier = kind.identifier();
            verify.arg(format!(
                r#"-R=anchor apple generic and identifier "{identifier}" and certificate leaf[subject.OU] = "{team}" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"#
            ));
        }
        MacSigningState::AdHoc if kind != MacPayload::Dmg => {}
        _ => return Err("Unsupported signing identity".into()),
    }
    verify.arg(path);
    Ok(verify)
}

#[cfg(target_os = "macos")]
fn verify_macos_payload(path: &Path, kind: MacPayload) -> Result<Option<MacSigningState>, String> {
    let output = Command::new("/usr/bin/codesign")
        .env("LC_ALL", "C")
        .args(["--display", "--verbose=4"])
        .arg(path)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.stdout.is_empty() {
        return Err("Unexpected signing output".into());
    }
    let state = macos_display_result(kind, path, output.status.code(), &output.stderr)?;
    if let Some(identity) = &state {
        let verification = macos_verify_command(path, kind, identity)?
            .output()
            .map_err(|e| e.to_string())?;
        if !verification.status.success() {
            return Err(format!("Invalid {kind:?} signature"));
        }
    }
    Ok(state)
}

#[cfg(target_os = "macos")]
fn verify_macos_app(app: &Path) -> Result<MacSigningState, String> {
    let [_, cli] = macos_executables(app)?;
    let state = verify_macos_payload(app, MacPayload::App)?.ok_or("Unsigned app")?;
    if verify_macos_payload(&cli, MacPayload::Cli)?.as_ref() != Some(&state) {
        return Err("App and embedded CLI signing identities differ".into());
    }
    Ok(state)
}

#[cfg(any(target_os = "macos", test))]
fn macos_gatekeeper_command(path: &Path, kind: MacPayload) -> Command {
    let mut command = Command::new("/usr/sbin/spctl");
    command.args(["--assess", "--type"]);
    if kind == MacPayload::Dmg {
        command.args(["open", "--context", "context:primary-signature"]);
    } else {
        command.arg("execute");
    }
    command.arg(path);
    command
}

#[cfg(target_os = "macos")]
fn macos_gatekeeper(path: &Path, kind: MacPayload) -> Result<(), String> {
    let result = macos_gatekeeper_command(path, kind)
        .output()
        .map_err(|e| e.to_string())?;
    if !result.status.success() {
        return Err(format!("Gatekeeper rejected {kind:?}"));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn assess_macos_update(
    current_app: &Path,
    target: &Path,
    dmg: &Path,
    expected_sha256: &str,
) -> Result<MacUpdatePlan, String> {
    check_macos_dmg_digest(dmg, expected_sha256)?;
    let current = verify_macos_app(current_app)?;
    let existing = if target == current_app {
        Some(current.clone())
    } else if target.is_symlink() || target.try_exists().map_err(|e| e.to_string())? {
        Some(verify_macos_app(target)?)
    } else {
        None
    };
    let container = verify_macos_payload(dmg, MacPayload::Dmg)?;
    let plan = MacUpdatePlan::new(current, existing, container)?;
    if matches!(plan.incoming, MacSigningState::Team(_)) {
        macos_gatekeeper(dmg, MacPayload::Dmg)?;
    }
    Ok(plan)
}

#[cfg(target_os = "macos")]
fn verify_macos_candidate(app: &Path, plan: &MacUpdatePlan) -> Result<[String; 2], String> {
    plan.check_incoming(&verify_macos_app(app)?)?;
    if matches!(plan.incoming, MacSigningState::Team(_)) {
        macos_gatekeeper(app, MacPayload::App)?;
    }
    let [desktop, cli] = macos_executables(app)?;
    Ok([macos_file_digest(&desktop)?, macos_file_digest(&cli)?])
}

#[cfg(target_os = "macos")]
async fn install_platform_package(
    app: AppHandle,
    stage_dir: PathBuf,
    dmg_path: PathBuf,
    expected_sha256: String,
) -> Result<InstallUpdateResult, String> {
    let current = resolve_target_app_bundle()?;
    let target_app = if current.parent().is_some_and(is_dir_writable) {
        current.clone()
    } else {
        // A translocated or mounted app must respect any /Applications install.
        PathBuf::from("/Applications/Flock.app")
    };
    let parent_dir = target_app
        .parent()
        .ok_or("Invalid target application path")?;
    let writable = is_dir_writable(parent_dir);
    // Even a manually opened DMG must pass the mounted and copied app checks.
    let swap = update_stage_in(if writable { parent_dir } else { &stage_dir })?;
    let stage_new_app = swap.path().join("Flock.app");
    let stage_dir_bg = stage_dir.clone();
    let dmg_bg = dmg_path.clone();
    let existing_app = target_app.clone();
    let (plan, [app_hash, cli_hash]) = tokio::task::spawn_blocking(move || {
        let plan = assess_macos_update(&current, &existing_app, &dmg_bg, &expected_sha256)
            .map_err(macos_signature_error)?;
        let mount_dir = stage_dir_bg.join("mnt");
        std::fs::create_dir_all(&mount_dir)
            .map_err(|e| format!("Failed to create mount point: {e}"))?;

        let attach = Command::new("/usr/bin/hdiutil")
            .arg("attach")
            .arg(&dmg_bg)
            .args(["-nobrowse", "-noautoopen", "-readonly", "-mountpoint"])
            .arg(&mount_dir)
            .output()
            .map_err(|e| format!("Failed to run hdiutil attach: {e}"))?;
        if !attach.status.success() {
            return Err(format!(
                "hdiutil attach failed: {}",
                String::from_utf8_lossy(&attach.stderr).trim()
            ));
        }

        let mounted_app = mount_dir.join("Flock.app");
        let copy_res = (|| -> Result<[String; 2], String> {
            let mounted =
                verify_macos_candidate(&mounted_app, &plan).map_err(macos_signature_error)?;
            let ditto = Command::new("/usr/bin/ditto")
                .arg(&mounted_app)
                .arg(&stage_new_app)
                .output()
                .map_err(|e| format!("Failed to copy Flock.app: {e}"))?;
            if !ditto.status.success() {
                return Err(format!(
                    "ditto failed: {}",
                    String::from_utf8_lossy(&ditto.stderr).trim()
                ));
            }
            let copied =
                verify_macos_candidate(&stage_new_app, &plan).map_err(macos_signature_error)?;
            if mounted != copied {
                return Err(macos_signature_error("Staged executables changed"));
            }
            Ok(copied)
        })();

        let detach = Command::new("/usr/bin/hdiutil")
            .arg("detach")
            .arg(&mount_dir)
            .arg("-force")
            .output();

        let hashes = copy_res?;
        let detached = detach.map_err(|e| format!("Failed to run hdiutil detach: {e}"))?;
        if !detached.status.success() {
            return Err(format!(
                "Could not detach update image: {}",
                String::from_utf8_lossy(&detached.stderr).trim()
            ));
        }
        if !writable {
            check_macos_dmg_digest(&dmg_bg, &expected_sha256).map_err(macos_signature_error)?;
        }
        Ok::<_, String>((plan, hashes))
    })
    .await
    .map_err(|e| format!("Update prepare task panicked: {e}"))??;

    if !writable {
        let opened = Command::new("/usr/bin/open")
            .arg(&dmg_path)
            .status()
            .map_err(|e| format!("Failed to open the verified DMG: {e}"))?;
        if !opened.success() {
            return Err(format!("Unable to open the verified DMG: {opened}"));
        }
        return Ok(InstallUpdateResult {
            action: "opened_installer".to_string(),
            message: "Target directory requires permission. Opened DMG for manual installation."
                .into(),
        });
    }

    let pid_str = std::process::id().to_string();
    let script = include_str!("macos-update.sh");
    let log_dir = crate::flock_home_dir().join("logs");
    let mut helper = Command::new("/bin/sh");
    let _diagnostics = capture_update_output(&mut helper, &std::env::temp_dir())?;
    helper
        .arg("-c")
        .arg(script)
        .env(
            "FLOCK_CURRENT_SIGNING",
            plan.current.helper_value().map_err(macos_signature_error)?,
        )
        .env(
            "FLOCK_TARGET_SIGNING",
            plan.existing
                .as_ref()
                .map(MacSigningState::helper_value)
                .transpose()
                .map_err(macos_signature_error)?
                .unwrap_or_else(|| "absent".into()),
        )
        .env(
            "FLOCK_UPDATE_SIGNING",
            plan.incoming
                .helper_value()
                .map_err(macos_signature_error)?,
        )
        .env("FLOCK_UPDATE_APP_SHA256", app_hash)
        .env("FLOCK_UPDATE_CLI_SHA256", cli_hash)
        .env("OLD_PID", &pid_str)
        .env("TARGET_APP", &target_app)
        .env("SWAP_DIR", swap.path())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("TEMP_DIR", &stage_dir)
        .env("FLOCK_LOG_DIR", &log_dir)
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to launch update swap helper: {e}"))?;
    let _ = swap.keep();

    emit_progress(
        &app,
        "restarting",
        100,
        Some(100),
        "Update verified; restarting Flock...",
    );

    let app_exit = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        app_exit.exit(0);
    });

    Ok(InstallUpdateResult {
        action: "restarting".to_string(),
        message: "Update verified. Restarting Flock...".into(),
    })
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn windows_silent_update_ps_script() -> &'static str {
    // All paths are passed strictly via environment variables (zero string interpolation)
    // so arbitrary characters in temp paths cannot inject into PowerShell.
    // Runs NSIS silently (`/S`) so no "Already Installed" wizard dialog pops up, stops
    // any running `flock.exe` (and lingering desktop processes) holding file locks
    // beforehand, applies harness configs afterward, relaunches Flock Desktop (which
    // spawns `flock.exe daemon`), and always cleans up the temp staging dir.
    concat!(
        r#"
try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}
$resultPath = $env:FLOCK_UPDATE_RESULT
$env:FLOCK_UPDATE_RESULT = $null
$result = @{ phase = 'initialization'; installer = $null; cli = $null }
try {
  $ErrorActionPreference = 'Stop'
  $installerLock = $null
  $installedLocks = [Collections.Generic.List[IO.FileStream]]::new()
  $logStatus = @{ Failure = $null }

  function Write-UpdateLog([string]$Message) {
    $line = "[$([DateTime]::UtcNow.ToString('o'))] [windows-update] $Message"
    try {
      if ([string]::IsNullOrWhiteSpace($env:FLOCK_LOG_DIR)) {
        throw 'FLOCK_LOG_DIR is missing'
      }
      [IO.Directory]::CreateDirectory($env:FLOCK_LOG_DIR) | Out-Null
      $logFile = Join-Path $env:FLOCK_LOG_DIR 'update-sync.log'
      foreach ($target in @($env:FLOCK_LOG_DIR, $logFile)) {
        if (Test-Path -LiteralPath $target) {
          if ((Get-Item -Force -LiteralPath $target).Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw 'Unexpected link in log path'
          }
        }
      }
      Add-Content -LiteralPath $logFile -Value $line -Encoding UTF8 -ErrorAction Stop
    } catch {
      # Rust captures stderr independently. Defer failure until after relaunch
      # and cleanup so we never mask the original update error.
      $logStatus.Failure = "Cannot write update-sync.log in '$env:FLOCK_LOG_DIR': $($_.Exception.Message)"
      try {
        [Console]::Error.WriteLine($logStatus.Failure)
        [Console]::Error.WriteLine($line)
      } catch {
        # The independent result still records the original failure.
      }
    }
  }

  $normalizePath = {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) {
      return $null
    }
    try {
      if ($Path.StartsWith('\\?\', [StringComparison]::Ordinal)) { $Path = $Path.Substring(4) }
      if ($Path -notmatch '^[A-Za-z]:[\\/]') { return $null }
      $fullPath = [System.IO.Path]::GetFullPath($Path)
      return $fullPath.TrimEnd([System.IO.Path]::DirectorySeparatorChar, [System.IO.Path]::AltDirectorySeparatorChar)
    } catch {
      return $null
    }
  }

  $oldPid = [int]$env:FLOCK_OLD_PID
  for ($i = 0; $i -lt 60; $i++) {
    if (-not (Get-Process -Id $oldPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 250
  }
  $result.phase = 'digest'
  # Keep the verified bytes read-only through NSIS launch. The detached helper
  # may have waited several seconds since the desktop finished the download.
  $installerLock = [IO.File]::Open($env:FLOCK_INSTALLER, 'Open', 'Read', 'Read')
  $sha = [Security.Cryptography.SHA256]::Create()
  try {
    $digest = [BitConverter]::ToString($sha.ComputeHash($installerLock)).Replace('-', '')
  } finally {
    $sha.Dispose()
  }
  if ($digest -ne $env:FLOCK_INSTALLER_SHA256) {
    throw 'Flock installer SHA-256 changed after download'
  }
  $result.phase = 'publisher'
"#,
        include_str!("verify-windows-update.ps1"),
        r#"
  if (-not [string]::Equals($signatureBinding, $env:FLOCK_UPDATE_PREFLIGHT, [StringComparison]::Ordinal)) {
    throw 'Flock signatures changed after preflight'
  }
  $env:FLOCK_UPDATE_PREFLIGHT = $null
  # Only this desktop installation owns these files. A separately installed
  # CLI, a FLOCK_BIN override or another user's install is outside the update.
  $appDir = Split-Path -Parent $env:FLOCK_APP_EXE
  $cliCandidates = @(
    (Join-Path $appDir 'flock.exe')
    (Join-Path $appDir 'resources\flock.exe')
  )
  $exactPaths = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
  foreach ($candidate in ($cliCandidates + $env:FLOCK_APP_EXE)) {
    $normalized = & $normalizePath $candidate
    if ($normalized) { [void]$exactPaths.Add($normalized) }
  }

  $result.phase = 'process'
  $processesToStop = @(
    Get-Process -Name 'flock','flock-desktop' -ErrorAction SilentlyContinue | Where-Object {
      # Pin the Windows process object before checking its executable.
      try {
        if (-not $_.Handle -or $_.HasExited) { return $false }
      } catch { return $false }
      $rawPath = try { $_.Path } catch { $null }
      $processPath = & $normalizePath $rawPath
      if (-not $processPath) {
        # If Windows cannot disclose the image path, leave the process alone.
        # Killing an inaccessible same-name process could terminate an unrelated
        # application and would not prove that it owns our install files.
        return $false
      }
      $exactPaths.Contains($processPath)
    }
  )
  foreach ($process in $processesToStop) {
    $targetPath = try { $process.Path } catch { '<unknown>' }
    try {
      Write-UpdateLog "Stopping Flock process PID $($process.Id) at $targetPath"
      # Keep the process object captured by the path filter. Reusing the PID
      # after enumeration must never redirect termination to another process.
      Stop-Process -InputObject $process -Force -ErrorAction Stop
    } catch {
      if ($process.HasExited) {
        Write-UpdateLog "Flock process PID $($process.Id) already exited"
        continue
      }
      throw "Failed to stop Flock process PID $($process.Id): $($_.Exception.Message)"
    }
  }
  Start-Sleep -Milliseconds 400

  $result.phase = 'installer'
  $proc = Start-Process -FilePath $env:FLOCK_INSTALLER -ArgumentList '/S' -Wait -PassThru -ErrorAction Stop
  if (-not $proc) {
    throw 'Flock installer did not return a process result'
  }
  $result.installer = $proc.ExitCode
  Write-UpdateLog "Flock installer exited with code $($proc.ExitCode)"
  if ($proc.ExitCode -ne 0) {
    throw "Flock installer failed with exit code $($proc.ExitCode)"
  }

  $result.phase = 'installed_files'
  $flockApp = $env:FLOCK_APP_EXE
  if (-not (Test-Path -LiteralPath $flockApp -PathType Leaf)) {
    throw 'Flock Desktop executable was not found after installation'
  }
  $installedClis = @($cliCandidates | Where-Object {
    Test-Path -LiteralPath $_ -PathType Leaf
  })
  if (-not $installedClis.Count) {
    throw 'Flock CLI executable was not found after installation'
  }
  $flockExe = $installedClis[0]
  $images = @($flockApp) + $installedClis
  function Assert-FlockCliPaths {
    # A read handle on a link target cannot pin the link itself.
    foreach ($path in (@($appDir, (Join-Path $appDir 'resources')) + $images)) {
      if ((Test-Path -LiteralPath $path) -and
          ([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Unexpected installed reparse point: $path"
      }
    }
    foreach ($candidate in $cliCandidates) {
      if ((Test-Path -LiteralPath $candidate -PathType Leaf) -ne $installedClis.Contains($candidate)) {
        throw "Installed CLI paths changed: $candidate"
      }
    }
  }

  # Keep all existing images read-only from verification through relaunch.
  # Desktop can resolve either CLI, including a copy not used for apply.
  Assert-FlockCliPaths
  foreach ($image in $images) {
    $installedLocks.Add([IO.File]::Open($image, 'Open', 'Read', 'Read'))
  }
  $result.phase = 'installed_publisher'
  foreach ($installed in $images) {
    $installedSig = Get-FlockAuthenticodeState $installed
    if ($null -ne $publisher) {
      if ($installedSig.State -ne 'Valid' -or
          -not [string]::Equals($installedSig.Publisher, $publisher, [StringComparison]::Ordinal)) {
        throw "Unexpected publisher on installed executable: $installed"
      }
    } elseif ($installedSig.State -eq 'Invalid') {
      throw "Invalid Authenticode state on installed executable: $installed"
    } elseif ($installed -eq $flockApp) {
      # Even an unsigned bundle may contain a signed desktop. Its CLI
      # must retain that publisher before apply or relaunch.
      $publisher = $installedSig.Publisher
    }
  }

  Assert-FlockCliPaths
  $result.phase = 'cli'
  $applyFailure = $null
  try {
    $prevErrorAction = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
      $global:LASTEXITCODE = $null
      $applyOutput = & $flockExe apply all 2>&1
      $applyExitCode = $LASTEXITCODE
      $result.cli = $applyExitCode
    } finally {
      $ErrorActionPreference = $prevErrorAction
    }
    $applyText = (($applyOutput | ForEach-Object { $_.ToString() }) -join "`n").Trim()
    if ($applyText) {
      Write-UpdateLog "flock apply all output: $applyText"
    }
    if ($applyExitCode -ne 0) {
      throw "Flock CLI apply all failed with exit code $applyExitCode"
    }
  } catch {
    $applyFailure = $_.Exception.Message
    Write-UpdateLog "WARNING: Post-install CLI sync failed (continuing to relaunch Flock Desktop): $applyFailure"
  }

  if (-not $applyFailure) { $result.phase = 'relaunch' }
  $flockAppPath = & $normalizePath $flockApp
  $alreadyRunning = @(
    Get-Process -Name 'flock-desktop' -ErrorAction SilentlyContinue | Where-Object {
      $rawPath = try { $_.Path } catch { $null }
      $processPath = & $normalizePath $rawPath
      $processPath -and $flockAppPath -and
        $processPath.Equals($flockAppPath, [System.StringComparison]::OrdinalIgnoreCase)
    }
  )
  Assert-FlockCliPaths
  if (-not $alreadyRunning) {
    Start-Process -FilePath $flockApp -ErrorAction Stop
    Write-UpdateLog "Started Flock Desktop at $flockApp"
  } else {
    Write-UpdateLog "Flock Desktop is already running at $flockApp"
  }

  if ($applyFailure) {
    throw $applyFailure
  }
  $result.phase = 'complete'
} catch {
  $message = $_.Exception.Message
  $position = $_.InvocationInfo.PositionMessage
  if ($position) {
    $message = "$message`n$position"
  }
  Write-UpdateLog "ERROR: $message"
  throw
} finally {
  if ($installerLock) { $installerLock.Dispose() }
  foreach ($held in $installedLocks) { $held.Dispose() }
  if ($env:FLOCK_STAGE_DIR -and (Test-Path -LiteralPath $env:FLOCK_STAGE_DIR -ErrorAction SilentlyContinue)) {
    try {
      Remove-Item -LiteralPath $env:FLOCK_STAGE_DIR -Recurse -Force -ErrorAction Stop
    } catch {
      Write-UpdateLog "Failed to remove staging directory $env:FLOCK_STAGE_DIR`: $($_.Exception.Message)"
    }
  }
  if ($result.phase -eq 'complete' -and $logStatus.Failure) { $result.phase = 'log' }
  if ($resultPath) {
    $bytes = [Text.Encoding]::ASCII.GetBytes((ConvertTo-Json -Compress -InputObject $result))
    $outcome = [IO.File]::Open($resultPath, 'Append', 'Write', 'Write')
    try { $outcome.Write($bytes, 0, $bytes.Length) } finally { $outcome.Dispose() }
  }
}
if ($logStatus.Failure) { throw $logStatus.Failure }
"#
    )
}

// The desktop has to quit before NSIS can run. A separate process owns the
// worker handle and records the OS exit code, even if the worker never gets
// to its finally block. Deny readers until both parts of the report are ready.
#[cfg(windows)]
const WINDOWS_UPDATE_SUPERVISOR: &str = r#"
try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}
$ErrorActionPreference = 'Stop'
$file = [IO.File]::Open($env:FLOCK_UPDATE_RESULT, 'Open', 'Write', 'Write')
$worker = [Diagnostics.Process]::new()
try {
  $worker.StartInfo.FileName = Join-Path $PSHOME 'powershell.exe'
  $worker.StartInfo.UseShellExecute = $false
  $worker.StartInfo.CreateNoWindow = $true
  $worker.StartInfo.RedirectStandardInput = $true
  $worker.StartInfo.Arguments = '-NoProfile -NonInteractive -WindowStyle Hidden -Command $code = $env:FLOCK_UPDATE_WORKER; $env:FLOCK_UPDATE_WORKER = $null; & ([scriptblock]::Create($code))'
  if (!$worker.Start()) { throw 'Cannot start update worker' }
  $worker.StandardInput.Close()
  $worker.WaitForExit()
  $code = $worker.ExitCode
  $bytes = [Text.Encoding]::ASCII.GetBytes([char]10 + $code.ToString())
  [void]$file.Seek(0, 'End')
  $file.Write($bytes, 0, $bytes.Length)
  $file.Flush($true)
} finally {
  $worker.Dispose()
  $file.Dispose()
}
exit $code
"#;

#[cfg(windows)]
const WINDOWS_UPDATE_PREFLIGHT: &str = concat!(
    include_str!("verify-windows-update.ps1"),
    "\n[Console]::Out.Write($signatureBinding)"
);

#[cfg(windows)]
const WINDOWS_UPDATE_RESULT: &str = "windows-update.result";
#[cfg(windows)]
const WINDOWS_UPDATE_PENDING: &str = "windows-update.pending";
#[cfg(windows)]
const WINDOWS_UPDATE_PREFIX: &str = "windows-update-";
#[cfg(windows)]
const WINDOWS_UPDATE_ID_LEN: usize = 16;

#[cfg(windows)]
fn prepare_windows_update_result(home: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(home)?;
    // Do not overwrite a report from a pre-marker desktop.
    if home.join(WINDOWS_UPDATE_RESULT).try_exists()? {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }

    // Publish the unique result name atomically before the helper can run.
    // A second launch cannot replace the pending update, even if its result vanished.
    let result = tempfile::Builder::new()
        .prefix(WINDOWS_UPDATE_PREFIX)
        .rand_bytes(WINDOWS_UPDATE_ID_LEN)
        .suffix(".result")
        .tempfile_in(home)?;
    let mut pending = tempfile::NamedTempFile::new_in(home)?;
    pending.write_all(result.path().file_name().unwrap().as_encoded_bytes())?;
    pending.as_file().sync_all()?;
    pending.persist_noclobber(home.join(WINDOWS_UPDATE_PENDING))?;
    let (file, path) = result.keep().map_err(|e| e.error)?;
    drop(file);

    Ok(path)
}

#[cfg(windows)]
fn launch_windows_update(
    helper: &mut Command,
    home: &Path,
) -> std::io::Result<std::process::Child> {
    let path = prepare_windows_update_result(home)?;
    helper
        .env("FLOCK_UPDATE_RESULT", &path)
        .spawn()
        .inspect_err(|_| {
            // No supervisor will write a final exit code. Leave the launch failure
            // for the same read/archive path instead of silently cancelling it.
            let _ = std::fs::write(
                &path,
                r#"{"phase":"initialization","installer":null,"cli":null}"#,
            );
        })
}

#[cfg(windows)]
fn windows_update_error(report: &str) -> Option<String> {
    #[derive(Deserialize, Default)]
    #[serde(deny_unknown_fields)]
    struct Outcome {
        phase: String,
        // Both keys are required. A failed phase can explicitly report null.
        #[serde(deserialize_with = "Deserialize::deserialize")]
        installer: Option<i32>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        cli: Option<i32>,
    }
    let (detail, exit) = report.rsplit_once('\n').unwrap_or((report, ""));
    // Only the supervisor reports the actual helper exit code. Reject any
    // second status source, including a "helper" property in the worker JSON.
    let helper = exit.parse::<i32>().ok().filter(|n| n.to_string() == exit);
    // Serde's derived struct visitor also accepts positional arrays.
    let outcome = if detail.starts_with('{') && !detail.contains('\n') {
        serde_json::from_str::<Outcome>(detail).unwrap_or_default()
    } else {
        Outcome::default()
    };
    let nonzero = |code: Option<i32>| code.is_some_and(|n| n != 0);
    let category = match outcome.phase.as_str() {
        "complete" if (helper, outcome.installer, outcome.cli) == (Some(0), Some(0), Some(0)) => {
            return None;
        }
        "complete" | "" if nonzero(helper) => "helper",
        "complete" if nonzero(outcome.installer) => "installer",
        "complete" if nonzero(outcome.cli) => "cli",
        "complete" | "" => "incomplete",
        phase @ ("initialization"
        | "digest"
        | "publisher"
        | "process"
        | "installer"
        | "installed_files"
        | "installed_publisher"
        | "cli"
        | "relaunch"
        | "log") => phase,
        _ => "invalid_result",
    };
    let status = |code: Option<i32>| code.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
    Some(format!(
        "Windows update failed [{category}] (helper={}, installer={}, cli={})",
        status(helper),
        status(outcome.installer),
        status(outcome.cli)
    ))
}

#[cfg(windows)]
fn read_report(path: &Path) -> std::io::Result<String> {
    String::from_utf8(crate::read_bounded(path, 4096)?)
        .map_err(|_| std::io::ErrorKind::InvalidData.into())
}

#[cfg(windows)]
async fn consume_windows_update_result(home: &Path) -> Result<(), String> {
    use std::io::ErrorKind;

    let pending = home.join(WINDOWS_UPDATE_PENDING);
    let (path, tracked) = match read_report(&pending) {
        Ok(name) => {
            // Accept only a basename generated by prepare_windows_update_result.
            let id = name
                .strip_prefix(WINDOWS_UPDATE_PREFIX)
                .and_then(|s| s.strip_suffix(".result"));
            if !id.is_some_and(|id| {
                id.len() == WINDOWS_UPDATE_ID_LEN && id.bytes().all(|c| c.is_ascii_alphanumeric())
            }) {
                return Err("Windows update failed [pending_invalid]".into());
            }
            (home.join(name), true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => (home.join(WINDOWS_UPDATE_RESULT), false),
        Err(_) => return Err("Windows update failed [pending_unavailable]".into()),
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let report = loop {
        match read_report(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if tracked {
                    return Err("Windows update failed [pending_result_missing]".into());
                }
                return Ok(());
            }
            // The relaunched desktop can reach us while its helper is still
            // cleaning up. An empty file also covers the supervisor startup gap.
            Err(e) if e.raw_os_error() == Some(32) && Instant::now() < deadline => {}
            Ok(report) if report.is_empty() && Instant::now() < deadline => {}
            Ok(report) => break report,
            Err(_) => return Err("Windows update failed [result_unavailable]".into()),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    // Archive even failed worker outcomes for diagnosis. A read or archive
    // failure must leave the pending record in place for the next startup.
    let error = windows_update_error(&report);
    std::fs::rename(&path, home.join("windows-update.last")).map_err(|_| {
        error
            .clone()
            .unwrap_or_else(|| "Windows update failed [result_archive]".into())
    })?;
    if tracked {
        std::fs::remove_file(&pending).map_err(|_| "Windows update failed [pending_cleanup]")?;
    }
    error.map_or(Ok(()), Err)
}

#[cfg(windows)]
async fn windows_update_failure(home: &Path) -> Option<PostUpdateSyncResult> {
    let error = consume_windows_update_result(home).await.err()?;
    Some(PostUpdateSyncResult {
        ran: true,
        previous_version: None,
        current_version: CURRENT_VERSION.to_string(),
        daemon_restarted: false,
        apply_ok: false,
        apply_changed: false,
        apply_error: Some(error),
        doctor_ok: false,
        failed_checks: vec![],
        iroh_update_triggered: false,
        iroh_update_target_version: None,
    })
}

#[cfg(target_os = "windows")]
fn windows_update_helper(diagnostics_dir: &Path) -> Result<(Command, PathBuf), String> {
    use std::os::windows::process::CommandExt;
    let mut helper = Command::new(windows_powershell());
    helper
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            WINDOWS_UPDATE_SUPERVISOR,
        ])
        .env("FLOCK_UPDATE_WORKER", windows_silent_update_ps_script())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null());
    let diagnostics = capture_update_output(&mut helper, diagnostics_dir)?;
    Ok((helper, diagnostics))
}

#[cfg(target_os = "windows")]
async fn install_platform_package(
    app: AppHandle,
    stage_dir: PathBuf,
    installer_path: PathBuf,
    expected_sha256: String,
) -> Result<InstallUpdateResult, String> {
    let home = crate::flock_home_dir();
    let log_dir = home.join("logs");
    let fail = |message: String| {
        let path = log_dir.join("update-sync.log");
        match crate::open_log("update-sync.log")
            .and_then(|mut file| writeln!(file, "[windows-update] {message}"))
        {
            Ok(()) => message,
            Err(e) => format!("{message} (cannot write {}: {e})", path.display()),
        }
    };
    let pid_str = std::process::id().to_string();
    let app_exe = std::env::current_exe()
        .map_err(|e| fail(format!("Failed to locate installed Flock executable: {e}")))?;
    // Reject bad packages before quitting. The detached helper repeats the
    // check before stopping any processes or invoking the installer.
    let verify = tokio::time::timeout(
        Duration::from_secs(45),
        tokio::process::Command::new(windows_powershell())
            .kill_on_drop(true)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                WINDOWS_UPDATE_PREFLIGHT,
            ])
            .env("FLOCK_INSTALLER", &installer_path)
            .env("FLOCK_APP_EXE", &app_exe)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| fail("Windows update signature verification failed (timeout)".into()))?
    .map_err(|e| fail(format!("Failed to start Authenticode verification: {e}")))?;
    if !verify.status.success() {
        let stderr = String::from_utf8_lossy(&verify.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&verify.stdout).trim().to_string();
        let detail = if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("PowerShell exited with status {}", verify.status)
        };
        return Err(fail(format!(
            "Windows update signature verification failed: {detail}"
        )));
    }
    let binding = std::str::from_utf8(&verify.stdout)
        .ok()
        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
        .ok_or_else(|| fail("Missing or invalid Windows update signature result".into()))?;
    let (mut helper, _diagnostics) = windows_update_helper(&std::env::temp_dir()).map_err(fail)?;
    helper
        .env("FLOCK_UPDATE_PREFLIGHT", binding)
        .env("FLOCK_OLD_PID", &pid_str)
        .env("FLOCK_INSTALLER_SHA256", &expected_sha256)
        .env("FLOCK_INSTALLER", &installer_path)
        .env("FLOCK_STAGE_DIR", &stage_dir)
        .env("FLOCK_APP_EXE", &app_exe)
        .env("FLOCK_LOG_DIR", &log_dir);
    let _supervisor = launch_windows_update(&mut helper, &home).map_err(|e| {
        fail(format!(
            "Failed to launch Windows silent updater helper: {e}"
        ))
    })?;

    emit_progress(
        &app,
        "restarting",
        100,
        Some(100),
        "Update verified; installing silently and restarting Flock...",
    );

    let app_exit = app.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        app_exit.exit(0);
    });

    Ok(InstallUpdateResult {
        action: "restarting".to_string(),
        message: "Update verified. Installation pending. Flock will check the result on startup."
            .into(),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
async fn install_platform_package(
    _app: AppHandle,
    _stage_dir: PathBuf,
    _package_path: PathBuf,
    _expected_sha256: String,
) -> Result<InstallUpdateResult, String> {
    Err("In-app update installation is only supported on macOS and Windows.".to_string())
}

fn validate_external_https_url(url: &str) -> Result<String, String> {
    let invalid = || "Invalid external HTTPS URL".to_string();
    if url.len() > 8192
        || url.contains('\\')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid());
    }
    let (scheme, rest) = url.split_once("://").ok_or_else(invalid)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains(['@', '%'])
        || authority.ends_with(':')
    {
        return Err(invalid());
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| invalid())?;
    if parsed.host_str().is_none()
        || parsed.port() == Some(0)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid());
    }
    Ok(parsed.to_string())
}

#[cfg(target_os = "windows")]
fn open_url_windows_shell_execute(url: &str) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut core::ffi::c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }
    const SW_SHOWNORMAL: i32 = 1;
    let op_wide: Vec<u16> = std::ffi::OsStr::new("open")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let url_wide: Vec<u16> = std::ffi::OsStr::new(url)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // ShellExecuteW bypasses cmd.exe entirely, eliminating `&`/`|`/`%VAR%` command injection.
    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op_wide.as_ptr(),
            url_wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if res <= 32 {
        return Err(format!("ShellExecuteW failed with code {res}"));
    }
    Ok(())
}

#[cfg(not(windows))]
fn launch_browser(executable: &str, url: &str) -> Result<(), String> {
    let mut child = Command::new(executable)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to open URL ({:?})", e.kind()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    let safe_url = validate_external_https_url(&url)?;
    #[cfg(target_os = "macos")]
    {
        launch_browser("/usr/bin/open", &safe_url)
    }
    #[cfg(target_os = "windows")]
    {
        open_url_windows_shell_execute(&safe_url)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        launch_browser("/usr/bin/xdg-open", &safe_url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_url_requires_explicit_https_authority_without_userinfo() {
        for raw in [
            "file:///tmp/readme",
            "javascript:void(0)",
            "https:example.org",
            "https:///example.org",
            "https://@example.org",
            "https://example.org:0",
            "https://sample_header_value@example.org",
            "https://example.org\\docs",
            "\nhttps://example.org",
            "https://example.org\t",
        ] {
            assert_eq!(
                validate_external_https_url(raw).unwrap_err(),
                "Invalid external HTTPS URL"
            );
        }
        assert!(
            validate_external_https_url(&format!("https://example.org/{}", "a".repeat(8192)))
                .is_err()
        );
        assert!(validate_external_https_url("HTTPS://example.org/path?q=a%20b&tag=v1").is_ok());
        let release = "https://github.com/CC19990113/flock/releases?tag=v1.0.0&ref=app#assets";
        assert_eq!(validate_external_https_url(release).unwrap(), release);
    }

    #[test]
    fn update_channel_rejects_unknown_ipc_values() {
        assert!(UpdateChannel::configured(Some("preview".into())).is_err());
        assert!(UpdateChannel::configured(Some("stable\n".into())).is_err());
        assert_eq!(
            UpdateChannel::configured(Some("beta".into())).unwrap(),
            UpdateChannel::All
        );
        assert_eq!(
            UpdateChannel::configured(Some("STABLE".into())).unwrap(),
            UpdateChannel::Stable
        );
    }

    #[test]
    fn install_errors_and_version_markers_never_echo_diagnostics() {
        let raw = "sample_header_value";
        for prefix in ["Gatekeeper rejected", "Failed to launch", "unrecognized"] {
            let msg = install_error(&format!("{prefix} {raw}"));
            assert!(msg.starts_with("Update failed ["));
            assert!(!msg.contains(raw));
        }
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("last-synced-version"), raw).unwrap();
        assert_eq!(
            evaluate_post_update_sync_action(home.path(), CURRENT_VERSION),
            PostUpdateSyncDecision::NeedsSync {
                previous_version: None
            }
        );
    }

    #[tokio::test]
    async fn health_probe_limits_partial_and_oversized_response_bodies() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let client = crate::daemon_client(Duration::from_secs(30)).unwrap();
        for size in [1, 64 * 1024 + 1] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let mut n = 0;
                while !request[..n].ends_with(b"\r\n\r\n") {
                    let count = socket.read(&mut request[n..]).await.unwrap();
                    assert!(count > 0);
                    n += count;
                }
                assert!(request[..n].starts_with(b"GET /healthz "));
                let mut body = br#"{"ok":true,"version":"1.0.0","pid":12}"#.to_vec();
                body.resize(size, b' ');
                let reply =
                    b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 65537\r\n\r\n";
                socket.write_all(reply).await.unwrap();
                socket.write_all(&body).await.unwrap();
                // The first response deliberately never finishes.
                let _ = socket.read(&mut request).await;
            });
            let result = tokio::time::timeout(Duration::from_secs(3), read_health(&client, addr))
                .await
                .expect("the 900 ms probe deadline must include the response body");
            assert!(result.is_none());
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .expect("probe did not close the socket")
                .unwrap();
        }
    }

    #[tokio::test]
    async fn health_probe_requires_valid_version_pid_and_no_redirect() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let client = crate::daemon_client(Duration::from_secs(2)).unwrap();
        for (body, valid) in [
            (r#"{"ok":true,"version":"1.2.3","pid":12}"#, true),
            (r#"{"version":"v0.2.12","pid":12}"#, true),
            (r#"{"ok":false,"version":"1.2.3","pid":12}"#, false),
            (r#"{"ok":true,"version":"unknown","pid":12}"#, false),
            (r#"{"ok":true,"version":"1.2.3","pid":0}"#, false),
            (r#"{"ok":true,"version":"1.2.3"}"#, false),
            ("redirect", false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 1024];
                let n = socket.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                assert!(request.starts_with("get /healthz "));
                assert!(!request.contains("authorization:"));
                let status = if body == "redirect" {
                    "302 Found\r\nLocation: /elsewhere"
                } else {
                    "200 OK"
                };
                let reply = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
                if body == "redirect" {
                    assert!(
                        tokio::time::timeout(Duration::from_millis(300), listener.accept())
                            .await
                            .is_err()
                    );
                }
            });
            let health = read_health(&client, addr).await;
            if body == r#"{"ok":true,"version":"1.2.3"}"# {
                // Parse legacy health, but never invent a PID from it.
                assert!(health.as_ref().is_some_and(|h| h.pid.is_none()));
            }
            assert_eq!(health.and_then(|h| h.pid).is_some(), valid);
            server.await.unwrap();
        }
    }

    #[test]
    fn iroh_update_target_requires_installed_and_update_available() {
        let st: IrohUpdateStatusPayload = serde_json::from_str(
            r#"{"iroh_module_installed":true,"iroh_module_update_available":true,"iroh_module_latest_version":"0.3.0","extra":1}"#,
        )
        .unwrap();
        assert_eq!(iroh_update_target(&st), Some(Some("0.3.0".to_string())));
        let st: IrohUpdateStatusPayload = serde_json::from_str(
            r#"{"iroh_module_installed":false,"iroh_module_update_available":true}"#,
        )
        .unwrap();
        assert_eq!(iroh_update_target(&st), None);
        let st: IrohUpdateStatusPayload = serde_json::from_str("{}").unwrap();
        assert_eq!(iroh_update_target(&st), None);
    }

    #[test]
    fn semver_comparison_handles_v_prefixes_and_upgrades() {
        assert!(is_newer_version("0.2.5", "0.2.6"));
        assert!(is_newer_version("0.2.5", "v0.3.0"));
        assert!(is_newer_version("v0.2.9", "1.0.0"));
        assert!(!is_newer_version("0.2.6", "0.2.6"));
        assert!(!is_newer_version("0.2.6", "v0.2.5"));
        assert!(!is_newer_version("bad", "0.2.6"));

        // Prerelease -> stable upgrade
        assert!(is_newer_version("0.3.1-beta.1", "0.3.1"));
        assert!(is_newer_version("v0.3.1-beta.1", "v0.3.1"));
        assert!(is_newer_version("V0.3.1-beta.1", "0.3.1"));
        assert!(!is_newer_version("0.3.1", "0.3.1-beta.1"));

        // Prerelease numeric & lexical ordering
        assert!(is_newer_version("0.3.1-beta.1", "0.3.1-beta.2"));
        assert!(is_newer_version("0.3.1-beta.2", "0.3.1-beta.10"));
        assert!(!is_newer_version("0.3.1-beta.10", "0.3.1-beta.2"));
        assert!(is_newer_version("0.3.1-beta.10", "0.3.1-rc.1"));
        assert!(is_newer_version("0.3.1-rc.1", "0.3.1"));
        assert!(is_newer_version("1.0.0-1", "1.0.0-alpha"));
        assert!(!is_newer_version("1.0.0-alpha", "1.0.0-1"));
        assert!(is_newer_version("1.0.0-alpha", "1.0.0-alpha.1"));
        assert!(is_newer_version("1.0.0-alpha.1", "1.0.0-alpha.beta"));

        // Build metadata ignored
        assert!(!is_newer_version("0.3.1+build.1", "0.3.1+build.2"));
        assert!(is_newer_version("0.3.1-beta.1+sha.1", "0.3.1+build.9"));

        // Malformed inputs rejected
        assert!(!is_newer_version("0.2.0", "vv0.3.1"));
        assert!(!is_newer_version("0.2.0", "01.2.3"));
        assert!(!is_newer_version("0.2.0", "0.3.1-"));
        assert!(!is_newer_version("0.2.0", "0.3.1-01"));
        assert!(!is_newer_version("0.2.0", "0.3.1-alpha..1"));

        assert!(is_prerelease_version("0.3.1-beta.1"));
        assert!(is_prerelease_version("v0.3.1-rc.1+sha.abc"));
        assert!(!is_prerelease_version("0.3.1"));
        assert!(!is_prerelease_version("bad"));
    }

    fn make_release(tag: &str, draft: bool, prerelease: bool) -> GithubRelease {
        GithubRelease {
            tag_name: tag.to_string(),
            html_url: format!("https://github.com/CC19990113/flock/releases/tag/{tag}"),
            published_at: None,
            body: None,
            draft,
            prerelease,
            assets: Vec::new(),
        }
    }

    #[test]
    fn semver_040_orders_every_pair_independently_of_build_metadata() {
        let ordered = [
            "0.4.0-alpha.1",
            "0.4.0-beta.1",
            "0.4.0-beta.2",
            "0.4.0-beta.3",
            "0.4.0-beta.10",
            "0.4.0-rc.1",
            "0.4.0",
        ];
        for (i, current) in ordered.iter().enumerate() {
            for (j, latest) in ordered.iter().enumerate() {
                assert_eq!(
                    is_newer_version(current, latest),
                    i < j,
                    "{current} -> {latest}"
                );
                assert_eq!(
                    is_newer_version(&format!("v{current}+build.9"), &format!("{latest}+build.1")),
                    i < j,
                    "{current} -> {latest} with metadata"
                );
            }
        }
    }

    #[test]
    fn release_channel_matrix_checks_both_tag_and_api_flags() {
        for requested in ["stable", "beta", "prerelease", "all"] {
            let channel = UpdateChannel::for_version("0.4.0-beta.2", Some(requested));
            for tag in ["v0.4.0-beta.10+build.1", "v0.4.0-rc.1", "v0.4.0"] {
                for draft in [true, false] {
                    for prerelease in [true, false] {
                        let release = make_release(tag, draft, prerelease);
                        let eligible =
                            !draft && (requested != "stable" || (!prerelease && tag == "v0.4.0"));
                        assert_eq!(
                            select_best_release(channel, &[release]).is_some(),
                            eligible,
                            "{requested} {tag} draft={draft} prerelease={prerelease}"
                        );
                    }
                }

                let base = format!("{GITHUB_REPO_WEB_BASE_URL}/releases/download/{tag}");
                let asset = expected_asset_name(tag, "windows", "x86_64").unwrap();
                let accepted = validate_release_download(
                    "0.4.0-beta.2",
                    channel,
                    "windows",
                    "x86_64",
                    &format!("{base}/{asset}"),
                    &asset,
                    &format!("{base}/SHA256SUMS.txt"),
                )
                .is_ok();
                assert_eq!(accepted, requested != "stable" || tag == "v0.4.0");
            }
        }
    }

    #[test]
    fn select_best_release_respects_prerelease_channel_and_skips_drafts() {
        let stable = UpdateChannel::for_version("0.3.0", None);
        let beta = UpdateChannel::for_version("0.3.1-beta.1", None);
        assert!(!stable.allows_release(&make_release("v0.3.1", false, true)));
        let only_beta_and_draft = vec![
            make_release("v0.4.0", true, false),
            make_release("v0.3.1-beta.1", false, false),
            make_release("v0.3.1-beta.2", false, true),
            make_release("v0.3.0", false, false),
        ];
        // Stable ignores drafts and prereleases
        assert_eq!(
            select_best_release(stable, &only_beta_and_draft).map(|r| r.tag_name.as_str()),
            Some("v0.3.0")
        );
        // Prerelease picks newer beta over older stable, still skipping drafts
        assert_eq!(
            select_best_release(beta, &only_beta_and_draft).map(|r| r.tag_name.as_str()),
            Some("v0.3.1-beta.2")
        );

        let with_stable = vec![
            make_release("v0.3.1-beta.2", false, true),
            make_release("v0.3.1", false, false),
            make_release("v0.3.2", true, false),
        ];
        assert_eq!(
            select_best_release(beta, &with_stable).map(|r| r.tag_name.as_str()),
            Some("v0.3.1")
        );
        assert_eq!(
            select_best_release(stable, &with_stable).map(|r| r.tag_name.as_str()),
            Some("v0.3.1")
        );
    }

    #[test]
    fn explicit_prerelease_channel_detects_and_accepts_the_same_beta_installer() {
        let current = "0.3.0";
        let tag = "v0.4.0-beta.10";
        let mut latest = make_release(tag, false, true);
        for name in ["Flock_0.4.0-beta.10_x64-setup.exe", "SHA256SUMS.txt"] {
            latest.assets.push(GithubAsset {
                name: name.to_string(),
                size: 100,
                browser_download_url: format!(
                    "{GITHUB_REPO_WEB_BASE_URL}/releases/download/{tag}/{name}"
                ),
            });
        }
        let releases = [
            make_release("v0.5.0", true, false),
            make_release("v0.4.0-beta.2", false, false),
            latest,
        ];
        for requested in ["all", "beta", "prerelease"] {
            let channel = UpdateChannel::for_version(current, Some(requested));
            let selected = select_best_release(channel, &releases).unwrap();
            let result = build_update_check_result(current, channel, selected, "windows", "x86_64");
            assert_eq!(result.latest_version, "0.4.0-beta.10");
            assert!(result.has_update && result.can_install_in_app);
        }
        let beta = UpdateChannel::for_version("0.4.0-beta.2", None);
        assert_eq!(select_best_release(beta, &releases).unwrap().tag_name, tag);
        for channel in [
            UpdateChannel::for_version(current, None),
            UpdateChannel::for_version(current, Some("unknown")),
            UpdateChannel::for_version("0.4.0-beta.2", Some("stable")),
        ] {
            assert!(select_best_release(channel, &releases).is_none());
        }
    }

    #[test]
    fn extract_tag_from_release_redirect_parses_and_validates_tags() {
        assert_eq!(
            extract_tag_from_release_redirect(
                "https://github.com/CC19990113/flock/releases/tag/v0.3.1"
            )
            .as_deref(),
            Some("v0.3.1")
        );
        assert_eq!(
            extract_tag_from_release_redirect(
                "/CC19990113/flock/releases/tag/v0.3.1-beta.2/?ref=app#top"
            )
            .as_deref(),
            Some("v0.3.1-beta.2")
        );
        assert_eq!(
            extract_tag_from_release_redirect("https://github.com/CC19990113/flock/releases"),
            None
        );
        assert_eq!(
            extract_tag_from_release_redirect(
                "https://github.com/CC19990113/flock/releases/tag/../v0.3.1"
            ),
            None
        );
        assert_eq!(
            extract_tag_from_release_redirect(
                "https://github.com/CC19990113/flock/releases/tag/not-a-semver"
            ),
            None
        );
    }

    #[tokio::test]
    async fn web_fallback_detects_prerelease_to_stable_upgrade_and_verifies_sha256sums() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/CC19990113/flock");
        let latest_url = format!("{base_url}/releases/latest");
        let sums_body =
            "dcb8d838ea715943fc114c82f1ce57ed11223344556677889900aabbccddeeff  Flock_0.3.1_x64-setup.exe\n";

        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let version =
                        if path.ends_with("/beta/latest") || path.contains("/v0.3.2-beta.1/") {
                            "0.3.2-beta.1"
                        } else {
                            "0.3.1"
                        };
                    let resp = if path.ends_with("/releases/latest")
                        || path.ends_with("/beta/latest")
                    {
                        format!("HTTP/1.1 302 Found\r\nLocation: /CC19990113/flock/releases/tag/v{version}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    } else if path
                        .ends_with(&format!("/releases/download/v{version}/SHA256SUMS.txt"))
                    {
                        let sums = sums_body.replace("0.3.1", version);
                        let body = if method == "HEAD" { "" } else { sums.as_str() };
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sums.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    };
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });

        let client = reqwest::Client::new();
        let win_res = check_update_via_web_fallback(
            &client,
            "0.3.1-beta.1",
            UpdateChannel::All,
            &latest_url,
            &base_url,
            "windows",
            "x86_64",
        )
        .await
        .unwrap();
        assert!(win_res.has_update);
        assert_eq!(win_res.current_version, "0.3.1-beta.1");
        assert_eq!(win_res.latest_version, "0.3.1");
        assert!(win_res.can_install_in_app);
        assert_eq!(
            win_res.asset_name.as_deref(),
            Some("Flock_0.3.1_x64-setup.exe")
        );
        assert_eq!(
            win_res.download_url.as_deref(),
            Some(format!("{base_url}/releases/download/v0.3.1/Flock_0.3.1_x64-setup.exe").as_str())
        );
        assert_eq!(
            win_res.sha256_url.as_deref(),
            Some(format!("{base_url}/releases/download/v0.3.1/SHA256SUMS.txt").as_str())
        );

        let mac_res = check_update_via_web_fallback(
            &client,
            "0.3.1-beta.1",
            UpdateChannel::All,
            &latest_url,
            &base_url,
            "macos",
            "aarch64",
        )
        .await
        .unwrap();
        assert!(mac_res.has_update);
        assert_eq!(mac_res.latest_version, "0.3.1");
        assert!(!mac_res.can_install_in_app);
        assert_eq!(mac_res.asset_name, None);

        let beta_url = format!("{base_url}/beta/latest");
        let check_beta = |channel| {
            check_update_via_web_fallback(
                &client, "0.3.1", channel, &beta_url, &base_url, "windows", "x86_64",
            )
        };
        assert!(check_beta(UpdateChannel::Stable)
            .await
            .unwrap_err()
            .contains("stable channel"));
        let beta = check_beta(UpdateChannel::All).await.unwrap();
        assert_eq!(beta.latest_version, "0.3.2-beta.1");
        assert!(beta.has_update && beta.can_install_in_app);

        server.abort();
    }

    #[test]
    fn expected_asset_name_matches_supported_platforms() {
        assert_eq!(
            expected_asset_name("v0.2.6", "macos", "aarch64").as_deref(),
            Some("Flock_0.2.6_arm64.dmg")
        );
        assert_eq!(
            expected_asset_name("0.2.6", "macos", "x86_64").as_deref(),
            Some("Flock_0.2.6_x86_64.dmg")
        );
        assert_eq!(
            expected_asset_name("0.2.6", "windows", "x86_64").as_deref(),
            Some("Flock_0.2.6_x64-setup.exe")
        );
        assert_eq!(expected_asset_name("0.2.6", "linux", "x86_64"), None);
    }

    #[test]
    fn sha256sums_parser_extracts_exact_hex_hash() {
        let sums = "\
dcb8d838ea715943fc114c82f1ce57ed11223344556677889900aabbccddeeff  Flock_0.2.6_arm64.dmg
810b8b376b675c11aaabbc2ba8e0e71111223344556677889900aabbccddeeff *./Flock_0.2.6_x86_64.dmg
";
        assert_eq!(
            parse_sha256_for_asset(sums, "Flock_0.2.6_arm64.dmg").as_deref(),
            Some("dcb8d838ea715943fc114c82f1ce57ed11223344556677889900aabbccddeeff")
        );
        assert_eq!(
            parse_sha256_for_asset(sums, "Flock_0.2.6_x86_64.dmg").as_deref(),
            Some("810b8b376b675c11aaabbc2ba8e0e71111223344556677889900aabbccddeeff")
        );
        assert_eq!(
            parse_sha256_for_asset(sums, "Flock_0.2.6_x64-setup.exe"),
            None
        );
        let name = "Flock_0.2.6_arm64.dmg";
        let digest = "ab".repeat(32);
        let row = format!("{digest}  {name}");
        assert_eq!(
            parse_sha256_for_asset(&format!("\u{feff}{row}\r\n"), name),
            Some(digest.clone())
        );
        for bad in [
            format!("{row}\n{row}"),
            format!("invalid  {name}\n{row}"),
            format!("{row}\nnotavalidhash  Flock_0.2.6_x64-setup.exe"),
            format!("{digest}  subdir/{name}"),
            format!("{digest}  ..\\{name}"),
        ] {
            assert_eq!(parse_sha256_for_asset(&bad, name), None);
        }
    }

    #[test]
    fn windows_checksums_accept_portable_rows_and_reject_corrupt_manifests() {
        let installer = "Flock_0.4.0-beta.10_x64-setup.exe";
        let cli = "flock.exe";
        let digest = hex_encode(&Sha256::digest(b"downloaded bytes"));
        let other = hex_encode(&Sha256::digest(b"different bytes"));
        for (name, sibling) in [(installer, cli), (cli, installer)] {
            let row = format!("{digest}  {name}");
            let sibling_row = format!("{other}  {sibling}");
            let expected = parse_sha256_for_asset(&row, name).unwrap();
            verify_download_digest(name, &expected, &digest).unwrap();
            assert_eq!(
                verify_download_digest(name, &expected, &other).unwrap_err(),
                format!("SHA-256 checksum mismatch for {name}: expected {digest}, got {other}")
            );
            for newline in ["\r\n", "\n"] {
                for end in ["", newline] {
                    let sums = format!(
                        "\u{feff}# release{newline}{sibling_row}{newline}{} *./{name}{end}",
                        digest.to_ascii_uppercase()
                    );
                    assert_eq!(parse_sha256_for_asset(&sums, name).as_ref(), Some(&digest));
                    assert_eq!(
                        parse_sha256_for_asset(&sums, sibling).as_ref(),
                        Some(&other)
                    );
                }
            }
            for invalid in [
                String::new(),
                " \r\n# no entries\n".into(),
                sibling_row.clone(),
                format!("{}g  {name}", &digest[..63]),
                format!("{}  {name}", &digest[..63]),
                format!("{digest}a  {name}"),
                format!("{row}\n{other} *./{name}"),
                format!("{other}  {name}\r\n{row}"),
                format!("{row}\n{row}"),
                format!("{row}\ninvalid  {sibling}"),
                format!("{row}\n{sibling_row}\n{digest} *{sibling}"),
            ] {
                assert_eq!(parse_sha256_for_asset(&invalid, name), None, "{invalid:?}");
            }
            for prefix in [
                "../",
                "..\\",
                "/",
                "\\\\host\\",
                "C:",
                "C:\\",
                "sub/../",
                ".//",
            ] {
                let unsafe_name = format!("{prefix}{name}");
                let invalid = format!("{other}  {unsafe_name}");
                assert_eq!(parse_sha256_for_asset(&invalid, &unsafe_name), None);
                assert_eq!(parse_sha256_for_asset(&invalid, name), None);
                assert_eq!(
                    parse_sha256_for_asset(&format!("{row}\n{invalid}"), name),
                    None
                );
            }
        }
    }

    #[test]
    fn mixed_release_manifest_accepts_portable_filenames_and_checks_every_row() {
        let target = "Flock_0.4.0-beta.10+build.1_x64-setup.exe";
        let hash = hex_encode(&Sha256::digest(b"release asset"));
        let upper = hash.to_ascii_uppercase();
        let other = hex_encode(&Sha256::digest(b"other asset"));
        let names = [
            "flock-v0.4.0-x86_64-unknown-linux-gnu.tar.gz",
            "flock-iroh-gateway-aarch64-apple-darwin",
            "Flock_0.4.0_arm64.dmg",
            "Flock_0.4.0_amd64.AppImage",
            "Flock_0.4.0_x64_en-US.msi",
            "flock-v0.4.0-x86_64-pc-windows-msvc.zip",
            "flock.exe",
        ];
        let mut sums =
            format!("\u{feff}# Windows\r\n{upper}  ./{target}\r\n\n  # Other platforms\n");
        for (i, name) in names.iter().enumerate() {
            let marker = ["  ", " *", "  ./", " *./"][i % 4];
            sums.push_str(&format!("\r\n{other}{marker}{name}"));
        }
        assert_eq!(parse_sha256_for_asset(&sums, target).as_ref(), Some(&hash));
        for name in names {
            assert_eq!(parse_sha256_for_asset(&sums, name).as_ref(), Some(&other));
        }
        for bad in [
            format!("{upper} *./flock.exe"),
            format!("{hash}  ../other.dmg"),
            format!("{hash} *./asset..zip"),
            format!("{hash}  /folder/asset"),
            format!("{hash} *\\asset"),
            format!("{hash}  .\\asset"),
            format!("{hash} *./C:asset"),
            format!("{hash}  ./"),
            format!("{hash} *"),
            hash.clone(),
            format!("{}z  other.AppImage", &hash[..63]),
        ] {
            for invalid in [
                format!("{sums}\n{bad}"),
                format!("{bad}\n{hash}  {target}\n{other}  flock.exe"),
            ] {
                assert_eq!(parse_sha256_for_asset(&invalid, target), None, "{bad:?}");
            }
        }
    }

    #[test]
    fn url_and_filename_safety_checks_reject_traversal_and_foreign_hosts() {
        assert!(is_safe_asset_name("Flock_0.2.6_arm64.dmg"));
        assert!(!is_safe_asset_name("../evil.dmg"));
        assert!(!is_safe_asset_name("sub/Flock.dmg"));

        assert!(!is_safe_asset_name("Flock.exe:other"));
        let allowed = |s: &str| trusted_redirect(&reqwest::Url::parse(s).unwrap());
        assert!(allowed(
            "https://github.com/CC19990113/flock/releases/download/v0.2.6/Flock_0.2.6_arm64.dmg"
        ));
        assert!(allowed(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        ));
        assert!(allowed(
            "https://release-assets.githubusercontent.com/asset?sig=test"
        ));
        for url in [
            "https://evil.example.com/Flock.dmg",
            "https://github.com/CC19990113/flock/releases/../../other/download",
            "https://github.com/other/flock/releases/download/v1.2.3/file",
            "http://objects.githubusercontent.com/asset",
            "https://objects.githubusercontent.com:8443/asset",
            "https://user@release-assets.githubusercontent.com/asset",
            "https://api.github.com/repos/CC19990113/flock/releases-other",
        ] {
            assert!(!allowed(url), "unexpected redirect {url}");
        }
    }

    #[test]
    fn install_requires_a_newer_matching_platform_asset_and_manifest_from_one_tag() {
        let base = format!("{GITHUB_REPO_WEB_BASE_URL}/releases/download");
        let name = "Flock_1.2.3_x64-setup.exe";
        let download = format!("{base}/v1.2.3/{name}");
        let sums = format!("{base}/v1.2.3/SHA256SUMS.txt");
        let check = |current: &str, url: &str, asset: &str, manifest: &str| {
            validate_release_download(
                current,
                UpdateChannel::for_version(current, None),
                "windows",
                "x86_64",
                url,
                asset,
                manifest,
            )
        };
        assert!(check("1.2.2", &download, name, &sums).is_ok());
        assert!(check("1.2.3-beta.2", &download, name, &sums).is_ok());
        assert!(check("1.2.3", &download, name, &sums).is_err());
        assert!(check("2.0.0", &download, name, &sums).is_err());
        assert!(check("1.2.2", &download, name, &sums.replace("1.2.3", "1.2.2")).is_err());
        assert!(check("1.2.2", &download, name, &format!("{sums}?tag=v2")).is_err());
        assert!(check("1.2.2", &download, "flock.exe", &sums).is_err());
        assert!(check("1.2.2", &format!("{download}/../flock.exe"), name, &sums).is_err());
        assert!(check(
            "1.2.2",
            "https://objects.githubusercontent.com/asset",
            name,
            &sums
        )
        .is_err());
        assert!(validate_release_download(
            "1.2.2",
            UpdateChannel::Stable,
            "macos",
            "aarch64",
            &download,
            name,
            &sums
        )
        .is_err());
        let tagged = |current: &str, version: &str| {
            check(
                current,
                &download.replace("1.2.3", version),
                &name.replace("1.2.3", version),
                &sums.replace("1.2.3", version),
            )
        };
        assert!(tagged("1.2.2", "1.2.3-beta.1").is_err());
        assert!(tagged("1.2.2-beta.1", "1.2.3-beta.1").is_ok());
        for invalid in ["1.2.3+", "1.2.3+a+b", "1.2.3+a..b", "1.2.3+a/b"] {
            assert!(tagged("1.2.2", invalid).is_err());
        }
        assert!(check(
            "1.2.2",
            &download.replace("1.2.3", "1.2.3%2Bbuild.1"),
            &name.replace("1.2.3", "1.2.3+build.1"),
            &sums.replace("1.2.3", "1.2.3%2Bbuild.1")
        )
        .is_ok());
    }

    #[test]
    fn external_url_validation_accepts_https_with_queries_and_rejects_injection_chars() {
        assert!(validate_external_https_url(
            "https://github.com/CC19990113/flock/releases?tag=v0.2.6&ref=app"
        )
        .is_ok());
        assert!(validate_external_https_url("http://github.com/CC19990113/flock").is_err());
        assert!(validate_external_https_url("javascript:alert(1)").is_err());
        assert!(validate_external_https_url("https://example.com\r\ncalc.exe").is_err());
        assert!(validate_external_https_url("https://example.com & calc.exe").is_err());
    }

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let seq = LAST_SYNC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("{prefix}-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn update_stage_guard_cleans_failures_and_preserves_detached_work() {
        let tmp = TempDirGuard::new("flock-update-stage-guard");
        let kept = update_stage_in(&tmp.0).unwrap();
        let marker = kept.path().join("payload");
        std::fs::write(&marker, "verified").unwrap();
        let failed_stage;
        {
            let failed = update_stage_in(&tmp.0).unwrap();
            failed_stage = failed.path().to_path_buf();
            assert_ne!(kept.path(), failed.path());
            std::fs::write(failed.path().join("partial"), "incomplete").unwrap();
        }
        assert!(!failed_stage.exists());
        let kept_stage = kept.keep();
        assert!(kept_stage.is_dir());
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "verified");
    }

    #[test]
    fn post_update_sync_decision_handles_fresh_upgrade_and_same_version() {
        let tmp = TempDirGuard::new("flock-post-update-sync");
        let home = &tmp.0;

        // Fresh install without stash.json -> stamp without forcing apply
        assert_eq!(
            evaluate_post_update_sync_action(home, "0.2.10"),
            PostUpdateSyncDecision::FirstInstallNeedsStamp
        );

        // Pre-existing stash.json without marker -> upgrade sync needed (legacy version)
        std::fs::write(home.join("stash.json"), "{}").unwrap();
        assert_eq!(
            evaluate_post_update_sync_action(home, "0.2.10"),
            PostUpdateSyncDecision::NeedsSync {
                previous_version: None
            }
        );

        // Older synced version marker -> upgrade sync needed with previous version
        write_last_synced_version(home, "0.2.9").unwrap();
        assert_eq!(
            evaluate_post_update_sync_action(home, "0.2.10"),
            PostUpdateSyncDecision::NeedsSync {
                previous_version: Some("0.2.9".to_string())
            }
        );

        // Matching version marker -> skip sync
        write_last_synced_version(home, "0.2.10").unwrap();
        assert_eq!(
            evaluate_post_update_sync_action(home, "0.2.10"),
            PostUpdateSyncDecision::AlreadySynced
        );
    }

    #[test]
    fn doctor_requires_checks_but_accepts_an_empty_array() {
        assert!(serde_json::from_str::<DoctorSummaryPayload>("{}").is_err());
        let report: DoctorSummaryPayload = serde_json::from_str(r#"{"checks":[]}"#).unwrap();
        assert!(report.checks.is_empty());
    }

    #[test]
    fn doctor_preserves_names_order_and_original_indices() {
        let mut checks = vec![serde_json::json!({"ok": true}); 49];
        for (index, name) in [
            (6, "antigravity_drift"),
            (8, "dsh_symlink"),
            (46, "sessiongraph_schema"),
        ] {
            checks[index - 1] =
                serde_json::json!({"name": name, "ok": false, "detail": "Schema 4 < 7"});
        }
        let report: DoctorSummaryPayload =
            serde_json::from_value(serde_json::json!({"checks": checks})).unwrap();
        let failures = report.failed_checks();
        assert_eq!(
            failures,
            [
                "antigravity_drift: failed",
                "dsh_symlink: failed",
                "sessiongraph_schema: failed"
            ]
        );
        let ipc = serde_json::to_value(PostUpdateSyncResult {
            ran: true,
            previous_version: None,
            current_version: CURRENT_VERSION.into(),
            daemon_restarted: false,
            apply_ok: true,
            apply_changed: false,
            apply_error: None,
            doctor_ok: failures.is_empty(),
            failed_checks: failures,
            iroh_update_triggered: false,
            iroh_update_target_version: None,
        })
        .unwrap();
        assert_eq!(ipc["doctorOk"], false);
        assert_eq!(ipc["failedChecks"].as_array().unwrap().len(), 3);
        assert!(!ipc.to_string().contains("Schema 4"));
        for index in [6, 8, 46] {
            checks[index - 1]["name"] = serde_json::Value::Null;
        }
        let report: DoctorSummaryPayload =
            serde_json::from_value(serde_json::json!({"checks": checks})).unwrap();
        assert_eq!(
            report.failed_checks(),
            [
                "doctor_check_6: failed",
                "doctor_check_8: failed",
                "doctor_check_46: failed"
            ]
        );
    }

    #[test]
    fn doctor_falls_back_only_for_unsafe_names() {
        assert_eq!(safe_doctor_check_name("A-z.0_9"), Some("A-z.0_9"));
        assert!(safe_doctor_check_name(&"a".repeat(64)).is_some());
        for name in [
            "",
            " bad",
            "a b",
            "/path",
            "a:b",
            "é",
            "a\n",
            "a\tb",
            &"a".repeat(65),
        ] {
            assert_eq!(safe_doctor_check_name(name), None);
        }
        let report: DoctorSummaryPayload = serde_json::from_value(serde_json::json!({"checks":[
            {"ok":true}, {"ok":false}, {"ok":false, "name":42},
            {"ok":false, "name":{}}, {"ok":false, "name":"bad\nname"},
            {"ok":false, "name":"repeat"}, {"ok":false, "name":"repeat"}
        ]}))
        .unwrap();
        assert_eq!(
            report.failed_checks(),
            [
                "doctor_check_2: failed",
                "doctor_check_3: failed",
                "doctor_check_4: failed",
                "doctor_check_5: failed",
                "repeat: failed",
                "repeat: failed"
            ]
        );
        for invalid in [
            r#"{"checks":null}"#,
            r#"{"checks":[{}]}"#,
            r#"{"checks":[{"ok":1}]}"#,
        ] {
            assert!(serde_json::from_str::<DoctorSummaryPayload>(invalid).is_err());
        }
    }

    #[test]
    fn macos_adhoc_cli_accepts_only_known_identifiers() {
        use MacSigningState::{AdHoc, Invalid};
        let parse = |id: &str| {
            parse_macos_signature(
                &format!("Identifier={id}\nSignature=adhoc\nTeamIdentifier=not set\n"),
                MacPayload::Cli,
            )
        };
        assert_eq!(parse("ai.flock.cli"), AdHoc);
        assert_eq!(
            parse("flock-55554944294ab80e438e3dbeba2672458bc41e8e"),
            AdHoc
        );
        for (len, expected) in [(15, Invalid), (16, AdHoc), (64, AdHoc), (65, Invalid)] {
            assert_eq!(parse(&format!("flock-{}", "a".repeat(len))), expected);
        }
        for id in [
            "evil-cli",
            "flock-short",
            "flock-UPPER",
            "flock-0123456789abcdeF",
            "flock-0123456789abcdeg",
            "flock-0123456789abcdef ",
            "flock-0123456 89abcdef",
            " ai.flock.cli",
        ] {
            assert_eq!(parse(id), Invalid, "{id:?}");
        }
    }

    #[test]
    fn macos_signature_requires_unambiguous_identity() {
        use MacPayload::{App, Cli, Dmg};
        use MacSigningState::{AdHoc, Invalid, Team};
        let app = "Identifier=ai.flock.desktop\nSignature=adhoc\nTeamIdentifier=not set\n";
        let signed = "Identifier=ai.flock.desktop\nSignature size=256\nTeamIdentifier=ABC123DE45\n";
        assert_eq!(parse_macos_signature(app, App), AdHoc);
        assert_eq!(
            parse_macos_signature(signed, App),
            Team("ABC123DE45".into())
        );
        let cli = app.replace(
            "ai.flock.desktop",
            "flock-55554944294ab80e438e3dbeba2672458bc41e8e",
        );
        assert_eq!(parse_macos_signature(&cli, Cli), AdHoc);
        assert_eq!(parse_macos_signature(&cli, App), Invalid);
        assert_eq!(parse_macos_signature(signed, Cli), Invalid);
        assert_eq!(parse_macos_signature(signed, Dmg), Invalid);
        assert_eq!(
            parse_macos_signature(&signed.replace("desktop", "cli"), Cli),
            Team("ABC123DE45".into())
        );
        assert_eq!(
            parse_macos_signature(&signed.replace("desktop", "desktop.dmg"), Dmg),
            Team("ABC123DE45".into())
        );
        for extra in [
            "TeamIdentifier=not set",
            "TeamIdentifier=ABC123DE45",
            "Identifier=ai.flock.desktop",
            "Identifier=other",
            "Signature=adhoc",
            " Signature=adhoc",
            "Signature size=100",
            "Authority=other",
            "\0",
        ] {
            assert_eq!(
                parse_macos_signature(&format!("{app}{extra}"), App),
                Invalid
            );
        }
        for id in [
            "",
            "abc123de45",
            "ABC123DE4",
            "ABC123DE451",
            "ABC123DE4\"",
            " ABC123DE45",
        ] {
            assert_eq!(
                parse_macos_signature(&signed.replace("ABC123DE45", id), App),
                Invalid
            );
        }
        for bad in [
            String::new(),
            app.replace("not set", "ABC123DE45"),
            app.replace("Signature=adhoc\n", ""),
            app.replace("ai.flock.desktop", ""),
            app.replace("ai.flock.desktop", "  "),
            app.replace("adhoc", "other"),
            app.replace("TeamIdentifier=not set", ""),
            format!("{signed}Signature=adhoc"),
            format!("{signed}TeamIdentifier=not set"),
        ] {
            assert_eq!(parse_macos_signature(&bad, Cli), Invalid);
            assert_eq!(parse_macos_signature(&bad, App), Invalid);
        }
    }

    #[test]
    fn macos_only_accepts_the_exact_unsigned_dmg_diagnostic() {
        let path = Path::new("/tmp/Flock.dmg");
        let unsigned = "/tmp/Flock.dmg: code object is not signed at all\n";
        let display = |kind, status, bytes: &[u8]| macos_display_result(kind, path, status, bytes);
        assert_eq!(
            display(MacPayload::Dmg, Some(1), unsigned.as_bytes()).unwrap(),
            None
        );
        for kind in [MacPayload::App, MacPayload::Cli] {
            assert!(display(kind, Some(1), unsigned.as_bytes()).is_err());
        }
        for status in [Some(0), Some(2), None] {
            assert!(display(MacPayload::Dmg, status, unsigned.as_bytes()).is_err());
        }
        for error in [
            "",
            "invalid signature",
            "other: code object is not signed at all",
            &format!("{unsigned}signature invalid"),
            &format!("TeamIdentifier=not set\n{unsigned}"),
        ] {
            assert!(display(MacPayload::Dmg, Some(1), error.as_bytes()).is_err());
        }
        assert!(display(MacPayload::Dmg, Some(0), &[0xff]).is_err());
    }

    #[test]
    fn macos_transition_protects_running_and_destination_teams() {
        use MacSigningState::{AdHoc, Invalid, Team};
        let a = Team("ABC123DE45".into());
        let b = Team("XYZ123DE45".into());
        for current in [AdHoc, a.clone(), b.clone(), Invalid] {
            for existing in [
                None,
                Some(AdHoc),
                Some(a.clone()),
                Some(b.clone()),
                Some(Invalid),
            ] {
                for dmg in [
                    None,
                    Some(AdHoc),
                    Some(a.clone()),
                    Some(b.clone()),
                    Some(Invalid),
                ] {
                    let result = MacUpdatePlan::new(current.clone(), existing.clone(), dmg.clone());
                    let allowed = match &dmg {
                        None => current == AdHoc && matches!(existing, None | Some(AdHoc)),
                        Some(team @ Team(_)) => {
                            (current == AdHoc || &current == team)
                                && (matches!(existing, None | Some(AdHoc)) || existing == dmg)
                        }
                        _ => false,
                    };
                    assert_eq!(result.is_ok(), allowed, "{current:?} {existing:?} {dmg:?}");
                    if let Ok(plan) = result {
                        assert_eq!(plan.incoming, dmg.unwrap_or(AdHoc));
                        assert!(plan.check_incoming(&Invalid).is_err());
                        assert_eq!(plan.check_incoming(&AdHoc).is_ok(), plan.incoming == AdHoc);
                        assert_eq!(plan.check_incoming(&a).is_ok(), plan.incoming == a);
                    }
                }
            }
        }
    }

    #[test]
    fn macos_verification_binds_exact_payload_and_gatekeeper_policy() {
        use MacPayload::{App, Cli, Dmg};
        use MacSigningState::{AdHoc, Invalid, Team};
        let path = Path::new("sample");
        let team = Team("ABC123DE45".into());
        assert_eq!(team.helper_value().unwrap(), "team:ABC123DE45");
        assert_eq!(AdHoc.helper_value().unwrap(), "adhoc");
        for invalid in [Invalid, Team("bad".into())] {
            assert!(invalid.helper_value().is_err());
            assert!(macos_verify_command(path, App, &invalid).is_err());
        }
        let args = |cmd: Command| {
            cmd.get_args()
                .map(|s| s.to_str().unwrap())
                .collect::<Vec<_>>()
                .join(" ")
        };
        for kind in [App, Cli, Dmg] {
            let signed = args(macos_verify_command(path, kind, &team).unwrap());
            assert!(signed.contains(&format!(
                r#"anchor apple generic and identifier "{}""#,
                kind.identifier()
            )));
            assert!(signed.contains(r#"leaf[subject.OU] = "ABC123DE45""#));
            assert!(signed.contains("leaf[field.1.2.840.113635.100.6.1.13] exists"));
            assert_eq!(signed.contains("--all-architectures"), kind != Dmg);
            if kind != Dmg {
                assert_eq!(
                    args(macos_verify_command(path, kind, &AdHoc).unwrap()),
                    "--verify --strict --deep --all-architectures sample"
                );
            }
        }
        assert!(macos_verify_command(path, Dmg, &AdHoc).is_err());
        assert_eq!(
            args(macos_gatekeeper_command(path, Dmg)),
            "--assess --type open --context context:primary-signature sample"
        );
        assert_eq!(
            args(macos_gatekeeper_command(path, App)),
            "--assess --type execute sample"
        );
        assert_eq!(
            install_error(&macos_signature_error("local diagnostic")),
            "Update failed [signature verification]"
        );
    }

    #[test]
    fn macos_download_rechecks_the_on_disk_image() {
        let dir = tempfile::tempdir().unwrap();
        let dmg = dir.path().join("Flock.dmg");
        std::fs::write(&dmg, b"release").unwrap();
        let expected = hex_encode(&Sha256::digest(b"release"));
        check_macos_dmg_digest(&dmg, &expected).unwrap();
        std::fs::write(&dmg, b"changed").unwrap();
        assert!(check_macos_dmg_digest(&dmg, &expected).is_err());
        #[cfg(target_os = "macos")]
        assert_eq!(
            assess_macos_update(dir.path(), dir.path(), &dmg, &expected).unwrap_err(),
            "Downloaded disk image changed"
        );
    }

    #[test]
    fn macos_bundle_requires_regular_executables() {
        let app = tempfile::tempdir().unwrap();
        let macos = app.path().join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        let cli = macos.join("flock");
        let main = macos.join("flock-desktop");
        std::fs::write(&main, b"desktop").unwrap();
        assert!(macos_executables(app.path()).is_err());
        std::fs::write(&cli, b"cli").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            std::fs::set_permissions(&main, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(macos_executables(app.path()).is_err());
            std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(macos_executables(app.path()).is_ok());
            std::fs::remove_file(&cli).unwrap();
            symlink(&main, &cli).unwrap();
            assert!(macos_executables(app.path()).is_err());
        }
    }

    #[test]
    fn macos_manual_open_and_detached_swap_follow_the_same_preflight() {
        let source = include_str!("updater.rs");
        let install = source
            .split_once("async fn install_platform_package(")
            .unwrap()
            .1
            .split_once("fn windows_silent_update_ps_script")
            .unwrap()
            .0;
        let assess = install.find("assess_macos_update(").unwrap();
        let mounted = install.find("verify_macos_candidate(&mounted_app").unwrap();
        let staged = install
            .find("verify_macos_candidate(&stage_new_app")
            .unwrap();
        let verified = install.find("let hashes = copy_res?").unwrap();
        let rechecked = install.find("check_macos_dmg_digest(").unwrap();
        let open = install.find("/usr/bin/open").unwrap();
        assert!(
            assess < mounted
                && mounted < staged
                && staged < verified
                && verified < rechecked
                && rechecked < open
        );
        let spawn = install.find(".spawn()").unwrap();
        for field in [
            "FLOCK_CURRENT_SIGNING",
            "FLOCK_TARGET_SIGNING",
            "FLOCK_UPDATE_SIGNING",
            "FLOCK_UPDATE_APP_SHA256",
            "FLOCK_UPDATE_CLI_SHA256",
        ] {
            let offset = install.find(field).unwrap();
            assert!(verified < offset && offset < spawn);
        }
    }

    #[test]
    fn update_helper_requires_an_independent_diagnostic_file() {
        let root = tempfile::tempdir().unwrap();
        let blocked = root.path().join("not-a-directory");
        std::fs::write(&blocked, "unchanged").unwrap();
        let mut command = Command::new("unused");
        let error = capture_update_output(&mut command, &blocked).unwrap_err();
        assert!(error.contains(blocked.to_string_lossy().as_ref()));
        assert_eq!(std::fs::read_to_string(blocked).unwrap(), "unchanged");
    }

    #[cfg(unix)]
    #[test]
    fn update_helper_captures_both_streams_in_a_private_file() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let mut command = Command::new("/bin/sh");
        let log = capture_update_output(&mut command, root.path()).unwrap();
        let status = command
            .args(["-c", "echo helper-out; echo helper-err >&2; exit 7"])
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(7));
        assert_eq!(log.metadata().unwrap().permissions().mode() & 0o077, 0);
        let output = std::fs::read_to_string(log).unwrap();
        assert!(output.contains("helper-out") && output.contains("helper-err"));
    }

    #[test]
    fn windows_verification_is_utf8_and_reused_before_and_after_install() {
        let verify = include_str!("verify-windows-update.ps1");
        let worker = windows_silent_update_ps_script();
        let utf8 = "try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}";
        assert!(verify.starts_with(utf8));
        assert!(worker.trim_start().starts_with(utf8));
        assert!(worker.contains(verify));
        for required in [
            "function Get-FlockAuthenticodeState([string]$Path)",
            "$sig.Status -eq 'Valid'",
            "$sig.SignatureType -eq 'Authenticode'",
            "$null -ne $sig.TimeStamperCertificate",
            "$null -ne $sig.SignerCertificate",
            "IsNullOrWhiteSpace($sig.SignerCertificate.Subject)",
            "$sig.Status -eq 'NotSigned'",
            "State = 'Invalid'",
            "$publisher = $installerSig.Publisher",
            "[string]::Equals($publisher, $appSig.Publisher, [StringComparison]::Ordinal)",
        ] {
            assert!(verify.contains(required), "missing {required}");
        }
        let installed = worker
            .split_once("$result.phase = 'installed_publisher'")
            .unwrap()
            .1;
        let checks = installed.split_once("$result.phase = 'cli'").unwrap().0;
        assert!(worker.contains("$images = @($flockApp) + $installedClis"));
        assert!(checks.contains("foreach ($installed in $images)"));
        assert!(checks.contains(
            "[string]::Equals($installedSig.Publisher, $publisher, [StringComparison]::Ordinal)"
        ));
        assert!(checks.contains("$installedSig.State -eq 'Invalid'"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_preflight_preserves_the_exact_unicode_publisher_for_the_worker() {
        use std::os::windows::process::CommandExt;
        let mock = r#"
function Get-AuthenticodeSignature {
    param([string]$LiteralPath)
    if ($LiteralPath -eq 'desktop') { return [pscustomobject]@{ Status = 'NotSigned' } }
    [pscustomobject]@{
        Status = 'Valid'
        SignatureType = 'Authenticode'
        TimeStamperCertificate = 'timestamp'
        SignerCertificate = @{ Subject = 'CN=测试 Publisher' }
    }
}
"#;
        let result = Command::new(windows_powershell())
            .creation_flags(CREATE_NO_WINDOW)
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("{mock}\n{WINDOWS_UPDATE_PREFLIGHT}"))
            .env("FLOCK_APP_EXE", "desktop")
            .env("FLOCK_INSTALLER", "installer")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert_eq!(
            result.stdout,
            "NotSigned|Valid|CN=测试 Publisher".as_bytes()
        );
    }

    #[test]
    fn windows_nsis_refreshes_shortcut_icons_after_success_in_all_modes() {
        let template = include_str!("../nsis/installer.nsi").replace("\r\n", "\n");
        let success = template
            .split_once("Function .onInstSuccess\n")
            .unwrap()
            .1
            .split_once("FunctionEnd")
            .unwrap()
            .0;
        // The interactive desktop shortcut runs on the finish page, after PostInstall.
        // Keep the notification outside the passive/silent restart conditional.
        let unconditional = success.split_once("${If}").unwrap().0;
        let refresh = "!insertmacro UPDATEFILEASSOC";
        assert!(unconditional.lines().any(|line| line.trim() == refresh));
        assert_eq!(template.matches(refresh).count(), 1);
    }

    #[test]
    fn windows_nsis_overwrite_checks_running_app_before_hooks() {
        let mut config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.windows.bundle.conf.json")).unwrap();
        let bundle: tauri::utils::config::BundleConfig =
            serde_json::from_value(config["bundle"].take()).unwrap();
        let nsis = bundle.windows.nsis.unwrap();
        assert_eq!(
            nsis.template.as_deref(),
            Some(Path::new("nsis/installer.nsi"))
        );
        assert_eq!(
            nsis.installer_hooks.as_deref(),
            Some(Path::new("nsis/installer-hooks.nsh"))
        );
        let template = include_str!("../nsis/installer.nsi").replace("\r\n", "\n");
        let hooks = include_str!("../nsis/installer-hooks.nsh");
        assert!(template.contains(r#"!include "{{installer_hooks}}""#));
        assert!(!template.contains("PageReinstall") && !template.contains("reinstall.nsh"));
        for (section, mode) in [("Install", "PreInstall"), ("Uninstall", "PreUninstall")] {
            let body = template
                .split_once(&format!("Section {section}\n"))
                .unwrap()
                .1;
            let body = body.split_once("SectionEnd").unwrap().0;
            let running = body.find("!insertmacro CheckIfAppIsRunning").unwrap();
            let prepare = body
                .find(&format!("!insertmacro NSIS_HOOK_{}", mode.to_uppercase()))
                .unwrap();
            assert!(running < prepare);
            if section == "Install" {
                let copy = body.find(r#"File "${MAINBINARYSRCPATH}""#).unwrap();
                let post = body.find("!insertmacro NSIS_HOOK_POSTINSTALL").unwrap();
                assert!(prepare < copy && copy < post);
            }
        }
        assert!(hooks.contains("stop-flock-installed-cli.ps1"));
        assert!(hooks.contains("-Mode ${MODE}"));
        for mode in ["PreInstall", "PreUninstall", "PostInstall"] {
            let name = format!("!macro NSIS_HOOK_{}", mode.to_uppercase());
            let body = hooks
                .split_once(&name)
                .unwrap()
                .1
                .split_once("!macroend")
                .unwrap()
                .0;
            assert!(body.contains(&format!("!insertmacro FlockRunHook {mode}")));
        }
        let stop = include_str!("../nsis/stop-flock-installed-cli.ps1");
        assert!(
            stop.find("[IO.File]::Move($target, $backup)").unwrap()
                < stop.find("Stop-Process -InputObject $process").unwrap()
        );
        assert!(!stop.contains("Stop-Process -Name") && !stop.contains("Stop-Process -Id"));
        assert!(
            stop.contains("CharSet = CharSet.Unicode, ExactSpelling = true, SetLastError = true")
        );
        assert!(
            stop.contains("extern bool MoveFileExW(string source, string destination, uint flags)")
        );
        assert!(stop.contains("MoveFileExW(path, null, 4)"));
    }

    #[test]
    fn windows_update_ps_script_avoids_macos_service_commands_and_keeps_update_steps() {
        let script = windows_silent_update_ps_script();

        let wait = script.find("Start-Sleep -Milliseconds 250").unwrap();
        let verify = script
            .find("Get-FlockAuthenticodeState $env:FLOCK_INSTALLER")
            .unwrap();
        assert!(script.find("try {").unwrap() < wait && wait < verify);
        let stop = script
            .find("Stop-Process -InputObject $process -Force -ErrorAction Stop")
            .unwrap();
        assert!(verify < stop);
        assert!(!script.contains("Stop-Process -Id $process.Id"));
        let install = script
            .find("Start-Process -FilePath $env:FLOCK_INSTALLER")
            .unwrap();
        assert!(verify < install);
        let apply_continue = script.find("$ErrorActionPreference = 'Continue'").unwrap();
        let relaunch = script
            .find("Start-Process -FilePath $flockApp -ErrorAction Stop")
            .unwrap();
        let rethrow_apply = script.find("if ($applyFailure)").unwrap();
        assert!(install < apply_continue && apply_continue < relaunch && relaunch < rethrow_apply);
        let catch = script
            .find("} catch {\n  $message = $_.Exception.Message")
            .unwrap();
        let finally = script.find("} finally {\n  if ($installerLock)").unwrap();
        assert!(rethrow_apply < catch && catch < finally);
        assert!(script.contains("update-sync.log"));
        assert!(script.contains("Add-Content -LiteralPath $logFile"));
        assert!(script[finally..].contains("Remove-Item -LiteralPath $env:FLOCK_STAGE_DIR"));
        assert!(!script.contains("service stop"));
        assert!(!script.contains("service restart"));
        assert!(!script.contains("$prevFlock"));
        assert!(!script.contains("'flock-desktop','Flock'"));
        assert!(!script.contains("Get-Process -Name 'Flock'"));
        assert!(!script.contains("Flock.exe"));

        assert!(script.contains("Get-Process -Name 'flock','flock-desktop'"));
        assert!(script.contains("Get-Process -Name 'flock-desktop'"));
        assert!(script.contains("$exactPaths"));
        assert!(script.contains("$normalizePath"));
        assert!(script.contains("try { $_.Path } catch { $null }"));
        assert!(script.contains("already exited"));
        assert!(script.contains("$applyFailure"));
        assert!(!script.contains("StartsWith($installRoot"));
        assert!(!script.contains("$installRoot"));
        assert!(script.contains("If Windows cannot disclose the image path"));
        assert!(script.contains("return $false"));
        assert!(script.contains("resources\\flock.exe"));
        assert!(!script.contains("FLOCK_CLI_HINT"));
        assert!(script.find("$_.Handle").unwrap() < stop);
        assert!(script.find("ComputeHash($installerLock)").unwrap() < verify);
        assert!(
            script
                .find("Get-FlockAuthenticodeState $installed")
                .unwrap()
                < apply_continue
        );
        assert!(script.contains("PathType Leaf"));
        assert!(!script.contains("Get-Command flock.exe"));
        assert!(script.contains("'/S'"));
        assert!(script.contains("-Wait"));
        assert!(script.contains("apply all"));
        assert!(script.contains("$applyExitCode"));
        assert!(script.contains("Flock CLI executable was not found"));
        assert!(script.contains("PositionMessage"));
        assert!(script.contains("update-sync.log"));
        assert!(script.contains("$flockApp = $env:FLOCK_APP_EXE"));
        assert!(script.contains("Start-Process -FilePath $flockApp"));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn windows_helper_keeps_digest_error_after_staging_cleanup_with_no_primary_log() {
        let root = tempfile::tempdir().unwrap();
        let stage = update_stage_in(root.path()).unwrap();
        let installer = stage.path().join("fixture");
        let blocked = root.path().join("blocked-日志");
        std::fs::write(&installer, "invalid payload").unwrap();
        std::fs::write(&blocked, "not a directory").unwrap();
        let (mut helper, diagnostics) = windows_update_helper(root.path()).unwrap();
        helper
            .env("FLOCK_OLD_PID", i32::MAX.to_string())
            .env("FLOCK_INSTALLER_SHA256", "0".repeat(64))
            .env("FLOCK_INSTALLER", &installer)
            .env("FLOCK_STAGE_DIR", stage.path())
            .env("FLOCK_APP_EXE", root.path().join("absent.exe"))
            .env("FLOCK_LOG_DIR", &blocked);
        let status = launch_windows_update(&mut helper, root.path())
            .unwrap()
            .wait()
            .unwrap();
        let output = std::fs::read_to_string(diagnostics).unwrap();
        assert!(!status.success() && !stage.path().exists(), "{output}");
        assert!(output.contains("Cannot write update-sync.log"), "{output}");
        assert!(output.contains("blocked-日志"), "{output}");
        assert!(
            output.contains("ERROR: Flock installer SHA-256 changed after download"),
            "{output}"
        );
        let failure = windows_update_failure(root.path()).await.unwrap();
        assert_eq!(
            failure.apply_error.as_deref(),
            Some("Windows update failed [digest] (helper=1, installer=unknown, cli=unknown)")
        );
    }

    #[cfg(target_os = "windows")]
    async fn run_windows_update_worker(case: &str) -> Option<String> {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let (mut helper, diagnostics) = windows_update_helper(home).unwrap();
        let harness = include_str!("../tests/windows-updater.ps1");
        helper
            .env("FLOCK_TEST_ROOT", home)
            .env("FLOCK_TEST_SCRIPT", windows_silent_update_ps_script())
            .env(
                "FLOCK_UPDATE_WORKER",
                format!("& {{\n{harness}\n}} -WorkerCase '{case}'"),
            );
        let header_len = diagnostics.metadata().unwrap().len();
        // Match production: no Rust wait and no retained process handle.
        drop(launch_windows_update(&mut helper, home).unwrap());
        assert!(home.join(WINDOWS_UPDATE_PENDING).is_file());
        let result = windows_update_failure(home).await;
        assert!(!home.join(WINDOWS_UPDATE_PENDING).exists());
        assert!(home.join("windows-update.last").is_file());
        assert!(windows_update_failure(home).await.is_none());
        if case == "dual-failure" {
            assert!(header_len > 0);
            assert_eq!(diagnostics.metadata().unwrap().len(), header_len);
            let primary =
                std::fs::read_to_string(home.join("logs-dual-failure/update-sync.log")).unwrap();
            assert!(!primary.is_empty() && !primary.contains("exit code 17"));
        }
        result.map(|sync| {
            assert!(sync.ran && !sync.apply_ok && !sync.doctor_ok);
            sync.apply_error.unwrap()
        })
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_update_publishes_pending_before_worker_and_archives_success() {
        assert!(run_windows_update_worker("success").await.is_none());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_update_final_exit_status_reaches_startup() {
        assert_eq!(run_windows_update_worker("success").await, None);
        for (case, expected) in [
            (
                "install-failed",
                "[installer] (helper=1, installer=17, cli=unknown)",
            ),
            ("apply-failed", "[cli] (helper=1, installer=0, cli=13)"),
            ("dir-blocked", "[log] (helper=1, installer=0, cli=0)"),
            ("late-failure", "[helper] (helper=23, installer=0, cli=0)"),
        ] {
            assert_eq!(
                run_windows_update_worker(case).await,
                Some(format!("Windows update failed {expected}"))
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_update_both_logs_fail_during_install() {
        assert_eq!(
            run_windows_update_worker("dual-failure").await.as_deref(),
            Some("Windows update failed [installer] (helper=1, installer=17, cli=unknown)")
        );
    }

    #[cfg(windows)]
    const WINDOWS_UPDATE_OK: &str = "{\"phase\":\"complete\",\"installer\":0,\"cli\":0}\n0";

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_update_enforces_named_reports_at_parse_and_startup() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let valid = r#"{"phase":"complete","installer":0,"cli":0}"#;
        for (detail, exit, accepted) in [
            (valid, "0", true),
            (r#"["complete",0,0]"#, "0", false),
            (
                r#"{"phase":"complete","installer":0,"cli":0,"extra":0}"#,
                "0",
                false,
            ),
            (r#"{"installer":0,"cli":0}"#, "0", false),
            (r#"{"phase":"complete","cli":0}"#, "0", false),
            (r#"{"phase":"complete","installer":0}"#, "0", false),
            (r#"{"phase":0,"installer":0,"cli":0}"#, "0", false),
            (
                r#"{"phase":"complete","installer":"0","cli":0}"#,
                "0",
                false,
            ),
            (
                r#"{"phase":"complete","installer":0,"cli":false}"#,
                "0",
                false,
            ),
            (
                r#"{"phase":"complete","installer":null,"cli":0}"#,
                "0",
                false,
            ),
            (
                r#"{"phase":"complete","installer":0,"cli":0,"cli":0}"#,
                "0",
                false,
            ),
            (
                r#"{"phase":"complete","installer":0,"cli":0,"helper":23}"#,
                "0",
                false,
            ),
            (
                r#"{"phase":"complete","installer":0,"cli":0,"helper":0}"#,
                "23",
                false,
            ),
            (r#"{"phase":"complete","installer":17,"cli":0}"#, "0", false),
            (r#"{"phase":"complete","installer":0,"cli":13}"#, "0", false),
            (valid, "23", false),
            (valid, "23\n0", false),
            (valid, "+0", false),
            (valid, "", false),
        ] {
            let report = format!("{detail}\n{exit}");
            assert_eq!(windows_update_error(&report).is_none(), accepted);
            let path = prepare_windows_update_result(home).unwrap();
            std::fs::write(&path, &report).unwrap();
            let result = windows_update_failure(home).await;
            assert_eq!(result.is_none(), accepted);
            if let Some(failure) = result {
                assert!(!failure.apply_ok && !failure.doctor_ok && failure.apply_error.is_some());
            }
            assert_eq!(
                std::fs::read_to_string(home.join("windows-update.last")).unwrap(),
                report
            );
            assert!(!home.join(WINDOWS_UPDATE_PENDING).exists());
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_update_missing_result_cannot_reuse_an_older_success() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        assert!(windows_update_failure(home).await.is_none());
        let first = prepare_windows_update_result(home).unwrap();
        std::fs::write(&first, WINDOWS_UPDATE_OK).unwrap();
        assert!(windows_update_failure(home).await.is_none());
        let current = prepare_windows_update_result(home).unwrap();
        assert_ne!(first, current);
        std::fs::remove_file(current).unwrap();
        assert!(prepare_windows_update_result(home).is_err());
        std::fs::write(first, WINDOWS_UPDATE_OK).unwrap();
        std::fs::write(home.join(WINDOWS_UPDATE_RESULT), WINDOWS_UPDATE_OK).unwrap();
        for _ in 0..2 {
            let failure = windows_update_failure(home).await.unwrap();
            assert!(!failure.apply_ok && !failure.doctor_ok);
            assert!(failure
                .apply_error
                .unwrap()
                .contains("[pending_result_missing]"));
            assert!(home.join(WINDOWS_UPDATE_PENDING).is_file());
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_update_keeps_pending_until_read_and_archive_succeed() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let path = prepare_windows_update_result(home).unwrap();
        let pending = home.join(WINDOWS_UPDATE_PENDING);
        let archive = home.join("windows-update.last");
        std::fs::write(&path, [0xff]).unwrap();
        let failure = windows_update_failure(home).await.unwrap();
        assert!(failure
            .apply_error
            .unwrap()
            .contains("[result_unavailable]"));
        assert!(pending.is_file() && path.is_file());
        std::fs::write(&path, WINDOWS_UPDATE_OK).unwrap();
        std::fs::create_dir(&archive).unwrap();
        let failure = windows_update_failure(home).await.unwrap();
        assert!(failure.apply_error.unwrap().contains("[result_archive]"));
        assert!(pending.is_file() && path.is_file());
        std::fs::remove_dir(&archive).unwrap();
        assert!(windows_update_failure(home).await.is_none());
        assert!(!pending.exists() && !path.exists());
        assert_eq!(std::fs::read_to_string(archive).unwrap(), WINDOWS_UPDATE_OK);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_update_rejects_unavailable_or_invalid_channels() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let pending = home.join(WINDOWS_UPDATE_PENDING);
        std::fs::create_dir(&pending).unwrap();
        assert!(prepare_windows_update_result(home).is_err());
        let failure = windows_update_failure(home).await.unwrap();
        assert!(failure
            .apply_error
            .unwrap()
            .contains("[pending_unavailable]"));
        std::fs::remove_dir(&pending).unwrap();
        std::fs::write(&pending, "../windows-update.result").unwrap();
        let failure = windows_update_failure(home).await.unwrap();
        assert!(failure.apply_error.unwrap().contains("[pending_invalid]"));
        assert!(pending.is_file());
        std::fs::remove_file(&pending).unwrap();
        std::fs::create_dir(home.join(WINDOWS_UPDATE_RESULT)).unwrap();
        assert!(prepare_windows_update_result(home).is_err());
        let failure = windows_update_failure(home).await.unwrap();
        assert!(failure
            .apply_error
            .unwrap()
            .contains("[result_unavailable]"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_update_spawn_failure_survives_until_startup() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let mut missing = Command::new(home.join("absent.exe"));
        assert!(launch_windows_update(&mut missing, home).is_err());
        assert!(home.join(WINDOWS_UPDATE_PENDING).is_file());
        let failure = windows_update_failure(home).await.unwrap();
        assert!(failure.apply_error.unwrap().contains("[initialization]"));
        assert!(home.join("windows-update.last").is_file());
        assert!(!home.join(WINDOWS_UPDATE_PENDING).exists());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_update_requires_complete_matching_statuses() {
        for (report, category) in [
            ("\n1", "helper"),
            ("\n0", "incomplete"),
            (
                r#"{"phase":"complete","installer":0,"cli":0}"#,
                "incomplete",
            ),
            ("{\"installer\":0,\"cli\":0}\n0", "incomplete"),
            (
                "{\"phase\":\"complete\",\"installer\":17,\"cli\":0}\n0",
                "installer",
            ),
            (
                "{\"phase\":\"complete\",\"installer\":0,\"cli\":13}\n0",
                "cli",
            ),
            (
                "{\"phase\":\"other\",\"installer\":0,\"cli\":0}\n0",
                "invalid_result",
            ),
        ] {
            let error = windows_update_error(report).unwrap();
            assert!(error.starts_with(&format!("Windows update failed [{category}]")));
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_update_ps_script_parses_and_enforces_exact_paths_and_stderr_handling() {
        use std::os::windows::process::CommandExt;
        let root = tempfile::tempdir().unwrap();
        let harness = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/windows-updater.ps1");
        let mut command = Command::new(windows_powershell());
        let diagnostics = capture_update_output(&mut command, root.path()).unwrap();
        let status = command
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(harness)
            .env("FLOCK_TEST_ROOT", root.path())
            .env_remove("FLOCK_UPDATE_RESULT")
            .env("FLOCK_TEST_SCRIPT", windows_silent_update_ps_script())
            .env(
                "FLOCK_TEST_STOP_DAEMON",
                include_str!("stop-windows-daemon.ps1"),
            )
            .status()
            .expect("failed to launch powershell.exe");
        let output = std::fs::read_to_string(diagnostics).unwrap();
        assert!(status.success(), "PowerShell check failed: {output}");
        for expected in [
            "Windows update and daemon checks passed",
            "Cannot write update-sync.log",
            "logs-dir-blocked",
            "Started Flock Desktop at",
            "logs-file-locked",
            "ERROR: Flock installer failed with exit code 17",
        ] {
            assert!(output.contains(expected), "Missing {expected}: {output}");
        }
    }

    #[test]
    fn daemon_stop_requires_a_healthy_outdated_version_and_positive_pid() {
        let mut payload = DaemonHealthPayload {
            ok: true,
            version: "1.0.0-beta.2".into(),
            pid: Some(4242),
        };
        assert_eq!(outdated_daemon_pid(&payload, "1.0.0"), Some(4242));
        for version in ["1.0.0-beta.1", "1.0.0-beta.2", "invalid"] {
            assert_eq!(outdated_daemon_pid(&payload, version), None);
        }
        payload.ok = false;
        assert_eq!(outdated_daemon_pid(&payload, "1.0.0"), None);
        payload.ok = true;
        for pid in [None, Some(0)] {
            payload.pid = pid;
            assert_eq!(outdated_daemon_pid(&payload, "1.0.0"), None);
        }
    }

    #[test]
    fn health_matches_expected_version_checks_ok_and_version() {
        let ready: DaemonHealthPayload =
            serde_json::from_str(r#"{"ok":true,"version":"0.2.12","pid":4242}"#).unwrap();
        assert_eq!(ready.pid, Some(4242));
        assert!(health_matches_expected_version(&ready, "0.2.12"));
        assert!(health_matches_expected_version(&ready, "v0.2.12"));
        assert!(!health_matches_expected_version(&ready, "0.2.11"));

        let not_ok: DaemonHealthPayload =
            serde_json::from_str(r#"{"ok":false,"version":"0.2.12"}"#).unwrap();
        assert!(!health_matches_expected_version(&not_ok, "0.2.12"));

        let omitted_ok: DaemonHealthPayload =
            serde_json::from_str(r#"{"version":"v0.2.12"}"#).unwrap();
        assert!(health_matches_expected_version(&omitted_ok, "0.2.12"));

        let empty_ver: DaemonHealthPayload =
            serde_json::from_str(r#"{"ok":true,"version":""}"#).unwrap();
        assert!(!health_matches_expected_version(&empty_ver, "0.2.12"));
    }

    #[tokio::test]
    async fn wait_for_daemon_health_waits_for_expected_version() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for idx in 0..3 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let body = if idx == 0 {
                    r#"{"ok":true,"version":"0.2.11","pid":12}"#
                } else {
                    r#"{"ok":true,"version":"0.2.12","pid":13}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        let client = reqwest::Client::new();
        let matched = wait_for_daemon_health(
            &client,
            addr,
            "0.2.12",
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert!(matched);

        server.abort();
    }
}
