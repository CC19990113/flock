use crate::Result;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const DEFAULT_FLOCK_ADDR: &str = "127.0.0.1:47200";
pub const DEFAULT_MAX_AUTONOMOUS_HOPS: u32 = 20;
pub const DEFAULT_DEBOUNCE_MS: u64 = 2000;
pub const DEFAULT_MAX_RETRIES: u32 = 3;
pub const DEFAULT_RETRY_BACKOFF_MS: u64 = 3000;

fn resolve_home_dir(
    prefer_windows: bool,
    home: Option<OsString>,
    userprofile: Option<OsString>,
    homedrive: Option<OsString>,
    homepath: Option<OsString>,
) -> PathBuf {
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
        if let Some(val) = userprofile {
            return PathBuf::from(val);
        }
        if let Some(combined) = drive_path {
            return combined;
        }
        if let Some(val) = home {
            return PathBuf::from(val);
        }
    } else {
        if let Some(val) = home {
            return PathBuf::from(val);
        }
        if let Some(val) = userprofile {
            return PathBuf::from(val);
        }
        if let Some(combined) = drive_path {
            return combined;
        }
    }
    PathBuf::from(".")
}

/// Returns the user's home directory, prioritizing `USERPROFILE` / `HOMEDRIVE`+`HOMEPATH`
/// on Windows and `HOME` on Unix.
pub fn user_home_dir() -> PathBuf {
    resolve_home_dir(
        cfg!(windows),
        std::env::var_os("HOME"),
        std::env::var_os("USERPROFILE"),
        std::env::var_os("HOMEDRIVE"),
        std::env::var_os("HOMEPATH"),
    )
}

/// Returns `$CLAUDE_CONFIG_DIR` or `~/.claude`.
pub fn claude_config_dir() -> PathBuf {
    if let Some(val) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".claude")
}

/// Returns `$CODEX_HOME` or `~/.codex`.
pub fn codex_home() -> PathBuf {
    if let Some(val) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".codex")
}

/// Returns `$OPENCODE_CONFIG_DIR`, `$XDG_CONFIG_HOME/opencode`, or `~/.config/opencode`
/// (with `%APPDATA%\opencode` fallback on Windows if `~/.config/opencode` does not exist).
pub fn opencode_config_dir() -> PathBuf {
    if let Some(val) = std::env::var_os("OPENCODE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let Some(val) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val).join("opencode");
    }
    let default_dir = user_home_dir().join(".config").join("opencode");
    #[cfg(windows)]
    {
        if !default_dir.exists() {
            if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
                let win_dir = PathBuf::from(appdata).join("opencode");
                if win_dir.exists() {
                    return win_dir;
                }
            }
        }
    }
    default_dir
}

#[derive(Debug, Default)]
struct CliBinEnv<'a> {
    appdata: Option<&'a Path>,
    local_appdata: Option<&'a Path>,
    program_files: Option<&'a Path>,
    program_files_x86: Option<&'a Path>,
    nvm_symlink: Option<&'a Path>,
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(any(windows, test))]
fn msix_package_version_key(package_full_name: &str, prefix: &str) -> Vec<u64> {
    let rest = package_full_name.get(prefix.len()..).unwrap_or("");
    let version_part = rest.split('_').next().unwrap_or("");
    let nums: Vec<u64> = version_part
        .split('.')
        .filter_map(|seg| seg.parse::<u64>().ok())
        .collect();
    if nums.is_empty() { vec![0] } else { nums }
}

#[cfg(any(windows, test))]
fn collect_msix_package_sub_dirs(
    packages: &[(String, PathBuf)],
    prefix: &str,
    rel_segments: &[&str],
) -> Vec<PathBuf> {
    let mut matching: Vec<(&str, &PathBuf, Vec<u64>)> = packages
        .iter()
        .filter(|(name, _)| {
            name.get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        })
        .map(|(name, root)| {
            (
                name.as_str(),
                root,
                msix_package_version_key(name, prefix),
            )
        })
        .collect();
    matching.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(a.0)));
    matching
        .into_iter()
        .filter_map(|(_, root, _)| {
            let mut candidate = root.clone();
            for seg in rel_segments {
                candidate.push(seg);
            }
            candidate.is_dir().then_some(candidate)
        })
        .collect()
}

