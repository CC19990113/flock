use std::fs::OpenOptions;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent, Wry};
use tauri_plugin_notification::NotificationExt;
use tokio_tungstenite::{connect_async, tungstenite::Message};

mod updater;

fn flock_base_addr() -> String {
    std::env::var("FLOCK_ADDR")
        .ok()
        .map(|s| s.trim().trim_start_matches("http://").trim_start_matches("https://").to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "127.0.0.1:47200".to_string())
}

pub(crate) fn flock_http_url() -> String {
    format!("http://{}", flock_base_addr())
}

fn flock_ws_url() -> String {
    format!("ws://{}/ws/ui", flock_base_addr())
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

pub(crate) fn flock_home_dir() -> PathBuf {
    if let Ok(val) = std::env::var("FLOCK_HOME") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(home) = user_home_dir_fallback() {
        return home.join(".config").join("flock");
    }
    PathBuf::from(".config/flock")
}

fn read_admin_token_strict() -> Option<String> {
    if let Ok(val) = std::env::var("FLOCK_ADMIN_TOKEN") {
        let trimmed = val.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    let path = flock_home_dir().join("admin.token");
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_admin_token() -> Option<String> {
    read_admin_token_strict().or_else(read_auth_token)
}

fn read_auth_token() -> Option<String> {
    if let Ok(val) = std::env::var("FLOCK_AUTH_TOKEN") {
        let trimmed = val.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    let path = flock_home_dir().join("auth.token");
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn with_auth(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    if let Some(token) = read_admin_token() {
        req.bearer_auth(token)
    } else {
        req
    }
}

fn flock_ws_url_with_token() -> String {
    let base = flock_ws_url();
    match read_admin_token() {
        Some(token) => format!("{base}?token={token}"),
        None => base,
    }
}

#[derive(Clone, Default)]
struct TrayStatusSnapshot {
    online: bool,
    paused: bool,
    sleeping: bool,
    peers_online: usize,
    queued_deliveries: usize,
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

struct DaemonChild(Mutex<Option<Child>>);

impl DaemonChild {
    fn kill_if_owned(&self) {
        if let Ok(mut guard) = self.0.lock() {
            if let Some(mut child) = guard.take() {
                #[cfg(unix)]
                {
                    let pid = child.id();
                    let _ = Command::new("kill")
                        .args(["-TERM", &pid.to_string()])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    let deadline = std::time::Instant::now() + Duration::from_millis(1500);
                    while std::time::Instant::now() < deadline {
                        match child.try_wait() {
                            Ok(Some(_)) => return,
                            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                            Err(_) => break,
                        }
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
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

#[tauri::command]
async fn get_daemon_urls() -> serde_json::Value {
    // On first upgrade/startup, flock-desktop can invoke `get_daemon_urls` a couple of
    // seconds before `flockd` finishes generating `admin.token`. Wait briefly for the
    // admin credential instead of immediately caching the lower-privilege peer `auth.token`.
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
    serde_json::json!({
        "httpUrl": flock_http_url(),
        "wsUrl": flock_ws_url(),
        "authToken": token,
        "isAdminToken": is_admin,
    })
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

fn image_mime_for_path(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        _ => "image/png",
    }
}

fn file_to_data_url(path: &std::path::Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() > 2 * 1024 * 1024 {
        return None;
    }
    let mime = image_mime_for_path(path);
    Some(format!("data:{mime};base64,{}", base64_encode(&bytes)))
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
    let raw = std::fs::read_to_string(flock_home.join("peers.toml")).ok()?;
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
                if v.starts_with("data:image/")
                    || v.starts_with("http://")
                    || v.starts_with("https://")
                {
                    return Some(v.to_string());
                }
                let path = expand_tilde(v);
                if let Some(url) = file_to_data_url(&path) {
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
        if candidate.is_file() {
            if let Some(url) = file_to_data_url(&candidate) {
                return Some(url);
            }
        }
    }
    resolve_peers_toml_avatar(flock_home, key)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn resolve_macos_app_icns_path(app: &std::path::Path) -> Option<PathBuf> {
    let contents_dir = app.join("Contents");
    let res_dir = contents_dir.join("Resources");
    if !res_dir.is_dir() {
        return None;
    }

    if let Ok(plist) = std::fs::read_to_string(contents_dir.join("Info.plist")) {
        if let Some(idx) = plist.find("<key>CFBundleIconFile</key>") {
            let after_key = &plist[idx + "<key>CFBundleIconFile</key>".len()..];
            if let Some(start) = after_key.find("<string>") {
                let after_start = &after_key[start + "<string>".len()..];
                if let Some(end) = after_start.find("</string>") {
                    let raw_name = after_start[..end].trim();
                    if !raw_name.is_empty() {
                        let file_name = if raw_name.to_ascii_lowercase().ends_with(".icns") {
                            raw_name.to_string()
                        } else {
                            format!("{raw_name}.icns")
                        };
                        let p = res_dir.join(file_name);
                        if p.is_file() {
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
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(entries) = std::fs::read_dir(&res_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("icns") && p.is_file() {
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
    let cache_dir = flock_home.join("cache").join("avatars");
    let _ = std::fs::create_dir_all(&cache_dir);
    let cache_png = cache_dir.join(format!("{key}.png"));

    let need_refresh = match (
        std::fs::metadata(&cache_png).and_then(|m| m.modified()),
        std::fs::metadata(&icns).and_then(|m| m.modified()),
    ) {
        (Ok(cache_mtime), Ok(icns_mtime)) => cache_mtime < icns_mtime,
        _ => true,
    };

    if need_refresh {
        let status = Command::new("/usr/bin/sips")
            .args(["-s", "format", "png", "-z", "96", "96"])
            .arg(&icns)
            .arg("--out")
            .arg(&cache_png)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        if !status.success() {
            return None;
        }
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

    let cache_dir = flock_home.join("cache").join("avatars");
    if std::fs::create_dir_all(&cache_dir).is_err() {
        return out;
    }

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
    if ($parsed -and (Test-Path -LiteralPath $parsed.Path -PathType Leaf)) {
      return $parsed
    }
    $loc = ([string]$item.InstallLocation).Trim().Trim('"', "'").Trim()
    if ($loc) {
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
          if ($root) {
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
          if ($root) {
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

  $srcItem = Get-Item -LiteralPath $src -ErrorAction SilentlyContinue
  $outItem = Get-Item -LiteralPath $outFile -ErrorAction SilentlyContinue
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
      $tmp = "$outFile.tmp.$PID"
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

    let _ = Command::new("powershell.exe")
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
fn hide_to_tray(app: AppHandle) {
    hide_main_window(&app);
}

#[tauri::command]
fn show_console(app: AppHandle) {
    show_main_window(&app);
}

#[tauri::command]
fn sync_app_preferences(app: AppHandle, theme: String, locale: String) {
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
    candidates.iter().find(|p| p.is_dir()).cloned()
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
    candidates.iter().find(|p| p.is_file()).cloned()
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
        dirs.extend(std::env::split_paths(p).filter(|d| !d.as_os_str().is_empty()));
    }
    if windows_mode {
        if let Some(h) = home {
            dirs.push(h.join(".local").join("bin"));
            dirs.push(h.join(".codebuddy").join("bin"));
            dirs.push(h.join(".zcode").join("bin"));
            dirs.push(h.join(".qoder").join("entry"));
            dirs.push(h.join(".qoder").join("bin"));
            dirs.push(h.join(".kimi-code").join("bin"));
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
            if candidate.is_file() {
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
            if macos_cjs.is_file() {
                return Some(macos_cjs);
            }
            // macOS Helper: <app>/Contents/Frameworks/ZCode Helper.app/Contents/MacOS/ZCode Helper
            if let Some(helper_app) = contents.parent() {
                if let Some(frameworks) = helper_app.parent() {
                    if frameworks.file_name().and_then(|n| n.to_str()) == Some("Frameworks") {
                        if let Some(outer_contents) = frameworks.parent() {
                            let helper_cjs =
                                outer_contents.join("Resources").join("glm").join("zcode.cjs");
                            if helper_cjs.is_file() {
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
    if win_cjs.is_file() {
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
            if helper.is_file() && resolve_bundled_zcode_cjs_for_exe(&helper).is_some() {
                return Some(helper);
            }
            let exe = app.join("Contents").join("MacOS").join("ZCode");
            if exe.is_file() && resolve_bundled_zcode_cjs_for_exe(&exe).is_some() {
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
            if exe.is_file() && resolve_bundled_zcode_cjs_for_exe(&exe).is_some() {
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
            .filter(|p| p.is_file())
            .or_else(|| find_cli_binary("qoder"))
            .or_else(|| find_cli_binary("qodercli"))
            .or_else(|| find_cli_binary("qoderclicn")),
        "kimi" => find_cli_binary("kimi"),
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
    let sid = session_id.map(str::trim).filter(|s| !s.is_empty())?;
    match normalized {
        "chatgpt" if !sid.chars().any(|c| c.is_whitespace() || c.is_control()) => {
            Some(format!("codex://threads/{sid}"))
        }
        "claude"
            if !sid
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '&' | '?' | '#')) =>
        {
            Some(format!("claude://resume?session={sid}"))
        }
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
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                format!("exit status {}", out.status)
            } else {
                stderr
            };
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
                "Could not run osascript for {term_name} ({e}); command ready to copy."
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
        .map_err(|e| format!("Failed to launch {target}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(format!("Failed to open {target}: {detail}"));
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
        .map_err(|e| format!("Failed to launch {target}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(format!("Failed to open {target}: {detail}"));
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
#[tauri::command]
fn open_in_harness(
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
    if ($loc) {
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
      if ($p -and $p.ToLowerInvariant().EndsWith('.exe') -and (Test-Path -LiteralPath $p -PathType Leaf)) {
        Write-Output $p
        exit 0
      }
    }
  }
}
"#;

    let output = Command::new("powershell.exe")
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
    found.is_file().then_some(found)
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
  if (-not $root) { continue }
  foreach ($rel in $rels) {
    $cand = Join-Path $root $rel
    if (Test-Path -LiteralPath $cand -PathType Leaf) {
      Write-Output $cand
      exit 0
    }
  }
}
"#;

    let output = Command::new("powershell.exe")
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
    found.is_file().then_some(found)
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
#[tauri::command]
fn open_in_harness(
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
        | "zcode" | "qoder" | "kimi" => {
            let target = match kind {
                "antigravity" => "Antigravity",
                "chatgpt" => "ChatGPT",
                "claude" => "Claude",
                "grok" => "Grok Build",
                "codebuddy_cn" => "CodeBuddy CN",
                "zcode" => "ZCode",
                "qoder" => "Qoder",
                "kimi" => "Kimi Code",
                _ => "DeepSeek Harness",
            };
            if !force_cli {
                if let Some(exe_path) = resolve_windows_app_exe(kind) {
                    Command::new(&exe_path)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .map_err(|e| format!("Failed to launch {target}: {e}"))?;
                    return Ok(OpenInHarnessResult {
                        mode: "app_activated".to_string(),
                        target: target.to_string(),
                        session_id,
                        command: None,
                        message: format!("Activated {target}."),
                    });
                }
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
#[tauri::command]
fn open_in_harness(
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

fn show_main_window(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
    }
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
}

fn hide_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
    }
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
        .map(|l| l.starts_with("zh"))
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

pub(crate) fn resolve_flock_binary() -> Option<PathBuf> {
    const FLOCK_BIN_NAME: &str = if cfg!(windows) { "flock.exe" } else { "flock" };

    if let Ok(env_bin) = std::env::var("FLOCK_BIN") {
        let p = PathBuf::from(env_bin.trim());
        if p.exists() {
            return Some(p);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(FLOCK_BIN_NAME);
            if sibling.exists() {
                return Some(sibling);
            }
            let resource_bin = dir.join("resources").join(FLOCK_BIN_NAME);
            if resource_bin.exists() {
                return Some(resource_bin);
            }
        }
    }

    if let Some(home) = user_home_dir_fallback() {
        let cargo_bin = home.join(".cargo").join("bin").join(FLOCK_BIN_NAME);
        if cargo_bin.exists() {
            return Some(cargo_bin);
        }
    }

    Some(PathBuf::from(FLOCK_BIN_NAME))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn normalize_windows_path_entry(dir: &std::path::Path) -> Option<String> {
    let raw = dir.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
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
    let _ = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", script])
        .env("FLOCK_PATH_DIR", &dir_str)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status();
}

async fn ensure_daemon_running(app: AppHandle) {
    #[cfg(windows)]
    if let Some(bin) = resolve_flock_binary() {
        if bin.is_file() {
            tokio::task::spawn_blocking(move || ensure_flock_dir_on_user_path(&bin));
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(1200))
        .build()
        .unwrap_or_default();
    let health_url = format!("{}/healthz", flock_http_url());

    if let Ok(resp) = client.get(&health_url).send().await {
        if resp.status().is_success() {
            if let Ok(body) = resp.json::<Value>().await {
                if body["version"]
                    .as_str()
                    .is_some_and(|v| updater::is_newer_version(v, env!("CARGO_PKG_VERSION")))
                {
                    let _ = updater::restart_daemon_service_and_wait(
                        &client,
                        &health_url,
                        Duration::from_secs(6),
                    )
                    .await;
                }
            }
            return;
        }
    }

    let Some(bin) = resolve_flock_binary() else {
        return;
    };

    let logs_dir = flock_home_dir().join("logs");
    let _ = std::fs::create_dir_all(&logs_dir);
    let log_path = logs_dir.join("flockd-app.log");
    let (stdout_cfg, stderr_cfg) = match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(file) => match file.try_clone() {
            Ok(err_file) => (Stdio::from(file), Stdio::from(err_file)),
            Err(_) => (Stdio::from(file), Stdio::null()),
        },
        Err(_) => (Stdio::null(), Stdio::null()),
    };

    let mut cmd = Command::new(&bin);
    cmd.arg("daemon")
        .stdin(Stdio::null())
        .stdout(stdout_cfg)
        .stderr(stderr_cfg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    match cmd.spawn()
    {
        Ok(child) => {
            if let Some(state) = app.try_state::<DaemonChild>() {
                if let Ok(mut guard) = state.0.lock() {
                    *guard = Some(child);
                }
            }
            // Wait briefly for daemon startup
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if client
                    .get(&health_url)
                    .send()
                    .await
                    .map(|r| r.status().is_success())
                    .unwrap_or(false)
                {
                    break;
                }
            }
        }
        Err(_) => {
            // Daemon binary not installed yet; UI and tray handle offline state gracefully.
        }
    }
}

async fn refresh_status_from_rest(app: &AppHandle, client: &reqwest::Client) {
    let url = format!("{}/api/v1/status?passive=1", flock_http_url());
    if let Ok(resp) = with_auth(client.get(&url).header("x-flock-passive", "1"))
        .send()
        .await
    {
        if let Ok(status) = resp.json::<StatusResponse>().await {
            if let Some(handles) = app.try_state::<TrayHandles>() {
                if let Ok(mut snap) = handles.snapshot.lock() {
                    snap.online = true;
                    if let Some(p) = status.paused {
                        snap.paused = p;
                    }
                    if let Some(s) = status.sleeping {
                        snap.sleeping = s;
                    }
                    if let Some(po) = status.peers_online {
                        snap.peers_online = po;
                    }
                    if let Some(qd) = status.queued_deliveries {
                        snap.queued_deliveries = qd;
                    }
                }
            }
            update_tray_ui(app);
        }
    }
}

async fn toggle_sleep_via_rest(app: AppHandle) {
    let is_sleeping = app
        .try_state::<TrayHandles>()
        .and_then(|h| h.snapshot.lock().ok().map(|s| s.sleeping))
        .unwrap_or(false);

    let endpoint = if is_sleeping {
        format!("{}/api/v1/control/wake", flock_http_url())
    } else {
        format!("{}/api/v1/control/sleep", flock_http_url())
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_default();

    let req = if is_sleeping {
        with_auth(client.post(&endpoint))
    } else {
        with_auth(client.post(&endpoint)).json(&serde_json::json!({ "force": false }))
    };

    if req.send().await.is_ok() {
        refresh_status_from_rest(&app, &client).await;
    }
}

async fn toggle_pause_via_rest(app: AppHandle) {
    let is_paused = app
        .try_state::<TrayHandles>()
        .and_then(|h| h.snapshot.lock().ok().map(|s| s.paused))
        .unwrap_or(false);

    let endpoint = if is_paused {
        format!("{}/api/v1/control/resume", flock_http_url())
    } else {
        format!("{}/api/v1/control/pause", flock_http_url())
    };

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_default();

    if with_auth(client.post(&endpoint)).send().await.is_ok() {
        refresh_status_from_rest(&app, &client).await;
        let _ = app.emit("flock:pause-toggled", !is_paused);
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
                    let target = payload
                        .get("target_peer")
                        .or_else(|| payload.get("peer_id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("peer");
                    let err = payload
                        .get("last_error")
                        .or_else(|| payload.get("error"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("Delivery could not be dispatched");
                    notify_user(
                        app,
                        &format!("Flock Delivery Failed ({})", target),
                        err,
                    );
                }
            }
            let app_clone = app.clone();
            let client_clone = client.clone();
            tauri::async_runtime::spawn(async move {
                refresh_status_from_rest(&app_clone, &client_clone).await;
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
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_default();

    let mut backoff_secs = 1u64;

    loop {
        let ws_url = flock_ws_url_with_token();
        match connect_async(&ws_url).await {
            Ok((ws_stream, _)) => {
                backoff_secs = 1;
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    if let Ok(mut snap) = handles.snapshot.lock() {
                        snap.online = true;
                    }
                }
                update_tray_ui(&app);
                refresh_status_from_rest(&app, &client).await;

                let (_write, mut read) = ws_stream.split();
                while let Some(msg) = read.next().await {
                    match msg {
                        Ok(Message::Text(text)) => {
                            handle_ws_event(&app, text.as_ref(), &client);
                        }
                        Ok(Message::Close(_)) | Err(_) => break,
                        _ => {}
                    }
                }
            }
            Err(_) => {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    if let Ok(mut snap) = handles.snapshot.lock() {
                        snap.online = false;
                    }
                }
                update_tray_ui(&app);
            }
        }

        tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
        backoff_secs = (backoff_secs * 2).min(6);
    }
}

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .manage(DaemonChild(Mutex::new(None)))
        .invoke_handler(tauri::generate_handler![
            get_daemon_urls,
            get_peer_avatars,
            hide_to_tray,
            open_in_harness,
            show_console,
            sync_app_preferences,
            updater::check_app_update,
            updater::download_and_install_update,
            updater::open_external_url,
            updater::run_post_update_sync
        ])
        .setup(|app| {
            let status_item = MenuItem::with_id(
                app,
                "status",
                "flockd: Connecting...",
                false,
                None::<&str>,
            )?;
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
                    "open_console" => show_main_window(app),
                    "toggle_pause" => {
                        let app_handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            toggle_pause_via_rest(app_handle).await;
                        });
                    }
                    "toggle_sleep" => {
                        let app_handle = app.clone();
                        tauri::async_runtime::spawn(async move {
                            toggle_sleep_via_rest(app_handle).await;
                        });
                    }
                    "quit" => {
                        if let Some(child) = app.try_state::<DaemonChild>() {
                            child.kill_if_owned();
                        }
                        app.exit(0);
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

            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                ensure_daemon_running(app_handle.clone()).await;
                run_ws_listener(app_handle).await;
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                hide_main_window(window.app_handle());
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Flock Desktop");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            if let Some(child) = app_handle.try_state::<DaemonChild>() {
                child.kill_if_owned();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
