use std::fs::OpenOptions;
use std::io::{self, Read};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use flock_store::LogLevel;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent, Wry};
use tauri_plugin_notification::NotificationExt;
use tokio_tungstenite::{connect_async, tungstenite::Message};

mod database;
mod diagnostics;
mod updater;

use updater::probe_daemon;

fn parse_daemon_addr(raw: &str) -> Result<SocketAddr, &'static str> {
    const INVALID: &str = "Invalid local daemon address";
    if raw.is_empty() {
        return Ok(SocketAddr::from(([127, 0, 0, 1], 47200)));
    }
    if raw.len() > 128 || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(INVALID);
    }
    let authority = raw.strip_prefix("http://").unwrap_or(raw);
    let (host, port) = authority.rsplit_once(':').ok_or(INVALID)?;
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(INVALID);
    }
    let addr = if host.eq_ignore_ascii_case("localhost") {
        SocketAddr::from(([127, 0, 0, 1], port.parse().map_err(|_| INVALID)?))
    } else {
        authority.parse::<SocketAddr>().map_err(|_| INVALID)?
    };
    if !addr.ip().is_loopback() || addr.port() == 0 || host.contains('%') {
        return Err(INVALID);
    }
    Ok(addr)
}

fn daemon_addr() -> Result<SocketAddr, &'static str> {
    match std::env::var("FLOCK_ADDR") {
        Ok(raw) => parse_daemon_addr(&raw),
        Err(std::env::VarError::NotPresent) => parse_daemon_addr(""),
        Err(_) => Err("Invalid local daemon address"),
    }
}

fn daemon_client(timeout: Duration) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
}

fn local_absolute(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    if !path.is_absolute()
        || raw.chars().any(char::is_control)
        || raw.split(['/', '\\']).any(|p| p == "..")
    {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            || raw[2..].contains(':')
            || raw[2..]
                .split(['/', '\\'])
                .any(|p| p != "." && p.ends_with([' ', '.']))
        {
            return false;
        }
    }
    true
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

fn plain_directory(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_dir() && !is_link(&m))
}

// Inspect from the root down so validation never probes through a junction
// before checking the junction itself.
fn plain_directory_tree(path: &Path) -> bool {
    path.ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .all(plain_directory)
}

fn regular_file(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && !is_link(&m))
}

fn regular_or_missing(path: &Path) -> bool {
    match path.symlink_metadata() {
        Ok(m) => m.is_file() && !is_link(&m),
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    }
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    if is_link(&meta) || !meta.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if meta.len() > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::new();
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if is_link(&opened) || !opened.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

fn open_log(name: &str) -> io::Result<std::fs::File> {
    let dir = flock_home_dir().join("logs");
    if !plain_directory(&dir) {
        std::fs::create_dir(&dir)?;
    }
    let path = dir.join(name);
    if !regular_or_missing(&path) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    OpenOptions::new().create(true).append(true).open(path)
}

fn resolve_home_dir(
    prefer_windows: bool,
    home: Option<std::ffi::OsString>,
    userprofile: Option<std::ffi::OsString>,
    homedrive: Option<std::ffi::OsString>,
    homepath: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let home = home.filter(|v| !v.is_empty());
    let userprofile = userprofile.filter(|v| !v.is_empty());
    let homedrive = homedrive.filter(|v| !v.is_empty());
    let homepath = homepath.filter(|v| !v.is_empty());

    let drive_path = match (homedrive, homepath) {
        (Some(drive), Some(path)) => {
            let mut combined = drive;
            combined.push(path);
            Some(PathBuf::from(combined))
        }
        _ => None,
    };

    if prefer_windows {
        return userprofile
            .map(PathBuf::from)
            .or(drive_path)
            .or_else(|| home.map(PathBuf::from));
    }

    home.map(PathBuf::from)
        .or_else(|| userprofile.map(PathBuf::from))
        .or(drive_path)
}

fn user_home_dir_fallback() -> Option<PathBuf> {
    resolve_home_dir(
        cfg!(windows),
        std::env::var_os("HOME"),
        std::env::var_os("USERPROFILE"),
        std::env::var_os("HOMEDRIVE"),
        std::env::var_os("HOMEPATH"),
    )
}

fn resolve_flock_home(
    configured: Option<std::ffi::OsString>,
    user_home: Option<PathBuf>,
) -> Result<PathBuf, &'static str> {
    if let Some(value) = configured {
        let raw = value
            .to_str()
            .ok_or("FLOCK_HOME must be valid UTF-8")?
            .trim();
        if !raw.is_empty() {
            let path = PathBuf::from(raw);
            return local_absolute(&path)
                .then_some(path)
                .ok_or("FLOCK_HOME must be an absolute local directory");
        }
    }
    user_home
        .filter(|home| local_absolute(home))
        .map(|home| home.join(".config").join("flock"))
        .ok_or("Cannot determine an absolute user home directory for Flock")
}

pub(crate) fn flock_home_dir() -> PathBuf {
    // Resolve once, before acquiring the instance lock or starting any workers.
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        resolve_flock_home(std::env::var_os("FLOCK_HOME"), user_home_dir_fallback()).unwrap_or_else(
            |error| {
                eprintln!("{error}");
                std::process::exit(1)
            },
        )
    })
    .clone()
}

#[derive(Debug, PartialEq, Eq)]
enum TokenReadError {
    Missing,
    Empty,
    TooLarge,
    InvalidUtf8,
    IoError,
}

fn read_token_file(path: &Path) -> Result<String, TokenReadError> {
    let bytes = read_bounded(path, 16 * 1024).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => TokenReadError::Missing,
        io::ErrorKind::FileTooLarge => TokenReadError::TooLarge,
        _ => TokenReadError::IoError,
    })?;
    let raw = String::from_utf8(bytes).map_err(|_| TokenReadError::InvalidUtf8)?;
    let value = raw.trim();
    if value.is_empty() {
        return Err(TokenReadError::Empty);
    }
    Ok(value.to_owned())
}

fn configured_token(variable: &str, file: &str) -> Option<String> {
    std::env::var(variable)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| read_token_file(&flock_home_dir().join(file)).ok())
}

fn read_admin_token_strict() -> Option<String> {
    configured_token("FLOCK_ADMIN_TOKEN", "admin.token")
}

fn read_admin_token() -> Option<String> {
    read_admin_token_strict().or_else(read_auth_token)
}

fn read_auth_token() -> Option<String> {
    configured_token("FLOCK_AUTH_TOKEN", "auth.token")
}

pub(crate) fn with_auth(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    if let Some(token) = read_admin_token() {
        req.bearer_auth(token)
    } else {
        req
    }
}

fn flock_ws_url_with_token(addr: SocketAddr, token: Option<&str>) -> String {
    let mut url = format!("ws://{addr}/ws/ui");
    if let Some(token) = token {
        let mut parsed = reqwest::Url::parse(&url).expect("numeric loopback socket address");
        parsed.query_pairs_mut().append_pair("token", token);
        url = parsed.into();
    }
    url
}

#[derive(Clone, Default)]
struct TrayStatusSnapshot {
    generation: u64,
    online: bool,
    paused: bool,
    sleeping: bool,
    peers_online: usize,
    queued_deliveries: usize,
}

#[derive(Debug, PartialEq, Eq)]
enum ApplyStatusResult {
    Stale,
    Applied(Option<bool>),
}

enum TrayRefresh {
    Background(u64),
    AfterControl { sleep: bool },
}

impl TrayRefresh {
    async fn run(
        &self,
        state: &DaemonChild,
        snapshot: &Mutex<TrayStatusSnapshot>,
        fetch: impl std::future::Future<Output = Option<StatusResponse>>,
    ) -> Option<ApplyStatusResult> {
        let _refresh = state.refresh.lock().await;
        if state.is_exiting() {
            return Some(ApplyStatusResult::Stale);
        }
        // A control confirms the latest online state. Queued WS work stays
        // bound to the event that scheduled it, even after waiting for the lock.
        let generation = {
            let snap = snapshot.lock().ok()?;
            match self {
                Self::AfterControl { .. } if snap.online => snap.generation,
                Self::Background(g) if *g == snap.generation => *g,
                _ => return Some(ApplyStatusResult::Stale),
            }
        };
        let status = fetch.await?;
        if state.is_exiting() {
            return Some(ApplyStatusResult::Stale);
        }
        Some(snapshot.lock().ok()?.apply_status(generation, status))
    }

    fn publish(&self, result: ApplyStatusResult, update: impl FnOnce(), emit: impl FnOnce(bool)) {
        let ApplyStatusResult::Applied(paused) = result else {
            return;
        };
        update();
        if let (Self::AfterControl { sleep: false }, Some(confirmed)) = (self, paused) {
            emit(confirmed);
        }
    }
}

struct TrayHandles {
    tray: TrayIcon<Wry>,
    status_item: MenuItem<Wry>,
    toggle_item: MenuItem<Wry>,
    sleep_item: MenuItem<Wry>,
    open_item: MenuItem<Wry>,
    quit_item: MenuItem<Wry>,
    snapshot: Mutex<TrayStatusSnapshot>,
    locale: Mutex<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum DaemonStartError {
    MissingBinary,
    PortInUse,
    Busy,
    Exiting,
    SpawnFailed,
    WaitFailed,
    EarlyExit,
    Timeout,
    UnexpectedEndpoint,
}

impl DaemonStartError {
    fn retryable(&self, attempt: usize) -> bool {
        attempt == 0 && *self == Self::EarlyExit
    }
}

#[derive(Default)]
struct DaemonProcess {
    child: Option<Child>,
    exiting: bool,
}

#[derive(Default)]
struct DaemonChild {
    process: std::sync::Arc<Mutex<DaemonProcess>>,
    startup: tokio::sync::Mutex<()>,
    refresh: tokio::sync::Mutex<()>,
    control: tokio::sync::Mutex<()>,
}

impl DaemonChild {
    fn process(&self) -> std::sync::MutexGuard<'_, DaemonProcess> {
        self.process.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn is_exiting(&self) -> bool {
        self.process().exiting
    }

    fn begin_control(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        if self.is_exiting() {
            return None;
        }
        self.control.try_lock().ok()
    }

    fn checked_pid(&self) -> Result<Option<u32>, DaemonStartError> {
        let mut state = self.process();
        let Some(child) = state.child.as_mut() else {
            return Ok(None);
        };
        if let Some(status) = child.try_wait().map_err(|_| DaemonStartError::WaitFailed)? {
            diagnostics::exited(child, status);
            state.child = None;
            return Ok(None);
        }
        Ok(Some(child.id()))
    }

    fn running_pid(&self) -> Option<u32> {
        self.checked_pid().ok().flatten()
    }

    fn owns(&self, pid: u32) -> bool {
        self.running_pid() == Some(pid)
    }

    #[cfg(test)]
    fn spawn_if_idle(&self, cmd: &mut Command, addr: SocketAddr) -> Option<u32> {
        self.try_spawn(cmd, addr).ok()
    }

    fn try_spawn(&self, cmd: &mut Command, addr: SocketAddr) -> Result<u32, DaemonStartError> {
        use DaemonStartError::*;
        let mut state = self.process();
        if state.exiting {
            return Err(Exiting);
        }
        if let Some(child) = &mut state.child {
            let Some(status) = child.try_wait().map_err(|_| WaitFailed)? else {
                return Err(Busy);
            };
            diagnostics::exited(child, status);
            state.child = None;
        }
        // A failed probe alone does not establish that the port is idle.
        drop(TcpListener::bind(addr).map_err(|_| {
            diagnostics::native(LogLevel::Error, "flockd", "port in use");
            PortInUse
        })?);
        let child = cmd.spawn().map_err(|err| {
            diagnostics::native(LogLevel::Error, "flockd", &format!("spawn failed ({:?})", err.kind()));
            match err.kind() {
                io::ErrorKind::NotFound => MissingBinary,
                _ => SpawnFailed,
            }
        })?;
        let pid = child.id();
        diagnostics::process(pid, LogLevel::Info, "spawned");
        state.child = Some(child);
        Ok(pid)
    }

    fn shutdown(&self) {
        self.process().exiting = true;
        self.stop_owned(None);
    }

    async fn stop_owned_async(&self, pid: u32) {
        let process = self.process.clone();
        let _ = tokio::task::spawn_blocking(move || {
            Self::stop_process(&process, Some(pid));
        })
        .await;
    }

    fn stop_owned(&self, expected: Option<u32>) {
        Self::stop_process(&self.process, expected);
    }

    fn stop_process(process: &Mutex<DaemonProcess>, expected: Option<u32>) {
        let mut state = process.lock().unwrap_or_else(|err| err.into_inner());
        if expected.is_some_and(|id| state.child.as_ref().map(Child::id) != Some(id)) {
            return;
        }
        let Some(mut child) = state.child.take() else {
            return;
        };
        // Keep ownership serialized until the bounded wait finishes. Otherwise
        // exit can race timeout recovery and leave before the child is reaped.
        if let Ok(Some(status)) = child.try_wait() {
            diagnostics::exited(&child, status);
            return;
        }
        diagnostics::process(child.id(), LogLevel::Info, "stop requested");
        #[cfg(unix)]
        {
            // An unreaped child retains its PID. Never signal a PID from HTTP.
            unsafe extern "C" {
                fn kill(pid: i32, signal: i32) -> i32;
            }
            // SAFETY: the child is still owned and has no other waiter.
            if unsafe { kill(child.id() as i32, 15) } == 0
                && wait_for_exit(&mut child, Duration::from_millis(1500))
            {
                return;
            }
        }
        let _ = child.kill();
        if !wait_for_exit(&mut child, Duration::from_millis(750)) {
            // Retain the original handle so a later cleanup can retry.
            state.child = Some(child);
            diagnostics::native(LogLevel::Error, "flockd", "exit timed out");
            eprintln!("Flock daemon exit timed out");
        }
    }
}

fn wait_for_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                diagnostics::exited(child, status);
                return true;
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => return false,
        }
    }
}

#[derive(Debug, Deserialize)]
struct StatusResponse {
    paused: Option<bool>,
    sleeping: Option<bool>,
    peers_online: Option<usize>,
    queued_deliveries: Option<usize>,
}

async fn ready_pid(state: &DaemonChild, client: &reqwest::Client, addr: SocketAddr) -> Option<u32> {
    probe_daemon(state, client, addr).await.map(|(_, pid)| pid)
}

// Keep the usual 10 s probe window. Waiting behind a serialized startup or
// restart can extend it, within a hard cap covering both startup attempts.
fn endpoint_budget(startup_wait: Duration) -> Duration {
    (Duration::from_secs(10) + startup_wait).min(Duration::from_secs(35))
}

async fn wait_for_endpoint(
    state: &DaemonChild,
    client: &reqwest::Client,
    addr: SocketAddr,
) -> Result<(String, u32), &'static str> {
    const TIMEOUT: &str = "Local daemon health check timed out";
    let start = tokio::time::Instant::now();
    let mut startup_wait = Duration::ZERO;
    tokio::time::timeout(Duration::from_secs(35), async {
        loop {
            let waiting = tokio::time::Instant::now();
            drop(state.startup.lock().await);
            startup_wait += waiting.elapsed();
            if state.is_exiting() {
                return Err("Desktop is exiting");
            }
            let deadline = start + endpoint_budget(startup_wait);
            let endpoint = tokio::time::timeout_at(deadline, probe_daemon(state, client, addr))
                .await
                .map_err(|_| TIMEOUT)?;
            if let Some(endpoint) = endpoint {
                return Ok(endpoint);
            }
            tokio::time::timeout_at(deadline, tokio::time::sleep(Duration::from_millis(200)))
                .await
                .map_err(|_| TIMEOUT)?;
        }
    })
    .await
    .map_err(|_| TIMEOUT)?
}

#[tauri::command]
async fn get_daemon_urls(app: AppHandle) -> Result<serde_json::Value, String> {
    let addr = daemon_addr()?;
    let client = daemon_client(Duration::from_secs(2)).map_err(|_| "Daemon client unavailable")?;
    let state = app.state::<DaemonChild>();
    let (_, pid) = wait_for_endpoint(&state, &client, addr).await?;
    let mut admin_tok = read_admin_token_strict();
    if admin_tok.is_none() {
        for _ in 0..25 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            admin_tok = read_admin_token_strict();
            if admin_tok.is_some() {
                break;
            }
        }
    }
    let is_admin = admin_tok.is_some();
    let token = admin_tok.or_else(read_auth_token);
    if ready_pid(&state, &client, addr).await != Some(pid) {
        return Err("Local daemon changed during startup".into());
    }
    Ok(serde_json::json!({
        "httpUrl": format!("http://{addr}"),
        "wsUrl": format!("ws://{addr}/ws/ui"),
        "authToken": token,
        "isAdminToken": is_admin,
    }))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

const AVATAR_LIMIT: u64 = 2 * 1024 * 1024;

fn image_mime_for_path(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

fn file_to_data_url(path: &Path) -> Option<String> {
    let mime = image_mime_for_path(path)?;
    let bytes = read_bounded(path, AVATAR_LIMIT).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(format!("data:{mime};base64,{}", base64_encode(&bytes)))
}

fn local_avatar(home: &Path, path: &Path) -> Option<String> {
    let dir = home.join("avatars");
    if !local_absolute(path) {
        return None;
    }
    let parent = path.parent()?;
    if parent != dir && !(cfg!(windows) && parent.as_os_str().eq_ignore_ascii_case(dir.as_os_str()))
    {
        return None;
    }
    // Always open relative to the configured avatar directory, including
    // on case-sensitive Windows volumes.
    if !plain_directory(&dir) {
        return None;
    }
    file_to_data_url(&dir.join(path.file_name()?))
}

#[cfg(any(windows, target_os = "macos"))]
fn avatar_cache(home: &Path) -> Option<PathBuf> {
    let cache = home.join("cache");
    let dir = cache.join("avatars");
    for path in [&cache, &dir] {
        if !plain_directory(path) {
            std::fs::create_dir(path).ok()?;
        }
    }
    Some(dir)
}

fn expand_tilde_with_home(raw: &str, home: Option<PathBuf>) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home_dir) = home {
            return home_dir.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn expand_tilde(raw: &str) -> PathBuf {
    expand_tilde_with_home(raw, user_home_dir_fallback())
}

fn resolve_peers_toml_avatar(flock_home: &std::path::Path, key: &str) -> Option<String> {
    let raw =
        String::from_utf8(read_bounded(&flock_home.join("peers.toml"), 4 * 1024 * 1024).ok()?)
            .ok()?;
    let mut in_target_peer = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("[[peers]]") {
            in_target_peer = false;
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let k = k.trim();
            let v = v.trim().trim_matches('"').trim_matches('\'');
            if k == "id" {
                in_target_peer = v == key;
            } else if in_target_peer && k == "avatar" && !v.is_empty() {
                if v.starts_with("data:image/") {
                    return Some(v.to_string());
                }
                let path = expand_tilde(v);
                let path = if path.is_relative() {
                    flock_home.join(path)
                } else {
                    path
                };
                if let Some(url) = local_avatar(flock_home, &path) {
                    return Some(url);
                }
            }
        }
    }
    None
}