#[cfg(windows)]
fn windows_msix_packages_from_registry(prefix: &str) -> Vec<(String, PathBuf)> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW,
        RegOpenKeyExW, RegQueryValueExW,
    };

    fn to_wide_nul(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    let subkey_w = to_wide_nul(
        r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages",
    );
    let value_w = to_wide_nul("PackageRootFolder");

    let mut root_key: HKEY = std::ptr::null_mut();
    let open_rc =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, KEY_READ, &mut root_key) };
    if open_rc != ERROR_SUCCESS || root_key.is_null() {
        return Vec::new();
    }

    let mut results = Vec::new();
    let mut index: u32 = 0;
    loop {
        let mut name_buf = vec![0u16; 512];
        let mut name_len = name_buf.len() as u32;
        let enum_rc = unsafe {
            RegEnumKeyExW(
                root_key,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        index += 1;

        if enum_rc == ERROR_NO_MORE_ITEMS {
            break;
        }
        if enum_rc == ERROR_MORE_DATA {
            continue;
        }
        if enum_rc != ERROR_SUCCESS {
            break;
        }

        let pkg_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        if !pkg_name
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        {
            continue;
        }

        let pkg_sub_w = to_wide_nul(&pkg_name);
        let mut pkg_key: HKEY = std::ptr::null_mut();
        let pkg_rc = unsafe {
            RegOpenKeyExW(root_key, pkg_sub_w.as_ptr(), 0, KEY_READ, &mut pkg_key)
        };
        if pkg_rc != ERROR_SUCCESS || pkg_key.is_null() {
            continue;
        }

        let mut val_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let size_rc = unsafe {
            RegQueryValueExW(
                pkg_key,
                value_w.as_ptr(),
                std::ptr::null_mut(),
                &mut val_type,
                std::ptr::null_mut(),
                &mut byte_len,
            )
        };
        if size_rc == ERROR_SUCCESS
            && (val_type == REG_SZ || val_type == REG_EXPAND_SZ)
            && byte_len > 0
        {
            let mut data_w = vec![0u16; (byte_len as usize).div_ceil(2)];
            let mut actual_bytes = (data_w.len() * 2) as u32;
            let read_rc = unsafe {
                RegQueryValueExW(
                    pkg_key,
                    value_w.as_ptr(),
                    std::ptr::null_mut(),
                    &mut val_type,
                    data_w.as_mut_ptr() as *mut u8,
                    &mut actual_bytes,
                )
            };
            if read_rc == ERROR_SUCCESS {
                let u16_len = (actual_bytes as usize / 2).min(data_w.len());
                let raw = String::from_utf16_lossy(&data_w[..u16_len]);
                let trimmed = raw.trim_end_matches('\0').trim();
                if !trimmed.is_empty() {
                    results.push((pkg_name, PathBuf::from(trimmed)));
                }
            }
        }

        unsafe {
            RegCloseKey(pkg_key);
        }
    }

    unsafe {
        RegCloseKey(root_key);
    }
    results
}

fn extra_cli_bin_dirs_with_env(
    windows_mode: bool,
    home: &Path,
    env: &CliBinEnv<'_>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if windows_mode {
        dirs.push(home.join(".local").join("bin"));
        if let Some(appdata_path) = env.appdata {
            dirs.push(appdata_path.join("npm"));
            dirs.push(appdata_path.join("pnpm"));
            dirs.push(appdata_path.join("fnm").join("aliases").join("default"));
        }
        if let Some(local_path) = env.local_appdata {
            dirs.push(local_path.join("pnpm"));
            dirs.push(local_path.join("Microsoft").join("WinGet").join("Links"));
            dirs.push(local_path.join("Microsoft").join("WindowsApps"));
            dirs.push(local_path.join("Programs").join("OpenCode").join("resources"));
            dirs.push(local_path.join("OpenCode").join("resources"));
            dirs.push(local_path.join("Programs").join("claude-code"));
            dirs.push(local_path.join("AnthropicClaude"));
            dirs.push(local_path.join("Flock"));
            dirs.push(local_path.join("Flock").join("resources"));
        }
        if let Some(pf) = env.program_files {
            dirs.push(pf.join("nodejs"));
            dirs.push(pf.join("OpenCode").join("resources"));
            dirs.push(pf.join("Flock"));
            dirs.push(pf.join("Flock").join("resources"));
        }
        if let Some(pf86) = env.program_files_x86 {
            dirs.push(pf86.join("nodejs"));
        }
        if let Some(nvm) = env.nvm_symlink {
            dirs.push(nvm.to_path_buf());
        }
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join(".opencode").join("bin"));
        dirs.push(home.join("scoop").join("shims"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join(".volta").join("bin"));

        // VS Code Claude Code extension native binary (newest version first)
        let vscode_exts = home.join(".vscode").join("extensions");
        if let Ok(entries) = std::fs::read_dir(&vscode_exts) {
            let mut ext_dirs: Vec<PathBuf> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if name.starts_with("anthropic.claude-code-") {
                        let native = e.path().join("resources").join("native-binary");
                        native.is_dir().then_some(native)
                    } else {
                        None
                    }
                })
                .collect();
            ext_dirs.sort_by(|a, b| b.cmp(a));
            dirs.extend(ext_dirs);
        }

        // Microsoft Store MSIX Codex Desktop bundled CLI (newest version first)
        #[cfg(windows)]
        {
            let msix_pkgs = windows_msix_packages_from_registry("OpenAI.Codex_");
            dirs.extend(collect_msix_package_sub_dirs(
                &msix_pkgs,
                "OpenAI.Codex_",
                &["app", "resources"],
            ));
        }
    } else {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".opencode").join("bin"));
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/Applications/Codex.app/Contents/Resources"));
        dirs.push(
            home.join("Applications")
                .join("Codex.app")
                .join("Contents")
                .join("Resources"),
        );
    }
    dirs
}

