use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

static LAST_SYNC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static POST_UPDATE_SYNC_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/CC19990113/flock/releases/latest";
const GITHUB_RELEASES_LIST_URL: &str =
    "https://api.github.com/repos/CC19990113/flock/releases?per_page=15";
const GITHUB_REPO_WEB_BASE_URL: &str = "https://github.com/CC19990113/flock";
const GITHUB_WEB_LATEST_RELEASE_URL: &str =
    "https://github.com/CC19990113/flock/releases/latest";
const ALLOWED_DOWNLOAD_PREFIXES: &[&str] = &[
    "https://github.com/CC19990113/flock/",
    "https://api.github.com/repos/CC19990113/flock/",
    "https://objects.githubusercontent.com/",
    "https://release-assets.githubusercontent.com/",
];
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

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
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pid: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct ApplySummaryPayload {
    #[serde(default)]
    changed: bool,
}

#[derive(Debug, Deserialize)]
struct DoctorCheckPayload {
    name: String,
    ok: bool,
    message: String,
}

#[derive(Debug, Deserialize)]
struct DoctorSummaryPayload {
    #[serde(default)]
    checks: Vec<DoctorCheckPayload>,
}

fn evaluate_post_update_sync_action(
    flock_home: &Path,
    current_version: &str,
) -> PostUpdateSyncDecision {
    let marker_path = flock_home.join("last-synced-version");
    match std::fs::read_to_string(&marker_path) {
        Ok(raw) => {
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
                    previous_version: Some(prev),
                }
            }
        }
        Err(_) => {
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
    let seq = LAST_SYNC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = flock_home.join(format!(
        ".last-synced-version.tmp-{}-{seq}",
        std::process::id()
    ));
    let payload = format!("{}\n", version.trim());
    std::fs::write(&tmp, payload.as_bytes())?;
    match std::fs::rename(&tmp, &dest) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            #[cfg(windows)]
            if err.kind() == std::io::ErrorKind::PermissionDenied {
                std::fs::write(&dest, payload.as_bytes())?;
                return Ok(());
            }
            Err(err)
        }
    }
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn health_matches_expected_version(payload: &DaemonHealthPayload, expected_version: &str) -> bool {
    if !payload.ok {
        return false;
    }
    let reported = strip_v_prefix(&payload.version);
    let expected = strip_v_prefix(expected_version);
    !reported.is_empty() && reported == expected
}

async fn wait_for_daemon_health(
    client: &reqwest::Client,
    health_url: &str,
    expected_version: Option<&str>,
    deadline: Instant,
) -> bool {
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Ok(resp) = client
            .get(health_url)
            .timeout(Duration::from_millis(900))
            .send()
            .await
        {
            if resp.status().is_success() {
                match expected_version {
                    Some(expected) => {
                        if let Ok(payload) = resp.json::<DaemonHealthPayload>().await {
                            if health_matches_expected_version(&payload, expected) {
                                return true;
                            }
                        }
                    }
                    None => return true,
                }
            }
        }
    }
    false
}

#[cfg(target_os = "windows")]
fn open_daemon_log_stdio() -> (Stdio, Stdio) {
    let logs_dir = crate::flock_home_dir().join("logs");
    let _ = std::fs::create_dir_all(&logs_dir);
    let log_path = logs_dir.join("flockd-app.log");
    match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(file) => match file.try_clone() {
            Ok(err_file) => (Stdio::from(file), Stdio::from(err_file)),
            Err(_) => (Stdio::from(file), Stdio::null()),
        },
        Err(_) => (Stdio::null(), Stdio::null()),
    }
}