fn resolve_custom_avatar(flock_home: &std::path::Path, key: &str) -> Option<String> {
    let avatars_dir = flock_home.join("avatars");
    for ext in ["png", "jpg", "jpeg", "webp", "svg"] {
        let candidate = avatars_dir.join(format!("{key}.{ext}"));
        if let Some(url) = local_avatar(flock_home, &candidate) {
            return Some(url);
        }
    }
    resolve_peers_toml_avatar(flock_home, key)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn resolve_macos_app_icns_path(app: &std::path::Path) -> Option<PathBuf> {
    let contents_dir = app.join("Contents");
    let res_dir = contents_dir.join("Resources");
    if !plain_directory(&contents_dir) || !plain_directory(&res_dir) {
        return None;
    }

    if let Some(plist) = read_bounded(&contents_dir.join("Info.plist"), AVATAR_LIMIT)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
    {
        if let Some(idx) = plist.find("<key>CFBundleIconFile</key>") {
            let after_key = &plist[idx + "<key>CFBundleIconFile</key>".len()..];
            if let Some(start) = after_key.find("<string>") {
                let after_start = &after_key[start + "<string>".len()..];
                if let Some(end) = after_start.find("</string>") {
                    let raw_name = after_start[..end].trim();
                    if !raw_name.is_empty() && !raw_name.contains(['/', '\\', ':']) {
                        let file_name = if raw_name.to_ascii_lowercase().ends_with(".icns") {
                            raw_name.to_string()
                        } else {
                            format!("{raw_name}.icns")
                        };
                        let p = res_dir.join(file_name);
                        if regular_file(&p) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }

    for name in [
        "Grok Build.icns",
        "Cursor.icns",
        "CodeBuddy CN.icns",
        "icon.icns",
        "AppIcon.icns",
        "electron.icns",
    ] {
        let p = res_dir.join(name);
        if regular_file(&p) {
            return Some(p);
        }
    }

    if let Ok(entries) = std::fs::read_dir(&res_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("icns") && regular_file(&p) {
                return Some(p);
            }
        }
    }

    None
}

#[cfg(target_os = "macos")]
fn resolve_macos_app_bundle_by_ids(bundle_ids: &[&str]) -> Option<PathBuf> {
    for bundle_id in bundle_ids {
        let query = format!("kMDItemCFBundleIdentifier == '{bundle_id}'");
        let Ok(output) = Command::new("/usr/bin/mdfind")
            .arg(&query)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let p = PathBuf::from(trimmed);
            if p.is_dir() && p.extension().and_then(|e| e.to_str()) == Some("app") {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn resolve_macos_app_icon(flock_home: &std::path::Path, key: &str) -> Option<String> {
    let (app_names, bundle_ids): (&[&str], &[&str]) = match key {
        "antigravity" => (&["Antigravity.app"], &[]),
        "dsh" => (&["DeepSeek Harness.app"], &[]),
        "chatgpt" | "codex" => (&["ChatGPT.app", "Codex.app"], &[]),
        "claude" | "claude_code" | "claude_desktop" => (&["Claude.app"], &[]),
        "grok" | "grok_build" | "grok-build" | "grokbuild" | "cursor" | "cursor_agent"
        | "cursor-agent" => (&["Grok Build.app", "Cursor.app"], &[]),
        "codebuddy_cn" | "codebuddy-cn" | "codebuddy_cn_cli" | "codebuddy-cn-cli"
        | "buddycn" => (&["CodeBuddy CN.app"], &[]),
        "zcode" | "zc" | "z-code" | "z_code" | "zcode_cli" | "zcode-cli" => (&["ZCode.app"], &[]),
        "qoder" | "qodercli" | "qoder_cli" | "qoder-cli" | "qoderclicn" => (
            &["Qoder.app", "QoderCN.app"],
            &["com.qoder.qoder", "com.qoder.app", "com.aliyun.lingma.ide"],
        ),
        "kimi" | "kimi_code" | "kimi-code" | "kimicode" | "kimi_cli" | "kimi-cli" | "moonshot" => {
            (&["Kimi Code.app", "Kimi.app"], &[])
        }
        _ => (&[], &[]),
    };

    let mut candidate_apps: Vec<PathBuf> = Vec::with_capacity(app_names.len() * 2 + 1);
    let user_apps = user_home_dir_fallback().map(|h| h.join("Applications"));
    for name in app_names {
        candidate_apps.push(PathBuf::from("/Applications").join(name));
        if let Some(ref ua) = user_apps {
            candidate_apps.push(ua.join(name));
        }
    }

    let icns = candidate_apps
        .iter()
        .find_map(|app| resolve_macos_app_icns_path(app))
        .or_else(|| {
            if bundle_ids.is_empty() {
                None
            } else {
                resolve_macos_app_bundle_by_ids(bundle_ids)
                    .and_then(|app| resolve_macos_app_icns_path(&app))
            }
        })?;
    let cache_dir = avatar_cache(flock_home)?;
    let cache_png = cache_dir.join(format!("{key}.png"));
    if !regular_or_missing(&cache_png) {
        return None;
    }

    let need_refresh = match (
        std::fs::metadata(&cache_png).and_then(|m| m.modified()),
        std::fs::metadata(&icns).and_then(|m| m.modified()),
    ) {
        (Ok(cache_mtime), Ok(icns_mtime)) => cache_mtime < icns_mtime,
        _ => true,
    };

    if need_refresh {
        let tmp = tempfile::Builder::new()
            .suffix(".png")
            .tempfile_in(&cache_dir)
            .ok()?;
        let status = Command::new("/usr/bin/sips")
            .args(["-s", "format", "png", "-z", "96", "96"])
            .arg(&icns)
            .arg("--out")
            .arg(tmp.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
        tmp.persist(&cache_png).ok()?;
    }

    file_to_data_url(&cache_png)
}

#[allow(dead_code)]
fn parse_windows_display_icon(raw: &str) -> Option<(String, i32)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (path_part, icon_index) = if let Some((lhs, rhs)) = trimmed.rsplit_once(',') {
        if let Ok(idx) = rhs.trim().parse::<i32>() {
            (lhs.trim(), idx)
        } else {
            (trimmed, 0)
        }
    } else {
        (trimmed, 0)
    };

    let clean_path = path_part
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim();
    if clean_path.is_empty() {
        return None;
    }

    Some((clean_path.to_string(), icon_index))
}

#[cfg(target_os = "windows")]
fn resolve_windows_app_icons(
    flock_home: &std::path::Path,
    keys: &[&str],
) -> std::collections::HashMap<String, String> {
    use std::os::windows::process::CommandExt;

    let mut out = std::collections::HashMap::new();
    if keys.is_empty() {
        return out;
    }

    let Some(cache_dir) = avatar_cache(flock_home) else {
        return out;
    };

    let keys_joined = keys.join(",");
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$cacheDir = $env:FLOCK_AVATAR_CACHE_DIR
$keysRaw = $env:FLOCK_AVATAR_KEYS
if (-not $cacheDir -or -not $keysRaw) { exit 0 }

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class FlockIconExtract {
  [DllImport("user32.dll", CharSet = CharSet.Unicode)]
  public static extern uint PrivateExtractIconsW(string lpszFile, int nIconIndex, int cxIcon, int cyIcon, IntPtr[] phicon, uint[] piconid, uint nIcons, uint flags);
  [DllImport("user32.dll")]
  public static extern bool DestroyIcon(IntPtr hIcon);
}
"@

$regItems = @()
foreach ($rp in @(
  'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
)) {
  $items = Get-ItemProperty -Path $rp -ErrorAction SilentlyContinue
  if ($items) { $regItems += $items }
}

function Parse-DisplayIcon([string]$raw) {
  if ([string]::IsNullOrWhiteSpace($raw)) { return $null }
  $t = $raw.Trim()
  $idx = 0
  $pathPart = $t
  $lastComma = $t.LastIndexOf(',')
  if ($lastComma -gt 0) {
    $rhs = $t.Substring($lastComma + 1).Trim()
    $parsed = 0
    if ([int]::TryParse($rhs, [ref]$parsed)) {
      $idx = $parsed
      $pathPart = $t.Substring(0, $lastComma)
    }
  }
  $clean = $pathPart.Trim().Trim('"', "'").Trim()
  if (-not $clean) { return $null }
  return @{ Path = $clean; Index = $idx }
}

function Find-RegIcon([string]$pattern, [string[]]$exeNames) {
  foreach ($item in $regItems) {
    $dn = [string]$item.DisplayName
    if (-not $dn -or ($dn -notmatch $pattern)) { continue }
    $parsed = Parse-DisplayIcon ([string]$item.DisplayIcon)
    if ($parsed -and $parsed.Path -match '^[A-Za-z]:[\\/]' -and (Test-Path -LiteralPath $parsed.Path -PathType Leaf)) {
      return $parsed
    }
    $loc = ([string]$item.InstallLocation).Trim().Trim('"', "'").Trim()
    if ($loc -match '^[A-Za-z]:[\\/]') {
      foreach ($exe in $exeNames) {
        $cand = Join-Path $loc $exe
        if (Test-Path -LiteralPath $cand -PathType Leaf) {
          return @{ Path = $cand; Index = 0 }
        }
      }
    }
  }
  return $null
}

function Resolve-Source([string]$key) {
  switch -Regex ($key) {
    '^antigravity$' {
      $reg = Find-RegIcon 'Antigravity' @('Antigravity.exe')
      if ($reg) { return $reg }
      foreach ($p in @(
        "$env:LOCALAPPDATA\Programs\Antigravity\Antigravity.exe",
        "$env:LOCALAPPDATA\Programs\antigravity\Antigravity.exe",
        "$env:LOCALAPPDATA\Antigravity\Antigravity.exe",
        "$env:ProgramFiles\Antigravity\Antigravity.exe"
      )) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
    }
    '^dsh$' {
      $reg = Find-RegIcon 'DeepSeek Harness' @('DeepSeek Harness.exe')
      if ($reg) { return $reg }
      foreach ($p in @(
        "$env:LOCALAPPDATA\Programs\DeepSeek Harness\DeepSeek Harness.exe",
        "$env:LOCALAPPDATA\DeepSeek Harness\DeepSeek Harness.exe",
        "$env:ProgramFiles\DeepSeek Harness\DeepSeek Harness.exe"
      )) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
    }
    '^chatgpt$|^codex$' {
      $reg = Find-RegIcon 'ChatGPT|Codex' @('ChatGPT.exe', 'Codex.exe', 'codex.exe')
      if ($reg) { return $reg }
      foreach ($p in @(
        "$env:LOCALAPPDATA\Programs\ChatGPT\ChatGPT.exe",
        "$env:ProgramFiles\ChatGPT\ChatGPT.exe",
        "$env:LOCALAPPDATA\Microsoft\WindowsApps\codex.exe"
      )) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
      $pkgReg = 'Registry::HKEY_CURRENT_USER\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages'
      if (Test-Path -LiteralPath $pkgReg) {
        $pkgs = Get-ChildItem -LiteralPath $pkgReg -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like 'OpenAI.ChatGPT*' -or $_.PSChildName -like 'OpenAI.Codex_*' } | Sort-Object -Descending -Property @{ Expression = {
          if ($_.PSChildName -match '^OpenAI\.(?:ChatGPT|Codex)_(\d+(?:\.\d+)+)_') {
            try { [version]$Matches[1] } catch { [version]'0.0' }
          } else {
            [version]'0.0'
          }
        } }, @{ Expression = { $_.PSChildName } }
        foreach ($pkg in $pkgs) {
          $root = (Get-ItemProperty -LiteralPath $pkg.PSPath -Name 'PackageRootFolder' -ErrorAction SilentlyContinue).PackageRootFolder
          if ($root -match '^[A-Za-z]:[\\/]') {
            foreach ($rel in @('app\ChatGPT.exe', 'app\Codex.exe', 'app\resources\codex.exe')) {
              $cand = Join-Path $root $rel
              if (Test-Path -LiteralPath $cand -PathType Leaf) { return @{ Path = $cand; Index = 0 } }
            }
          }
        }
      }
    }
    '^claude$|^claude_code$|^claude_desktop$' {
      $reg = Find-RegIcon '^Claude' @('Claude.exe', 'claude.exe')
      if ($reg) { return $reg }
      $cands = @(
        "$env:LOCALAPPDATA\AnthropicClaude\Claude.exe",
        "$env:LOCALAPPDATA\Programs\Claude\Claude.exe",
        "$env:ProgramFiles\Claude\Claude.exe",
        "$env:LOCALAPPDATA\Programs\claude-code\claude.exe",
        "$env:APPDATA\npm\node_modules\@anthropic-ai\claude-code\bin\claude.exe"
      )
      $extRoot = "$env:USERPROFILE\.vscode\extensions"
      if (Test-Path -LiteralPath $extRoot -PathType Container) {
        $exts = Get-ChildItem -LiteralPath $extRoot -Directory -Filter 'anthropic.claude-code-*' | Sort-Object Name -Descending
        foreach ($ext in $exts) {
          $cands += (Join-Path $ext.FullName 'resources\native-binary\claude.exe')
        }
      }
      foreach ($p in $cands) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
      $pkgReg = 'Registry::HKEY_CURRENT_USER\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages'
      if (Test-Path -LiteralPath $pkgReg) {
        $pkgs = Get-ChildItem -LiteralPath $pkgReg -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like 'Claude_*' -or $_.PSChildName -like 'Anthropic*Claude*' } | Sort-Object -Descending -Property @{ Expression = {
          if ($_.PSChildName -match '_(\d+(?:\.\d+)+)_') {
            try { [version]$Matches[1] } catch { [version]'0.0' }
          } else {
            [version]'0.0'
          }
        } }, @{ Expression = { $_.PSChildName } }
        foreach ($pkg in $pkgs) {
          $root = (Get-ItemProperty -LiteralPath $pkg.PSPath -Name 'PackageRootFolder' -ErrorAction SilentlyContinue).PackageRootFolder
          if ($root -match '^[A-Za-z]:[\\/]') {
            foreach ($rel in @('app\Claude.exe', 'Claude.exe')) {
              $cand = Join-Path $root $rel
              if (Test-Path -LiteralPath $cand -PathType Leaf) { return @{ Path = $cand; Index = 0 } }
            }
          }
        }
      }
    }
    '^grok$|^grok_build$|^grok-build$|^grokbuild$|^cursor$|^cursor_agent$|^cursor-agent$' {
      $reg = Find-RegIcon 'Grok Build|Cursor' @('Grok Build.exe', 'Cursor.exe')
      if ($reg) { return $reg }
      foreach ($p in @(
        "$env:LOCALAPPDATA\Programs\Grok Build\Grok Build.exe",
        "$env:LOCALAPPDATA\Grok Build\Grok Build.exe",
        "$env:ProgramFiles\Grok Build\Grok Build.exe",
        "$env:LOCALAPPDATA\Programs\cursor\Cursor.exe",
        "$env:LOCALAPPDATA\Programs\Cursor\Cursor.exe",
        "$env:LOCALAPPDATA\Cursor\Cursor.exe",
        "$env:ProgramFiles\Cursor\Cursor.exe"
      )) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
    }
    '^codebuddy_cn$|^codebuddy-cn$|^codebuddy_cn_cli$|^codebuddy-cn-cli$|^buddycn$' {
      $reg = Find-RegIcon 'CodeBuddy\s*CN' @('CodeBuddy CN.exe')
      if ($reg) { return $reg }
      foreach ($p in @(
        "$env:LOCALAPPDATA\Programs\CodeBuddy CN\CodeBuddy CN.exe",
        "$env:LOCALAPPDATA\Programs\codebuddy-cn\CodeBuddy CN.exe",
        "$env:LOCALAPPDATA\CodeBuddy CN\CodeBuddy CN.exe",
        "$env:ProgramFiles\CodeBuddy CN\CodeBuddy CN.exe"
      )) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
    }
    '^zcode$|^zc$|^z-code$|^z_code$|^zcode_cli$|^zcode-cli$' {
      $reg = Find-RegIcon 'ZCode' @('ZCode.exe')
      if ($reg) { return $reg }
      foreach ($p in @(
        "$env:LOCALAPPDATA\Programs\ZCode\ZCode.exe",
        "$env:LOCALAPPDATA\ZCode\ZCode.exe",
        "$env:ProgramFiles\ZCode\ZCode.exe"
      )) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
    }
    '^qoder$|^qodercli$|^qoder_cli$|^qoder-cli$|^qoderclicn$' {
      $reg = Find-RegIcon 'Qoder' @('Qoder.exe', 'QoderCN.exe')
      if ($reg) { return $reg }
      foreach ($p in @(
        "$env:LOCALAPPDATA\Programs\Qoder\Qoder.exe",
        "$env:LOCALAPPDATA\Qoder\Qoder.exe",
        "$env:ProgramFiles\Qoder\Qoder.exe",
        "$env:LOCALAPPDATA\Programs\QoderCN\QoderCN.exe",
        "$env:LOCALAPPDATA\QoderCN\QoderCN.exe",
        "$env:ProgramFiles\QoderCN\QoderCN.exe"
      )) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
    }
    '^kimi$|^kimi_code$|^kimi-code$|^kimicode$|^kimi_cli$|^kimi-cli$|^moonshot$' {
      $reg = Find-RegIcon 'Kimi' @('Kimi Code.exe', 'Kimi.exe')
      if ($reg) { return $reg }
      foreach ($p in @(
        "$env:LOCALAPPDATA\Programs\Kimi Code\Kimi Code.exe",
        "$env:LOCALAPPDATA\Kimi Code\Kimi Code.exe",
        "$env:ProgramFiles\Kimi Code\Kimi Code.exe",
        "$env:LOCALAPPDATA\Programs\Kimi\Kimi.exe",
        "$env:LOCALAPPDATA\Kimi\Kimi.exe",
        "$env:ProgramFiles\Kimi\Kimi.exe"
      )) {
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) { return @{ Path = $p; Index = 0 } }
      }
    }
  }
  return $null
}

foreach ($key in ($keysRaw -split ',')) {
  if (-not $key) { continue }
  $resolved = Resolve-Source $key
  if (-not $resolved) { continue }
  $src = $resolved.Path
  $idx = [int]$resolved.Index
  $outFile = Join-Path $cacheDir "$key.png"

  if ($src -notmatch '^[A-Za-z]:[\\/]') { continue }
  $srcItem = Get-Item -LiteralPath $src -ErrorAction SilentlyContinue
  $outItem = Get-Item -LiteralPath $outFile -ErrorAction SilentlyContinue
  if ($outItem -and ($outItem.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
  if ($outItem -and $srcItem -and $outItem.Length -gt 0 -and ($outItem.LastWriteTimeUtc -ge $srcItem.LastWriteTimeUtc)) {
    continue
  }

  $h = New-Object IntPtr[] 1
  $id = New-Object uint32[] 1
  $cnt = [FlockIconExtract]::PrivateExtractIconsW($src, $idx, 96, 96, $h, $id, 1, 0)
  $icon = $null
  $ownsHandle = $false
  if ($cnt -gt 0 -and $h[0] -ne [IntPtr]::Zero) {
    $icon = [System.Drawing.Icon]::FromHandle($h[0])
    $ownsHandle = $true
  } else {
    $icon = [System.Drawing.Icon]::ExtractAssociatedIcon($src)
  }
  if (-not $icon) { continue }

  try {
    $bmp = $icon.ToBitmap()
    try {
      $tmp = "$outFile.tmp.$([guid]::NewGuid())"
      $bmp.Save($tmp, [System.Drawing.Imaging.ImageFormat]::Png)
      if (Test-Path -LiteralPath $tmp -PathType Leaf) {
        Move-Item -LiteralPath $tmp -Destination $outFile -Force
      }
    } finally {
      $bmp.Dispose()
    }
  } finally {
    $icon.Dispose()
    if ($ownsHandle -and $h[0] -ne [IntPtr]::Zero) {
      [FlockIconExtract]::DestroyIcon($h[0]) | Out-Null
    }
  }
}
"#;

    let _ = Command::new(updater::windows_powershell())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .env("FLOCK_AVATAR_CACHE_DIR", &cache_dir)
        .env("FLOCK_AVATAR_KEYS", &keys_joined)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status();

    for key in keys {
        let cache_png = cache_dir.join(format!("{key}.png"));
        if let Some(url) = file_to_data_url(&cache_png) {
            out.insert((*key).to_string(), url);
        }
    }
    out
}

#[tauri::command]
async fn get_peer_avatars() -> std::collections::HashMap<String, String> {
    tokio::task::spawn_blocking(|| {
        let home = flock_home_dir();
        let mut map = std::collections::HashMap::new();
        let mut missing_apps = Vec::new();

        for key in [
            "antigravity",
            "dsh",
            "chatgpt",
            "claude",
            "grok",
            "codebuddy_cn",
            "zcode",
            "qoder",
            "kimi",
            "human",
        ] {
            if let Some(url) = resolve_custom_avatar(&home, key) {
                map.insert(key.to_string(), url);
            } else if key != "human" {
                missing_apps.push(key);
            }
        }

        #[cfg(target_os = "macos")]
        {
            for key in missing_apps {
                if let Some(url) = resolve_macos_app_icon(&home, key) {
                    map.insert(key.to_string(), url);
                }
            }
        }

        #[cfg(target_os = "windows")]
        {
            for (k, url) in resolve_windows_app_icons(&home, &missing_apps) {
                map.insert(k, url);
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &missing_apps;
        }

        map
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
fn hide_to_tray(app: AppHandle) -> Result<(), &'static str> {
    hide_main_window(&app)
        .then_some(())
        .ok_or("Cannot hide main window")
}

#[tauri::command]
fn show_console(app: AppHandle) -> Result<(), &'static str> {
    show_main_window(&app)
        .then_some(())
        .ok_or("Cannot restore main window")
}

#[tauri::command]
fn sync_app_preferences(app: AppHandle, theme: String, locale: String) -> Result<(), String> {
    validate_preferences(&theme, &locale)?;
    if let Some(win) = app.get_webview_window("main") {
        let native_theme = match theme.as_str() {
            "light" => Some(tauri::Theme::Light),
            "dark" => Some(tauri::Theme::Dark),
            _ => None,
        };
        let _ = win.set_theme(native_theme);
    }

    if let Some(handles) = app.try_state::<TrayHandles>() {
        if let Ok(mut guard) = handles.locale.lock() {
            *guard = locale;
        }
    }
    update_tray_ui(&app);
    Ok(())
}

fn validate_preferences(theme: &str, locale: &str) -> Result<(), String> {
    if !matches!(theme, "light" | "dark" | "system" | "auto") {
        return Err("Invalid theme".into());
    }
    let language = locale.split(['-', '_']).next().unwrap_or_default();
    if !(2..=8).contains(&language.len())
        || !language.bytes().all(|c| c.is_ascii_alphabetic())
        || locale.len() > 35
        || locale
            .split(['-', '_'])
            .any(|s| s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err("Invalid locale".into());
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
struct OpenInHarnessResult {
    mode: String, // "terminal_session" | "app_activated" | "copied_fallback"
    target: String,
    session_id: Option<String>,
    command: Option<String>,
    message: String,
}

fn shell_single_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "'\\''"))
}

fn normalize_open_kind(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "antigravity" => "antigravity",
        "dsh" | "dsh_desktop" => "dsh_desktop",
        "chatgpt" | "codex" => "chatgpt",
        "claude" | "claude_code" | "claude-code" | "claude_desktop" | "claude-desktop" => "claude",
        "grok" | "grok_build" | "grok-build" | "grokbuild" | "cursor" | "cursor_agent"
        | "cursor-agent" | "agent" => "grok",
        "codebuddy_cn" | "codebuddy-cn" | "codebuddy_cn_cli" | "codebuddy-cn-cli" | "buddycn" => {
            "codebuddy_cn"
        }
        "zcode" | "zc" | "z-code" | "z_code" | "zcode_cli" | "zcode-cli" => "zcode",
        "qoder" | "qodercli" | "qoder_cli" | "qoder-cli" | "qoderclicn" => "qoder",
        "kimi" | "kimi_code" | "kimi-code" | "kimicode" | "kimi_cli" | "kimi-cli" | "moonshot" => {
            "kimi"
        }
        "pi" | "pi_code" | "pi-code" | "pi_agent" | "pi-agent" | "pi_coding_agent"
        | "pi-coding-agent" => "pi",
        _ => "",
    }
}

fn build_cli_resume_command_with_bin_and_home(
    kind: &str,
    cli_bin: Option<&std::path::Path>,
    session_id: Option<&str>,
    workspace_path: Option<&str>,
    _home: Option<&std::path::Path>,
) -> Option<String> {
    let normalized = normalize_open_kind(kind);
    let sid = session_id.map(str::trim).filter(|s| !s.is_empty());

    let bin_cmd = |default_bin: &str| -> String {
        match cli_bin {
            Some(p) => shell_single_quote(&p.to_string_lossy()),
            None => default_bin.to_string(),
        }
    };

    let cmd = match normalized {
        "antigravity" => {
            let bin = bin_cmd("agy");
            match sid {
                Some(id) => format!("{bin} --resume {}", shell_single_quote(id)),
                None => bin,
            }
        }
        "chatgpt" => {
            let bin = bin_cmd("codex");
            match sid {
                Some(id) => format!("{bin} resume {}", shell_single_quote(id)),
                None => bin,
            }
        }
        "claude" => {
            let bin = bin_cmd("claude");
            match sid {
                Some(id) => format!("{bin} --resume {}", shell_single_quote(id)),
                None => bin,
            }
        }
        "grok" => {
            let is_ide_wrapper = cli_bin
                .and_then(|p| p.file_stem())
                .and_then(|s| s.to_str())
                .map(|s| {
                    let lower = s.to_ascii_lowercase();
                    lower == "grok-build" || lower == "cursor"
                })
                .unwrap_or(false);
            let bin = bin_cmd("agent");
            let base = if is_ide_wrapper {
                format!("{bin} agent")
            } else {
                bin
            };
            match sid {
                Some(id) => format!("{base} --resume {}", shell_single_quote(id)),
                None => base,
            }
        }
        "codebuddy_cn" => {
            let bin = bin_cmd("buddycn");
            match sid {
                Some(id) => format!("{bin} --cli -- -r {}", shell_single_quote(id)),
                None => format!("{bin} --cli"),
            }
        }
        "zcode" => {
            if let Some((bin_path, cjs_path)) =
                cli_bin.and_then(|p| resolve_bundled_zcode_cjs_for_exe(p).map(|cjs| (p, cjs)))
            {
                let mut parts = vec![
                    "ELECTRON_RUN_AS_NODE=1".to_string(),
                    shell_single_quote(&bin_path.to_string_lossy()),
                    shell_single_quote(&cjs_path.to_string_lossy()),
                ];
                if let Some(dir) = workspace_path
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .filter(|s| std::path::Path::new(s).is_dir())
                {
                    parts.push("--cwd".to_string());
                    parts.push(shell_single_quote(dir));
                }
                if let Some(id) = sid {
                    parts.push("--resume".to_string());
                    parts.push(shell_single_quote(id));
                }
                parts.join(" ")
            } else {
                let bin = bin_cmd("zcode");
                let mut parts = vec![bin];
                if let Some(dir) = workspace_path
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .filter(|s| std::path::Path::new(s).is_dir())
                {
                    parts.push("--cwd".to_string());
                    parts.push(shell_single_quote(dir));
                }
                if let Some(id) = sid {
                    parts.push("--resume".to_string());
                    parts.push(shell_single_quote(id));
                }
                parts.join(" ")
            }
        }
        "qoder" => {
            let bin = bin_cmd("qoder");
            let mut parts = vec![bin];
            if let Some(dir) = workspace_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .filter(|s| std::path::Path::new(s).is_dir())
            {
                parts.push("-w".to_string());
                parts.push(shell_single_quote(dir));
            }
            if let Some(id) = sid {
                parts.push("-r".to_string());
                parts.push(shell_single_quote(id));
            }
            parts.join(" ")
        }
        "kimi" => {
            // Kimi Code uses `-w` for git worktree, NOT work-dir; working directory is set via trailing `cd <cwd> && ...`
            let bin = bin_cmd("kimi");
            match sid {
                Some(id) => format!("{bin} --session {}", shell_single_quote(id)),
                None => bin,
            }
        }
        "pi" => {
            let bin = bin_cmd("pi");
            match sid {
                Some(id) => format!("{bin} --session-id {}", shell_single_quote(id)),
                None => bin,
            }
        }
        _ => return None,
    };

    let ws = workspace_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|s| std::path::Path::new(s).is_dir());

    match ws {
        Some(dir) => Some(format!("cd {} && {cmd}", shell_single_quote(dir))),
        None => Some(cmd),
    }
}

fn build_cli_resume_command_with_bin(
    kind: &str,
    cli_bin: Option<&std::path::Path>,
    session_id: Option<&str>,
    workspace_path: Option<&str>,
) -> Option<String> {
    let home = user_home_dir_fallback();
    build_cli_resume_command_with_bin_and_home(
        kind,
        cli_bin,
        session_id,
        workspace_path,
        home.as_deref(),
    )
}

#[cfg_attr(not(test), allow(dead_code))]
fn build_cli_resume_command(
    kind: &str,
    session_id: Option<&str>,
    workspace_path: Option<&str>,
) -> Option<String> {
    build_cli_resume_command_with_bin(kind, None, session_id, workspace_path)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn macos_app_bundle_candidates(app_name: &str, home: Option<&std::path::Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::with_capacity(2);
    candidates.push(PathBuf::from("/Applications").join(app_name));
    if let Some(h) = home {
        candidates.push(h.join("Applications").join(app_name));
    }
    candidates
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn find_first_existing_dir(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|p| local_absolute(p) && plain_directory(p))
        .cloned()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn open_gui_macos_with<F>(
    target: &str,
    app_bundle_name: &str,
    url_scheme: Option<&str>,
    candidates: &[PathBuf],
    session_id: Option<String>,
    mut try_open: F,
) -> Result<OpenInHarnessResult, String>
where
    F: FnMut(&[&std::ffi::OsStr]) -> Result<(), String>,
{
    if let Some(app_path) = find_first_existing_dir(candidates) {
        try_open(&[std::ffi::OsStr::new("-a"), app_path.as_os_str()])?;
        return Ok(OpenInHarnessResult {
            mode: "app_activated".to_string(),
            target: target.to_string(),
            session_id,
            command: None,
            message: format!("Activated {target}."),
        });
    }

    // Fall back to LaunchServices lookup or the app's URL scheme
    // for installs outside /Applications and ~/Applications.
    let mut fallback_attempts: Vec<Vec<&str>> = vec![vec!["-a", target]];
    if let Some(scheme) = url_scheme {
        fallback_attempts.push(vec![scheme]);
    }
    for args in fallback_attempts {
        let os_args: Vec<&std::ffi::OsStr> = args.iter().map(std::ffi::OsStr::new).collect();
        if try_open(&os_args).is_ok() {
            return Ok(OpenInHarnessResult {
                mode: "app_activated".to_string(),
                target: target.to_string(),
                session_id,
                command: None,
                message: format!("Activated {target}."),
            });
        }
    }

    Ok(OpenInHarnessResult {
        mode: "copied_fallback".to_string(),
        target: target.to_string(),
        session_id,
        command: None,
        message: format!("{app_bundle_name} was not found; session ID ready to copy."),
    })
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn open_dsh_macos_with<F>(
    candidates: &[PathBuf],
    session_id: Option<String>,
    try_open: F,
) -> Result<OpenInHarnessResult, String>
where
    F: FnMut(&[&std::ffi::OsStr]) -> Result<(), String>,
{
    // DSH Desktop is GUI-only (no default CLI in PATH and no session deep-link route);
    // launching focuses/activates the app without jumping to a specific session tab.
    open_gui_macos_with(
        "DeepSeek Harness",
        "DeepSeek Harness.app",
        Some("dsh://open"),
        candidates,
        session_id,
        try_open,
    )
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn windows_app_exe_candidates(
    kind: &str,
    local_appdata: Option<&std::path::Path>,
    program_files: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    match kind {
        "antigravity" => {
            if let Some(la) = local_appdata {
                candidates.push(la.join("Programs").join("Antigravity").join("Antigravity.exe"));
                candidates.push(la.join("Programs").join("antigravity").join("Antigravity.exe"));
                candidates.push(la.join("Antigravity").join("Antigravity.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("Antigravity").join("Antigravity.exe"));
            }
        }
        "dsh_desktop" => {
            if let Some(la) = local_appdata {
                candidates.push(
                    la.join("Programs")
                        .join("DeepSeek Harness")
                        .join("DeepSeek Harness.exe"),
                );
                candidates.push(la.join("DeepSeek Harness").join("DeepSeek Harness.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("DeepSeek Harness").join("DeepSeek Harness.exe"));
            }
        }
        "chatgpt" => {
            if let Some(la) = local_appdata {
                candidates.push(la.join("Programs").join("ChatGPT").join("ChatGPT.exe"));
                candidates.push(la.join("ChatGPT").join("ChatGPT.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("ChatGPT").join("ChatGPT.exe"));
            }
        }
        "claude" => {
            if let Some(la) = local_appdata {
                candidates.push(la.join("AnthropicClaude").join("Claude.exe"));
                candidates.push(la.join("Programs").join("Claude").join("Claude.exe"));
                candidates.push(la.join("Claude").join("Claude.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("Claude").join("Claude.exe"));
            }
        }
        "grok" => {
            if let Some(la) = local_appdata {
                candidates.push(la.join("Programs").join("Grok Build").join("Grok Build.exe"));
                candidates.push(la.join("Grok Build").join("Grok Build.exe"));
                candidates.push(la.join("Programs").join("cursor").join("Cursor.exe"));
                candidates.push(la.join("Programs").join("Cursor").join("Cursor.exe"));
                candidates.push(la.join("Cursor").join("Cursor.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("Grok Build").join("Grok Build.exe"));
                candidates.push(pf.join("Cursor").join("Cursor.exe"));
            }
        }
        "codebuddy_cn" => {
            if let Some(la) = local_appdata {
                candidates.push(
                    la.join("Programs")
                        .join("CodeBuddy CN")
                        .join("CodeBuddy CN.exe"),
                );
                candidates.push(
                    la.join("Programs")
                        .join("codebuddy-cn")
                        .join("CodeBuddy CN.exe"),
                );
                candidates.push(la.join("CodeBuddy CN").join("CodeBuddy CN.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("CodeBuddy CN").join("CodeBuddy CN.exe"));
            }
        }
        "zcode" => {
            if let Some(la) = local_appdata {
                candidates.push(la.join("Programs").join("ZCode").join("ZCode.exe"));
                candidates.push(la.join("ZCode").join("ZCode.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("ZCode").join("ZCode.exe"));
            }
        }
        "qoder" => {
            if let Some(la) = local_appdata {
                candidates.push(la.join("Programs").join("Qoder").join("Qoder.exe"));
                candidates.push(la.join("Qoder").join("Qoder.exe"));
                candidates.push(la.join("Programs").join("QoderCN").join("QoderCN.exe"));
                candidates.push(la.join("QoderCN").join("QoderCN.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("Qoder").join("Qoder.exe"));
                candidates.push(pf.join("QoderCN").join("QoderCN.exe"));
            }
        }
        "kimi" => {
            if let Some(la) = local_appdata {
                candidates.push(la.join("Programs").join("Kimi Code").join("Kimi Code.exe"));
                candidates.push(la.join("Kimi Code").join("Kimi Code.exe"));
                candidates.push(la.join("Programs").join("Kimi").join("Kimi.exe"));
                candidates.push(la.join("Kimi").join("Kimi.exe"));
            }
            if let Some(pf) = program_files {
                candidates.push(pf.join("Kimi Code").join("Kimi Code.exe"));
                candidates.push(pf.join("Kimi").join("Kimi.exe"));
            }
        }
        _ => {}
    }
    candidates
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn find_first_existing_file(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|p| local_absolute(p) && p.parent().is_some_and(binary_directory) && regular_file(p))
        .cloned()
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn cli_binary_search_dirs(
    windows_mode: bool,
    path_var: Option<&std::ffi::OsStr>,
    home: Option<&std::path::Path>,
    local_appdata: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if !windows_mode {
        dirs.push(PathBuf::from(
            "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin",
        ));
        if let Some(h) = home {
            dirs.push(
                h.join("Applications")
                    .join("ChatGPT.app")
                    .join("Contents")
                    .join("Resources")
                    .join("codex-cli")
                    .join("bin"),
            );
        }
        dirs.push(PathBuf::from("/Applications/Codex.app/Contents/Resources"));
        if let Some(h) = home {
            dirs.push(
                h.join("Applications")
                    .join("Codex.app")
                    .join("Contents")
                    .join("Resources"),
            );
        }
    }
    if let Some(p) = path_var {
        dirs.extend(std::env::split_paths(p).filter(|d| local_absolute(d)));
    }
    if windows_mode {
        if let Some(h) = home {
            dirs.push(h.join(".local").join("bin"));
            dirs.push(h.join(".codebuddy").join("bin"));
            dirs.push(h.join(".zcode").join("bin"));
            dirs.push(h.join(".qoder").join("entry"));
            dirs.push(h.join(".qoder").join("bin"));
            dirs.push(h.join(".kimi-code").join("bin"));
            dirs.push(h.join(".pi").join("agent").join("bin"));
            dirs.push(h.join(".cursor").join("bin"));
            dirs.push(h.join(".antigravity").join("antigravity").join("bin"));
            dirs.push(h.join(".claude").join("local"));
            dirs.push(h.join(".volta").join("bin"));
            dirs.push(h.join(".bun").join("bin"));
            dirs.push(h.join("AppData").join("Roaming").join("npm"));
        }
        if let Some(la) = local_appdata {
            dirs.push(la.join("Programs").join("Antigravity").join("bin"));
            dirs.push(la.join("Programs").join("antigravity").join("bin"));
            dirs.push(la.join("Antigravity").join("bin"));
            dirs.push(la.join("Programs").join("ChatGPT"));
            dirs.push(la.join("Programs").join("claude-code"));
            dirs.push(la.join("AnthropicClaude"));
            dirs.push(
                la.join("Programs")
                    .join("Grok Build")
                    .join("resources")
                    .join("app")
                    .join("bin"),
            );
            dirs.push(
                la.join("Programs")
                    .join("cursor")
                    .join("resources")
                    .join("app")
                    .join("bin"),
            );
            dirs.push(la.join("Microsoft").join("WindowsApps"));
        }
    } else {
        if let Some(h) = home {
            dirs.push(h.join(".local").join("bin"));
            dirs.push(h.join(".codebuddy").join("bin"));
            dirs.push(h.join(".zcode").join("bin"));
            dirs.push(h.join(".qoder").join("entry"));
            dirs.push(h.join(".qoder").join("bin"));
            dirs.push(h.join(".kimi-code").join("bin"));
            dirs.push(h.join(".pi").join("agent").join("bin"));
            dirs.push(h.join(".cursor").join("bin"));
            dirs.push(h.join(".antigravity").join("antigravity").join("bin"));
            dirs.push(h.join(".claude").join("local"));
            dirs.push(h.join(".npm-global").join("bin"));
            dirs.push(h.join(".volta").join("bin"));
            dirs.push(h.join(".cargo").join("bin"));
            dirs.push(h.join(".bun").join("bin"));
        }
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from(
            "/Applications/Grok Build.app/Contents/Resources/app/bin",
        ));
        if let Some(h) = home {
            dirs.push(
                h.join("Applications")
                    .join("Grok Build.app")
                    .join("Contents")
                    .join("Resources")
                    .join("app")
                    .join("bin"),
            );
        }
        dirs.push(PathBuf::from(
            "/Applications/Cursor.app/Contents/Resources/app/bin",
        ));
        if let Some(h) = home {
            dirs.push(
                h.join("Applications")
                    .join("Cursor.app")
                    .join("Contents")
                    .join("Resources")
                    .join("app")
                    .join("bin"),
            );
        }
    }
    dirs
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
fn find_cli_binary_in_dirs(
    bin_name: &str,
    dirs: &[PathBuf],
    windows_mode: bool,
) -> Option<PathBuf> {
    let exts: &[&str] = if windows_mode {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    for dir in dirs {
        for ext in exts {
            let candidate = if ext.is_empty() {
                dir.join(bin_name)
            } else {
                dir.join(format!("{bin_name}{ext}"))
            };
            if local_absolute(&candidate) && plain_directory(dir) && regular_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn find_cli_binary(bin_name: &str) -> Option<PathBuf> {
    let home = user_home_dir_fallback();
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let path_var = std::env::var_os("PATH");
    let dirs = cli_binary_search_dirs(
        cfg!(windows),
        path_var.as_deref(),
        home.as_deref(),
        local_appdata.as_deref(),
    );
    find_cli_binary_in_dirs(bin_name, &dirs, cfg!(windows))
}

fn resolve_bundled_zcode_cjs_for_exe(exe_path: &std::path::Path) -> Option<PathBuf> {
    let parent = exe_path.parent()?;
    if parent.file_name().and_then(|n| n.to_str()) == Some("MacOS") {
        if let Some(contents) = parent.parent() {
            // macOS: <app>/Contents/MacOS/ZCode -> <app>/Contents/Resources/glm/zcode.cjs
            let macos_cjs = contents.join("Resources").join("glm").join("zcode.cjs");
            if regular_file(&macos_cjs) {
                return Some(macos_cjs);
            }
            // macOS Helper: <app>/Contents/Frameworks/ZCode Helper.app/Contents/MacOS/ZCode Helper
            if let Some(helper_app) = contents.parent() {
                if let Some(frameworks) = helper_app.parent() {
                    if frameworks.file_name().and_then(|n| n.to_str()) == Some("Frameworks") {
                        if let Some(outer_contents) = frameworks.parent() {
                            let helper_cjs = outer_contents
                                .join("Resources")
                                .join("glm")
                                .join("zcode.cjs");
                            if regular_file(&helper_cjs) {
                                return Some(helper_cjs);
                            }
                        }
                    }
                }
            }
        }
    }
    // Windows: <dir>/ZCode.exe -> <dir>/resources/glm/zcode.cjs
    let win_cjs = parent.join("resources").join("glm").join("zcode.cjs");
    if regular_file(&win_cjs) {
        return Some(win_cjs);
    }
    None
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn find_bundled_zcode_binary() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let home = user_home_dir_fallback();
        for app in macos_app_bundle_candidates("ZCode.app", home.as_deref()) {
            let helper = app
                .join("Contents")
                .join("Frameworks")
                .join("ZCode Helper.app")
                .join("Contents")
                .join("MacOS")
                .join("ZCode Helper");
            if allowed_binary(&helper, &["ZCode Helper"])
                && resolve_bundled_zcode_cjs_for_exe(&helper).is_some()
            {
                return Some(helper);
            }
            let exe = app.join("Contents").join("MacOS").join("ZCode");
            if allowed_binary(&exe, &["ZCode"]) && resolve_bundled_zcode_cjs_for_exe(&exe).is_some()
            {
                return Some(exe);
            }
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
        for exe in windows_app_exe_candidates("zcode", local_appdata.as_deref(), pf.as_deref()) {
            if allowed_binary(&exe, &["ZCode.exe"])
                && resolve_bundled_zcode_cjs_for_exe(&exe).is_some()
            {
                return Some(exe);
            }
        }
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn resolve_cli_binary_for_kind(kind: &str) -> Option<PathBuf> {
    match normalize_open_kind(kind) {
        "antigravity" => find_cli_binary("agy"),
        "chatgpt" => find_cli_binary("codex").or_else(|| find_cli_binary("chatgpt")),
        "claude" => find_cli_binary("claude"),
        "grok" => find_cli_binary("agent")
            .or_else(|| find_cli_binary("cursor-agent"))
            .or_else(|| find_cli_binary("grok-build")),
        "codebuddy_cn" => find_cli_binary("buddycn"),
        "zcode" => find_cli_binary("zcode")
            .or_else(|| find_cli_binary("zc"))
            .or_else(find_bundled_zcode_binary),
        "qoder" => std::env::var_os("QODERCLI_PATH")
            .map(PathBuf::from)
            .filter(|p| {
                allowed_binary(
                    p,
                    &[
                        "qoder",
                        "qodercli",
                        "qoderclicn",
                        "qoder.exe",
                        "qodercli.exe",
                        "qoderclicn.exe",
                    ],
                )
            })
            .or_else(|| find_cli_binary("qoder"))
            .or_else(|| find_cli_binary("qodercli"))
            .or_else(|| find_cli_binary("qoderclicn")),
        "kimi" => find_cli_binary("kimi"),
        "pi" => find_cli_binary("pi"),
        _ => None,
    }
}

fn normalize_dispatch_preference(raw: Option<&str>) -> &str {
    match raw.map(str::trim).unwrap_or("") {
        "cli_only" => "cli_only",
        "app_only" => "app_only",
        _ => "app_first",
    }
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.starts_with(['-', '.'])
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b))
}

fn validate_workspace(raw: &str) -> Result<(), String> {
    let path = Path::new(raw);
    if raw.len() > 4096 || raw.trim() != raw || !local_absolute(path) || !plain_directory_tree(path)
    {
        return Err("Invalid local workspace directory".into());
    }
    Ok(())
}

#[tauri::command]
async fn open_in_harness(
    harness_kind: String,
    session_id: Option<String>,
    workspace_path: Option<String>,
    dispatch_preference: Option<String>,
) -> Result<OpenInHarnessResult, String> {
    if harness_kind.len() > 64
        || harness_kind.chars().any(char::is_control)
        || normalize_open_kind(&harness_kind).is_empty()
    {
        return Err("Unsupported harness".into());
    }
    if !matches!(
        dispatch_preference.as_deref(),
        None | Some("app_first" | "app_only" | "cli_only")
    ) {
        return Err("Invalid dispatch preference".into());
    }
    let session_id = session_id.filter(|s| !s.is_empty());
    if session_id.as_deref().is_some_and(|s| !valid_session_id(s)) {
        return Err("Invalid session ID".into());
    }
    let workspace_path = workspace_path.filter(|p| !p.is_empty());
    tokio::task::spawn_blocking(move || {
        if let Some(path) = &workspace_path {
            validate_workspace(path)?;
        }
        open_harness_platform(
            harness_kind,
            session_id,
            workspace_path,
            dispatch_preference,
        )
    })
    .await
    .map_err(|_| "Harness launch task failed".to_string())?
}

fn resolve_deep_link_url(kind: &str, session_id: Option<&str>) -> Option<String> {
    let normalized = normalize_open_kind(kind);
    if normalized == "codebuddy_cn" {
        return Some("codebuddycn://".to_string());
    }
    if normalized == "zcode" {
        return Some("zcode://".to_string());
    }
    if normalized == "qoder" {
        return Some("qoder://".to_string());
    }
    let sid = session_id.filter(|s| valid_session_id(s))?;
    match normalized {
        "chatgpt" => Some(format!("codex://threads/{sid}")),
        "claude" => Some(format!("claude://resume?session={sid}")),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn open_cli_in_macos_terminal(
    kind: &str,
    cli_bin: Option<PathBuf>,
    session_id: Option<String>,
    workspace_path: Option<String>,
) -> Result<OpenInHarnessResult, String> {
    let cmd = build_cli_resume_command_with_bin(
        kind,
        cli_bin.as_deref(),
        session_id.as_deref(),
        workspace_path.as_deref(),
    )
    .ok_or_else(|| format!("Failed to build resume command for {kind}"))?;

    let use_iterm = Command::new("/usr/bin/pgrep")
        .args(["-xq", "iTerm2"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    let (term_name, script_args): (&str, &[&str]) = if use_iterm {
        (
            "iTerm",
            &[
                "-e",
                "on run argv",
                "-e",
                "tell application \"iTerm\"",
                "-e",
                "activate",
                "-e",
                "create window with default profile command (item 1 of argv)",
                "-e",
                "end tell",
                "-e",
                "end run",
                "--",
            ],
        )
    } else {
        (
            "Terminal",
            &[
                "-e",
                "on run argv",
                "-e",
                "tell application \"Terminal\"",
                "-e",
                "activate",
                "-e",
                "do script (item 1 of argv)",
                "-e",
                "end tell",
                "-e",
                "end run",
                "--",
            ],
        )
    };

    let output = Command::new("/usr/bin/osascript")
        .args(script_args)
        .arg(&cmd)
        .stdin(Stdio::null())
        .output();

    match output {
        Ok(out) if out.status.success() => Ok(OpenInHarnessResult {
            mode: "terminal_session".to_string(),
            target: term_name.to_string(),
            session_id,
            command: Some(cmd),
            message: format!("Opened {kind} session in {term_name}."),
        }),
        Ok(out) => {
            let detail = out.status;
            Ok(OpenInHarnessResult {
                mode: "copied_fallback".to_string(),
                target: term_name.to_string(),
                session_id,
                command: Some(cmd),
                message: format!(
                    "Could not open {term_name} ({detail}); command ready to copy."
                ),
            })
        }
        Err(e) => Ok(OpenInHarnessResult {
            mode: "copied_fallback".to_string(),
            target: term_name.to_string(),
            session_id,
            command: Some(cmd),
            message: format!(
                "Could not run osascript for {term_name} ({:?}). Command ready to copy.",
                e.kind()
            ),
        }),
    }
}

#[cfg(target_os = "macos")]
fn try_open_macos_app_bundle(
    target: &str,
    app_name: &str,
    home: Option<&std::path::Path>,
    session_id: &Option<String>,
) -> Result<Option<OpenInHarnessResult>, String> {
    let candidates = macos_app_bundle_candidates(app_name, home);
    let Some(app_path) = find_first_existing_dir(&candidates) else {
        return Ok(None);
    };
    let output = Command::new("/usr/bin/open")
        .arg("-a")
        .arg(&app_path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Failed to launch {target} ({:?})", e.kind()))?;
    if !output.status.success() {
        return Err(format!("Failed to open {target} ({})", output.status));
    }
    Ok(Some(OpenInHarnessResult {
        mode: "app_activated".to_string(),
        target: target.to_string(),
        session_id: session_id.clone(),
        command: None,
        message: format!("Activated {target}."),
    }))
}

#[cfg(target_os = "macos")]
fn run_macos_open(target: &str, args: &[&std::ffi::OsStr]) -> Result<(), String> {
    let output = Command::new("/usr/bin/open")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Failed to launch {target} ({:?})", e.kind()))?;
    if !output.status.success() {
        return Err(format!("Failed to open {target} ({})", output.status));
    }
    Ok(())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn open_dual_mode_macos_with<F, G>(
    kind: &str,
    target: &str,
    deep_link_message: &str,
    not_found_message: &str,
    app_candidates: &[PathBuf],
    cli_bin: Option<PathBuf>,
    dispatch_preference: Option<&str>,
    session_id: Option<String>,
    workspace_path: Option<String>,
    mut try_open: F,
    mut open_cli: G,
) -> Result<OpenInHarnessResult, String>
where
    F: FnMut(&[&std::ffi::OsStr]) -> Result<(), String>,
    G: FnMut(Option<PathBuf>, Option<String>, Option<String>) -> Result<OpenInHarnessResult, String>,
{
    let pref = normalize_dispatch_preference(dispatch_preference);
    let force_cli = pref == "cli_only";
    let force_app = pref == "app_only";

    if !force_cli {
        if let Some(app_path) = find_first_existing_dir(app_candidates) {
            if let Some(deep_link) = resolve_deep_link_url(kind, session_id.as_deref()) {
                if try_open(&[std::ffi::OsStr::new(&deep_link)]).is_ok() {
                    return Ok(OpenInHarnessResult {
                        mode: "app_activated".to_string(),
                        target: target.to_string(),
                        session_id,
                        command: None,
                        message: deep_link_message.to_string(),
                    });
                }
            }
            try_open(&[std::ffi::OsStr::new("-a"), app_path.as_os_str()])?;
            return Ok(OpenInHarnessResult {
                mode: "app_activated".to_string(),
                target: target.to_string(),
                session_id,
                command: None,
                message: format!("Activated {target}."),
            });
        }
    }

    if !force_app {
        if let Some(bin) = cli_bin {
            return open_cli(Some(bin), session_id, workspace_path);
        }
    }

    let command = build_cli_resume_command_with_bin(
        kind,
        None,
        session_id.as_deref(),
        workspace_path.as_deref(),
    );
    Ok(OpenInHarnessResult {
        mode: "copied_fallback".to_string(),
        target: target.to_string(),
        session_id,
        command,
        message: not_found_message.to_string(),
    })
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn open_chatgpt_macos_with<F, G>(
    app_candidates: &[PathBuf],
    cli_bin: Option<PathBuf>,
    dispatch_preference: Option<&str>,
    session_id: Option<String>,
    workspace_path: Option<String>,
    try_open: F,
    open_cli: G,
) -> Result<OpenInHarnessResult, String>
where
    F: FnMut(&[&std::ffi::OsStr]) -> Result<(), String>,
    G: FnMut(Option<PathBuf>, Option<String>, Option<String>) -> Result<OpenInHarnessResult, String>,
{
    open_dual_mode_macos_with(
        "chatgpt",
        "ChatGPT",
        "Opened thread in ChatGPT.",
        "ChatGPT.app and codex CLI were not found; resume command ready to copy.",
        app_candidates,
        cli_bin,
        dispatch_preference,
        session_id,
        workspace_path,
        try_open,
        open_cli,
    )
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn open_claude_macos_with<F, G>(
    app_candidates: &[PathBuf],
    cli_bin: Option<PathBuf>,
    dispatch_preference: Option<&str>,
    session_id: Option<String>,
    workspace_path: Option<String>,
    try_open: F,
    open_cli: G,
) -> Result<OpenInHarnessResult, String>
where
    F: FnMut(&[&std::ffi::OsStr]) -> Result<(), String>,
    G: FnMut(Option<PathBuf>, Option<String>, Option<String>) -> Result<OpenInHarnessResult, String>,
{
    open_dual_mode_macos_with(
        "claude",
        "Claude",
        "Opened session in Claude.",
        "Claude.app and claude CLI were not found; resume command ready to copy.",
        app_candidates,
        cli_bin,
        dispatch_preference,
        session_id,
        workspace_path,
        try_open,
        open_cli,
    )
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn open_grok_macos_with<F, G>(
    app_candidates: &[PathBuf],
    cli_bin: Option<PathBuf>,
    dispatch_preference: Option<&str>,
    session_id: Option<String>,
    workspace_path: Option<String>,
    try_open: F,
    open_cli: G,
) -> Result<OpenInHarnessResult, String>
where
    F: FnMut(&[&std::ffi::OsStr]) -> Result<(), String>,
    G: FnMut(Option<PathBuf>, Option<String>, Option<String>) -> Result<OpenInHarnessResult, String>,
{
    open_dual_mode_macos_with(
        "grok",
        "Grok Build",
        "Opened session in Grok Build.",
        "Grok Build.app (Cursor.app) and agent CLI were not found; resume command ready to copy.",
        app_candidates,
        cli_bin,
        dispatch_preference,
        session_id,
        workspace_path,
        try_open,
        open_cli,
    )
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn buddy_macos_spec(
    kind: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    match kind {
        "codebuddy_cn" => Some((
            "CodeBuddy CN",
            "CodeBuddy CN.app",
            "Opened session in CodeBuddy CN.",
            "CodeBuddy CN.app and buddycn CLI were not found; resume command ready to copy.",
        )),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn open_harness_platform(
    harness_kind: String,
    session_id: Option<String>,
    workspace_path: Option<String>,
    dispatch_preference: Option<String>,
) -> Result<OpenInHarnessResult, String> {
    let session_id = session_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let workspace_path = workspace_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let kind = normalize_open_kind(&harness_kind);
    let pref = normalize_dispatch_preference(dispatch_preference.as_deref());
    let force_cli = pref == "cli_only";
    let force_app = pref == "app_only";
    let home = user_home_dir_fallback();

    match kind {
        "antigravity" => {
            let target = "Antigravity";
            if !force_cli {
                if let Some(res) =
                    try_open_macos_app_bundle(target, "Antigravity.app", home.as_deref(), &session_id)?
                {
                    return Ok(res);
                }
            }

            if !force_app {
                if let Some(bin) = resolve_cli_binary_for_kind("antigravity") {
                    return open_cli_in_macos_terminal(kind, Some(bin), session_id, workspace_path);
                }
            }

            let command =
                build_cli_resume_command(kind, session_id.as_deref(), workspace_path.as_deref());
            Ok(OpenInHarnessResult {
                mode: "copied_fallback".to_string(),
                target: target.to_string(),
                session_id,
                command,
                message: "Antigravity.app and agy CLI were not found; resume command ready to copy."
                    .to_string(),
            })
        }
        "dsh_desktop" => {
            if force_cli {
                return Err("DeepSeek Harness only supports GUI launch".into());
            }
            let target = "DeepSeek Harness";
            let candidates =
                macos_app_bundle_candidates("DeepSeek Harness.app", home.as_deref());
            open_dsh_macos_with(&candidates, session_id, |args| run_macos_open(target, args))
        }
        "chatgpt" => {
            let mut app_candidates = macos_app_bundle_candidates("ChatGPT.app", home.as_deref());
            app_candidates.extend(macos_app_bundle_candidates("Codex.app", home.as_deref()));
            let cli_bin = resolve_cli_binary_for_kind("chatgpt");
            open_chatgpt_macos_with(
                &app_candidates,
                cli_bin,
                dispatch_preference.as_deref(),
                session_id,
                workspace_path,
                |args| run_macos_open("ChatGPT", args),
                |bin, sid, ws| open_cli_in_macos_terminal(kind, bin, sid, ws),
            )
        }
        "claude" => {
            let app_candidates = macos_app_bundle_candidates("Claude.app", home.as_deref());
            let cli_bin = resolve_cli_binary_for_kind("claude");
            open_claude_macos_with(
                &app_candidates,
                cli_bin,
                dispatch_preference.as_deref(),
                session_id,
                workspace_path,
                |args| run_macos_open("Claude", args),
                |bin, sid, ws| open_cli_in_macos_terminal(kind, bin, sid, ws),
            )
        }
        "grok" => {
            let mut app_candidates = macos_app_bundle_candidates("Grok Build.app", home.as_deref());
            app_candidates.extend(macos_app_bundle_candidates("Cursor.app", home.as_deref()));
            let cli_bin = resolve_cli_binary_for_kind("grok");
            open_grok_macos_with(
                &app_candidates,
                cli_bin,
                dispatch_preference.as_deref(),
                session_id,
                workspace_path,
                |args| run_macos_open("Grok Build", args),
                |bin, sid, ws| open_cli_in_macos_terminal(kind, bin, sid, ws),
            )
        }
        "codebuddy_cn" => {
            let (target, app_bundle, deep_link_msg, not_found_msg) =
                buddy_macos_spec(kind).expect("buddy kind spec");
            let app_candidates = macos_app_bundle_candidates(app_bundle, home.as_deref());
            let cli_bin = resolve_cli_binary_for_kind(kind);
            open_dual_mode_macos_with(
                kind,
                target,
                deep_link_msg,
                not_found_msg,
                &app_candidates,
                cli_bin,
                dispatch_preference.as_deref(),
                session_id,
                workspace_path,
                |args| run_macos_open(target, args),
                |bin, sid, ws| open_cli_in_macos_terminal(kind, bin, sid, ws),
            )
        }
        "zcode" => {
            let app_candidates = macos_app_bundle_candidates("ZCode.app", home.as_deref());
            let cli_bin = resolve_cli_binary_for_kind(kind);
            open_dual_mode_macos_with(
                kind,
                "ZCode",
                "Opened session in ZCode.",
                "ZCode.app and zcode CLI were not found; resume command ready to copy.",
                &app_candidates,
                cli_bin,
                dispatch_preference.as_deref(),
                session_id,
                workspace_path,
                |args| run_macos_open("ZCode", args),
                |bin, sid, ws| open_cli_in_macos_terminal(kind, bin, sid, ws),
            )
        }
        "qoder" => {
            let mut app_candidates = macos_app_bundle_candidates("Qoder.app", home.as_deref());
            app_candidates.extend(macos_app_bundle_candidates("QoderCN.app", home.as_deref()));
            let cli_bin = resolve_cli_binary_for_kind(kind);
            open_dual_mode_macos_with(
                kind,
                "Qoder",
                "Opened session in Qoder.",
                "Qoder.app and qoder CLI were not found; resume command ready to copy.",
                &app_candidates,
                cli_bin,
                dispatch_preference.as_deref(),
                session_id,
                workspace_path,
                |args| run_macos_open("Qoder", args),
                |bin, sid, ws| open_cli_in_macos_terminal(kind, bin, sid, ws),
            )
        }
        "kimi" => {
            let mut app_candidates = macos_app_bundle_candidates("Kimi Code.app", home.as_deref());
            app_candidates.extend(macos_app_bundle_candidates("Kimi.app", home.as_deref()));
            let cli_bin = resolve_cli_binary_for_kind(kind);
            open_dual_mode_macos_with(
                kind,
                "Kimi Code",
                "Opened session in Kimi Code.",
                "Kimi Code.app and kimi CLI were not found; resume command ready to copy.",
                &app_candidates,
                cli_bin,
                dispatch_preference.as_deref(),
                session_id,
                workspace_path,
                |args| run_macos_open("Kimi Code", args),
                |bin, sid, ws| open_cli_in_macos_terminal(kind, bin, sid, ws),
            )
        }
        "pi" => {
            let cli_bin = resolve_cli_binary_for_kind(kind);
            open_dual_mode_macos_with(
                kind,
                "Pi",
                "Opened session in Pi.",
                "pi CLI was not found; resume command ready to copy.",
                &[],
                cli_bin,
                dispatch_preference.as_deref(),
                session_id,
                workspace_path,
                |args| run_macos_open("Pi", args),
                |bin, sid, ws| open_cli_in_macos_terminal(kind, bin, sid, ws),
            )
        }
        _ => Ok(OpenInHarnessResult {
            mode: "copied_fallback".to_string(),
            target: harness_kind.trim().to_string(),
            session_id,
            command: None,
            message: "Unsupported or remote harness; session ID ready to copy.".to_string(),
        }),
    }
}

#[cfg(target_os = "windows")]
fn find_windows_uninstall_registry_exe(pattern: &str, exe_names: &[&str]) -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;

    let exe_joined = exe_names.join(",");
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$pattern = $env:FLOCK_REG_PATTERN
$exeNames = ($env:FLOCK_REG_EXES -split ',') | Where-Object { $_ }
if (-not $pattern -or -not $exeNames) { exit 0 }

foreach ($rp in @(
  'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
)) {
  $items = Get-ItemProperty -Path $rp -ErrorAction SilentlyContinue
  foreach ($item in $items) {
    $dn = [string]$item.DisplayName
    if (-not $dn -or ($dn -notmatch $pattern)) { continue }
    $loc = ([string]$item.InstallLocation).Trim().Trim('"', "'").Trim()
    if ($loc -match '^[A-Za-z]:[\\/]') {
      foreach ($exe in $exeNames) {
        $cand = Join-Path $loc $exe
        if (Test-Path -LiteralPath $cand -PathType Leaf) {
          Write-Output $cand
          exit 0
        }
      }
    }
    $icon = [string]$item.DisplayIcon
    if ($icon) {
      $p = $icon.Trim()
      $comma = $p.LastIndexOf(',')
      if ($comma -gt 0) {
        $rhs = $p.Substring($comma + 1).Trim()
        $parsed = 0
        if ([int]::TryParse($rhs, [ref]$parsed)) {
          $p = $p.Substring(0, $comma)
        }
      }
      $p = $p.Trim().Trim('"', "'").Trim()
      if ($p -match '^[A-Za-z]:[\\/]' -and ($exeNames -contains [IO.Path]::GetFileName($p)) -and (Test-Path -LiteralPath $p -PathType Leaf)) {
        Write-Output $p
        exit 0
      }
    }
  }
}
"#;

    let output = Command::new(updater::windows_powershell())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .env("FLOCK_REG_PATTERN", pattern)
        .env("FLOCK_REG_EXES", &exe_joined)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }
    let found = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(PathBuf::from)?;
    allowed_binary(&found, exe_names).then_some(found)
}

#[cfg(target_os = "windows")]
fn find_windows_msix_app_exe(pkg_patterns: &[&str], rel_exes: &[&str]) -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;

    let patterns_joined = pkg_patterns.join(",");
    let rels_joined = rel_exes.join(",");
    let script = r#"
$ErrorActionPreference = 'SilentlyContinue'
$patterns = ($env:FLOCK_MSIX_PATTERNS -split ',') | Where-Object { $_ }
$rels = ($env:FLOCK_MSIX_RELS -split ',') | Where-Object { $_ }
if (-not $patterns -or -not $rels) { exit 0 }

$pkgReg = 'Registry::HKEY_CURRENT_USER\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages'
if (-not (Test-Path -LiteralPath $pkgReg)) { exit 0 }

$pkgs = Get-ChildItem -LiteralPath $pkgReg -ErrorAction SilentlyContinue | Where-Object {
  $name = $_.PSChildName
  foreach ($pat in $patterns) {
    if ($name -like $pat) { return $true }
  }
  return $false
} | Sort-Object -Descending -Property @{ Expression = {
  if ($_.PSChildName -match '_(\d+(?:\.\d+)+)_') {
    try { [version]$Matches[1] } catch { [version]'0.0' }
  } else {
    [version]'0.0'
  }
} }, @{ Expression = { $_.PSChildName } }

foreach ($pkg in $pkgs) {
  $root = (Get-ItemProperty -LiteralPath $pkg.PSPath -Name 'PackageRootFolder' -ErrorAction SilentlyContinue).PackageRootFolder
  if ($root -notmatch '^[A-Za-z]:[\\/]') { continue }
  foreach ($rel in $rels) {
    $cand = Join-Path $root $rel
    if (Test-Path -LiteralPath $cand -PathType Leaf) {
      Write-Output $cand
      exit 0
    }
  }
}
"#;

    let output = Command::new(updater::windows_powershell())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .env("FLOCK_MSIX_PATTERNS", &patterns_joined)
        .env("FLOCK_MSIX_RELS", &rels_joined)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }
    let found = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(PathBuf::from)?;
    let names: Vec<_> = rel_exes
        .iter()
        .filter_map(|p| Path::new(p).file_name()?.to_str())
        .collect();
    allowed_binary(&found, &names).then_some(found)
}

#[cfg(target_os = "windows")]
fn resolve_windows_app_exe(kind: &str) -> Option<PathBuf> {
    let local_appdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let program_files = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let candidates =
        windows_app_exe_candidates(kind, local_appdata.as_deref(), program_files.as_deref());
    if let Some(found) = find_first_existing_file(&candidates) {
        return Some(found);
    }
    match kind {
        "antigravity" => find_windows_uninstall_registry_exe("Antigravity", &["Antigravity.exe"]),
        "dsh_desktop" => {
            find_windows_uninstall_registry_exe("DeepSeek Harness", &["DeepSeek Harness.exe"])
        }
        "chatgpt" => {
            find_windows_uninstall_registry_exe("ChatGPT|Codex", &["ChatGPT.exe", "Codex.exe"])
        }
        "claude" => find_windows_uninstall_registry_exe("^Claude", &["Claude.exe"])
            .or_else(|| {
                find_windows_msix_app_exe(
                    &["Claude_*", "Anthropic*Claude*"],
                    &[r"app\Claude.exe", "Claude.exe"],
                )
            }),
        "grok" => find_windows_uninstall_registry_exe(
            "Grok Build|Cursor",
            &["Grok Build.exe", "Cursor.exe"],
        ),
        "codebuddy_cn" => {
            find_windows_uninstall_registry_exe(r"CodeBuddy\s*CN", &["CodeBuddy CN.exe"])
        }
        "zcode" => find_windows_uninstall_registry_exe("^ZCode", &["ZCode.exe"]),
        "qoder" => find_windows_uninstall_registry_exe("^Qoder", &["Qoder.exe", "QoderCN.exe"]),
        "kimi" => find_windows_uninstall_registry_exe("^Kimi", &["Kimi Code.exe", "Kimi.exe"]),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn open_harness_platform(
    harness_kind: String,
    session_id: Option<String>,
    workspace_path: Option<String>,
    dispatch_preference: Option<String>,
) -> Result<OpenInHarnessResult, String> {
    let session_id = session_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let workspace_path = workspace_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let kind = normalize_open_kind(&harness_kind);
    let pref = normalize_dispatch_preference(dispatch_preference.as_deref());
    let force_cli = pref == "cli_only";
    let _ = resolve_deep_link_url(kind, session_id.as_deref());

    match kind {
        "antigravity" | "dsh_desktop" | "chatgpt" | "claude" | "grok" | "codebuddy_cn"
        | "zcode" | "qoder" | "kimi" | "pi" => {
            let target = match kind {
                "antigravity" => "Antigravity",
                "chatgpt" => "ChatGPT",
                "claude" => "Claude",
                "grok" => "Grok Build",
                "codebuddy_cn" => "CodeBuddy CN",
                "zcode" => "ZCode",
                "qoder" => "Qoder",
                "kimi" => "Kimi Code",
                "pi" => "Pi",
                _ => "DeepSeek Harness",
            };
            if !force_cli {
                if let Some(exe_path) = resolve_windows_app_exe(kind) {
                    Command::new(&exe_path)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .map_err(|e| format!("Failed to launch {target} ({:?})", e.kind()))?;
                    return Ok(OpenInHarnessResult {
                        mode: "app_activated".to_string(),
                        target: target.to_string(),
                        session_id,
                        command: None,
                        message: format!("Activated {target}."),
                    });
                }
            }

            if pref == "app_only" {
                return Err(format!("{target} desktop app was not found."));
            }
            let cli_bin = resolve_cli_binary_for_kind(kind);
            let command = build_cli_resume_command_with_bin(
                kind,
                cli_bin.as_deref(),
                session_id.as_deref(),
                workspace_path.as_deref(),
            );
            let message = if kind == "antigravity" && cli_bin.is_some() {
                "Antigravity desktop app was not found; agy CLI resume command ready to copy."
                    .to_string()
            } else if kind == "chatgpt" && cli_bin.is_some() {
                "Codex CLI resume command ready to copy.".to_string()
            } else if kind == "claude" && cli_bin.is_some() {
                "Claude CLI resume command ready to copy.".to_string()
            } else if kind == "grok" && cli_bin.is_some() {
                "Grok Build (Cursor) CLI resume command ready to copy.".to_string()
            } else if kind == "codebuddy_cn" && cli_bin.is_some() {
                "CodeBuddy CN CLI resume command ready to copy.".to_string()
            } else if kind == "zcode" && cli_bin.is_some() {
                "ZCode CLI resume command ready to copy.".to_string()
            } else if kind == "qoder" && cli_bin.is_some() {
                "Qoder CLI resume command ready to copy.".to_string()
            } else if kind == "kimi" && cli_bin.is_some() {
                "Kimi Code CLI resume command ready to copy.".to_string()
            } else if kind == "pi" && cli_bin.is_some() {
                "Pi CLI resume command ready to copy.".to_string()
            } else {
                format!("{target} was not found; command or session ID ready to copy.")
            };
            Ok(OpenInHarnessResult {
                mode: "copied_fallback".to_string(),
                target: target.to_string(),
                session_id,
                command,
                message,
            })
        }
        _ => {
            let target = if kind.is_empty() {
                harness_kind.trim().to_string()
            } else {
                kind.to_string()
            };
            Ok(OpenInHarnessResult {
                mode: "copied_fallback".to_string(),
                target,
                session_id,
                command: None,
                message: "CLI resume command or session ID ready to copy.".to_string(),
            })
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn open_harness_platform(
    harness_kind: String,
    session_id: Option<String>,
    workspace_path: Option<String>,
    _dispatch_preference: Option<String>,
) -> Result<OpenInHarnessResult, String> {
    let session_id = session_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let workspace_path = workspace_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let kind = normalize_open_kind(&harness_kind);
    let _ = resolve_deep_link_url(kind, session_id.as_deref());
    let command = build_cli_resume_command(kind, session_id.as_deref(), workspace_path.as_deref());
    let target = if kind.is_empty() {
        harness_kind.trim().to_string()
    } else {
        kind.to_string()
    };

    Ok(OpenInHarnessResult {
        mode: "copied_fallback".to_string(),
        target,
        session_id,
        command,
        message: "Direct harness launch is not supported on this platform; command or session ID ready to copy.".to_string(),
    })
}

fn is_exiting(app: &AppHandle) -> bool {
    app.state::<DaemonChild>().is_exiting()
}

fn restore_window(
    show: impl FnOnce() -> bool,
    unminimize: impl FnOnce() -> bool,
    focus: impl FnOnce() -> bool,
) -> bool {
    show() && unminimize() && focus()
}

fn show_main_window(app: &AppHandle) -> bool {
    if is_exiting(app) {
        return false;
    }
    let Some(win) = app.get_webview_window("main") else {
        return false;
    };
    #[cfg(target_os = "macos")]
    if app
        .set_activation_policy(tauri::ActivationPolicy::Regular)
        .is_err()
        || app.show().is_err()
    {
        return false;
    }
    restore_window(
        || win.show().is_ok(),
        || win.unminimize().is_ok(),
        || win.set_focus().is_ok(),
    )
}

fn should_hide_on_close(label: &str, exiting: bool) -> bool {
    label == "main" && !exiting
}

fn hide_main_window(app: &AppHandle) -> bool {
    let hidden = !is_exiting(app)
        && app
            .get_webview_window("main")
            .is_some_and(|win| win.hide().is_ok());
    #[cfg(target_os = "macos")]
    if hidden {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    }
    hidden
}

fn is_chinese_locale(locale: &str) -> bool {
    locale
        .split(['-', '_'])
        .next()
        .is_some_and(|s| s.eq_ignore_ascii_case("zh"))
}

fn update_tray_ui(app: &AppHandle) {
    let Some(handles) = app.try_state::<TrayHandles>() else {
        return;
    };
    let snap = match handles.snapshot.lock() {
        Ok(g) => g.clone(),
        Err(_) => return,
    };
    let is_zh = handles
        .locale
        .lock()
        .map(|l| is_chinese_locale(&l))
        .unwrap_or(false);

    let (status_text, toggle_text, sleep_text, open_text, quit_text, tooltip) = if is_zh {
        let status = if !snap.online {
            "flockd: 离线（重连中...）".to_string()
        } else if snap.sleeping {
            "休眠中（按需唤醒）".to_string()
        } else if snap.paused {
            format!(
                "已暂停 · {} 节点 · {} 排队",
                snap.peers_online, snap.queued_deliveries
            )
        } else {
            format!(
                "在线: {} 节点 · 排队: {}",
                snap.peers_online, snap.queued_deliveries
            )
        };
        let toggle = if snap.paused {
            "恢复全部投递（关闭熔断）"
        } else {
            "暂停全部投递（全局熔断）"
        };
        let sleep = if snap.sleeping {
            "唤醒 Flock"
        } else {
            "立即休眠（省电）"
        };
        let tip = format!("Flock — {}", status);
        (status, toggle, sleep, "打开控制台", "退出 Flock", tip)
    } else {
        let status = if !snap.online {
            "flockd: Offline (reconnecting...)".to_string()
        } else if snap.sleeping {
            "Sleeping (on-demand wake)".to_string()
        } else if snap.paused {
            format!(
                "PAUSED · {} peer{} · {} queued",
                snap.peers_online,
                if snap.peers_online == 1 { "" } else { "s" },
                snap.queued_deliveries
            )
        } else {
            format!(
                "Online: {} peer{} · Queued: {}",
                snap.peers_online,
                if snap.peers_online == 1 { "" } else { "s" },
                snap.queued_deliveries
            )
        };
        let toggle = if snap.paused {
            "Resume Deliveries (Kill Switch Off)"
        } else {
            "Pause All Deliveries (Kill Switch)"
        };
        let sleep = if snap.sleeping {
            "Wake Flock"
        } else {
            "Sleep Now (Low Power)"
        };
        let tip = format!("Flock — {}", status);
        (status, toggle, sleep, "Open Console", "Quit Flock", tip)
    };

    let _ = handles.status_item.set_text(&status_text);
    let _ = handles.toggle_item.set_text(toggle_text);
    let _ = handles.toggle_item.set_enabled(snap.online && !snap.sleeping);
    let _ = handles.sleep_item.set_text(sleep_text);
    let _ = handles.sleep_item.set_enabled(snap.online);
    let _ = handles.open_item.set_text(open_text);
    let _ = handles.quit_item.set_text(quit_text);
    let _ = handles.tray.set_tooltip(Some(&tooltip));
}

fn binary_directory(dir: &Path) -> bool {
    if cfg!(windows) {
        plain_directory_tree(dir)
    } else {
        plain_directory(dir)
    }
}

fn allowed_binary(path: &Path, names: &[&str]) -> bool {
    local_absolute(path)
        && path.parent().is_some_and(binary_directory)
        && path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|name| {
                names.iter().any(|n| {
                    if cfg!(windows) {
                        name.eq_ignore_ascii_case(n)
                    } else {
                        name == *n
                    }
                })
            })
        && regular_file(path)
}

const FLOCK_EXE: &str = if cfg!(windows) { "flock.exe" } else { "flock" };

fn usable_daemon_binary(path: &Path) -> bool {
    if !allowed_binary(path, &[FLOCK_EXE]) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.symlink_metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    true
}

fn select_daemon_binary(
    configured: Option<std::ffi::OsString>,
    candidates: impl IntoIterator<Item = PathBuf>,
) -> Result<PathBuf, &'static str> {
    if let Some(value) = configured {
        let path = PathBuf::from(value.to_str().unwrap_or_default().trim());
        return usable_daemon_binary(&path)
            .then_some(path)
            .ok_or("Invalid FLOCK_BIN: expected an absolute executable flock binary");
    }
    candidates
        .into_iter()
        .find(|p| usable_daemon_binary(p))
        .ok_or("Flock daemon executable not found")
}

pub(crate) fn resolve_flock_binary() -> Option<PathBuf> {
    const NAME: &str = FLOCK_EXE;
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(NAME));
            candidates.push(dir.join("resources").join(NAME));
        }
    }
    if let Some(home) = user_home_dir_fallback() {
        candidates.push(home.join(".cargo").join("bin").join(NAME));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(
            std::env::split_paths(&path)
                .filter(|p| local_absolute(p))
                .map(|p| p.join(NAME)),
        );
    }
    select_daemon_binary(std::env::var_os("FLOCK_BIN"), candidates)
        .inspect_err(|message| eprintln!("{message}"))
        .ok()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_windows_path_entry(dir: &std::path::Path) -> Option<String> {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains([';', '%']) || trimmed.chars().any(char::is_control) {
        return None;
    }
    let stripped = trimmed.trim_end_matches(['\\', '/']);
    if stripped.is_empty() {
        return None;
    }
    let bytes = stripped.as_bytes();
    if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some(format!(r"{stripped}\"))
    } else {
        Some(stripped.to_string())
    }
}

#[cfg(windows)]
fn ensure_flock_dir_on_user_path(bin_path: &std::path::Path) {
    use std::os::windows::process::CommandExt;

    if !bin_path.is_file() {
        return;
    }
    let Some(bin_dir) = bin_path.parent() else {
        return;
    };
    let Some(dir_str) = normalize_windows_path_entry(bin_dir) else {
        return;
    };

    if let Some(current_path) = std::env::var_os("PATH") {
        let already_in_proc = std::env::split_paths(&current_path).any(|p| {
            normalize_windows_path_entry(&p)
                .map(|norm| norm.eq_ignore_ascii_case(&dir_str))
                .unwrap_or(false)
        });
        if already_in_proc {
            return;
        }
    }

    let script = r#"$d=$env:FLOCK_PATH_DIR; if(-not $d){exit 0}; $cur=[Environment]::GetEnvironmentVariable('Path','User'); $parts=@(); if($cur){$parts=$cur -split ';' | Where-Object { $_.Trim() -ne '' }}; $exists=$false; foreach($p in $parts){ $np=$p.Trim().TrimEnd('\','/'); if($np -match '^[A-Za-z]:$'){$np=$np+'\'}; if($np -ieq $d){ $exists=$true; break } }; if(-not $exists){ $next=($parts + $d) -join ';'; [Environment]::SetEnvironmentVariable('Path',$next,'User') }"#;
    let _ = Command::new(updater::windows_powershell())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .env("FLOCK_PATH_DIR", &dir_str)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status();
}

fn daemon_log_stdio() -> (Stdio, Stdio) {
    match open_log("flockd-app.log") {
        Ok(file) => {
            let stderr = file
                .try_clone()
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::null());
            (Stdio::from(file), stderr)
        }
        Err(_) => (Stdio::null(), Stdio::null()),
    }
}

fn daemon_command(bin: &Path, addr: SocketAddr, home: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.arg("daemon")
        .env("FLOCK_HOME", home)
        .stdin(Stdio::null());
    // The probe address is a client default. A fixed bind disables the daemon's
    // configured LAN listener and runtime rebinding.
    if std::env::var_os("FLOCK_ADDR").is_some_and(|value| !value.is_empty()) {
        cmd.env("FLOCK_ADDR", addr.to_string());
    } else {
        cmd.env_remove("FLOCK_ADDR");
    }
    // Preserve the distinction between a user override and the profile
    // default on first Windows boot. The CLI resolves the same profile path.
    #[cfg(windows)]
    if std::env::var_os("FLOCK_HOME").is_none_or(|s| s.to_string_lossy().trim().is_empty())
        && user_home_dir_fallback().is_some_and(|p| p.join(".config").join("flock") == home)
    {
        cmd.env_remove("FLOCK_HOME");
    }
    cmd
}

// Called under DaemonChild::startup by both startup and update recovery.
async fn start_daemon(
    state: &DaemonChild,
    bin: &Path,
    addr: SocketAddr,
    client: &reqwest::Client,
    timeout: Duration,
    expected_version: Option<&str>,
) -> Option<String> {
    try_start_daemon(state, bin, addr, client, timeout, expected_version)
        .await
        .ok()
}

async fn try_start_daemon(
    state: &DaemonChild,
    bin: &Path,
    addr: SocketAddr,
    client: &reqwest::Client,
    timeout: Duration,
    expected_version: Option<&str>,
) -> Result<String, DaemonStartError> {
    let (stdout, stderr) = daemon_log_stdio();
    let mut cmd = daemon_command(bin, addr, &flock_home_dir());
    cmd.stdout(stdout).stderr(stderr);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let pid = state.try_spawn(&mut cmd, addr)?;
    check_owned_daemon(state, pid, addr, client, timeout, expected_version).await
}

#[cfg(test)]
async fn wait_for_owned_daemon(
    state: &DaemonChild,
    pid: u32,
    addr: SocketAddr,
    client: &reqwest::Client,
    timeout: Duration,
    expected_version: Option<&str>,
) -> Option<String> {
    check_owned_daemon(state, pid, addr, client, timeout, expected_version)
        .await
        .ok()
}

async fn check_owned_daemon(
    state: &DaemonChild,
    pid: u32,
    addr: SocketAddr,
    client: &reqwest::Client,
    timeout: Duration,
    expected_version: Option<&str>,
) -> Result<String, DaemonStartError> {
    use DaemonStartError::*;
    let ready = tokio::time::timeout(timeout, async {
        loop {
            match state.checked_pid()? {
                None if !state.is_exiting() => return Err(EarlyExit),
                Some(current) if current == pid => (),
                _ => return Err(UnexpectedEndpoint),
            }
            if let Some((version, reported)) = probe_daemon(state, client, addr).await {
                if expected_version
                    .is_some_and(|v| version.trim().trim_start_matches(['v', 'V']) != v)
                    || reported != pid
                    || state.checked_pid()? != Some(pid)
                {
                    return Err(UnexpectedEndpoint);
                }
                return Ok(version);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap_or(Err(Timeout));
    if let Err(error) = &ready {
        diagnostics::process(pid, LogLevel::Error, &format!("startup failed ({error:?})"));
        state.stop_owned_async(pid).await;
    } else {
        diagnostics::process(pid, LogLevel::Info, "ready");
    }
    ready
}

async fn ensure_daemon_running(app: AppHandle) {
    let (Ok(addr), Ok(client)) = (daemon_addr(), daemon_client(Duration::from_secs(3))) else {
        diagnostics::native(LogLevel::Error, "flockd", "invalid address or client initialization failed");
        return;
    };
    let state = app.state::<DaemonChild>();
    if state.is_exiting() {
        return;
    }
    let Some(bin) = resolve_flock_binary() else {
        diagnostics::native(LogLevel::Error, "flockd", "daemon executable unavailable");
        return;
    };
    #[cfg(windows)]
    {
        let path = bin.clone();
        tokio::task::spawn_blocking(move || ensure_flock_dir_on_user_path(&path));
    }
    for attempt in 0..=1 {
        if attempt != 0 {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let _startup = state.startup.lock().await;
        if state.is_exiting() {
            return;
        }
        if let Some((version, _)) = probe_daemon(&state, &client, addr).await {
            // A service which appeared during backoff is never ours to restart.
            if attempt == 0 && updater::is_newer_version(&version, env!("CARGO_PKG_VERSION")) {
                updater::restart_daemon_service_and_wait(
                    &state,
                    &client,
                    addr,
                    Duration::from_secs(8),
                )
                .await;
            }
            return;
        }
        match try_start_daemon(&state, &bin, addr, &client, Duration::from_secs(8), None).await {
            Ok(_) => return,
            Err(error) if error.retryable(attempt) => continue,
            Err(error) => {
                eprintln!("Flock daemon startup failed ({error:?})");
                return;
            }
        }
    }
}

fn tray_generation(app: &AppHandle) -> Option<u64> {
    let handles = app.try_state::<TrayHandles>()?;
    let snapshot = handles.snapshot.lock().ok()?;
    Some(snapshot.generation)
}

async fn refresh_status_from_rest(app: &AppHandle, client: &reqwest::Client, source: TrayRefresh) {
    let Some(handles) = app.try_state::<TrayHandles>() else {
        return;
    };
    let state = app.state::<DaemonChild>();
    let fetch = async {
        let addr = daemon_addr().ok()?;
        ready_pid(&state, client, addr).await?;
        let url = format!("http://{addr}/api/v1/status?passive=1");
        let resp = with_auth(client.get(&url).header("x-flock-passive", "1"))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<StatusResponse>().await.ok()
    };
    if let Some(result) = source.run(&state, &handles.snapshot, fetch).await {
        source.publish(
            result,
            || update_tray_ui(app),
            |paused| {
                let _ = app.emit("flock:pause-toggled", paused);
            },
        );
    }
}

async fn tray_control(app: AppHandle, sleep: bool) {
    let state = app.state::<DaemonChild>();
    let Some(_control) = state.begin_control() else {
        return;
    };
    let Some(snapshot) = app
        .try_state::<TrayHandles>()
        .and_then(|h| h.snapshot.lock().ok().map(|s| s.clone()))
    else {
        return;
    };
    let Some(action) = snapshot.control(sleep) else {
        return;
    };
    let (Ok(addr), Ok(client)) = (daemon_addr(), daemon_client(Duration::from_secs(3))) else {
        return;
    };
    if ready_pid(&state, &client, addr).await.is_none()
        || state.is_exiting()
        || tray_generation(&app) != Some(snapshot.generation)
    {
        return;
    }
    let mut req = with_auth(client.post(format!("http://{addr}/api/v1/control/{action}")));
    if action == "sleep" {
        req = req.json(&serde_json::json!({ "force": false }));
    }
    if control_succeeded(req).await {
        refresh_status_from_rest(&app, &client, TrayRefresh::AfterControl { sleep }).await;
    }
}

async fn control_succeeded(req: reqwest::RequestBuilder) -> bool {
    req.send()
        .await
        .is_ok_and(|resp| resp.status().is_success())
}

impl TrayStatusSnapshot {
    fn advance(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn disconnect(&mut self) {
        self.advance();
        self.online = false;
    }

    fn apply_status(&mut self, generation: u64, status: StatusResponse) -> ApplyStatusResult {
        if self.generation != generation {
            return ApplyStatusResult::Stale;
        }
        self.advance();
        self.online = true;
        self.paused = status.paused.unwrap_or(self.paused);
        self.sleeping = status.sleeping.unwrap_or(self.sleeping);
        self.peers_online = status.peers_online.unwrap_or(self.peers_online);
        self.queued_deliveries = status.queued_deliveries.unwrap_or(self.queued_deliveries);
        ApplyStatusResult::Applied(status.paused)
    }

    fn control(&self, sleep: bool) -> Option<&'static str> {
        match (self.online, sleep, self.sleeping, self.paused) {
            (false, ..) | (_, false, true, _) => None,
            (_, true, true, _) => Some("wake"),
            (_, true, false, _) => Some("sleep"),
            (_, false, _, true) => Some("resume"),
            (_, false, _, false) => Some("pause"),
        }
    }
}

fn notify_user(app: &AppHandle, title: &str, body: &str) {
    let _ = app.notification().builder().title(title).body(body).show();
}

fn handle_ws_event(app: &AppHandle, raw: &str, client: &reqwest::Client) {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let payload = val.get("payload").unwrap_or(&Value::Null);

    match ev_type {
        "snapshot" => {
            if let Some(handles) = app.try_state::<TrayHandles>() {
                if let Ok(mut snap) = handles.snapshot.lock() {
                    snap.advance();
                    snap.online = true;
                    if let Some(p) = payload.get("paused").and_then(|v| v.as_bool()) {
                        snap.paused = p;
                    }
                    if let Some(s) = payload.get("sleeping").and_then(|v| v.as_bool()) {
                        snap.sleeping = s;
                    }
                    if let Some(peers) = payload.get("peers").and_then(|v| v.as_array()) {
                        snap.peers_online = peers.len();
                    }
                    if let Some(deliveries) = payload.get("deliveries").and_then(|v| v.as_array()) {
                        snap.queued_deliveries = deliveries
                            .iter()
                            .filter(|d| {
                                let st = d
                                    .get("status")
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("")
                                    .to_ascii_lowercase();
                                matches!(
                                    st.as_str(),
                                    "queued" | "waitingidle" | "waiting_idle" | "debouncing" | "dispatched"
                                )
                            })
                            .count();
                    }
                }
            }
            update_tray_ui(app);
        }
        "pause_changed" => {
            let paused = payload
                .get("paused")
                .and_then(|v| v.as_bool())
                .or_else(|| payload.as_bool());
            if let Some(p) = paused {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    if let Ok(mut snap) = handles.snapshot.lock() {
                        snap.advance();
                        snap.paused = p;
                    }
                }
                update_tray_ui(app);
            }
        }
        "sleep_changed" => {
            if let Some(s) = payload.get("sleeping").and_then(|v| v.as_bool()) {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    if let Ok(mut snap) = handles.snapshot.lock() {
                        snap.advance();
                        snap.sleeping = s;
                    }
                }
                update_tray_ui(app);
            }
        }
        "delivery_updated" | "peer_updated" => {
            if ev_type == "delivery_updated" {
                let status = payload
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if status == "failed" {
                    notify_user(
                        app,
                        "Flock Delivery Failed",
                        "Check delivery details in Flock.",
                    );
                }
            }
            // Capture the revision before scheduling, including for queued events.
            let Some(generation) = app
                .try_state::<TrayHandles>()
                .and_then(|h| h.snapshot.lock().ok().map(|mut s| s.advance()))
            else {
                return;
            };
            let app_clone = app.clone();
            let client_clone = client.clone();
            tauri::async_runtime::spawn(async move {
                let source = TrayRefresh::Background(generation);
                refresh_status_from_rest(&app_clone, &client_clone, source).await;
            });
        }
        "approval_blocked" => {
            let peer = payload
                .get("peer_id")
                .and_then(|v| v.as_str())
                .unwrap_or("Agent");
            let session = payload
                .get("session_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let reason = payload
                .get("reason")
                .or_else(|| payload.get("summary"))
                .and_then(|v| v.as_str())
                .unwrap_or("Waiting for human approval in host harness.");
            let title = if session.is_empty() {
                format!("Approval Required — {}", peer)
            } else {
                format!("Approval Required — {} ({})", peer, session)
            };
            notify_user(app, &title, reason);
        }
        "goal_attention" => {
            let kind = payload
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("attention");
            let goal_title = payload
                .get("goal_title")
                .and_then(|v| v.as_str())
                .unwrap_or("Goal");
            let task_title = payload
                .get("task_title")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let msg = payload
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Goal requires your attention.");
            let prefix = match kind {
                "pending_approval" => "Goal Approval Required",
                "needs_input" => "Goal Needs Input",
                "needs_review" => "Goal Needs Review",
                "failed" => "Goal Task Failed",
                "completed" => "Goal Completed",
                _ => "Goal Attention",
            };
            let title = if task_title.is_empty() {
                format!("{prefix} — {goal_title}")
            } else {
                format!("{prefix} — {goal_title} · {task_title}")
            };
            notify_user(app, &title, msg);
        }
        _ => {}
    }
}

async fn run_ws_listener(app: AppHandle) {
    let (Ok(addr), Ok(client)) = (daemon_addr(), daemon_client(Duration::from_secs(3))) else {
        return;
    };
    let mut backoff_secs = 1u64;
    while !is_exiting(&app) {
        if ready_pid(&app.state::<DaemonChild>(), &client, addr)
            .await
            .is_some()
        {
            let ws_url = flock_ws_url_with_token(addr, read_admin_token().as_deref());
            if let Ok(Ok((ws_stream, _))) =
                tokio::time::timeout(Duration::from_secs(4), connect_async(&ws_url)).await
            {
                backoff_secs = 1;
                if let Some(generation) = tray_generation(&app) {
                    let source = TrayRefresh::Background(generation);
                    refresh_status_from_rest(&app, &client, source).await;
                }
                let (_write, mut read) = ws_stream.split();
                while let Some(msg) = read.next().await {
                    match msg {
                        Ok(Message::Text(text)) => handle_ws_event(&app, text.as_ref(), &client),
                        Ok(Message::Close(_)) | Err(_) => break,
                        _ => {}
                    }
                }
            }
        }
        if let Some(handles) = app.try_state::<TrayHandles>() {
            if let Ok(mut snap) = handles.snapshot.lock() {
                snap.disconnect();
            }
        }
        update_tray_ui(&app);
        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        backoff_secs = (backoff_secs * 2).min(6);
    }
}

// Per-profile OS lock. A second launch can only request focus, never supply
// a URL, command line or working directory. A crash releases the file lock.
struct DesktopInstance {
    _lock: std::fs::File,
    wake: PathBuf,
}

impl DesktopInstance {
    fn acquire(home: &Path) -> std::io::Result<Option<Self>> {
        use std::fs::TryLockError;
        if !local_absolute(home) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        #[cfg(windows)]
        {
            // Check existing ancestors before creating any missing subdirectory.
            for dir in home.ancestors().collect::<Vec<_>>().into_iter().rev() {
                match dir.symlink_metadata() {
                    Ok(m) if m.is_dir() && !is_link(&m) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                    _ => return Err(io::ErrorKind::InvalidInput.into()),
                }
            }
        }
        std::fs::create_dir_all(home)?;
        if !plain_directory(home) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let lock_path = home.join("desktop.lock");
        let wake = home.join("desktop.wake");
        if !regular_or_missing(&lock_path) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self { _lock: lock, wake })),
            Err(TryLockError::WouldBlock) => {
                match std::fs::File::create_new(&wake) {
                    Ok(_) => (),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        if !regular_file(&wake) {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "Invalid desktop wake marker",
                            ));
                        }
                    }
                    Err(e) => return Err(e),
                }
                Ok(None)
            }
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    fn deliver_wake(path: &Path, show: impl FnOnce() -> bool) -> bool {
        // A missing or not-yet-ready window must leave the marker pending.
        regular_file(path) && show() && std::fs::remove_file(path).is_ok()
    }
}

fn main_only(
    handler: impl Fn(tauri::ipc::Invoke<Wry>) -> bool,
) -> impl Fn(tauri::ipc::Invoke<Wry>) -> bool {
    move |invoke| {
        if invoke.message.webview().label() != "main" {
            invoke
                .resolver
                .reject("Desktop commands require the main window");
            return true;
        }
        handler(invoke)
    }
}

pub fn run() {
    let instance = match DesktopInstance::acquire(&flock_home_dir()) {
        Ok(Some(instance)) => instance,
        Ok(None) => return,
        Err(err) => {
            eprintln!("Cannot acquire Flock desktop lock ({:?})", err.kind());
            return;
        }
    };
    diagnostics::init();
    let wake = instance.wake.clone();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .manage(DaemonChild::default())
        .invoke_handler(main_only(tauri::generate_handler![
            get_daemon_urls,
            database::database_location,
            database::choose_database_directory,
            diagnostics::local_timeline,
            diagnostics::clear_local_diagnostics,
            diagnostics::report_frontend,
            get_peer_avatars,
            hide_to_tray,
            open_in_harness,
            show_console,
            sync_app_preferences,
            updater::check_app_update,
            updater::download_and_install_update,
            updater::open_external_url,
            updater::run_post_update_sync
        ]))
        .setup(move |app| {
            let status_item =
                MenuItem::with_id(app, "status", "flockd: Connecting...", false, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let toggle_item = MenuItem::with_id(
                app,
                "toggle_pause",
                "Pause All Deliveries (Kill Switch)",
                false,
                None::<&str>,
            )?;
            let sleep_item = MenuItem::with_id(
                app,
                "toggle_sleep",
                "Sleep Now (Low Power)",
                false,
                None::<&str>,
            )?;
            let open_item = MenuItem::with_id(app, "open_console", "Open Console", true, None::<&str>)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit Flock", true, None::<&str>)?;

            let menu = Menu::with_items(
                app,
                &[
                    &status_item,
                    &sep1,
                    &toggle_item,
                    &sleep_item,
                    &open_item,
                    &sep2,
                    &quit_item,
                ],
            )?;

            let tray_icon = Image::from_bytes(include_bytes!("../icons/tray.png"))?;

            let builder = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip("Flock — Agent Communication Bus")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open_console" => {
                        show_main_window(app);
                    }
                    "toggle_pause" => {
                        let app_handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            tray_control(app_handle, false).await;
                        });
                    }
                    "toggle_sleep" => {
                        let app_handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            tray_control(app_handle, true).await;
                        });
                    }
                    "quit" => {
                        let child = app.state::<DaemonChild>();
                        {
                            let mut state = child.process();
                            if state.exiting {
                                return;
                            }
                            state.exiting = true;
                        }
                        let app = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            app.state::<DaemonChild>().stop_owned(None);
                            app.exit(0);
                        });
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });

            let builder = builder.icon(tray_icon);

            let tray = builder.build(app)?;

            app.manage(TrayHandles {
                tray,
                status_item,
                toggle_item,
                sleep_item,
                open_item,
                quit_item,
                snapshot: Mutex::new(TrayStatusSnapshot::default()),
                locale: Mutex::new("en".to_string()),
            });

            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while !is_exiting(&handle) {
                    if regular_file(&wake) {
                        let app = handle.clone();
                        let path = wake.clone();
                        // Serialize with window close/hide and acknowledge only
                        // after the window has actually been restored.
                        let _ = handle.run_on_main_thread(move || {
                            DesktopInstance::deliver_wake(&path, || show_main_window(&app));
                        });
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            });
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                ensure_daemon_running(app_handle.clone()).await;
                run_ws_listener(app_handle).await;
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if should_hide_on_close(window.label(), is_exiting(window.app_handle()))
                    && hide_main_window(window.app_handle())
                {
                    api.prevent_close();
                }
            }
        })
        .build(tauri::generate_context!());
    let Ok(app) = app else {
        diagnostics::native(LogLevel::Error, "desktop", "initialization failed");
        flock_store::flush_diagnostics();
        eprintln!("Cannot initialize Flock Desktop");
        return;
    };

    let mut instance = Some(instance);
    app.run(move |app_handle, event| match event {
        RunEvent::Exit => {
            app_handle.state::<DaemonChild>().shutdown();
            diagnostics::native(LogLevel::Info, "desktop", "exiting");
            flock_store::flush_diagnostics();
            instance.take();
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => {
            show_main_window(app_handle);
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn dsh_cli_only_never_opens_a_gui() {
        let result = open_harness_platform("dsh".into(), None, None, Some("cli_only".into()));
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn cleanup_preserves_unrelated_child_and_keeps_startup_wait_bounded() {
        assert_eq!(endpoint_budget(Duration::ZERO), Duration::from_secs(10));
        assert_eq!(
            endpoint_budget(Duration::from_secs(8)),
            Duration::from_secs(18)
        );
        assert_eq!(
            endpoint_budget(Duration::from_secs(60)),
            Duration::from_secs(35)
        );
        let state = DaemonChild::default();
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "tests::daemon_ownership_blocks_duplicates_conflicts_and_late_spawn",
        ])
        .env("FLOCK_DESKTOP_TEST_CHILD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let pid = state.try_spawn(&mut cmd, addr).unwrap();
        state.stop_owned_async(pid.wrapping_add(1)).await;
        assert!(state.owns(pid));
        state.stop_owned_async(pid).await;
        assert!(state.running_pid().is_none());
    }

    #[test]
    fn only_a_confirmed_early_exit_allows_one_restart() {
        use DaemonStartError::*;
        assert!(EarlyExit.retryable(0));
        assert!(!EarlyExit.retryable(1));
        for error in [
            MissingBinary,
            PortInUse,
            Busy,
            Exiting,
            WaitFailed,
            Timeout,
            SpawnFailed,
            UnexpectedEndpoint,
        ] {
            assert!(!error.retryable(0));
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let mut cmd = Command::new(tmp.path().join("absent"));
        let state = DaemonChild::default();
        assert_eq!(state.try_spawn(&mut cmd, addr), Err(PortInUse));
        drop(listener);
        assert_eq!(state.try_spawn(&mut cmd, addr), Err(MissingBinary));
        state.shutdown();
        assert_eq!(state.try_spawn(&mut cmd, addr), Err(Exiting));
    }

    #[test]
    fn tray_controls_coalesce_until_result_and_stop_on_exit() {
        let state = DaemonChild::default();
        let active = state.begin_control().unwrap();
        assert!(state.begin_control().is_none());
        drop(active);
        assert!(state.begin_control().is_some());
        state.shutdown();
        assert!(state.begin_control().is_none());
    }

    #[tokio::test]
    async fn tray_control_refresh_uses_the_generation_after_waiting_for_the_lock() {
        use futures_util::FutureExt;
        let state = DaemonChild::default();
        let snapshot = Mutex::new(TrayStatusSnapshot {
            online: true,
            ..Default::default()
        });
        let control = TrayRefresh::AfterControl { sleep: false };
        // A WS event arrives during the POST, then another refresh wins the lock.
        snapshot.lock().unwrap().advance();
        let busy = state.refresh.lock().await;
        let mut pending = std::pin::pin!(control.run(&state, &snapshot, async {
            Some(StatusResponse {
                paused: Some(true),
                sleeping: None,
                peers_online: None,
                queued_deliveries: None,
            })
        }));
        assert!(pending.as_mut().now_or_never().is_none());
        snapshot.lock().unwrap().advance();
        drop(busy);
        assert_eq!(pending.await, Some(ApplyStatusResult::Applied(Some(true))));
        assert!(snapshot.lock().unwrap().paused);
    }

    #[tokio::test]
    async fn tray_refresh_rejects_obsolete_work_before_fetching() {
        let state = DaemonChild::default();
        let snapshot = Mutex::new(TrayStatusSnapshot {
            online: true,
            ..Default::default()
        });
        let background = TrayRefresh::Background(0);
        let control = TrayRefresh::AfterControl { sleep: false };
        async fn unexpected() -> Option<StatusResponse> {
            panic!("stale refresh fetched status")
        }
        snapshot.lock().unwrap().advance();
        assert_eq!(
            background.run(&state, &snapshot, unexpected()).await,
            Some(ApplyStatusResult::Stale)
        );
        snapshot.lock().unwrap().disconnect();
        assert_eq!(
            control.run(&state, &snapshot, unexpected()).await,
            Some(ApplyStatusResult::Stale)
        );
        snapshot.lock().unwrap().online = true;
        state.shutdown();
        assert_eq!(
            control.run(&state, &snapshot, unexpected()).await,
            Some(ApplyStatusResult::Stale)
        );
    }

    #[test]
    fn tray_refresh_publishes_only_confirmed_pause_controls() {
        use ApplyStatusResult::{Applied, Stale};
        use TrayRefresh::{AfterControl, Background};
        let pause = || AfterControl { sleep: false };
        for (source, result, updates, event) in [
            (pause(), Stale, 0, None),
            (pause(), Applied(None), 1, None),
            (pause(), Applied(Some(true)), 1, Some(true)),
            (pause(), Applied(Some(false)), 1, Some(false)),
            (AfterControl { sleep: true }, Applied(Some(true)), 1, None),
            (Background(0), Applied(Some(true)), 1, None),
        ] {
            let mut refreshed = 0;
            let mut emitted = None;
            source.publish(result, || refreshed += 1, |v| emitted = Some(v));
            assert_eq!((refreshed, emitted), (updates, event));
        }
    }

    #[test]
    fn tray_refresh_distinguishes_missing_pause_from_stale_status() {
        let mut snap = TrayStatusSnapshot {
            paused: true,
            ..Default::default()
        };
        let status = || StatusResponse {
            paused: None,
            sleeping: Some(true),
            peers_online: Some(2),
            queued_deliveries: None,
        };
        let generation = snap.generation;
        let applied = snap.apply_status(generation, status());
        let stale = snap.apply_status(generation, status());
        assert_eq!(applied, ApplyStatusResult::Applied(None));
        assert_eq!(stale, ApplyStatusResult::Stale);
        assert!(snap.online && snap.paused && snap.sleeping);
        assert_eq!(snap.peers_online, 2);
    }

    #[test]
    fn tray_refresh_cannot_overwrite_a_newer_event_or_disconnect() {
        let mut snap = TrayStatusSnapshot::default();
        let response = || StatusResponse {
            paused: Some(false),
            sleeping: Some(false),
            peers_online: Some(2),
            queued_deliveries: Some(1),
        };
        let initial = snap.generation;
        assert_eq!(
            snap.apply_status(initial, response()),
            ApplyStatusResult::Applied(Some(false))
        );
        let pending = snap.generation;
        snap.advance();
        snap.paused = true;
        assert_eq!(
            snap.apply_status(pending, response()),
            ApplyStatusResult::Stale
        );
        assert!(snap.paused);
        let pending = snap.generation;
        snap.disconnect();
        assert_eq!(
            snap.apply_status(pending, response()),
            ApplyStatusResult::Stale
        );
        assert!(!snap.online);
        assert!(snap.paused);
    }

    #[test]
    fn tray_locale_matches_only_the_primary_chinese_tag() {
        for tag in ["zh", "Zh-Hant", "ZH_CN"] {
            assert!(is_chinese_locale(tag));
        }
        for tag in ["en-zh", "zhx", "en"] {
            assert!(!is_chinese_locale(tag));
        }
    }

    #[test]
    fn wake_is_acknowledged_only_after_restoring_and_focusing() {
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("wake");
        std::fs::File::create_new(&marker).unwrap();
        for failure in 0..=3 {
            let restored = DesktopInstance::deliver_wake(&marker, || {
                restore_window(|| failure != 0, || failure != 1, || failure != 2)
            });
            assert_eq!(restored, failure == 3);
            assert_eq!(marker.exists(), !restored);
        }
    }

    #[test]
    fn token_file_errors_are_distinct_without_returning_contents() {
        use TokenReadError::*;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("input");
        assert_eq!(read_token_file(&path).err(), Some(Missing));
        assert_eq!(read_token_file(tmp.path()).err(), Some(IoError));
        let file = std::fs::File::create(&path).unwrap();
        assert_eq!(read_token_file(&path).err(), Some(Empty));
        file.set_len(16 * 1024 + 1).unwrap();
        drop(file);
        assert_eq!(read_token_file(&path).err(), Some(TooLarge));
        std::fs::write(&path, b" \t\n").unwrap();
        assert_eq!(read_token_file(&path).err(), Some(Empty));
        std::fs::write(&path, [0xff]).unwrap();
        assert_eq!(read_token_file(&path).err(), Some(InvalidUtf8));
    }

    #[cfg(unix)]
    #[test]
    fn daemon_binary_skips_non_executable_candidates_but_respects_explicit_choice() {
        use std::os::unix::fs::PermissionsExt;
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let bad = first.path().join(FLOCK_EXE);
        let good = second.path().join(FLOCK_EXE);
        for (path, mode) in [(&bad, 0o600), (&good, 0o700)] {
            std::fs::File::create(path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let choices = [bad.clone(), good.clone()];
        assert_eq!(select_daemon_binary(None, choices.clone()).unwrap(), good);
        assert!(select_daemon_binary(Some(bad.into_os_string()), choices)
            .unwrap_err()
            .contains("FLOCK_BIN"));
        assert!(select_daemon_binary(None, []).is_err());
    }

    #[test]
    fn daemon_forwards_only_explicit_bind_addresses() {
        // Isolate each environment from the other tests in this process.
        const EXPECTED: &str = "FLOCK_TEST_EXPECTED_BIND";
        if let Ok(expected) = std::env::var(EXPECTED) {
            let home = tempfile::tempdir().unwrap();
            let cmd = daemon_command(Path::new("flock"), daemon_addr().unwrap(), home.path());
            let sent = cmd
                .get_envs()
                .find(|(k, _)| *k == "FLOCK_ADDR")
                .and_then(|(_, v)| v);
            let expected = (!expected.is_empty()).then(|| std::ffi::OsStr::new(&expected));
            assert_eq!(sent, expected);
            return;
        }
        for (raw, expected) in [
            (None, ""),
            (Some(""), ""),
            (Some("127.0.0.1:47200"), "127.0.0.1:47200"),
            (Some("http://localhost:48001"), "127.0.0.1:48001"),
            (Some("[::1]:48002"), "[::1]:48002"),
        ] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child.args([
                "--exact",
                "tests::daemon_forwards_only_explicit_bind_addresses",
            ]);
            child.env(EXPECTED, expected).env_remove("FLOCK_ADDR");
            if let Some(value) = raw {
                child.env("FLOCK_ADDR", value);
            }
            assert!(child.status().unwrap().success());
        }
    }

    #[test]
    fn desktop_home_is_absolute_and_shared_with_daemon() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().to_path_buf();
        let home =
            resolve_flock_home(Some(format!("  {}  ", base.display()).into()), None).unwrap();
        assert_eq!(home, base);
        let cmd = daemon_command(Path::new("flock"), parse_daemon_addr("").unwrap(), &home);
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == "FLOCK_HOME" && v == Some(home.as_os_str())));
        assert_eq!(
            resolve_flock_home(Some("  ".into()), Some(base.clone())).unwrap(),
            base.join(".config").join("flock")
        );
        assert!(resolve_flock_home(Some("relative".into()), Some(base)).is_err());
        assert!(resolve_flock_home(None, None).is_err());
        assert!(resolve_flock_home(None, Some("relative".into())).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            assert!(
                resolve_flock_home(Some(std::ffi::OsString::from_vec(vec![0xff])), None).is_err()
            );
        }
    }

    #[test]
    fn instance_rejects_a_directory_in_place_of_a_wake_marker() {
        let home = tempfile::tempdir().unwrap();
        let first = DesktopInstance::acquire(home.path()).unwrap().unwrap();
        std::fs::create_dir(&first.wake).unwrap();
        assert!(matches!(
            DesktopInstance::acquire(home.path()),
            Err(e) if e.kind() == io::ErrorKind::InvalidData
        ));
        assert!(first.wake.is_dir());
    }

    #[test]
    fn daemon_addresses_are_numeric_loopback_and_nonzero() {
        assert_eq!(
            parse_daemon_addr("").unwrap().to_string(),
            "127.0.0.1:47200"
        );
        assert_eq!(
            parse_daemon_addr("http://LOCALHOST:81")
                .unwrap()
                .to_string(),
            "127.0.0.1:81"
        );
        assert_eq!(
            parse_daemon_addr("[::1]:65535").unwrap().to_string(),
            "[::1]:65535"
        );
        for raw in [
            "127.0.0.1:0",
            "localhost:65536",
            "localhost:+80",
            "[::1%1]:90",
            "http://localhost:10/path",
            "localhost:80?name=value",
            "localhost:80#abc",
            "localhost:42\n",
            "http://localhost@localhost:80",
            "https://127.0.0.1:80",
            "0.0.0.0:5000",
            "[::]:1234",
            "192.0.2.1:443",
            "example.org:443",
            "file:///tmp",
            "javascript:void(0)",
            "127.1:80",
        ] {
            assert!(parse_daemon_addr(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn ws_query_value_is_encoded_as_one_field() {
        let addr = parse_daemon_addr("127.0.0.1:8080").unwrap();
        let url = flock_ws_url_with_token(addr, Some("sample_header_value & #"));
        let parsed = reqwest::Url::parse(&url).unwrap();
        assert_eq!(parsed.query_pairs().count(), 1);
        assert_eq!(
            parsed.query_pairs().next().unwrap().1,
            "sample_header_value & #"
        );
        assert!(parsed.fragment().is_none());
        assert_eq!(
            flock_ws_url_with_token(addr, None),
            "ws://127.0.0.1:8080/ws/ui"
        );
    }

    #[test]
    fn instance_recovers_after_owner_exits_without_running_destructors() {
        const HOME_VAR: &str = "FLOCK_DESKTOP_TEST_LOCK_HOME";
        if let Some(home) = std::env::var_os(HOME_VAR) {
            let instance = DesktopInstance::acquire(Path::new(&home)).unwrap().unwrap();
            std::fs::File::create_new(&instance.wake).unwrap();
            // Skip Drop just as an abruptly terminated owner would.
            std::process::exit(23);
        }
        let home = tempfile::tempdir().unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::instance_recovers_after_owner_exits_without_running_destructors",
            ])
            .env(HOME_VAR, home.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(23));
        let next = DesktopInstance::acquire(home.path()).unwrap().unwrap();
        assert!(DesktopInstance::deliver_wake(&next.wake, || true));
        assert!(DesktopInstance::acquire(home.path()).unwrap().is_none());
    }

    #[test]
    fn instance_lock_coalesces_wake_and_allows_relaunch_after_drop() {
        let home = tempfile::tempdir().unwrap();
        let first = DesktopInstance::acquire(home.path()).unwrap().unwrap();
        assert!(!DesktopInstance::deliver_wake(&first.wake, || panic!(
            "no wake requested"
        )));
        for _ in 0..2 {
            assert!(DesktopInstance::acquire(home.path()).unwrap().is_none());
        }
        assert!(!DesktopInstance::deliver_wake(&first.wake, || false));
        assert!(first.wake.is_file());
        assert!(DesktopInstance::deliver_wake(&first.wake, || true));
        assert!(!DesktopInstance::deliver_wake(&first.wake, || panic!(
            "duplicate wake"
        )));
        drop(first);
        assert!(DesktopInstance::acquire(home.path()).unwrap().is_some());
    }

    #[test]
    fn daemon_ownership_blocks_duplicates_conflicts_and_late_spawn() {
        if std::env::var_os("FLOCK_DESKTOP_TEST_CHILD").is_some() {
            std::thread::sleep(Duration::from_secs(10));
            return;
        }
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "tests::daemon_ownership_blocks_duplicates_conflicts_and_late_spawn",
        ])
        .env("FLOCK_DESKTOP_TEST_CHILD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = DaemonChild::default();
        assert!(state.spawn_if_idle(&mut cmd, addr).is_none());
        drop(listener);
        let pid = state.spawn_if_idle(&mut cmd, addr).unwrap();
        assert!(state.spawn_if_idle(&mut cmd, addr).is_none());
        state.stop_owned(Some(pid.wrapping_add(1)));
        assert!(state.owns(pid));
        state.shutdown();
        state.shutdown();
        assert!(!state.owns(pid));
        assert!(state.spawn_if_idle(&mut cmd, addr).is_none());
    }

    #[tokio::test]
    async fn startup_timeout_reaps_only_the_owned_child() {
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "tests::daemon_ownership_blocks_duplicates_conflicts_and_late_spawn",
        ])
        .env("FLOCK_DESKTOP_TEST_CHILD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let state = DaemonChild::default();
        let pid = state.spawn_if_idle(&mut cmd, addr).unwrap();
        let client = daemon_client(Duration::from_secs(1)).unwrap();
        assert_eq!(
            wait_for_owned_daemon(&state, pid, addr, &client, Duration::from_millis(100), None)
                .await,
            None
        );
        assert!(state.running_pid().is_none());
        assert!(!state.is_exiting());
    }

    #[tokio::test]
    async fn restart_reaps_healthy_child_reporting_the_wrong_version() {
        const ENDPOINT_VAR: &str = "FLOCK_DESKTOP_TEST_RESTART_ADDR";
        if let Ok(raw) = std::env::var(ENDPOINT_VAR) {
            use std::io::Write;
            let addr = parse_daemon_addr(&raw).unwrap();
            let listener = TcpListener::bind(addr).unwrap();
            let body = serde_json::json!({
                "ok": true, "version": "1.0.0", "pid": std::process::id()
            })
            .to_string();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().unwrap();
                let mut request = [0; 1024];
                let n = socket.read(&mut request).unwrap();
                assert!(request[..n].starts_with(b"GET /healthz "));
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            std::thread::sleep(Duration::from_secs(10));
            return;
        }
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "tests::restart_reaps_healthy_child_reporting_the_wrong_version",
        ])
        .env(ENDPOINT_VAR, addr.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        let state = DaemonChild::default();
        let pid = state.spawn_if_idle(&mut cmd, addr).unwrap();
        let timeout = Duration::from_secs(5);
        let client = daemon_client(timeout).unwrap();
        // The same legacy binary is acceptable for launch but cannot satisfy
        // a restart which specifically requires the newly installed version.
        let version = wait_for_owned_daemon(&state, pid, addr, &client, timeout, None).await;
        assert_eq!(version.as_deref(), Some("1.0.0"));
        assert!(state.owns(pid));
        let restart =
            wait_for_owned_daemon(&state, pid, addr, &client, timeout, Some("2.0.0")).await;
        assert!(restart.is_none());
        assert!(state.running_pid().is_none());
        assert!(TcpListener::bind(addr).is_ok());
    }

    #[tokio::test]
    async fn tray_control_reports_only_http_success() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let client = daemon_client(Duration::from_secs(2)).unwrap();
        for (status, success) in [
            ("204 No Content", true),
            ("403 Forbidden", false),
            ("502 Bad Gateway", false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0; 1024];
                let mut used = 0;
                while !buf[..used].ends_with(b"\r\n\r\n") {
                    let n = socket.read(&mut buf[used..]).await.unwrap();
                    assert!(n > 0);
                    used += n;
                }
                assert_eq!(&buf[..4], b"POST");
                let reply =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                socket.write_all(reply.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            });
            assert_eq!(
                control_succeeded(client.post(format!("http://{addr}/control"))).await,
                success
            );
            server.await.unwrap();
        }
    }

    #[test]
    fn daemon_reaps_early_exit_before_retry() {
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.arg("--list")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let state = DaemonChild::default();
        let pid = state.spawn_if_idle(&mut cmd, addr).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while state.owns(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!state.owns(pid));
        assert!(state.spawn_if_idle(&mut cmd, addr).is_some());
        state.shutdown();
    }

    #[test]
    fn tray_and_close_follow_current_lifecycle_state() {
        assert!(should_hide_on_close("main", false));
        assert!(!should_hide_on_close("main", true));
        assert!(!should_hide_on_close("other", false));
        let mut snap = TrayStatusSnapshot::default();
        assert_eq!(snap.control(true), None);
        assert_eq!(snap.control(false), None);
        snap.online = true;
        assert_eq!(snap.control(false), Some("pause"));
        assert_eq!(snap.control(true), Some("sleep"));
        snap.paused = true;
        assert_eq!(snap.control(false), Some("resume"));
        snap.sleeping = true;
        assert_eq!(snap.control(false), None);
        assert_eq!(snap.control(true), Some("wake"));
    }

    #[test]
    fn preferences_bound_theme_and_locale() {
        assert!(validate_preferences("system", "zh-CN").is_ok());
        assert!(validate_preferences("dark", "en").is_ok());
        assert!(validate_preferences("unrecognized", "en").is_err());
        assert!(validate_preferences("system", "zh_Hans_CN").is_ok());
        for value in [
            "",
            "en\n",
            "zh--CN",
            "0123456789",
            "en/US",
            "123",
            "1a-CN",
            "a",
        ] {
            assert!(validate_preferences("light", value).is_err());
        }
    }

    #[tokio::test]
    async fn harness_rejects_unknown_dispatch_and_unsafe_identifiers_before_launch() {
        for sid in [
            "--help", "../dir", "a/b", "a\\b", "a%2Fb", "a?b", "a#b", "a&b", "a\nb", "x; y",
        ] {
            assert_eq!(resolve_deep_link_url("codex", Some(sid)), None);
            assert_eq!(resolve_deep_link_url("claude", Some(sid)), None);
            assert_eq!(
                open_in_harness("codex".into(), Some(sid.into()), None, None)
                    .await
                    .unwrap_err(),
                "Invalid session ID"
            );
        }
        assert!(valid_session_id("thread-123_4"));
        assert!(!valid_session_id(&"a".repeat(257)));
        assert!(open_in_harness("unknown".into(), None, None, None)
            .await
            .is_err());
        assert!(
            open_in_harness("codex".into(), None, None, Some("unknown".into()))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn waiting_webview_yields_the_daemon_startup_lock() {
        let state = DaemonChild::default();
        let client = daemon_client(Duration::from_secs(2)).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let startup = async {
            let (socket, _) = listener.accept().await.unwrap();
            // Keep the HTTP request pending until startup gets the lock.
            let _guard = tokio::time::timeout(Duration::from_millis(300), state.startup.lock())
                .await
                .expect("startup lock held during HTTP probe");
            state.shutdown();
            drop(socket);
        };
        let (result, ()) = tokio::join!(wait_for_endpoint(&state, &client, addr), startup);
        assert_eq!(result.unwrap_err(), "Desktop is exiting");
    }

    #[cfg(windows)]
    #[test]
    fn workspace_and_cache_reject_directory_junctions() {
        use std::os::windows::process::CommandExt;
        let home = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let junction = home.path().join("cache");
        let status = Command::new(updater::windows_powershell())
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "$ErrorActionPreference = 'Stop'; New-Item -ItemType Junction -Path $env:FLOCK_TEST_LINK -Target $env:FLOCK_TEST_ROOT | Out-Null"])
            .env("FLOCK_TEST_LINK", &junction)
            .env("FLOCK_TEST_ROOT", target.path())
            .creation_flags(0x0800_0000)
            .status().unwrap();
        assert!(status.success());
        assert!(validate_workspace(junction.to_str().unwrap()).is_err());
        assert!(avatar_cache(home.path()).is_none());
        assert!(!target.path().join("avatars").exists());
        assert!(DesktopInstance::acquire(&junction.join("profile")).is_err());
        assert!(!target.path().join("profile").exists());
        std::fs::remove_dir(junction).unwrap();
    }

    #[test]
    fn workspace_requires_existing_local_directory_without_traversal() {
        let root = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let dir = root.path().canonicalize().unwrap().join("demo dir");
        #[cfg(windows)]
        let dir = root.path().join("demo dir");
        std::fs::create_dir(&dir).unwrap();
        assert!(validate_workspace(dir.to_str().unwrap()).is_ok());
        assert!(validate_workspace(dir.join("..").to_str().unwrap()).is_err());
        assert!(validate_workspace(dir.join("absent").to_str().unwrap()).is_err());
        for raw in ["relative", "../dir", "file:///dir", "folder\nname"] {
            assert!(validate_workspace(raw).is_err());
        }
        #[cfg(windows)]
        for raw in [
            r"C:\repo\..\windows",
            r"\\server\share",
            r"\\?\C:\dir",
            r"\\.\C:\dir",
            r"C:\dir:stream",
        ] {
            assert!(!local_absolute(Path::new(raw)));
        }
    }

    #[test]
    fn local_reads_are_bounded_and_avatar_paths_stay_scoped() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("notes.txt");
        std::fs::write(&path, "sample_header_value").unwrap();
        assert!(read_bounded(&path, 3).is_err());
        assert!(read_bounded(&path, 32).is_ok());
        assert!(file_to_data_url(&path).is_none());
        std::fs::create_dir(home.path().join("avatars")).unwrap();
        let outside = home.path().join("outside.png");
        assert!(local_avatar(home.path(), &outside).is_none());
        assert!(local_avatar(home.path(), &home.path().join("avatars/../outside.png")).is_none());
        std::fs::write(
            home.path().join("peers.toml"),
            "[[peers]]\nid = 'human'\navatar = 'notes.txt'",
        )
        .unwrap();
        assert!(resolve_peers_toml_avatar(home.path(), "human").is_none());
    }

    #[test]
    fn binaries_require_absolute_regular_files_and_expected_names() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("sample.exe");
        std::fs::write(&path, "sample").unwrap();
        assert!(allowed_binary(&path, &["sample.exe"]));
        assert!(!allowed_binary(&path, &["different.exe"]));
        assert!(!allowed_binary(Path::new("sample.exe"), &["sample.exe"]));
        assert!(!allowed_binary(root.path(), &["sample.exe"]));
        assert!(normalize_windows_path_entry(Path::new("dir;other")).is_none());
        #[cfg(windows)]
        {
            assert!(allowed_binary(&path, &["SAMPLE.EXE"]));
            let alias = root.path().join(r".\SAMPLE.EXE");
            assert!(allowed_binary(&alias, &["sample.exe"]));
            let lower = path.to_string_lossy().to_lowercase();
            assert!(allowed_binary(Path::new(&lower), &["sample.exe"]));
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_rejected_by_scoped_file_and_workspace_checks() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let target = home.path().join("notes.txt");
        std::fs::write(&target, "sample").unwrap();
        let link = home.path().join("alias");
        symlink(&target, &link).unwrap();
        assert!(read_bounded(&link, 100).is_err());
        assert!(!allowed_binary(&link, &["alias"]));
        let alias = home.path().join("workspace");
        symlink(home.path(), &alias).unwrap();
        assert!(validate_workspace(alias.to_str().unwrap()).is_err());
    }

    #[test]
    fn shell_single_quote_handles_spaces_quotes_and_cjk() {
        assert_eq!(shell_single_quote("simple"), "'simple'");
        assert_eq!(shell_single_quote("hello world"), "'hello world'");
        assert_eq!(shell_single_quote("it's 'fine'"), "'it'\\''s '\\''fine'\\'''");
        assert_eq!(
            shell_single_quote("/Users/测试/我的项目 dir"),
            "'/Users/测试/我的项目 dir'"
        );
    }

    #[test]
    fn normalize_open_kind_maps_aliases_and_rejects_unknown() {
        assert_eq!(normalize_open_kind("antigravity"), "antigravity");
        assert_eq!(normalize_open_kind(" DSH "), "dsh_desktop");
        assert_eq!(normalize_open_kind("dsh_desktop"), "dsh_desktop");
        assert_eq!(normalize_open_kind("chatgpt"), "chatgpt");
        assert_eq!(normalize_open_kind(" ChatGPT "), "chatgpt");
        assert_eq!(normalize_open_kind("codex"), "chatgpt");
        assert_eq!(normalize_open_kind(" Codex "), "chatgpt");
        assert_eq!(normalize_open_kind("claude"), "claude");
        assert_eq!(normalize_open_kind(" Claude "), "claude");
        assert_eq!(normalize_open_kind("claude_code"), "claude");
        assert_eq!(normalize_open_kind("claude-code"), "claude");
        assert_eq!(normalize_open_kind("claude_desktop"), "claude");
        assert_eq!(normalize_open_kind("claude-desktop"), "claude");
        assert_eq!(normalize_open_kind("remote-peer"), "");
        assert_eq!(normalize_open_kind("unknown"), "");
    }

    #[test]
    fn build_cli_resume_command_covers_supported_clis_with_and_without_session() {
        assert_eq!(
            build_cli_resume_command("antigravity", Some("conv-123"), None),
            Some("agy --resume 'conv-123'".to_string())
        );
        assert_eq!(
            build_cli_resume_command("antigravity", Some("a'b"), None),
            Some("agy --resume 'a'\\''b'".to_string())
        );
        assert_eq!(
            build_cli_resume_command("antigravity", None, None),
            Some("agy".to_string())
        );
        assert_eq!(
            build_cli_resume_command("antigravity", Some("   "), None),
            Some("agy".to_string())
        );
        assert_eq!(
            build_cli_resume_command("chatgpt", Some("c'id"), None),
            Some("codex resume 'c'\\''id'".to_string())
        );
        assert_eq!(
            build_cli_resume_command("codex", Some("c'id"), None),
            Some("codex resume 'c'\\''id'".to_string())
        );
        assert_eq!(
            build_cli_resume_command("chatgpt", Some(""), None),
            Some("codex".to_string())
        );
        assert_eq!(
            build_cli_resume_command("chatgpt", None, None),
            Some("codex".to_string())
        );
        assert_eq!(
            build_cli_resume_command_with_bin(
                "chatgpt",
                Some(std::path::Path::new(
                    "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"
                )),
                Some("thread-99"),
                None,
            ),
            Some(
                "'/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex' resume 'thread-99'"
                    .to_string()
            )
        );
        assert_eq!(
            build_cli_resume_command("claude", Some("sess-123"), None),
            Some("claude --resume 'sess-123'".to_string())
        );
        assert_eq!(
            build_cli_resume_command("claude_code", Some("s'id"), None),
            Some("claude --resume 's'\\''id'".to_string())
        );
        assert_eq!(
            build_cli_resume_command("claude", None, None),
            Some("claude".to_string())
        );
        assert_eq!(
            build_cli_resume_command("claude", Some("   "), None),
            Some("claude".to_string())
        );
        assert_eq!(
            build_cli_resume_command_with_bin(
                "claude",
                Some(std::path::Path::new("/usr/local/bin/claude")),
                Some("sess-99"),
                None,
            ),
            Some("'/usr/local/bin/claude' --resume 'sess-99'".to_string())
        );
        assert_eq!(build_cli_resume_command("dsh_desktop", Some("a"), None), None);
        assert_eq!(build_cli_resume_command("dsh_desktop", None, None), None);
        assert_eq!(build_cli_resume_command("dsh", Some("sess-1"), None), None);
        assert_eq!(build_cli_resume_command("unknown", Some("a"), None), None);
    }

    #[test]
    fn build_cli_resume_command_prepends_valid_workspace_dir() {
        let dir = std::env::temp_dir().join(format!(
            "flock_open_harness_test_{}_我的 dir",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp workspace dir");
        let dir_str = dir.to_str().expect("utf-8 temp dir");

        let agy_cmd = build_cli_resume_command("antigravity", Some("conv-42"), Some(dir_str));
        assert_eq!(
            agy_cmd,
            Some(format!(
                "cd {} && agy --resume 'conv-42'",
                shell_single_quote(dir_str)
            ))
        );
        let agy_str = agy_cmd.as_deref().unwrap_or("");
        assert!(!agy_str.contains("--model"));
        assert!(!agy_str.contains("--provider"));

        let codex_cmd = build_cli_resume_command_with_bin(
            "chatgpt",
            Some(std::path::Path::new(
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex",
            )),
            Some("abc"),
            Some(dir_str),
        );
        assert_eq!(
            codex_cmd,
            Some(format!(
                "cd {} && '/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex' resume 'abc'",
                shell_single_quote(dir_str)
            ))
        );
        let codex_str = codex_cmd.as_deref().unwrap_or("");
        assert!(!codex_str.contains("--model"));
        assert!(!codex_str.contains("--provider"));

        let claude_cmd = build_cli_resume_command_with_bin(
            "claude",
            Some(std::path::Path::new("/usr/local/bin/claude")),
            Some("sess-77"),
            Some(dir_str),
        );
        assert_eq!(
            claude_cmd,
            Some(format!(
                "cd {} && '/usr/local/bin/claude' --resume 'sess-77'",
                shell_single_quote(dir_str)
            ))
        );
        let claude_str = claude_cmd.as_deref().unwrap_or("");
        assert!(!claude_str.contains("--model"));
        assert!(!claude_str.contains("--provider"));

        let missing = dir.join("does_not_exist");
        let agy_missing =
            build_cli_resume_command("antigravity", Some("conv-42"), missing.to_str());
        assert_eq!(agy_missing, Some("agy --resume 'conv-42'".to_string()));
        let codex_missing = build_cli_resume_command("chatgpt", Some("abc"), missing.to_str());
        assert_eq!(codex_missing, Some("codex resume 'abc'".to_string()));
        let claude_missing = build_cli_resume_command("claude", Some("sess-77"), missing.to_str());
        assert_eq!(claude_missing, Some("claude --resume 'sess-77'".to_string()));
        assert_eq!(
            build_cli_resume_command("dsh_desktop", Some("sess-42"), Some(dir_str)),
            None
        );

        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn macos_app_bundle_candidates_checks_system_and_user_applications() {
        let home = PathBuf::from("/Users/alice");
        let cands = macos_app_bundle_candidates("Antigravity.app", Some(&home));
        assert_eq!(
            cands,
            vec![
                PathBuf::from("/Applications/Antigravity.app"),
                PathBuf::from("/Users/alice/Applications/Antigravity.app"),
            ]
        );
        assert_eq!(
            macos_app_bundle_candidates("Antigravity.app", None),
            vec![PathBuf::from("/Applications/Antigravity.app")]
        );

        let tmp = std::env::temp_dir().join(format!(
            "flock_macos_app_bundle_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let missing = tmp.join("system").join("Antigravity.app");
        let user_app = tmp.join("user").join("Applications").join("Antigravity.app");
        std::fs::create_dir_all(&user_app).expect("create fake user .app bundle");

        assert_eq!(
            find_first_existing_dir(&[missing, user_app.clone()]),
            Some(user_app)
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(windows)]
    #[test]
    fn app_only_does_not_offer_a_cli_command_for_a_cli_only_harness() {
        let result = open_harness_platform(
            "pi".into(),
            Some("session".into()),
            None,
            Some("app_only".into()),
        );
        assert!(result.is_err());
    }

    #[test]
    fn windows_app_exe_candidates_includes_all_antigravity_install_paths() {
        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let pf = PathBuf::from(r"C:\Program Files");
        let cands = windows_app_exe_candidates("antigravity", Some(&local), Some(&pf));
        assert_eq!(
            cands,
            vec![
                local
                    .join("Programs")
                    .join("Antigravity")
                    .join("Antigravity.exe"),
                local
                    .join("Programs")
                    .join("antigravity")
                    .join("Antigravity.exe"),
                local.join("Antigravity").join("Antigravity.exe"),
                pf.join("Antigravity").join("Antigravity.exe"),
            ]
        );
        assert!(windows_app_exe_candidates("unknown", Some(&local), Some(&pf)).is_empty());

        let tmp = std::env::temp_dir().join(format!(
            "flock_win_exe_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let exe_dir = tmp.join("Programs").join("Antigravity");
        std::fs::create_dir_all(&exe_dir).expect("create fake exe dir");
        let exe_file = exe_dir.join("Antigravity.exe");
        std::fs::write(&exe_file, b"fake").expect("write fake exe");

        let real_cands = windows_app_exe_candidates("antigravity", Some(&tmp), None);
        assert_eq!(find_first_existing_file(&real_cands), Some(exe_file));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn dsh_macos_bundle_candidates_and_launch_fallbacks() {
        let home = PathBuf::from("/Users/alice");
        assert_eq!(
            macos_app_bundle_candidates("DeepSeek Harness.app", Some(&home)),
            vec![
                PathBuf::from("/Applications/DeepSeek Harness.app"),
                PathBuf::from("/Users/alice/Applications/DeepSeek Harness.app"),
            ]
        );
        assert_eq!(
            macos_app_bundle_candidates("DeepSeek Harness.app", None),
            vec![PathBuf::from("/Applications/DeepSeek Harness.app")]
        );

        let tmp = std::env::temp_dir().join(format!(
            "flock_dsh_macos_bundle_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let missing_sys = tmp.join("Applications").join("DeepSeek Harness.app");
        let user_bundle = tmp
            .join("user")
            .join("Applications")
            .join("DeepSeek Harness.app");
        std::fs::create_dir_all(&user_bundle).expect("create fake user DSH .app bundle");

        // 1. Existing bundle path is launched directly via `open -a <bundle_path>`.
        let mut seen: Vec<Vec<String>> = Vec::new();
        let res = open_dsh_macos_with(
            &[missing_sys.clone(), user_bundle.clone()],
            Some("sess-1".to_string()),
            |args| {
                seen.push(args.iter().map(|a| a.to_string_lossy().into_owned()).collect());
                Ok(())
            },
        )
        .expect("explicit bundle launch should succeed");
        assert_eq!(res.mode, "app_activated");
        assert_eq!(res.target, "DeepSeek Harness");
        assert_eq!(res.session_id.as_deref(), Some("sess-1"));
        assert_eq!(res.command, None);
        assert_eq!(
            seen,
            vec![vec![
                "-a".to_string(),
                user_bundle.to_string_lossy().into_owned()
            ]]
        );

        // 2. Missing explicit bundles -> tries `open -a "DeepSeek Harness"` first.
        let mut seen_ls: Vec<Vec<String>> = Vec::new();
        let res_ls = open_dsh_macos_with(
            std::slice::from_ref(&missing_sys),
            Some("sess-2".to_string()),
            |args| {
                seen_ls.push(args.iter().map(|a| a.to_string_lossy().into_owned()).collect());
                Ok(())
            },
        )
        .expect("LaunchServices fallback should succeed");
        assert_eq!(res_ls.mode, "app_activated");
        assert_eq!(res_ls.command, None);
        assert_eq!(
            seen_ls,
            vec![vec!["-a".to_string(), "DeepSeek Harness".to_string()]]
        );

        // 3. If `-a "DeepSeek Harness"` fails -> tries `dsh://open`.
        let mut seen_scheme: Vec<Vec<String>> = Vec::new();
        let res_scheme = open_dsh_macos_with(
            std::slice::from_ref(&missing_sys),
            Some("sess-3".to_string()),
            |args| {
                let row: Vec<String> =
                    args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
                let ok = row == vec!["dsh://open".to_string()];
                seen_scheme.push(row);
                if ok {
                    Ok(())
                } else {
                    Err("not found".to_string())
                }
            },
        )
        .expect("dsh://open fallback should succeed");
        assert_eq!(res_scheme.mode, "app_activated");
        assert_eq!(res_scheme.command, None);
        assert_eq!(
            seen_scheme,
            vec![
                vec!["-a".to_string(), "DeepSeek Harness".to_string()],
                vec!["dsh://open".to_string()],
            ]
        );

        // 4. If all launch attempts fail -> gracefully returns `copied_fallback` with `command: None`.
        let mut seen_fail: Vec<Vec<String>> = Vec::new();
        let res_fallback = open_dsh_macos_with(
            &[missing_sys],
            Some("sess-4".to_string()),
            |args| {
                seen_fail.push(args.iter().map(|a| a.to_string_lossy().into_owned()).collect());
                Err("unable to find application".to_string())
            },
        )
        .expect("missing DSH app should return copied_fallback instead of Err");
        assert_eq!(res_fallback.mode, "copied_fallback");
        assert_eq!(res_fallback.target, "DeepSeek Harness");
        assert_eq!(res_fallback.session_id.as_deref(), Some("sess-4"));
        assert_eq!(res_fallback.command, None);
        assert_eq!(
            seen_fail,
            vec![
                vec!["-a".to_string(), "DeepSeek Harness".to_string()],
                vec!["dsh://open".to_string()],
            ]
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn windows_app_exe_candidates_includes_all_dsh_install_paths() {
        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let pf = PathBuf::from(r"C:\Program Files");
        let cands = windows_app_exe_candidates("dsh_desktop", Some(&local), Some(&pf));
        assert_eq!(
            cands,
            vec![
                local
                    .join("Programs")
                    .join("DeepSeek Harness")
                    .join("DeepSeek Harness.exe"),
                local.join("DeepSeek Harness").join("DeepSeek Harness.exe"),
                pf.join("DeepSeek Harness").join("DeepSeek Harness.exe"),
            ]
        );

        let tmp = std::env::temp_dir().join(format!(
            "flock_win_dsh_exe_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let pf_dir = tmp.join("Program Files").join("DeepSeek Harness");
        std::fs::create_dir_all(&pf_dir).expect("create fake Program Files DSH dir");
        let exe_file = pf_dir.join("DeepSeek Harness.exe");
        std::fs::write(&exe_file, b"fake").expect("write fake DSH exe");

        let pf_root = tmp.join("Program Files");
        let real_cands = windows_app_exe_candidates("dsh_desktop", None, Some(&pf_root));
        assert_eq!(find_first_existing_file(&real_cands), Some(exe_file));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn find_cli_binary_in_dirs_detects_agy_on_unix_and_windows() {
        let tmp = std::env::temp_dir().join(format!(
            "flock_cli_bin_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let bin_dir = tmp.join(".local").join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create fake bin dir");

        let agy_unix = bin_dir.join("agy");
        std::fs::write(&agy_unix, b"#!/bin/sh\n").expect("write fake agy");
        let search_dirs = cli_binary_search_dirs(false, None, Some(&tmp), None);
        assert_eq!(
            find_cli_binary_in_dirs("agy", &search_dirs, false),
            Some(agy_unix)
        );
        assert_eq!(
            find_cli_binary_in_dirs("nonexistent_cli_xyz", &search_dirs, false),
            None
        );

        let win_bin_dir = tmp.join("Programs").join("Antigravity").join("bin");
        std::fs::create_dir_all(&win_bin_dir).expect("create fake win bin dir");
        let agy_win = win_bin_dir.join("agy.exe");
        std::fs::write(&agy_win, b"MZ").expect("write fake agy.exe");
        let win_dirs = cli_binary_search_dirs(true, None, None, Some(&tmp));
        assert_eq!(
            find_cli_binary_in_dirs("agy", &win_dirs, true),
            Some(agy_win)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cli_binary_search_dirs_prioritizes_chatgpt_app_codex_cli() {
        let tmp = std::env::temp_dir().join(format!(
            "flock_chatgpt_cli_dirs_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let path_bin = tmp.join("custom-path-bin");
        let user_codex_bin_dir = tmp
            .join("Applications")
            .join("ChatGPT.app")
            .join("Contents")
            .join("Resources")
            .join("codex-cli")
            .join("bin");
        std::fs::create_dir_all(&path_bin).expect("create fake PATH bin");
        std::fs::create_dir_all(&user_codex_bin_dir).expect("create fake ChatGPT.app codex-cli bin");

        let dirs = cli_binary_search_dirs(
            false,
            Some(path_bin.as_os_str()),
            Some(&tmp),
            None,
        );
        let sys_idx = dirs
            .iter()
            .position(|d| {
                d == std::path::Path::new(
                    "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin",
                )
            })
            .expect("system ChatGPT.app codex-cli bin should be present");
        let user_idx = dirs
            .iter()
            .position(|d| d == &user_codex_bin_dir)
            .expect("user ChatGPT.app codex-cli bin should be present");
        let path_idx = dirs
            .iter()
            .position(|d| d == &path_bin)
            .expect("PATH bin should be present");
        assert!(sys_idx < user_idx);
        assert!(user_idx < path_idx);

        let user_codex = user_codex_bin_dir.join("codex");
        let path_codex = path_bin.join("codex");
        std::fs::write(&user_codex, b"#!/bin/sh\n").expect("write fake user ChatGPT codex");
        std::fs::write(&path_codex, b"#!/bin/sh\n").expect("write fake PATH codex");
        let user_only_dirs = vec![user_codex_bin_dir.clone(), path_bin.clone()];
        assert_eq!(
            find_cli_binary_in_dirs("codex", &user_only_dirs, false),
            Some(user_codex)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_home_and_expand_tilde_support_windows_and_unix() {
        assert_eq!(
            resolve_home_dir(
                true,
                Some(std::ffi::OsString::from("/c/msys")),
                Some(std::ffi::OsString::from(r"C:\Users\win")),
                None,
                None,
            ),
            Some(PathBuf::from(r"C:\Users\win"))
        );
        assert_eq!(
            resolve_home_dir(
                false,
                Some(std::ffi::OsString::from("/Users/mac")),
                Some(std::ffi::OsString::from("/ignored")),
                None,
                None,
            ),
            Some(PathBuf::from("/Users/mac"))
        );
        assert_eq!(
            expand_tilde_with_home(r"~\.config\flock\avatar.png", Some(PathBuf::from("/home/u"))),
            PathBuf::from("/home/u").join(r".config\flock\avatar.png")
        );
        assert_eq!(
            expand_tilde_with_home("~/.config/flock/avatar.png", Some(PathBuf::from("/home/u"))),
            PathBuf::from("/home/u").join(".config/flock/avatar.png")
        );
    }

    #[test]
    fn normalize_windows_path_entry_preserves_drive_root_backslash() {
        assert_eq!(
            normalize_windows_path_entry(std::path::Path::new(r"E:\")),
            Some(r"E:\".to_string())
        );
        assert_eq!(
            normalize_windows_path_entry(std::path::Path::new(r"E:\\\")),
            Some(r"E:\".to_string())
        );
        assert_eq!(
            normalize_windows_path_entry(std::path::Path::new("e:/")),
            Some(r"e:\".to_string())
        );
        assert_eq!(
            normalize_windows_path_entry(std::path::Path::new(
                r"C:\Users\cc\AppData\Local\Flock\"
            )),
            Some(r"C:\Users\cc\AppData\Local\Flock".to_string())
        );
        assert_eq!(
            normalize_windows_path_entry(std::path::Path::new(
                r"C:\Users\cc\AppData\Local\Flock"
            )),
            Some(r"C:\Users\cc\AppData\Local\Flock".to_string())
        );
        assert_eq!(
            normalize_windows_path_entry(std::path::Path::new("")),
            None
        );
        assert_eq!(
            normalize_windows_path_entry(std::path::Path::new("   ")),
            None
        );
    }

    #[test]
    fn parse_windows_display_icon_handles_quotes_indices_and_plain_paths() {
        assert_eq!(
            parse_windows_display_icon(r#""E:\dsh\DeepSeek Harness.exe",0"#),
            Some((r"E:\dsh\DeepSeek Harness.exe".to_string(), 0))
        );
        assert_eq!(
            parse_windows_display_icon(
                r"C:\Users\cc\AppData\Local\Programs\antigravity\Antigravity.exe,0"
            ),
            Some((
                r"C:\Users\cc\AppData\Local\Programs\antigravity\Antigravity.exe".to_string(),
                0
            ))
        );
        assert_eq!(
            parse_windows_display_icon(r"C:\app\app.exe,-101"),
            Some((r"C:\app\app.exe".to_string(), -101))
        );
        assert_eq!(
            parse_windows_display_icon(r"C:\app\icon.ico"),
            Some((r"C:\app\icon.ico".to_string(), 0))
        );
        assert_eq!(parse_windows_display_icon(""), None);
        assert_eq!(parse_windows_display_icon(",0"), None);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn resolve_windows_app_icons_extracts_installed_apps_into_temp_cache() {
        let dir = std::env::temp_dir().join(format!(
            "flock_win_icon_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let icons =
            resolve_windows_app_icons(&dir, &["antigravity", "dsh", "chatgpt", "claude", "grok"]);
        for url in icons.values() {
            assert!(
                url.starts_with("data:image/png;base64,"),
                "expected PNG data URL"
            );
        }
        // On a machine with any of these installed, verify cache file was persisted.
        if !icons.is_empty() {
            let cache_dir = dir.join("cache").join("avatars");
            assert!(cache_dir.is_dir());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chatgpt_macos_open_supports_deep_link_app_fallback_and_cli_override() {
        let tmp = std::env::temp_dir().join(format!(
            "flock_chatgpt_open_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let chatgpt_app = tmp.join("Applications").join("ChatGPT.app");
        let missing_app = tmp.join("Applications").join("MissingChatGPT.app");
        std::fs::create_dir_all(&chatgpt_app).expect("create fake ChatGPT.app");
        let fake_cli = tmp.join("codex");
        std::fs::write(&fake_cli, b"#!/bin/sh\n").expect("create fake codex cli");

        assert_eq!(
            resolve_deep_link_url("chatgpt", Some("thread-123")),
            Some("codex://threads/thread-123".to_string())
        );
        assert_eq!(
            resolve_deep_link_url("codex", Some("thread-123")),
            Some("codex://threads/thread-123".to_string())
        );
        assert_eq!(resolve_deep_link_url("chatgpt", None), None);
        assert_eq!(resolve_deep_link_url("antigravity", Some("conv-1")), None);

        // 1. app_first + ChatGPT.app + session_id => opens codex://threads/<id>
        let mut seen_open: Vec<Vec<String>> = Vec::new();
        let res_dl = open_chatgpt_macos_with(
            std::slice::from_ref(&chatgpt_app),
            Some(fake_cli.clone()),
            Some("app_first"),
            Some("thread-123".to_string()),
            None,
            |args| {
                seen_open.push(args.iter().map(|a| a.to_string_lossy().into_owned()).collect());
                Ok(())
            },
            |_, _, _| unreachable!("should not invoke terminal when deep link succeeds"),
        )
        .expect("deep link launch should succeed");
        assert_eq!(res_dl.mode, "app_activated");
        assert_eq!(res_dl.target, "ChatGPT");
        assert_eq!(
            seen_open,
            vec![vec!["codex://threads/thread-123".to_string()]]
        );

        // 2. app_first + ChatGPT.app + deep link fails => falls back to `open -a <ChatGPT.app>`
        let mut seen_fallback_app: Vec<Vec<String>> = Vec::new();
        let res_app = open_chatgpt_macos_with(
            std::slice::from_ref(&chatgpt_app),
            Some(fake_cli.clone()),
            None,
            Some("thread-123".to_string()),
            None,
            |args| {
                let row: Vec<String> =
                    args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
                let is_dl = row.first().map(|s| s.starts_with("codex://")).unwrap_or(false);
                seen_fallback_app.push(row);
                if is_dl {
                    Err("no handler".to_string())
                } else {
                    Ok(())
                }
            },
            |_, _, _| unreachable!("should not invoke terminal when app bundle succeeds"),
        )
        .expect("app bundle fallback should succeed");
        assert_eq!(res_app.mode, "app_activated");
        assert_eq!(
            seen_fallback_app,
            vec![
                vec!["codex://threads/thread-123".to_string()],
                vec![
                    "-a".to_string(),
                    chatgpt_app.to_string_lossy().into_owned()
                ],
            ]
        );

        // 3. cli_only bypasses ChatGPT.app and opens Terminal with resolved codex bin
        let res_cli = open_chatgpt_macos_with(
            std::slice::from_ref(&chatgpt_app),
            Some(fake_cli.clone()),
            Some("cli_only"),
            Some("thread-123".to_string()),
            None,
            |_| unreachable!("cli_only must not open GUI app"),
            |bin, sid, _| {
                Ok(OpenInHarnessResult {
                    mode: "terminal_session".to_string(),
                    target: "Terminal".to_string(),
                    session_id: sid,
                    command: bin.map(|p| p.to_string_lossy().into_owned()),
                    message: "ok".to_string(),
                })
            },
        )
        .expect("cli_only should launch terminal");
        assert_eq!(res_cli.mode, "terminal_session");
        assert_eq!(
            res_cli.command.as_deref(),
            Some(fake_cli.to_string_lossy().as_ref())
        );

        // 4. app_first + missing ChatGPT.app => falls back to terminal
        let res_no_app = open_chatgpt_macos_with(
            std::slice::from_ref(&missing_app),
            Some(fake_cli),
            Some("app_first"),
            Some("thread-123".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |bin, sid, _| {
                Ok(OpenInHarnessResult {
                    mode: "terminal_session".to_string(),
                    target: "Terminal".to_string(),
                    session_id: sid,
                    command: bin.map(|p| p.to_string_lossy().into_owned()),
                    message: "ok".to_string(),
                })
            },
        )
        .expect("missing app should fall back to terminal");
        assert_eq!(res_no_app.mode, "terminal_session");

        // 5. app_only + missing ChatGPT.app => copied_fallback (does NOT fall back to terminal)
        let res_app_only = open_chatgpt_macos_with(
            &[missing_app],
            Some(tmp.join("codex")),
            Some("app_only"),
            Some("thread-123".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |_, _, _| unreachable!("app_only must not fall back to terminal"),
        )
        .expect("app_only missing app should return copied_fallback");
        assert_eq!(res_app_only.mode, "copied_fallback");
        assert_eq!(
            res_app_only.command.as_deref(),
            Some("codex resume 'thread-123'")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claude_macos_open_supports_deep_link_app_fallback_and_cli_override() {
        let tmp = std::env::temp_dir().join(format!(
            "flock_claude_open_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let claude_app = tmp.join("Applications").join("Claude.app");
        let missing_app = tmp.join("Applications").join("MissingClaude.app");
        std::fs::create_dir_all(&claude_app).expect("create fake Claude.app");
        let fake_cli = tmp.join("claude");
        std::fs::write(&fake_cli, b"#!/bin/sh\n").expect("create fake claude cli");

        assert_eq!(
            resolve_deep_link_url("claude", Some("sess-123")),
            Some("claude://resume?session=sess-123".to_string())
        );
        assert_eq!(
            resolve_deep_link_url("claude_code", Some("sess-123")),
            Some("claude://resume?session=sess-123".to_string())
        );
        assert_eq!(resolve_deep_link_url("claude", None), None);
        assert_eq!(resolve_deep_link_url("claude", Some("bad&param")), None);

        // 1. app_first + Claude.app + session_id => opens claude://resume?session=<id>
        let mut seen_open: Vec<Vec<String>> = Vec::new();
        let res_dl = open_claude_macos_with(
            std::slice::from_ref(&claude_app),
            Some(fake_cli.clone()),
            Some("app_first"),
            Some("sess-123".to_string()),
            None,
            |args| {
                seen_open.push(args.iter().map(|a| a.to_string_lossy().into_owned()).collect());
                Ok(())
            },
            |_, _, _| unreachable!("should not invoke terminal when deep link succeeds"),
        )
        .expect("deep link launch should succeed");
        assert_eq!(res_dl.mode, "app_activated");
        assert_eq!(res_dl.target, "Claude");
        assert_eq!(
            seen_open,
            vec![vec!["claude://resume?session=sess-123".to_string()]]
        );

        // 2. app_first + Claude.app + deep link fails => falls back to `open -a <Claude.app>`
        let mut seen_fallback_app: Vec<Vec<String>> = Vec::new();
        let res_app = open_claude_macos_with(
            std::slice::from_ref(&claude_app),
            Some(fake_cli.clone()),
            None,
            Some("sess-123".to_string()),
            None,
            |args| {
                let row: Vec<String> =
                    args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
                let is_dl = row.first().map(|s| s.starts_with("claude://")).unwrap_or(false);
                seen_fallback_app.push(row);
                if is_dl {
                    Err("no handler".to_string())
                } else {
                    Ok(())
                }
            },
            |_, _, _| unreachable!("should not invoke terminal when app bundle succeeds"),
        )
        .expect("app bundle fallback should succeed");
        assert_eq!(res_app.mode, "app_activated");
        assert_eq!(
            seen_fallback_app,
            vec![
                vec!["claude://resume?session=sess-123".to_string()],
                vec![
                    "-a".to_string(),
                    claude_app.to_string_lossy().into_owned()
                ],
            ]
        );

        // 3. cli_only bypasses Claude.app and opens Terminal with resolved claude bin
        let res_cli = open_claude_macos_with(
            std::slice::from_ref(&claude_app),
            Some(fake_cli.clone()),
            Some("cli_only"),
            Some("sess-123".to_string()),
            None,
            |_| unreachable!("cli_only must not open GUI app"),
            |bin, sid, _| {
                Ok(OpenInHarnessResult {
                    mode: "terminal_session".to_string(),
                    target: "Terminal".to_string(),
                    session_id: sid,
                    command: bin.map(|p| p.to_string_lossy().into_owned()),
                    message: "ok".to_string(),
                })
            },
        )
        .expect("cli_only should launch terminal");
        assert_eq!(res_cli.mode, "terminal_session");
        assert_eq!(
            res_cli.command.as_deref(),
            Some(fake_cli.to_string_lossy().as_ref())
        );

        // 4. app_first + missing Claude.app => falls back to terminal
        let res_no_app = open_claude_macos_with(
            std::slice::from_ref(&missing_app),
            Some(fake_cli),
            Some("app_first"),
            Some("sess-123".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |bin, sid, _| {
                Ok(OpenInHarnessResult {
                    mode: "terminal_session".to_string(),
                    target: "Terminal".to_string(),
                    session_id: sid,
                    command: bin.map(|p| p.to_string_lossy().into_owned()),
                    message: "ok".to_string(),
                })
            },
        )
        .expect("missing app should fall back to terminal");
        assert_eq!(res_no_app.mode, "terminal_session");

        // 5. app_only + missing Claude.app => copied_fallback (does NOT fall back to terminal)
        let res_app_only = open_claude_macos_with(
            &[missing_app],
            Some(tmp.join("claude")),
            Some("app_only"),
            Some("sess-123".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |_, _, _| unreachable!("app_only must not fall back to terminal"),
        )
        .expect("app_only missing app should return copied_fallback");
        assert_eq!(res_app_only.mode, "copied_fallback");
        assert_eq!(
            res_app_only.command.as_deref(),
            Some("claude --resume 'sess-123'")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claude_windows_exe_and_cli_dirs_include_expected_paths() {
        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let pf = PathBuf::from(r"C:\Program Files");
        let cands = windows_app_exe_candidates("claude", Some(&local), Some(&pf));
        assert_eq!(
            cands,
            vec![
                local.join("AnthropicClaude").join("Claude.exe"),
                local.join("Programs").join("Claude").join("Claude.exe"),
                local.join("Claude").join("Claude.exe"),
                pf.join("Claude").join("Claude.exe"),
            ]
        );

        let tmp = std::env::temp_dir().join(format!(
            "flock_claude_cli_dirs_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let claude_local = tmp.join(".claude").join("local");
        std::fs::create_dir_all(&claude_local).expect("create fake ~/.claude/local");
        let claude_bin = claude_local.join("claude");
        std::fs::write(&claude_bin, b"#!/bin/sh\n").expect("write fake claude bin");

        let unix_dirs = cli_binary_search_dirs(false, None, Some(&tmp), None);
        assert_eq!(
            find_cli_binary_in_dirs("claude", &unix_dirs, false),
            Some(claude_bin)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn grok_normalize_and_resume_command_builds_agent_and_fallback_commands() {
        for alias in [
            "grok",
            "grok_build",
            "grok-build",
            "grokbuild",
            "cursor",
            "cursor_agent",
            "cursor-agent",
            "agent",
        ] {
            assert_eq!(normalize_open_kind(alias), "grok", "alias={alias}");
        }

        assert_eq!(
            build_cli_resume_command_with_bin("grok", None, Some("sess-123"), None).as_deref(),
            Some("agent --resume 'sess-123'")
        );
        assert_eq!(
            build_cli_resume_command_with_bin("cursor", None, None, None).as_deref(),
            Some("agent")
        );

        let tmp = std::env::temp_dir().join(format!(
            "flock_grok_resume_cmd_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp workspace");

        let agent_bin = tmp.join("agent");
        let cursor_agent_bin = tmp.join("cursor-agent");
        let wrapper_bin = tmp.join("grok-build");

        assert_eq!(
            build_cli_resume_command_with_bin(
                "grok",
                Some(&agent_bin),
                Some("sess-123"),
                Some(&tmp.to_string_lossy()),
            )
            .as_deref(),
            Some(
                format!(
                    "cd '{}' && '{}' --resume 'sess-123'",
                    tmp.to_string_lossy(),
                    agent_bin.to_string_lossy()
                )
                .as_str()
            )
        );
        assert_eq!(
            build_cli_resume_command_with_bin(
                "grok",
                Some(&cursor_agent_bin),
                Some("sess-123"),
                None,
            )
            .as_deref(),
            Some(format!("'{}' --resume 'sess-123'", cursor_agent_bin.to_string_lossy()).as_str())
        );
        assert_eq!(
            build_cli_resume_command_with_bin("grok", Some(&wrapper_bin), Some("sess-123"), None)
                .as_deref(),
            Some(
                format!(
                    "'{}' agent --resume 'sess-123'",
                    wrapper_bin.to_string_lossy()
                )
                .as_str()
            )
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn grok_macos_open_supports_app_bundle_cli_override_and_fallback() {
        let tmp = std::env::temp_dir().join(format!(
            "flock_grok_open_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let grok_app = tmp.join("Applications").join("Grok Build.app");
        let cursor_app = tmp.join("Applications").join("Cursor.app");
        let missing_app = tmp.join("Applications").join("MissingGrok.app");
        std::fs::create_dir_all(&grok_app).expect("create fake Grok Build.app");
        std::fs::create_dir_all(&cursor_app).expect("create fake Cursor.app");
        let fake_cli = tmp.join("agent");
        std::fs::write(&fake_cli, b"#!/bin/sh\n").expect("create fake agent cli");

        // 1. app_first + Grok Build.app => opens `open -a <Grok Build.app>`
        let mut seen_grok_open: Vec<Vec<String>> = Vec::new();
        let res_grok = open_grok_macos_with(
            &[grok_app.clone(), cursor_app.clone()],
            Some(fake_cli.clone()),
            Some("app_first"),
            Some("sess-123".to_string()),
            None,
            |args| {
                seen_grok_open.push(args.iter().map(|a| a.to_string_lossy().into_owned()).collect());
                Ok(())
            },
            |_, _, _| unreachable!("should not invoke terminal when Grok Build.app succeeds"),
        )
        .expect("Grok Build.app launch should succeed");
        assert_eq!(res_grok.mode, "app_activated");
        assert_eq!(res_grok.target, "Grok Build");
        assert_eq!(res_grok.session_id.as_deref(), Some("sess-123"));
        assert_eq!(
            seen_grok_open,
            vec![vec!["-a".to_string(), grok_app.to_string_lossy().into_owned()]]
        );

        // 2. app_only + missing Grok Build.app + Cursor.app => falls back to `open -a <Cursor.app>`
        let mut seen_cursor_open: Vec<Vec<String>> = Vec::new();
        let res_cursor = open_grok_macos_with(
            &[missing_app.clone(), cursor_app.clone()],
            Some(fake_cli.clone()),
            Some("app_only"),
            Some("sess-123".to_string()),
            None,
            |args| {
                seen_cursor_open.push(args.iter().map(|a| a.to_string_lossy().into_owned()).collect());
                Ok(())
            },
            |_, _, _| unreachable!("app_only must not invoke terminal"),
        )
        .expect("Cursor.app fallback should succeed");
        assert_eq!(res_cursor.mode, "app_activated");
        assert_eq!(
            seen_cursor_open,
            vec![vec!["-a".to_string(), cursor_app.to_string_lossy().into_owned()]]
        );

        // 3. cli_only bypasses Grok Build.app and opens Terminal with resolved agent bin
        let res_cli = open_grok_macos_with(
            std::slice::from_ref(&grok_app),
            Some(fake_cli.clone()),
            Some("cli_only"),
            Some("sess-123".to_string()),
            None,
            |_| unreachable!("cli_only must not open GUI app"),
            |bin, sid, _| {
                Ok(OpenInHarnessResult {
                    mode: "terminal_session".to_string(),
                    target: "Terminal".to_string(),
                    session_id: sid,
                    command: bin.map(|p| p.to_string_lossy().into_owned()),
                    message: "ok".to_string(),
                })
            },
        )
        .expect("cli_only should launch terminal");
        assert_eq!(res_cli.mode, "terminal_session");
        assert_eq!(
            res_cli.command.as_deref(),
            Some(fake_cli.to_string_lossy().as_ref())
        );

        // 4. app_first + missing app => falls back to terminal
        let res_no_app = open_grok_macos_with(
            std::slice::from_ref(&missing_app),
            Some(fake_cli),
            Some("app_first"),
            Some("sess-123".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |bin, sid, _| {
                Ok(OpenInHarnessResult {
                    mode: "terminal_session".to_string(),
                    target: "Terminal".to_string(),
                    session_id: sid,
                    command: bin.map(|p| p.to_string_lossy().into_owned()),
                    message: "ok".to_string(),
                })
            },
        )
        .expect("missing app should fall back to terminal");
        assert_eq!(res_no_app.mode, "terminal_session");

        // 5. app_only + missing app => copied_fallback (does NOT fall back to terminal)
        let res_app_only = open_grok_macos_with(
            &[missing_app],
            Some(tmp.join("agent")),
            Some("app_only"),
            Some("sess-123".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |_, _, _| unreachable!("app_only must not fall back to terminal"),
        )
        .expect("app_only missing app should return copied_fallback");
        assert_eq!(res_app_only.mode, "copied_fallback");
        assert_eq!(
            res_app_only.command.as_deref(),
            Some("agent --resume 'sess-123'")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn grok_windows_exe_and_cli_dirs_include_expected_paths() {
        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let pf = PathBuf::from(r"C:\Program Files");
        let cands = windows_app_exe_candidates("grok", Some(&local), Some(&pf));
        assert_eq!(
            cands,
            vec![
                local.join("Programs").join("Grok Build").join("Grok Build.exe"),
                local.join("Grok Build").join("Grok Build.exe"),
                local.join("Programs").join("cursor").join("Cursor.exe"),
                local.join("Programs").join("Cursor").join("Cursor.exe"),
                local.join("Cursor").join("Cursor.exe"),
                pf.join("Grok Build").join("Grok Build.exe"),
                pf.join("Cursor").join("Cursor.exe"),
            ]
        );

        let tmp = std::env::temp_dir().join(format!(
            "flock_grok_cli_dirs_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let local_bin_dir = tmp.join(".local").join("bin");
        let cursor_bin_dir = tmp.join(".cursor").join("bin");
        let app_bin_dir = tmp
            .join("Applications")
            .join("Grok Build.app")
            .join("Contents")
            .join("Resources")
            .join("app")
            .join("bin");
        std::fs::create_dir_all(&local_bin_dir).expect("create fake ~/.local/bin");
        std::fs::create_dir_all(&cursor_bin_dir).expect("create fake ~/.cursor/bin");
        std::fs::create_dir_all(&app_bin_dir).expect("create fake Grok Build.app/bin");

        let agent_bin = local_bin_dir.join("agent");
        let cursor_agent_bin = cursor_bin_dir.join("cursor-agent");
        let grok_build_bin = app_bin_dir.join("grok-build");
        std::fs::write(&agent_bin, b"#!/bin/sh\n").expect("write fake agent");
        std::fs::write(&cursor_agent_bin, b"#!/bin/sh\n").expect("write fake cursor-agent");
        std::fs::write(&grok_build_bin, b"#!/bin/sh\n").expect("write fake grok-build");

        let unix_dirs = cli_binary_search_dirs(false, None, Some(&tmp), None);
        assert!(unix_dirs.contains(&local_bin_dir));
        assert!(unix_dirs.contains(&cursor_bin_dir));
        assert!(unix_dirs.contains(&app_bin_dir));

        let scoped_dirs: Vec<PathBuf> = unix_dirs
            .into_iter()
            .filter(|d| d.starts_with(&tmp))
            .collect();
        assert_eq!(
            find_cli_binary_in_dirs("agent", &scoped_dirs, false),
            Some(agent_bin)
        );
        assert_eq!(
            find_cli_binary_in_dirs("cursor-agent", &scoped_dirs, false),
            Some(cursor_agent_bin)
        );
        assert_eq!(
            find_cli_binary_in_dirs("grok-build", &scoped_dirs, false),
            Some(grok_build_bin)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn macos_app_icns_resolution_prefers_bundle_icon_over_document_icons() {
        let tmp = std::env::temp_dir().join(format!(
            "flock_grok_icns_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let app = tmp.join("Grok Build.app");
        let contents = app.join("Contents");
        let res = contents.join("Resources");
        std::fs::create_dir_all(&res).expect("create fake Grok Build.app/Contents/Resources");

        let bat_icns = res.join("bat.icns");
        let cursor_icns = res.join("Cursor.icns");
        let custom_icns = res.join("BrandIcon.icns");
        std::fs::write(&bat_icns, b"icns-bat").expect("write bat.icns");
        std::fs::write(&cursor_icns, b"icns-cursor").expect("write Cursor.icns");
        std::fs::write(&custom_icns, b"icns-brand").expect("write BrandIcon.icns");

        // Without Info.plist, prefers Cursor.icns over document-type bat.icns
        assert_eq!(resolve_macos_app_icns_path(&app), Some(cursor_icns));

        // With Info.plist CFBundleIconFile, prefers the declared bundle icon
        std::fs::write(
            contents.join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIconFile</key>
  <string>BrandIcon</string>
</dict></plist>"#,
        )
        .expect("write Info.plist");
        assert_eq!(resolve_macos_app_icns_path(&app), Some(custom_icns));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codebuddy_cn_normalizes_deep_link_and_resume_commands() {
        assert_eq!(normalize_open_kind("codebuddy_cn"), "codebuddy_cn");
        assert_eq!(normalize_open_kind("codebuddy-cn"), "codebuddy_cn");
        assert_eq!(normalize_open_kind("codebuddy_cn_cli"), "codebuddy_cn");
        assert_eq!(normalize_open_kind("codebuddy-cn-cli"), "codebuddy_cn");
        assert_eq!(normalize_open_kind("buddycn"), "codebuddy_cn");
        assert_eq!(normalize_open_kind("workbuddy"), "");
        assert_eq!(normalize_open_kind("workbuddy_ai"), "");
        assert_eq!(normalize_open_kind("codebuddy"), "");

        assert_eq!(
            resolve_deep_link_url("codebuddy_cn", None),
            Some("codebuddycn://".to_string())
        );

        let tmp = std::env::temp_dir().join(format!(
            "flock_buddy_resume_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).expect("create temp workspace");

        let cb_bin_dir = tmp.join(".codebuddy").join("bin");
        std::fs::create_dir_all(&cb_bin_dir).expect("create ~/.codebuddy/bin");
        let buddycn_bin = cb_bin_dir.join("buddycn");
        std::fs::write(&buddycn_bin, b"#!/bin/sh\n").expect("write buddycn");

        assert_eq!(
            build_cli_resume_command_with_bin_and_home(
                "codebuddy_cn",
                Some(&buddycn_bin),
                Some("cn-sid"),
                None,
                Some(&tmp),
            )
            .as_deref(),
            Some(format!("'{}' --cli -- -r 'cn-sid'", buddycn_bin.to_string_lossy()).as_str())
        );
        assert_eq!(
            build_cli_resume_command_with_bin_and_home(
                "codebuddy_cn_cli",
                None,
                None,
                None,
                Some(&tmp),
            )
            .as_deref(),
            Some("buddycn --cli")
        );

        let unix_dirs = cli_binary_search_dirs(false, None, Some(&tmp), None);
        assert!(unix_dirs.contains(&cb_bin_dir));
        assert_eq!(
            find_cli_binary_in_dirs("buddycn", &unix_dirs, false),
            Some(buddycn_bin)
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codebuddy_cn_macos_gui_cli_and_windows_candidates_and_icns_work() {
        let tmp = std::env::temp_dir().join(format!(
            "flock_buddy_open_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);

        // macOS icns resolution for CodeBuddy CN.app
        let cbcn_app = tmp.join("Applications").join("CodeBuddy CN.app");
        let cbcn_res = cbcn_app.join("Contents").join("Resources");
        std::fs::create_dir_all(&cbcn_res).expect("create CodeBuddy CN.app");
        let cbcn_icns = cbcn_res.join("CodeBuddy CN.icns");
        std::fs::write(&cbcn_icns, b"icns-cbcn").expect("write CodeBuddy CN.icns");
        assert_eq!(resolve_macos_app_icns_path(&cbcn_app), Some(cbcn_icns));

        let fake_buddycn = tmp.join("buddycn");
        std::fs::write(&fake_buddycn, b"#!/bin/sh\n").expect("write fake buddycn");
        let (cn_target, _, cn_dl_msg, cn_nf_msg) = buddy_macos_spec("codebuddy_cn").unwrap();

        // 1. app_first + CodeBuddy CN.app -> deep link first, then falls back to `open -a <bundle>`
        let mut seen_gui: Vec<Vec<String>> = Vec::new();
        let res_cn = open_dual_mode_macos_with(
            "codebuddy_cn",
            cn_target,
            cn_dl_msg,
            cn_nf_msg,
            std::slice::from_ref(&cbcn_app),
            Some(fake_buddycn.clone()),
            Some("app_first"),
            Some("cn-1".to_string()),
            None,
            |args| {
                let row: Vec<String> =
                    args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
                let is_dl = row
                    .first()
                    .map(|s| s.starts_with("codebuddycn://"))
                    .unwrap_or(false);
                seen_gui.push(row);
                if is_dl {
                    Err("no handler".to_string())
                } else {
                    Ok(())
                }
            },
            |_, _, _| unreachable!("should not invoke terminal when app bundle succeeds"),
        )
        .expect("CodeBuddy CN.app launch should succeed");
        assert_eq!(res_cn.mode, "app_activated");
        assert_eq!(res_cn.target, "CodeBuddy CN");
        assert_eq!(
            seen_gui,
            vec![
                vec!["codebuddycn://".to_string()],
                vec!["-a".to_string(), cbcn_app.to_string_lossy().into_owned()],
            ]
        );

        // 2. cli_only + CodeBuddy CN.app -> bypasses GUI app and opens Terminal with buddycn
        let res_cn_cli = open_dual_mode_macos_with(
            "codebuddy_cn",
            cn_target,
            cn_dl_msg,
            cn_nf_msg,
            std::slice::from_ref(&cbcn_app),
            Some(fake_buddycn.clone()),
            Some("cli_only"),
            Some("cn-1".to_string()),
            None,
            |_| unreachable!("cli_only must not open GUI app"),
            |bin, sid, _| {
                Ok(OpenInHarnessResult {
                    mode: "terminal_session".to_string(),
                    target: "Terminal".to_string(),
                    session_id: sid,
                    command: bin.map(|p| p.to_string_lossy().into_owned()),
                    message: "ok".to_string(),
                })
            },
        )
        .expect("cli_only should launch terminal");
        assert_eq!(res_cn_cli.mode, "terminal_session");
        assert_eq!(
            res_cn_cli.command.as_deref(),
            Some(fake_buddycn.to_string_lossy().as_ref())
        );

        // 3. app_first + missing CodeBuddy CN.app + buddycn CLI -> falls back to Terminal
        let missing = tmp.join("Missing.app");
        let res_cn_fallback = open_dual_mode_macos_with(
            "codebuddy_cn",
            cn_target,
            cn_dl_msg,
            cn_nf_msg,
            std::slice::from_ref(&missing),
            Some(fake_buddycn.clone()),
            Some("app_first"),
            Some("cn-9".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |bin, sid, _| {
                Ok(OpenInHarnessResult {
                    mode: "terminal_session".to_string(),
                    target: "Terminal".to_string(),
                    session_id: sid,
                    command: bin.map(|p| p.to_string_lossy().into_owned()),
                    message: "ok".to_string(),
                })
            },
        )
        .expect("missing app should fall back to terminal");
        assert_eq!(res_cn_fallback.mode, "terminal_session");
        assert_eq!(
            res_cn_fallback.command.as_deref(),
            Some(fake_buddycn.to_string_lossy().as_ref())
        );

        // 4. app_only + missing CodeBuddy CN.app -> copied_fallback with `buddycn --cli -- -r 'cn-9'`
        let res_cli_missing = open_dual_mode_macos_with(
            "codebuddy_cn",
            cn_target,
            cn_dl_msg,
            cn_nf_msg,
            std::slice::from_ref(&missing),
            Some(fake_buddycn),
            Some("app_only"),
            Some("cn-9".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |_, _, _| unreachable!("app_only must not fall back to terminal"),
        )
        .expect("app_only missing app should return copied_fallback");
        assert_eq!(res_cli_missing.mode, "copied_fallback");
        assert_eq!(
            res_cli_missing.command.as_deref(),
            Some("buddycn --cli -- -r 'cn-9'")
        );

        // 5. missing app and missing CLI -> copied_fallback with command
        let res_both_missing = open_dual_mode_macos_with(
            "codebuddy_cn",
            cn_target,
            cn_dl_msg,
            cn_nf_msg,
            std::slice::from_ref(&missing),
            None,
            Some("app_first"),
            Some("cn-7".to_string()),
            None,
            |_| unreachable!("missing app should not call open"),
            |_, _, _| unreachable!("missing cli should not invoke terminal"),
        )
        .expect("missing both should return copied_fallback");
        assert_eq!(res_both_missing.mode, "copied_fallback");
        assert_eq!(
            res_both_missing.command.as_deref(),
            Some("buddycn --cli -- -r 'cn-7'")
        );

        // Windows exe candidates
        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let pf = PathBuf::from(r"C:\Program Files");
        assert!(windows_app_exe_candidates("codebuddy_cn", Some(&local), Some(&pf))
            .contains(&local.join("Programs").join("CodeBuddy CN").join("CodeBuddy CN.exe")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn zcode_normalizes_deep_link_bundled_and_standalone_resume_commands() {
        assert_eq!(normalize_open_kind("zcode"), "zcode");
        assert_eq!(normalize_open_kind("zc"), "zcode");
        assert_eq!(normalize_open_kind("z-code"), "zcode");
        assert_eq!(normalize_open_kind("z_code"), "zcode");
        assert_eq!(normalize_open_kind("zcode_cli"), "zcode");
        assert_eq!(normalize_open_kind("zcode-cli"), "zcode");

        assert_eq!(
            resolve_deep_link_url("zcode", None),
            Some("zcode://".to_string())
        );

        let tmp = std::env::temp_dir().join(format!(
            "flock_zcode_resume_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).expect("create temp workspace");

        // 1. Standalone binary command
        let standalone_bin = tmp.join(".zcode").join("bin").join("zcode");
        std::fs::create_dir_all(standalone_bin.parent().unwrap()).unwrap();
        std::fs::write(&standalone_bin, b"#!/bin/sh\n").unwrap();
        let standalone_cmd = build_cli_resume_command_with_bin_and_home(
            "zcode",
            Some(&standalone_bin),
            Some("sess_123"),
            Some(&ws.to_string_lossy()),
            Some(&tmp),
        )
        .unwrap();
        assert!(standalone_cmd.contains("--resume 'sess_123'"));
        assert!(standalone_cmd.contains("--cwd"));
        assert!(!standalone_cmd.contains("ELECTRON_RUN_AS_NODE"));

        // 2. Bundled ZCode.app Electron command (contains ELECTRON_RUN_AS_NODE=1 and glm/zcode.cjs)
        let app_dir = tmp.join("Applications").join("ZCode.app");
        let exe = app_dir.join("Contents").join("MacOS").join("ZCode");
        let cjs = app_dir
            .join("Contents")
            .join("Resources")
            .join("glm")
            .join("zcode.cjs");
        let icns = app_dir
            .join("Contents")
            .join("Resources")
            .join("icon.icns");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(cjs.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"bin").unwrap();
        std::fs::write(&cjs, b"// js").unwrap();
        std::fs::write(&icns, b"icns-zcode").unwrap();
        assert_eq!(resolve_macos_app_icns_path(&app_dir), Some(icns));

        let bundled_cmd = build_cli_resume_command_with_bin_and_home(
            "zcode",
            Some(&exe),
            Some("sess_456"),
            None,
            Some(&tmp),
        )
        .unwrap();
        assert!(bundled_cmd.starts_with("ELECTRON_RUN_AS_NODE=1 "));
        assert!(bundled_cmd.contains("zcode.cjs"));
        assert!(bundled_cmd.contains("--resume 'sess_456'"));

        let helper_exe = app_dir
            .join("Contents")
            .join("Frameworks")
            .join("ZCode Helper.app")
            .join("Contents")
            .join("MacOS")
            .join("ZCode Helper");
        std::fs::create_dir_all(helper_exe.parent().unwrap()).unwrap();
        std::fs::write(&helper_exe, b"bin").unwrap();
        let helper_cmd = build_cli_resume_command_with_bin_and_home(
            "zcode",
            Some(&helper_exe),
            Some("sess_789"),
            None,
            Some(&tmp),
        )
        .unwrap();
        assert!(helper_cmd.starts_with("ELECTRON_RUN_AS_NODE=1 "));
        assert!(helper_cmd.contains("ZCode Helper"));
        assert!(helper_cmd.contains("zcode.cjs"));
        assert!(helper_cmd.contains("--resume 'sess_789'"));

        // 3. Windows exe candidates
        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let pf = PathBuf::from(r"C:\Program Files");
        assert!(
            windows_app_exe_candidates("zcode", Some(&local), Some(&pf))
                .contains(&local.join("Programs").join("ZCode").join("ZCode.exe"))
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn qoder_and_kimi_normalize_deep_link_resume_and_candidates() {
        for alias in ["qoder", "qodercli", "qoder_cli", "qoder-cli", "qoderclicn"] {
            assert_eq!(normalize_open_kind(alias), "qoder");
        }
        for alias in [
            "kimi",
            "kimi_code",
            "kimi-code",
            "kimicode",
            "kimi_cli",
            "kimi-cli",
            "moonshot",
        ] {
            assert_eq!(normalize_open_kind(alias), "kimi");
        }

        assert_eq!(
            resolve_deep_link_url("qoder", None),
            Some("qoder://".to_string())
        );
        assert_eq!(resolve_deep_link_url("kimi", Some("s1")), None);

        let tmp = std::env::temp_dir().join(format!(
            "flock_qoder_kimi_resume_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let ws = tmp.join("project");
        std::fs::create_dir_all(&ws).expect("create temp workspace");
        let ws_str = ws.to_string_lossy().to_string();

        // Qoder: `qoder -w <cwd> -r <sid>` when cwd is present, `qoder -r <sid>` without cwd
        let qoder_bin = tmp.join(".local").join("bin").join("qoder");
        let qoder_cmd_ws = build_cli_resume_command_with_bin_and_home(
            "qoder",
            Some(&qoder_bin),
            Some("qoder_sess_1"),
            Some(&ws_str),
            Some(&tmp),
        )
        .unwrap();
        assert!(qoder_cmd_ws.starts_with(&format!("cd {} && ", shell_single_quote(&ws_str))));
        assert!(qoder_cmd_ws.contains(&format!("-w {}", shell_single_quote(&ws_str))));
        assert!(qoder_cmd_ws.contains("-r 'qoder_sess_1'"));

        let qoder_cmd_no_ws = build_cli_resume_command_with_bin_and_home(
            "qodercli",
            None,
            Some("qoder_sess_2"),
            None,
            Some(&tmp),
        )
        .unwrap();
        assert_eq!(qoder_cmd_no_ws, "qoder -r 'qoder_sess_2'");

        // Kimi: `cd <cwd> && kimi --session <sid>` (NO -w flag!)
        let kimi_bin = tmp.join(".kimi-code").join("bin").join("kimi");
        let kimi_cmd = build_cli_resume_command_with_bin_and_home(
            "kimi-code",
            Some(&kimi_bin),
            Some("kimi_sess_1"),
            Some(&ws_str),
            Some(&tmp),
        )
        .unwrap();
        assert!(kimi_cmd.starts_with(&format!("cd {} && ", shell_single_quote(&ws_str))));
        assert!(kimi_cmd.contains("--session 'kimi_sess_1'"));
        assert!(!kimi_cmd.contains(" -w "));
        assert!(!kimi_cmd.contains("--cwd"));

        // CLI binary search dirs
        let unix_dirs = cli_binary_search_dirs(false, None, Some(&tmp), None);
        assert!(unix_dirs.contains(&tmp.join(".qoder").join("bin")));
        assert!(unix_dirs.contains(&tmp.join(".kimi-code").join("bin")));

        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let pf = PathBuf::from(r"C:\Program Files");
        let win_dirs = cli_binary_search_dirs(true, None, Some(&tmp), Some(&local));
        assert!(win_dirs.contains(&tmp.join(".qoder").join("bin")));
        assert!(win_dirs.contains(&tmp.join(".kimi-code").join("bin")));

        // Windows exe candidates
        let qoder_win = windows_app_exe_candidates("qoder", Some(&local), Some(&pf));
        assert!(qoder_win.contains(&local.join("Programs").join("Qoder").join("Qoder.exe")));
        assert!(qoder_win.contains(&pf.join("QoderCN").join("QoderCN.exe")));

        let kimi_win = windows_app_exe_candidates("kimi", Some(&local), Some(&pf));
        assert!(kimi_win.contains(&local.join("Programs").join("Kimi Code").join("Kimi Code.exe")));
        assert!(kimi_win.contains(&pf.join("Kimi").join("Kimi.exe")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pi_normalize_deep_link_resume_and_candidates() {
        for alias in [
            "pi",
            "pi_code",
            "pi-code",
            "pi_agent",
            "pi-agent",
            "pi_coding_agent",
            "pi-coding-agent",
        ] {
            assert_eq!(normalize_open_kind(alias), "pi");
        }

        assert_eq!(resolve_deep_link_url("pi", Some("s1")), None);

        let tmp = std::env::temp_dir().join(format!("flock_pi_resume_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let ws = tmp.join("project");
        std::fs::create_dir_all(&ws).expect("create temp workspace");
        let ws_str = ws.to_string_lossy().to_string();

        let pi_bin = tmp.join(".pi").join("agent").join("bin").join("pi");
        let pi_cmd = build_cli_resume_command_with_bin_and_home(
            "pi-coding-agent",
            Some(&pi_bin),
            Some("pi_sess_1"),
            Some(&ws_str),
            Some(&tmp),
        )
        .unwrap();
        assert!(pi_cmd.starts_with(&format!("cd {} && ", shell_single_quote(&ws_str))));
        assert!(pi_cmd.contains("--session-id 'pi_sess_1'"));

        let unix_dirs = cli_binary_search_dirs(false, None, Some(&tmp), None);
        assert!(unix_dirs.contains(&tmp.join(".pi").join("agent").join("bin")));

        let local = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let win_dirs = cli_binary_search_dirs(true, None, Some(&tmp), Some(&local));
        assert!(win_dirs.contains(&tmp.join(".pi").join("agent").join("bin")));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