/// Returns standard per-user / package-manager CLI binary directories to search
/// in addition to `PATH`.
pub fn extra_cli_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let appdata = non_empty_env_path("APPDATA");
    let local_appdata = non_empty_env_path("LOCALAPPDATA");
    let program_files = non_empty_env_path("ProgramFiles");
    let program_files_x86 = non_empty_env_path("ProgramFiles(x86)");
    let nvm_symlink = non_empty_env_path("NVM_SYMLINK");

    extra_cli_bin_dirs_with_env(
        cfg!(windows),
        home,
        &CliBinEnv {
            appdata: appdata.as_deref(),
            local_appdata: local_appdata.as_deref(),
            program_files: program_files.as_deref(),
            program_files_x86: program_files_x86.as_deref(),
            nvm_symlink: nvm_symlink.as_deref(),
        },
    )
}

/// Returns `$FLOCK_HOME` or `~/.config/flock`.
pub fn flock_home() -> PathBuf {
    if let Some(val) = std::env::var_os("FLOCK_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".config").join("flock")
}

/// Returns `$DSH_HOME` or `~/.dsh`.
pub fn dsh_home() -> PathBuf {
    if let Some(val) = std::env::var_os("DSH_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".dsh")
}

/// Returns `$GEMINI_HOME` or `~/.gemini`.
pub fn gemini_home() -> PathBuf {
    if let Some(val) = std::env::var_os("GEMINI_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".gemini")
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let mut current = lexical_normalize_path(path);
    for _ in 0..8 {
        if let Ok(canon) = std::fs::canonicalize(&current) {
            return canon;
        }
        if let Ok(target) = std::fs::read_link(&current) {
            let resolved = if target.is_absolute() {
                target
            } else if let Some(parent) = current.parent() {
                parent.join(target)
            } else {
                target
            };
            current = lexical_normalize_path(&resolved);
            continue;
        }
        break;
    }
    let mut tail = Vec::new();
    let mut cur = current.as_path();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut out = canon_parent;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        cur = parent;
    }
    current
}

fn normalized_cmp_key(path: &Path, case_insensitive: bool) -> String {
    let norm = lexical_normalize_path(path);
    let mut s = norm.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    if case_insensitive {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn is_forbidden_config_path_impl(
    path: &Path,
    home_dir: &Path,
    gemini_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let forbidden_targets = [
        home_dir.join(".gemini").join("config").join("config.json"),
        gemini_home_dir.join("config").join("config.json"),
    ];

    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon =
        normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);

    for target in &forbidden_targets {
        let target_lex = normalized_cmp_key(target, case_insensitive);
        if candidate_lex == target_lex || candidate_canon == target_lex {
            return true;
        }
        let target_canon =
            normalized_cmp_key(&canonicalize_best_effort(target), case_insensitive);
        if candidate_lex == target_canon || candidate_canon == target_canon {
            return true;
        }
    }
    false
}

/// Hard Zero-Interference Redline check against explicit `(home_dir, gemini_home_dir)` roots.
///
/// Strictly rejects `<home_dir>/.gemini/config/config.json` and
/// `<gemini_home_dir>/config/config.json` (normalized lexically + via canonicalized parent,
/// case-insensitively on Windows and macOS).
pub fn is_forbidden_config_path_with_roots(
    path: &Path,
    home_dir: &Path,
    gemini_home_dir: &Path,
) -> bool {
    is_forbidden_config_path_impl(
        path,
        home_dir,
        gemini_home_dir,
        cfg!(any(windows, target_os = "macos")),
    )
}

/// Hard Zero-Interference Redline: returns `true` if `path` resolves to
/// `~/.gemini/config/config.json` or `$GEMINI_HOME/config/config.json`
/// (normalized case-insensitively on Windows and macOS).
pub fn is_forbidden_config_path(path: &Path) -> bool {
    is_forbidden_config_path_with_roots(path, &user_home_dir(), &gemini_home())
}

fn is_macos_app_bundle_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".app")
}

fn path_touches_macos_app_bundle(norm_key: &str) -> bool {
    norm_key.split('/').any(is_macos_app_bundle_segment)
}

fn candidate_matches_profile_cordis_yml(candidate_key: &str, profiles_key: &str) -> bool {
    let Some(rest) = candidate_key.strip_prefix(profiles_key) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('/') else {
        return false;
    };
    let Some((profile, file)) = rest.split_once('/') else {
        return false;
    };
    !profile.is_empty() && !file.contains('/') && file.eq_ignore_ascii_case("cordis.yml")
}

fn is_forbidden_write_path_impl(
    path: &Path,
    home_dir: &Path,
    gemini_home_dir: &Path,
    dsh_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    // 1. `~/.gemini/config/config.json` and `$GEMINI_HOME/config/config.json`
    if is_forbidden_config_path_impl(path, home_dir, gemini_home_dir, case_insensitive) {
        return true;
    }

    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);

    // 2. Any path inside (or targeting) a macOS `.app/` bundle (e.g. `*.app/Contents/...`)
    if path_touches_macos_app_bundle(&candidate_lex)
        || path_touches_macos_app_bundle(&candidate_canon)
    {
        return true;
    }

    let dsh_roots = [home_dir.join(".dsh"), dsh_home_dir.to_path_buf()];

    // 3. `$DSH_HOME/sessiongraph/index.db` (and SQLite WAL/SHM/journal sidecars)
    for dsh_root in &dsh_roots {
        let sg_dir = dsh_root.join("sessiongraph");
        for file_name in [
            "index.db",
            "index.db-wal",
            "index.db-shm",
            "index.db-journal",
        ] {
            let target = sg_dir.join(file_name);
            let target_lex = normalized_cmp_key(&target, case_insensitive);
            if candidate_lex == target_lex || candidate_canon == target_lex {
                return true;
            }
            let target_canon =
                normalized_cmp_key(&canonicalize_best_effort(&target), case_insensitive);
            if candidate_lex == target_canon || candidate_canon == target_canon {
                return true;
            }
        }
    }

    // 4. `$DSH_HOME/profiles/*/cordis.yml` (user root cordis file; `cordis.patch.yml` is
    //    permitted here and guarded separately by the installer's fenced guard and asset redlines)
    for dsh_root in &dsh_roots {
        let profiles_dir = dsh_root.join("profiles");
        let profiles_lex = normalized_cmp_key(&profiles_dir, case_insensitive);
        if candidate_matches_profile_cordis_yml(&candidate_lex, &profiles_lex)
            || candidate_matches_profile_cordis_yml(&candidate_canon, &profiles_lex)
        {
            return true;
        }
        let profiles_canon =
            normalized_cmp_key(&canonicalize_best_effort(&profiles_dir), case_insensitive);
        if candidate_matches_profile_cordis_yml(&candidate_lex, &profiles_canon)
            || candidate_matches_profile_cordis_yml(&candidate_canon, &profiles_canon)
        {
            return true;
        }
    }

    false
}