#[cfg(target_os = "windows")]
pub(crate) async fn restart_daemon_service_and_wait(
    client: &reqwest::Client,
    health_url: &str,
    timeout: Duration,
) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    let Some(bin) = crate::resolve_flock_binary() else {
        return false;
    };

    let deadline = Instant::now() + timeout;
    let running_pid = match client
        .get(health_url)
        .timeout(Duration::from_millis(500))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp
            .json::<DaemonHealthPayload>()
            .await
            .ok()
            .and_then(|p| p.pid)
            .filter(|&pid| pid > 0),
        _ => None,
    };
    let bin_for_stop = bin.clone();

    // Windows has no `launchctl`-backed `flock.exe service restart`; stop only the
    // running daemon by exact PID from `/healthz` (falling back to exact executable path
    // filtering), wait briefly for the listening socket to release, then spawn a
    // detached, windowless `flock.exe daemon`.
    let _ = tokio::task::spawn_blocking(move || {
        let killed_by_pid = if let Some(pid) = running_pid {
            Command::new("taskkill")
                .args(["/F", "/PID", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .is_ok_and(|st| st.success())
        } else {
            false
        };
        if !killed_by_pid {
            let _ = Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-WindowStyle",
                    "Hidden",
                    "-Command",
                    "if ($env:FLOCK_DAEMON_BIN) { Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.Equals($env:FLOCK_DAEMON_BIN, [System.StringComparison]::OrdinalIgnoreCase) } | Stop-Process -Force -ErrorAction SilentlyContinue }",
                ])
                .env("FLOCK_DAEMON_BIN", &bin_for_stop)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    })
    .await;

    let stop_wait = timeout.min(Duration::from_secs(2));
    let stop_deadline = Instant::now() + stop_wait;
    while Instant::now() < stop_deadline {
        let still_up = client
            .get(health_url)
            .timeout(Duration::from_millis(300))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        if !still_up {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;

    let spawn_res = tokio::task::spawn_blocking(move || {
        let (stdout_cfg, stderr_cfg) = open_daemon_log_stdio();
        Command::new(&bin)
            .arg("daemon")
            .stdin(Stdio::null())
            .stdout(stdout_cfg)
            .stderr(stderr_cfg)
            .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
            .spawn()
    })
    .await;

    if !matches!(spawn_res, Ok(Ok(_))) {
        return false;
    }

    wait_for_daemon_health(client, health_url, Some(CURRENT_VERSION), deadline).await
}

#[cfg(not(target_os = "windows"))]
pub(crate) async fn restart_daemon_service_and_wait(
    client: &reqwest::Client,
    health_url: &str,
    timeout: Duration,
) -> bool {
    let Some(bin) = crate::resolve_flock_binary() else {
        return false;
    };
    let log_dir = crate::flock_home_dir().join("logs");
    let _ = std::fs::create_dir_all(&log_dir);
    let log_path = log_dir.join("update-sync.log");
    let spawn_res = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(
                f,
                "[unix={ts}] [version-mismatch] invoking flock service restart"
            );
        }
        let (out_cfg, err_cfg) = match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            Ok(f) => match f.try_clone() {
                Ok(e) => (Stdio::from(f), Stdio::from(e)),
                Err(_) => (Stdio::from(f), Stdio::null()),
            },
            Err(_) => (Stdio::null(), Stdio::null()),
        };
        Command::new(&bin)
            .args(["service", "restart"])
            .stdin(Stdio::null())
            .stdout(out_cfg)
            .stderr(err_cfg)
            .status()
    })
    .await;

    let ok_exec = matches!(spawn_res, Ok(Ok(st)) if st.success());
    if !ok_exec {
        return false;
    }

    wait_for_daemon_health(client, health_url, None, Instant::now() + timeout).await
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
    base_url: &str,
) -> (bool, Option<String>) {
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
pub async fn run_post_update_sync() -> Result<PostUpdateSyncResult, String> {
    let lock = POST_UPDATE_SYNC_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;

    let flock_home = crate::flock_home_dir();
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
            let _ = write_last_synced_version(&flock_home, CURRENT_VERSION);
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

    let base_url = crate::flock_http_url();
    let health_url = format!("{base_url}/healthz");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("Failed to initialize HTTP client: {e}"))?;

    let mut health_version: Option<String> = None;
    let health_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(resp) = client
            .get(&health_url)
            .timeout(Duration::from_millis(900))
            .send()
            .await
        {
            if resp.status().is_success() {
                health_version = resp
                    .json::<DaemonHealthPayload>()
                    .await
                    .ok()
                    .map(|p| p.version);
                break;
            }
        }
        if Instant::now() >= health_deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    let Some(daemon_ver) = health_version else {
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

    let mut daemon_restarted = false;
    if !daemon_ver.is_empty() && is_newer_version(&daemon_ver, CURRENT_VERSION) {
        daemon_restarted =
            restart_daemon_service_and_wait(&client, &health_url, Duration::from_secs(8)).await;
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
            apply_ok = true;
            if let Ok(summary) = resp.json::<ApplySummaryPayload>().await {
                apply_changed = summary.changed;
            }
        }
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let detail = body.trim();
            apply_error = Some(if detail.is_empty() {
                format!("HTTP {status}")
            } else {
                format!("HTTP {status}: {detail}")
            });
        }
        Err(err) => {
            apply_error = Some(err.to_string());
        }
    }

    let doctor_url = format!("{base_url}/api/v1/harnesses/doctor");
    let mut failed_checks = Vec::new();
    match crate::with_auth(client.get(&doctor_url))
        .timeout(Duration::from_secs(20))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.json::<DoctorSummaryPayload>().await {
            Ok(report) => {
                for chk in report.checks {
                    if !chk.ok {
                        failed_checks.push(format!("{}: {}", chk.name, chk.message));
                    }
                }
            }
            Err(err) => {
                failed_checks.push(format!("doctor_parse: {err}"));
            }
        },
        Ok(resp) => {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            let detail = body.trim();
            failed_checks.push(if detail.is_empty() {
                format!("doctor_http: HTTP {status}")
            } else {
                format!("doctor_http: HTTP {status}: {detail}")
            });
        }
        Err(err) => {
            failed_checks.push(format!("doctor_request: {err}"));
        }
    }

    let doctor_ok = failed_checks.is_empty();
    if apply_ok {
        let _ = write_last_synced_version(&flock_home, CURRENT_VERSION);
    }

    let (iroh_update_triggered, iroh_update_target_version) =
        trigger_iroh_module_update_if_available(&client, &base_url).await;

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
        iroh_update_target_version,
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
    let without_build = without_v
        .split_once('+')
        .map(|(before, _)| before)
        .unwrap_or(without_v);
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
    let target_name = Path::new(filename)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(filename)
        .trim();
    if target_name.is_empty() {
        return None;
    }
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next().unwrap_or("").trim();
        let rest = parts
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('*')
            .trim();
        let entry_name = Path::new(rest)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(rest);
        if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) && entry_name == target_name
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub(crate) fn is_safe_asset_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
        && !trimmed.contains("..")
        && !trimmed.contains('\0')
}

pub(crate) fn is_trusted_download_url(url: &str) -> bool {
    let trimmed = url.trim();
    ALLOWED_DOWNLOAD_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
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

fn select_best_release<'a>(
    current_version: &str,
    releases: &'a [GithubRelease],
) -> Option<&'a GithubRelease> {
    let include_prereleases = is_prerelease_version(current_version);
    let mut best: Option<(ParsedSemVer<'a>, &'a GithubRelease)> = None;
    for release in releases {
        if release.draft || (release.prerelease && !include_prereleases) {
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
    release: &GithubRelease,
    os: &str,
    arch: &str,
) -> UpdateCheckResult {
    let latest_version = strip_v_prefix(&release.tag_name).to_string();
    let has_update = is_newer_version(current_version, &latest_version);

    let desired_name = expected_asset_name(&latest_version, os, arch);
    let matched_asset = desired_name.as_ref().and_then(|target| {
        release.assets.iter().find(|a| a.name == *target)
    });
    let sha256_url = release
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS.txt")
        .map(|a| a.browser_download_url.clone());

    let can_install_in_app = matched_asset.is_some()
        && sha256_url.is_some()
        && matches!(os, "macos" | "windows");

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
) -> Result<GithubRelease, String> {
    let user_agent = format!("Flock-Desktop/{current_version}");
    let include_prereleases = is_prerelease_version(current_version);

    if include_prereleases {
        if let Ok(resp) = client
            .get(GITHUB_RELEASES_LIST_URL)
            .header("User-Agent", &user_agent)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(releases) = resp.json::<Vec<GithubRelease>>().await {
                    if let Some(selected) = select_best_release(current_version, &releases) {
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
        .map_err(|e| format!("Failed to check updates: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub Releases API returned HTTP {}", resp.status()));
    }

    let release: GithubRelease = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse release metadata: {e}"))?;

    if release.draft || (release.prerelease && !include_prereleases) {
        return Err("Latest GitHub release is not eligible for this update channel".to_string());
    }

    Ok(release)
}

async fn check_update_via_web_fallback(
    follow_client: &reqwest::Client,
    current_version: &str,
    latest_url: &str,
    repo_web_base_url: &str,
    os: &str,
    arch: &str,
) -> Result<UpdateCheckResult, String> {
    let no_redirect_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("Failed to initialize fallback HTTP client: {e}"))?;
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
            .map_err(|e| format!("Fallback redirect probe failed: {e}"))?;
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
    let tag = extract_tag_from_release_redirect(&loc)
        .ok_or_else(|| "Fallback redirect did not contain a valid SemVer release tag".to_string())?;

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
pub async fn check_app_update() -> Result<UpdateCheckResult, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("Failed to initialize HTTP client: {e}"))?;

    match fetch_release_from_api(&client, CURRENT_VERSION).await {
        Ok(release) => Ok(build_update_check_result(
            CURRENT_VERSION,
            &release,
            std::env::consts::OS,
            std::env::consts::ARCH,
        )),
        Err(api_err) => check_update_via_web_fallback(
            &client,
            CURRENT_VERSION,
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
) -> Result<InstallUpdateResult, String> {
    if !is_trusted_download_url(&download_url) {
        return Err("Untrusted update download URL".to_string());
    }
    if !is_safe_asset_name(&asset_name) {
        return Err("Invalid update asset filename".to_string());
    }
    let sum_url = sha256_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Release is missing SHA256SUMS.txt; refusing unverified installation".to_string()
        })?;
    if !is_trusted_download_url(sum_url) {
        return Err("Untrusted SHA256SUMS URL".to_string());
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("Failed to initialize HTTP client: {e}"))?;

    emit_progress(&app, "downloading", 0, None, "Fetching SHA256SUMS.txt...");
    let sum_resp = client
        .get(sum_url)
        .header("User-Agent", format!("Flock-Desktop/{CURRENT_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("Failed to fetch SHA256SUMS.txt: {e}"))?;
    if !sum_resp.status().is_success() {
        return Err(format!(
            "Failed to fetch SHA256SUMS.txt: HTTP {}",
            sum_resp.status()
        ));
    }
    let sum_text = sum_resp
        .text()
        .await
        .map_err(|e| format!("Failed to read SHA256SUMS.txt: {e}"))?;
    let expected_sha256 = parse_sha256_for_asset(&sum_text, &asset_name).ok_or_else(|| {
        format!(
            "SHA256SUMS.txt does not contain a valid SHA-256 entry for {asset_name}; refusing unverified installation"
        )
    })?;

    let stage_dir = std::env::temp_dir().join(format!("flock-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage_dir);
    std::fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("Failed to create staging dir: {e}"))?;
    let download_path = stage_dir.join(asset_name.trim());

    let mut resp = client
        .get(download_url.trim())
        .header("User-Agent", format!("Flock-Desktop/{CURRENT_VERSION}"))
        .send()
        .await
        .map_err(|e| format!("Failed to download update: {e}"))?;
    if !resp.status().is_success() {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(format!("Download failed: HTTP {}", resp.status()));
    }

    let total_bytes = resp.content_length();
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&download_path)
        .map_err(|e| format!("Failed to create update file: {e}"))?;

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
        .map_err(|e| format!("Download interrupted: {e}"))?
    {
        file.write_all(&chunk)
            .map_err(|e| format!("Failed to write update file: {e}"))?;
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
        .map_err(|e| format!("Failed to flush update file: {e}"))?;
    drop(file);

    emit_progress(
        &app,
        "verifying",
        downloaded,
        total_bytes.or(Some(downloaded)),
        "Verifying SHA-256 checksum...",
    );

    let actual_sha = hex_encode(&hasher.finalize());
    if actual_sha != expected_sha256 {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(format!(
            "SHA-256 checksum mismatch for {asset_name}: expected {expected_sha256}, got {actual_sha}"
        ));
    }

    emit_progress(
        &app,
        "installing",
        downloaded,
        total_bytes.or(Some(downloaded)),
        "Installing update...",
    );

    install_platform_package(app, stage_dir, download_path).await
}

#[cfg(target_os = "macos")]
fn resolve_target_app_bundle() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            if ancestor
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("app"))
            {
                return ancestor.to_path_buf();
            }
        }
    }
    PathBuf::from("/Applications/Flock.app")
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

#[cfg(target_os = "macos")]
async fn install_platform_package(
    app: AppHandle,
    stage_dir: PathBuf,
    dmg_path: PathBuf,
) -> Result<InstallUpdateResult, String> {
    let target_app = {
        let detected = resolve_target_app_bundle();
        if detected.parent().is_some_and(is_dir_writable) {
            detected
        } else {
            // Handles read-only launches (e.g. macOS App Translocation or mounted DMG)
            // by installing silently into /Applications/Flock.app when writable.
            let applications_app = PathBuf::from("/Applications/Flock.app");
            if applications_app.parent().is_some_and(is_dir_writable) {
                applications_app
            } else {
                detected
            }
        }
    };
    let parent_dir = target_app
        .parent()
        .ok_or_else(|| "Invalid target application path".to_string())?
        .to_path_buf();

    if !is_dir_writable(&parent_dir) {
        let _ = Command::new("open").arg(&dmg_path).spawn();
        return Ok(InstallUpdateResult {
            action: "opened_installer".to_string(),
            message: format!(
                "Target directory {} requires permission; opened DMG for manual drag-to-Applications.",
                parent_dir.display()
            ),
        });
    }

    let stage_dir_bg = stage_dir.clone();
    let dmg_bg = dmg_path.clone();

    let new_app = tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
        let mount_dir = stage_dir_bg.join("mnt");
        std::fs::create_dir_all(&mount_dir)
            .map_err(|e| format!("Failed to create mount point: {e}"))?;

        let attach = Command::new("hdiutil")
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
        let stage_new_app = parent_dir.join("Flock.app.update-new");
        let copy_res = (|| -> Result<(), String> {
            if !mounted_app.is_dir() {
                return Err("Flock.app not found inside mounted DMG".to_string());
            }
            let verify_sig = Command::new("codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&mounted_app)
                .output()
                .map_err(|e| format!("Failed to run codesign verify: {e}"))?;
            if !verify_sig.status.success() {
                return Err(format!(
                    "Mounted Flock.app signature verification failed: {}",
                    String::from_utf8_lossy(&verify_sig.stderr).trim()
                ));
            }
            let _ = std::fs::remove_dir_all(&stage_new_app);
            let ditto = Command::new("ditto")
                .arg(&mounted_app)
                .arg(&stage_new_app)
                .output()
                .map_err(|e| format!("Failed to copy Flock.app: {e}"))?;
            if !ditto.status.success() {
                let _ = std::fs::remove_dir_all(&stage_new_app);
                return Err(format!(
                    "ditto failed: {}",
                    String::from_utf8_lossy(&ditto.stderr).trim()
                ));
            }
            Ok(())
        })();

        let _ = Command::new("hdiutil")
            .arg("detach")
            .arg(&mount_dir)
            .arg("-force")
            .output();

        copy_res?;
        Ok(stage_new_app)
    })
    .await
    .map_err(|e| format!("Update prepare task panicked: {e}"))??;

    let old_app = target_app.with_file_name("Flock.app.update-old");
    let pid_str = std::process::id().to_string();

    let script = r#"
trap 'rm -rf "$TEMP_DIR"' EXIT
i=0
while kill -0 "$OLD_PID" 2>/dev/null && [ "$i" -lt 60 ]; do
  sleep 0.25
  i=$((i + 1))
done
rm -rf "$OLD_APP"
if [ -e "$TARGET_APP" ]; then
  mv "$TARGET_APP" "$OLD_APP" || exit 1
fi
if ! mv "$NEW_APP" "$TARGET_APP"; then
  if [ -e "$OLD_APP" ] && [ ! -e "$TARGET_APP" ]; then
    mv "$OLD_APP" "$TARGET_APP"
  fi
  exit 1
fi
rm -rf "$OLD_APP"
xattr -cr "$TARGET_APP" 2>/dev/null || true
if [ -w "$HOME/.cargo/bin" ] && [ -x "$HOME/.cargo/bin/flock" ] && [ -x "$TARGET_APP/Contents/MacOS/flock" ]; then
  install -m 755 "$TARGET_APP/Contents/MacOS/flock" "$HOME/.cargo/bin/flock.update-new" && mv "$HOME/.cargo/bin/flock.update-new" "$HOME/.cargo/bin/flock"
fi
if [ -x "$TARGET_APP/Contents/MacOS/flock" ]; then
  if [ -n "$FLOCK_LOG_DIR" ]; then
    mkdir -p "$FLOCK_LOG_DIR" 2>/dev/null || true
    LOG_FILE="$FLOCK_LOG_DIR/update-sync.log"
    echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] [post-update-swap] invoking flock service restart" >>"$LOG_FILE" 2>&1 || true
    "$TARGET_APP/Contents/MacOS/flock" service restart >>"$LOG_FILE" 2>&1 || true
    sleep 1
    echo "[$(date -u +%Y-%m-%dT%H:%M:%SZ)] [post-update-swap] invoking flock apply all" >>"$LOG_FILE" 2>&1 || true
    "$TARGET_APP/Contents/MacOS/flock" apply all >>"$LOG_FILE" 2>&1 || true
  else
    "$TARGET_APP/Contents/MacOS/flock" service restart >/dev/null 2>&1 || true
    sleep 1
    "$TARGET_APP/Contents/MacOS/flock" apply all >/dev/null 2>&1 || true
  fi