/// Hard Zero-Interference Redline write-path check against explicit
/// `(home_dir, gemini_home, dsh_home)` roots.
///
/// Strictly blocks:
/// - `~/.gemini/config/config.json` and `$GEMINI_HOME/config/config.json`
/// - Any path inside a macOS `.app/` bundle (e.g. `*.app/Contents/...`)
/// - `$DSH_HOME/sessiongraph/index.db` (plus `-wal`, `-shm`, `-journal` sidecars)
/// - `$DSH_HOME/profiles/*/cordis.yml` (user root Cordis file; does not match `cordis.patch.yml`)
pub fn is_forbidden_write_path_with_roots(
    path: &Path,
    home_dir: &Path,
    gemini_home: &Path,
    dsh_home: &Path,
) -> bool {
    is_forbidden_write_path_impl(
        path,
        home_dir,
        gemini_home,
        dsh_home,
        cfg!(any(windows, target_os = "macos")),
    )
}

/// Hard Zero-Interference Redline write-path check using environment-derived roots
/// (`user_home_dir()`, `gemini_home()`, `dsh_home()`).
pub fn is_forbidden_write_path(path: &Path) -> bool {
    is_forbidden_write_path_with_roots(path, &user_home_dir(), &gemini_home(), &dsh_home())
}