fi
open "$TARGET_APP"
"#;

    let log_dir = crate::flock_home_dir().join("logs");
    Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .env("OLD_PID", &pid_str)
        .env("TARGET_APP", &target_app)
        .env("NEW_APP", &new_app)
        .env("OLD_APP", &old_app)
        .env("TEMP_DIR", &stage_dir)
        .env("FLOCK_LOG_DIR", &log_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&new_app);
            format!("Failed to launch update swap helper: {e}")
        })?;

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
        message: "Update installed; restarting Flock...".to_string(),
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
    r#"
$ErrorActionPreference = 'SilentlyContinue'
try {
  $oldPid = [int]$env:FLOCK_OLD_PID
  for ($i = 0; $i -lt 60; $i++) {
    if (-not (Get-Process -Id $oldPid -ErrorAction SilentlyContinue)) { break }
    Start-Sleep -Milliseconds 250
  }

  $findFlockExe = {
    $candidates = @()
    if ($env:LOCALAPPDATA) { $candidates += (Join-Path $env:LOCALAPPDATA 'Flock\flock.exe') }
    if ($env:FLOCK_CLI_HINT) { $candidates += $env:FLOCK_CLI_HINT }
    $cmd = Get-Command flock.exe -ErrorAction SilentlyContinue
    if ($cmd) { $candidates += $cmd.Source }
    $candidates | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
  }

  $findFlockApp = {
    $appCandidates = @()
    if ($env:FLOCK_APP_EXE) { $appCandidates += $env:FLOCK_APP_EXE }
    if ($env:LOCALAPPDATA) {
      $appCandidates += (Join-Path $env:LOCALAPPDATA 'Flock\flock-desktop.exe')
    }
    $appCandidates | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
  }

  # Stop running flock.exe daemon (and any lingering desktop processes) under %LOCALAPPDATA%\Flock
  # (or matching the exact target executable paths) before NSIS overwrites binaries.
  $installRoot = if ($env:LOCALAPPDATA) { (Join-Path $env:LOCALAPPDATA 'Flock').TrimEnd('\') + '\' } else { $null }
  $exactPaths = @()
  $preFlockExe = & $findFlockExe
  if ($preFlockExe) { $exactPaths += $preFlockExe }
  if ($env:FLOCK_CLI_HINT) { $exactPaths += $env:FLOCK_CLI_HINT }
  $preFlockApp = & $findFlockApp
  if ($preFlockApp) { $exactPaths += $preFlockApp }
  if ($env:FLOCK_APP_EXE) { $exactPaths += $env:FLOCK_APP_EXE }

  Get-Process -Name 'flock','flock-desktop' -ErrorAction SilentlyContinue | Where-Object {
    $p = $_.Path
    if ($p) {
      $inInstallRoot = $installRoot -and $p.StartsWith($installRoot, [System.StringComparison]::OrdinalIgnoreCase)
      $matchesExact = $false
      foreach ($ep in $exactPaths) {
        if ($ep -and $p.Equals($ep, [System.StringComparison]::OrdinalIgnoreCase)) {
          $matchesExact = $true
          break
        }
      }
      $inInstallRoot -or $matchesExact
    } else {
      $true
    }
  } | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 400

  $proc = Start-Process -FilePath $env:FLOCK_INSTALLER -ArgumentList '/S' -Wait -PassThru
  if ($proc -and $proc.ExitCode -eq 0) {
    $flockExe = & $findFlockExe
    if ($flockExe) {
      if ($env:FLOCK_LOG_DIR) {
        New-Item -ItemType Directory -Force -Path $env:FLOCK_LOG_DIR | Out-Null
        $logFile = Join-Path $env:FLOCK_LOG_DIR 'update-sync.log'
        & $flockExe apply all *>> $logFile
      } else {
        & $flockExe apply all *> $null
      }
    }

    $flockApp = & $findFlockApp
    $alreadyRunning = Get-Process -Name 'flock-desktop' -ErrorAction SilentlyContinue | Where-Object {
      if ($_.Path -and $flockApp) {
        $_.Path.Equals($flockApp, [System.StringComparison]::OrdinalIgnoreCase)
      } else {
        $true
      }
    }
    if ($flockApp -and -not $alreadyRunning) {
      Start-Process -FilePath $flockApp
    }
  }
} finally {
  if ($env:FLOCK_STAGE_DIR -and (Test-Path -LiteralPath $env:FLOCK_STAGE_DIR)) {
    Remove-Item -LiteralPath $env:FLOCK_STAGE_DIR -Recurse -Force -ErrorAction SilentlyContinue
  }
}
"#
}

#[cfg(target_os = "windows")]
async fn install_platform_package(
    app: AppHandle,
    stage_dir: PathBuf,
    installer_path: PathBuf,
) -> Result<InstallUpdateResult, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let pid_str = std::process::id().to_string();
    let app_exe = std::env::current_exe().unwrap_or_default();
    let cli_hint = app_exe
        .parent()
        .map(|d| d.join("flock.exe"))
        .unwrap_or_default();

    let ps_script = windows_silent_update_ps_script();

    let log_dir = crate::flock_home_dir().join("logs");
    Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", ps_script])
        .env("FLOCK_OLD_PID", &pid_str)
        .env("FLOCK_INSTALLER", &installer_path)
        .env("FLOCK_STAGE_DIR", &stage_dir)
        .env("FLOCK_APP_EXE", &app_exe)
        .env("FLOCK_CLI_HINT", &cli_hint)
        .env("FLOCK_LOG_DIR", &log_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&stage_dir);
            format!("Failed to launch Windows silent updater helper: {e}")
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
        message: "Update verified; installing silently and restarting Flock...".to_string(),
    })
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
async fn install_platform_package(
    _app: AppHandle,
    stage_dir: PathBuf,
    _package_path: PathBuf,
) -> Result<InstallUpdateResult, String> {
    let _ = std::fs::remove_dir_all(&stage_dir);
    Err("In-app update installation is only supported on macOS and Windows.".to_string())
}

fn validate_external_https_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("Invalid external URL".to_string());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|_| "Invalid external URL".to_string())?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err("Only https:// URLs with a valid host are supported".to_string());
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

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    let safe_url = validate_external_https_url(&url)?;
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(&safe_url)
            .spawn()
            .map_err(|e| format!("Failed to open URL: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        open_url_windows_shell_execute(&safe_url)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Command::new("xdg-open")
            .arg(&safe_url)
            .spawn()
            .map_err(|e| format!("Failed to open URL: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn select_best_release_respects_prerelease_channel_and_skips_drafts() {
        let only_beta_and_draft = vec![
            make_release("v0.4.0", true, false),
            make_release("v0.3.1-beta.2", false, true),
            make_release("v0.3.0", false, false),
        ];
        // Stable ignores drafts and prereleases
        assert_eq!(
            select_best_release("0.3.0", &only_beta_and_draft).map(|r| r.tag_name.as_str()),
            Some("v0.3.0")
        );
        // Prerelease picks newer beta over older stable, still skipping drafts
        assert_eq!(
            select_best_release("0.3.1-beta.1", &only_beta_and_draft).map(|r| r.tag_name.as_str()),
            Some("v0.3.1-beta.2")
        );

        let with_stable = vec![
            make_release("v0.3.1-beta.2", false, true),
            make_release("v0.3.1", false, false),
            make_release("v0.3.2", true, false),
        ];
        assert_eq!(
            select_best_release("0.3.1-beta.1", &with_stable).map(|r| r.tag_name.as_str()),
            Some("v0.3.1")
        );
        assert_eq!(
            select_best_release("0.3.0", &with_stable).map(|r| r.tag_name.as_str()),
            Some("v0.3.1")
        );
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
                let sums = sums_body.to_string();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");

                    let resp = if path.ends_with("/releases/latest") {
                        "HTTP/1.1 302 Found\r\nLocation: /CC19990113/flock/releases/tag/v0.3.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else if path.ends_with("/releases/download/v0.3.1/SHA256SUMS.txt") {
                        let body = if method == "HEAD" { "" } else { sums.as_str() };
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sums.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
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
notavalidhash  Flock_0.2.6_x64-setup.exe
";
        assert_eq!(
            parse_sha256_for_asset(sums, "Flock_0.2.6_arm64.dmg").as_deref(),
            Some("dcb8d838ea715943fc114c82f1ce57ed11223344556677889900aabbccddeeff")
        );
        assert_eq!(
            parse_sha256_for_asset(sums, "Flock_0.2.6_x86_64.dmg").as_deref(),
            Some("810b8b376b675c11aaabbc2ba8e0e71111223344556677889900aabbccddeeff")
        );
        assert_eq!(parse_sha256_for_asset(sums, "Flock_0.2.6_x64-setup.exe"), None);
    }

    #[test]
    fn url_and_filename_safety_checks_reject_traversal_and_foreign_hosts() {
        assert!(is_safe_asset_name("Flock_0.2.6_arm64.dmg"));
        assert!(!is_safe_asset_name("../evil.dmg"));
        assert!(!is_safe_asset_name("sub/Flock.dmg"));

        assert!(is_trusted_download_url(
            "https://github.com/CC19990113/flock/releases/download/v0.2.6/Flock_0.2.6_arm64.dmg"
        ));
        assert!(is_trusted_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        ));
        assert!(!is_trusted_download_url("https://evil.example.com/Flock.dmg"));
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
    fn windows_update_ps_script_avoids_macos_service_commands_and_keeps_update_steps() {
        let script = windows_silent_update_ps_script();

        assert!(!script.contains("service stop"));
        assert!(!script.contains("service restart"));
        assert!(!script.contains("$prevFlock"));
        assert!(!script.contains("'flock-desktop','Flock'"));
        assert!(!script.contains("Get-Process -Name 'Flock'"));
        assert!(!script.contains("Flock.exe"));

        assert!(script.contains("Get-Process -Name 'flock','flock-desktop'"));
        assert!(script.contains("Get-Process -Name 'flock-desktop'"));
        assert!(script.contains("StartsWith($installRoot"));
        assert!(script.contains("Stop-Process -Force"));
        assert!(script.contains("'/S'"));
        assert!(script.contains("-Wait"));
        assert!(script.contains("apply all"));
        assert!(script.contains("update-sync.log"));
        assert!(script.contains("flock-desktop.exe"));
        assert!(script.contains("Start-Process -FilePath $flockApp"));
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
                    r#"{"ok":true,"version":"0.2.11"}"#
                } else {
                    r#"{"ok":true,"version":"0.2.12"}"#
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
        let health_url = format!("http://{addr}/healthz");
        let matched = wait_for_daemon_health(
            &client,
            &health_url,
            Some("0.2.12"),
            Instant::now() + Duration::from_secs(3),
        )
        .await;
        assert!(matched);

        server.abort();
    }
}