/// Returns `$FLOCK_ADDR` or `127.0.0.1:47200`.
pub fn flock_addr() -> String {
    std::env::var("FLOCK_ADDR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_FLOCK_ADDR.to_string())
}

/// Returns base HTTP URL for flockd, e.g. `http://127.0.0.1:47200`.
pub fn flock_base_url() -> String {
    let addr = flock_addr();
    if addr.starts_with("http://") || addr.starts_with("https://") {
        addr.trim_end_matches('/').to_string()
    } else {
        format!("http://{addr}")
    }
}

pub fn db_path() -> PathBuf {
    flock_home().join("flock.db")
}

pub fn peers_toml_path() -> PathBuf {
    flock_home().join("peers.toml")
}

pub fn stash_path() -> PathBuf {
    flock_home().join("stash.json")
}

pub fn backups_dir() -> PathBuf {
    flock_home().join("backups")
}

pub fn pid_path() -> PathBuf {
    flock_home().join("flockd.pid")
}

pub fn lock_path() -> PathBuf {
    flock_home().join("flockd.lock")
}

pub fn auth_token_path() -> PathBuf {
    flock_home().join("auth.token")
}

pub fn logs_dir() -> PathBuf {
    flock_home().join("logs")
}

pub fn sessiongraph_db_path() -> PathBuf {
    flock_home().join("sessiongraph.db")
}

pub fn sessiongraph_config_path() -> PathBuf {
    flock_home().join("sessiongraph.json")
}

pub fn launchd_plist_path() -> PathBuf {
    user_home_dir()
        .join("Library")
        .join("LaunchAgents")
        .join("ai.flock.daemon.plist")
}

/// Reads `$FLOCK_HOME/auth.token`, trimming whitespace, returning `None` if missing or empty.
pub fn read_auth_token(flock_home: &Path) -> Option<String> {
    let path = flock_home.join("auth.token");
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Loads `$FLOCK_HOME/auth.token` if present and non-empty, or creates a new 32-byte random hex token with `0600` permissions on Unix.
pub fn load_or_create_auth_token(flock_home: &Path) -> Result<String> {
    if let Some(existing) = read_auth_token(flock_home) {
        return Ok(existing);
    }

    std::fs::create_dir_all(flock_home)?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let path = flock_home.join("auth.token");

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }

    #[cfg(not(unix))]
    {
        std::fs::write(&path, token.as_bytes())?;
    }

    Ok(token)
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_paths_helpers() {
        let home = flock_home();
        assert_eq!(auth_token_path(), home.join("auth.token"));
        assert_eq!(logs_dir(), home.join("logs"));
        assert_eq!(sessiongraph_db_path(), home.join("sessiongraph.db"));
        assert_eq!(sessiongraph_config_path(), home.join("sessiongraph.json"));
        assert_eq!(
            launchd_plist_path(),
            user_home_dir().join("Library/LaunchAgents/ai.flock.daemon.plist")
        );
    }

    #[test]
    fn test_load_or_create_and_read_auth_token() {
        let tmp = std::env::temp_dir().join(format!("flock-core-paths-{}", Uuid::new_v4()));
        assert!(read_auth_token(&tmp).is_none());

        let token = load_or_create_auth_token(&tmp).unwrap();
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(read_auth_token(&tmp).as_deref(), Some(token.as_str()));
        assert_eq!(load_or_create_auth_token(&tmp).unwrap(), token);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(tmp.join("auth.token")).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }

        std::fs::write(tmp.join("auth.token"), format!("  {token}\n")).unwrap();
        assert_eq!(read_auth_token(&tmp).as_deref(), Some(token.as_str()));

        std::fs::write(tmp.join("auth.token"), "   \n").unwrap();
        assert!(read_auth_token(&tmp).is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_resolve_home_dir_windows_and_unix_precedence() {
        // On Windows, USERPROFILE must beat Git Bash / MSYS2 HOME
        assert_eq!(
            resolve_home_dir(
                true,
                Some(OsString::from("/c/msys-home")),
                Some(OsString::from(r"C:\Users\alice")),
                Some(OsString::from("D:")),
                Some(OsString::from(r"\Users\fallback")),
            ),
            PathBuf::from(r"C:\Users\alice")
        );

        // On Windows, empty USERPROFILE falls back to HOMEDRIVE+HOMEPATH before HOME
        assert_eq!(
            resolve_home_dir(
                true,
                Some(OsString::from("/c/msys-home")),
                Some(OsString::from("")),
                Some(OsString::from("C:")),
                Some(OsString::from(r"\Users\alice")),
            ),
            PathBuf::from(r"C:\Users\alice")
        );

        // On Windows, fallback to HOME if both USERPROFILE and HOMEDRIVE+HOMEPATH are empty
        assert_eq!(
            resolve_home_dir(
                true,
                Some(OsString::from("/home/alice")),
                None,
                Some(OsString::from("")),
                Some(OsString::from(r"\Users\alice")),
            ),
            PathBuf::from("/home/alice")
        );

        // On Unix, HOME must beat USERPROFILE
        assert_eq!(
            resolve_home_dir(
                false,
                Some(OsString::from("/Users/alice")),
                Some(OsString::from("/ignored")),
                None,
                None,
            ),
            PathBuf::from("/Users/alice")
        );

        // Fallback to "." when nothing is set
        assert_eq!(
            resolve_home_dir(true, None, None, None, None),
            PathBuf::from(".")
        );
    }

    #[test]
    fn test_extra_cli_bin_dirs_includes_user_local_bin() {
        let home = PathBuf::from("/tmp/fake-home");
        let dirs = extra_cli_bin_dirs_with_env(false, &home, &CliBinEnv::default());
        assert!(dirs.contains(&home.join(".local").join("bin")));
        assert!(dirs.contains(&home.join(".cargo").join("bin")));
        assert!(dirs.contains(&home.join(".bun").join("bin")));
        assert!(dirs.contains(&home.join(".opencode").join("bin")));
    }

    #[test]
    fn test_windows_extra_cli_bin_dirs_includes_windowsapps_opencode_claude_and_vscode() {
        let tmp = std::env::temp_dir().join(format!("flock-win-dirs-{}", Uuid::new_v4()));
        let home = tmp.join("home");
        let vscode_v1 = home
            .join(".vscode")
            .join("extensions")
            .join("anthropic.claude-code-2.0.10-win32-x64")
            .join("resources")
            .join("native-binary");
        let vscode_v2 = home
            .join(".vscode")
            .join("extensions")
            .join("anthropic.claude-code-2.1.0-win32-x64")
            .join("resources")
            .join("native-binary");
        std::fs::create_dir_all(&vscode_v1).unwrap();
        std::fs::create_dir_all(&vscode_v2).unwrap();

        let appdata = tmp.join("AppDataRoaming");
        let local = tmp.join("AppDataLocal");
        let pf = tmp.join("ProgramFiles");
        let pf86 = tmp.join("ProgramFilesX86");
        let nvm = tmp.join("nvm");

        let dirs = extra_cli_bin_dirs_with_env(
            true,
            &home,
            &CliBinEnv {
                appdata: Some(&appdata),
                local_appdata: Some(&local),
                program_files: Some(&pf),
                program_files_x86: Some(&pf86),
                nvm_symlink: Some(&nvm),
            },
        );

        assert!(dirs.contains(&local.join("Microsoft").join("WindowsApps")));
        assert!(dirs.contains(&local.join("Programs").join("OpenCode").join("resources")));
        assert!(dirs.contains(&local.join("OpenCode").join("resources")));
        assert!(dirs.contains(&local.join("Programs").join("claude-code")));
        assert!(dirs.contains(&local.join("AnthropicClaude")));
        assert!(dirs.contains(&local.join("Flock").join("resources")));
        assert!(dirs.contains(&pf.join("nodejs")));
        assert!(dirs.contains(&pf.join("OpenCode").join("resources")));
        assert!(dirs.contains(&pf86.join("nodejs")));
        assert!(dirs.contains(&appdata.join("fnm").join("aliases").join("default")));
        assert!(dirs.contains(&nvm));

        let pos_v2 = dirs.iter().position(|p| p == &vscode_v2).expect("v2 present");
        let pos_v1 = dirs.iter().position(|p| p == &vscode_v1).expect("v1 present");
        assert!(pos_v2 < pos_v1, "newer VS Code extension should appear first");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_collect_msix_package_sub_dirs_filters_and_sorts_newest_first() {
        let tmp = std::env::temp_dir().join(format!("flock-msix-dirs-{}", Uuid::new_v4()));
        let codex_v1 = tmp.join("OpenAI.Codex_26.900.0_x64__abc");
        let codex_v2 = tmp.join("OpenAI.Codex_26.1100.0_x64__abc");
        let codex_v3 = tmp.join("OpenAI.Codex_26.1201.5006.0_x64__abc");
        let runtime_pkg = tmp.join("OpenAI.CodexPrimaryRuntime.v26_x64__xyz");

        std::fs::create_dir_all(codex_v1.join("app").join("resources")).unwrap();
        std::fs::create_dir_all(codex_v2.join("app").join("resources")).unwrap();
        std::fs::create_dir_all(codex_v3.join("app").join("resources")).unwrap();
        std::fs::create_dir_all(runtime_pkg.join("app").join("resources")).unwrap();

        let packages = vec![
            (
                "OpenAI.CodexPrimaryRuntime.v26_x64__xyz".to_string(),
                runtime_pkg,
            ),
            (
                "OpenAI.Codex_26.900.0_x64__abc".to_string(),
                codex_v1.clone(),
            ),
            (
                "OpenAI.Codex_26.1100.0_x64__abc".to_string(),
                codex_v2.clone(),
            ),
            (
                "OpenAI.Codex_26.1201.5006.0_x64__abc".to_string(),
                codex_v3.clone(),
            ),
        ];

        let dirs = collect_msix_package_sub_dirs(&packages, "OpenAI.Codex_", &["app", "resources"]);
        assert_eq!(
            dirs,
            vec![
                codex_v3.join("app").join("resources"),
                codex_v2.join("app").join("resources"),
                codex_v1.join("app").join("resources"),
            ]
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_is_forbidden_config_path_redline() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let custom_gemini = tmp.path().join("custom-gemini");
        std::fs::create_dir_all(home.join(".gemini").join("config")).unwrap();
        std::fs::create_dir_all(custom_gemini.join("config")).unwrap();

        let default_forbidden = home.join(".gemini").join("config").join("config.json");
        let custom_forbidden = custom_gemini.join("config").join("config.json");
        let allowed_mcp = home.join(".gemini").join("config").join("mcp_config.json");
        let allowed_gemini_cli = home.join(".gemini").join("settings.json");

        assert!(is_forbidden_config_path_with_roots(
            &default_forbidden,
            &home,
            &custom_gemini
        ));
        assert!(is_forbidden_config_path_with_roots(
            &custom_forbidden,
            &home,
            &custom_gemini
        ));
        // Traversal segments (`..` / `.`) must still be rejected
        let traversed = home
            .join(".gemini")
            .join("config")
            .join("plugins")
            .join("..")
            .join("config.json");
        assert!(is_forbidden_config_path_with_roots(
            &traversed,
            &home,
            &custom_gemini
        ));

        // Case-insensitive match (Windows/macOS mode)
        let upper_case = home.join(".GEMINI").join("Config").join("CONFIG.JSON");
        assert!(is_forbidden_config_path_impl(
            &upper_case,
            &home,
            &custom_gemini,
            true
        ));

        // Symlink pointing to forbidden config.json must also be rejected
        #[cfg(unix)]
        {
            std::fs::write(&default_forbidden, b"{}").unwrap();
            let sneaky_link = tmp.path().join("sneaky.json");
            std::os::unix::fs::symlink(&default_forbidden, &sneaky_link).unwrap();
            assert!(is_forbidden_config_path_with_roots(
                &sneaky_link,
                &home,
                &custom_gemini
            ));
        }

        // Allowed sibling files must pass
        assert!(!is_forbidden_config_path_with_roots(
            &allowed_mcp,
            &home,
            &custom_gemini
        ));
        assert!(!is_forbidden_config_path_with_roots(
            &allowed_gemini_cli,
            &home,
            &custom_gemini
        ));

        // Env-backed helper matches current user_home_dir/.gemini/config/config.json
        assert!(is_forbidden_config_path(
            &user_home_dir()
                .join(".gemini")
                .join("config")
                .join("config.json")
        ));
    }

    #[test]
    fn test_is_forbidden_write_path_redlines() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let custom_gemini = tmp.path().join("custom-gemini");
        let custom_dsh = tmp.path().join("custom-dsh");
        std::fs::create_dir_all(home.join(".gemini").join("config")).unwrap();
        std::fs::create_dir_all(custom_gemini.join("config")).unwrap();
        std::fs::create_dir_all(home.join(".dsh").join("sessiongraph")).unwrap();
        std::fs::create_dir_all(home.join(".dsh").join("profiles").join("desktop")).unwrap();
        std::fs::create_dir_all(custom_dsh.join("sessiongraph")).unwrap();
        std::fs::create_dir_all(custom_dsh.join("profiles").join("desktop")).unwrap();
        std::fs::create_dir_all(custom_dsh.join("profiles").join("headless")).unwrap();

        // 1. Forbidden ~/.gemini/config/config.json and $GEMINI_HOME/config/config.json
        assert!(is_forbidden_write_path_with_roots(
            &home.join(".gemini").join("config").join("config.json"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(is_forbidden_write_path_with_roots(
            &custom_gemini.join("config").join("config.json"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));

        // 2. macOS .app bundles
        assert!(is_forbidden_write_path_with_roots(
            Path::new("/Applications/DeepSeek Harness.app/Contents/Info.plist"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(is_forbidden_write_path_with_roots(
            &tmp.path()
                .join("DeepSeek Harness.app")
                .join("Contents")
                .join("Resources")
                .join("app.asar"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(is_forbidden_write_path_with_roots(
            &tmp.path().join("Antigravity.APP").join("Contents").join("MacOS"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(is_forbidden_write_path_with_roots(
            Path::new("/Applications/DeepSeek Harness.app"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));

        // 3. $DSH_HOME/sessiongraph/index.db and -wal / -shm / -journal (both home/.dsh and custom_dsh)
        for root in [home.join(".dsh"), custom_dsh.clone()] {
            for fname in ["index.db", "index.db-wal", "index.db-shm", "index.db-journal"] {
                assert!(
                    is_forbidden_write_path_with_roots(
                        &root.join("sessiongraph").join(fname),
                        &home,
                        &custom_gemini,
                        &custom_dsh,
                    ),
                    "expected {fname} under {} to be forbidden",
                    root.display()
                );
            }
        }
        // Traversal into DSH sessiongraph/index.db
        assert!(is_forbidden_write_path_with_roots(
            &custom_dsh
                .join("sessions")
                .join("..")
                .join("sessiongraph")
                .join("index.db"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));

        // 4. $DSH_HOME/profiles/*/cordis.yml
        assert!(is_forbidden_write_path_with_roots(
            &home
                .join(".dsh")
                .join("profiles")
                .join("desktop")
                .join("cordis.yml"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(is_forbidden_write_path_with_roots(
            &custom_dsh
                .join("profiles")
                .join("headless")
                .join("cordis.yml"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(is_forbidden_write_path_impl(
            &custom_dsh
                .join("profiles")
                .join("desktop")
                .join("CORDIS.YML"),
            &home,
            &custom_gemini,
            &custom_dsh,
            true,
        ));

        // Symlink pointing to forbidden targets must also be blocked
        #[cfg(unix)]
        {
            let real_cordis = custom_dsh
                .join("profiles")
                .join("desktop")
                .join("cordis.yml");
            std::fs::write(&real_cordis, b"[]\n").unwrap();
            let link_cordis = tmp.path().join("sneaky-cordis.yml");
            std::os::unix::fs::symlink(&real_cordis, &link_cordis).unwrap();
            assert!(is_forbidden_write_path_with_roots(
                &link_cordis,
                &home,
                &custom_gemini,
                &custom_dsh,
            ));

            let real_app = tmp.path().join("Fake.app");
            std::fs::create_dir_all(real_app.join("Contents")).unwrap();
            let link_app = tmp.path().join("sneaky-app-link");
            std::os::unix::fs::symlink(&real_app, &link_app).unwrap();
            assert!(is_forbidden_write_path_with_roots(
                &link_app.join("Contents").join("Resources").join("new.txt"),
                &home,
                &custom_gemini,
                &custom_dsh,
            ));
        }

        // Allowed paths must NOT be blocked
        assert!(!is_forbidden_write_path_with_roots(
            &custom_dsh
                .join("profiles")
                .join("desktop")
                .join("cordis.patch.yml"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(!is_forbidden_write_path_with_roots(
            &home.join(".config").join("flock").join("sessiongraph.db"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(!is_forbidden_write_path_with_roots(
            &custom_dsh.join("mcp.json"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(!is_forbidden_write_path_with_roots(
            &custom_dsh.join("skills"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(!is_forbidden_write_path_with_roots(
            &home.join(".app").join("settings.json"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));

        // Env-backed helper blocks default ~/.dsh/sessiongraph/index.db and .app bundle
        assert!(is_forbidden_write_path(
            &user_home_dir()
                .join(".dsh")
                .join("sessiongraph")
                .join("index.db")
        ));
        assert!(is_forbidden_write_path(Path::new(
            "/Applications/DeepSeek Harness.app/Contents/Resources/app.asar"
        )));
    }
}
