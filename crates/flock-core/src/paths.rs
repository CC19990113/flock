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

/// Compare recorded routing paths without resolving them on a different host.
pub fn workspace_paths_match(a: &str, b: &str) -> bool {
    fn norm(p: &str) -> String {
        let t = p.trim().replace('\\', "/");
        let t = t.trim_end_matches('/');
        if t.is_empty() {
            "/".to_string()
        } else {
            t.to_string()
        }
    }
    norm(a) == norm(b)
}

/// A legacy create_session ACK may omit the path. If the adapter reports a
/// directory, it must agree with the requested one before sending any input.
pub fn check_created_workspace(requested: Option<&str>, created: &serde_json::Value) -> Result<()> {
    if let Some(expected) = requested.filter(|s| !s.trim().is_empty()) {
        for key in ["workspace_path", "cwd"] {
            if let Some(actual) = created[key].as_str().filter(|p| !p.trim().is_empty())
                && !workspace_paths_match(actual, expected)
            {
                return Err(crate::FlockError::InvalidRequest(
                    "create_session returned a different workspace".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Accepts only an existing absolute workspace on this host.
/// Windows drive paths with a spurious leading slash are never local.
pub fn local_workspace_dir(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    let without_slashes = raw.trim_start_matches('/');
    let drive = without_slashes
        .as_bytes()
        .get(..2)
        .is_some_and(|p| p[0].is_ascii_alphabetic() && p[1] == b':');
    if (drive && (!cfg!(windows) || without_slashes != raw))
        || (!cfg!(windows) && raw.starts_with(r"\\"))
        || is_scratch_workspace(raw)
    {
        return None;
    }
    let path = Path::new(raw);
    (path.is_absolute() && path.is_dir()).then_some(raw)
}

pub fn is_scratch_workspace(raw: &str) -> bool {
    let path = raw
        .trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    path.is_empty()
        || path == "antigravity"
        || (path.ends_with("/scratch")
            && ["antigravity", "antigravity-cli", "antigravity-ide"]
                .iter()
                .any(|kind| path.contains(&format!("/.gemini/{kind}/brain/"))))
}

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
            dirs.push(local_path.join("Flock"));
            dirs.push(local_path.join("Flock").join("resources"));
        }
        if let Some(pf) = env.program_files {
            dirs.push(pf.join("nodejs"));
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
        dirs.push(home.join("scoop").join("shims"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join(".volta").join("bin"));
    } else {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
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

/// Returns `$CODEX_HOME` or `~/.codex`.
pub fn codex_home() -> PathBuf {
    if let Some(val) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".codex")
}

/// Returns `$CLAUDE_CONFIG_DIR` or `~/.claude`.
pub fn claude_home() -> PathBuf {
    if let Some(val) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".claude")
}

/// Returns `$CURSOR_CONFIG_DIR`, `$XDG_CONFIG_HOME/cursor` (when set), or `~/.cursor`.
pub fn cursor_home() -> PathBuf {
    if let Some(val) = std::env::var_os("CURSOR_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("cursor");
    }
    user_home_dir().join(".cursor")
}

/// Returns `$GROK_HOME` or `~/.grok`.
pub fn grok_home() -> PathBuf {
    if let Some(val) = std::env::var_os("GROK_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".grok")
}

/// Returns `$CODEBUDDY_HOME` or `~/.codebuddy`.
pub fn codebuddy_home() -> PathBuf {
    if let Some(val) = std::env::var_os("CODEBUDDY_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".codebuddy")
}

/// Returns `$CODEBUDDY_CN_HOME` or `~/.codebuddycn`.
pub fn codebuddy_cn_home() -> PathBuf {
    if let Some(val) = std::env::var_os("CODEBUDDY_CN_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".codebuddycn")
}

/// Returns `$ZCODE_HOME`, `$ZCODE_DATA_BASE_DIR/.zcode`, or `~/.zcode`.
pub fn zcode_home() -> PathBuf {
    if let Some(val) = std::env::var_os("ZCODE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let Some(base) = std::env::var_os("ZCODE_DATA_BASE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(base).join(".zcode");
    }
    user_home_dir().join(".zcode")
}

/// Returns `$QODER_CONFIG_DIR`, `$QODER_HOME`, or `~/.qoder`.
pub fn qoder_home() -> PathBuf {
    if let Some(val) = std::env::var_os("QODER_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let Some(val) = std::env::var_os("QODER_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".qoder")
}

/// Returns `$KIMI_CODE_HOME`, `$KIMI_HOME`, or `~/.kimi-code`.
pub fn kimi_home() -> PathBuf {
    if let Some(val) = std::env::var_os("KIMI_CODE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let Some(val) = std::env::var_os("KIMI_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".kimi-code")
}

/// Returns `$PI_CODING_AGENT_DIR` or `~/.pi/agent`.
pub fn pi_home() -> PathBuf {
    if let Some(val) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    user_home_dir().join(".pi").join("agent")
}

/// Returns `$PI_CODING_AGENT_SESSION_DIR` or `<pi_home>/sessions`.
pub fn pi_sessions_dir() -> PathBuf {
    if let Some(val) = std::env::var_os("PI_CODING_AGENT_SESSION_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    pi_home().join("sessions")
}

/// Returns `~/.claude.json` (Claude Code CLI user config file).
pub fn claude_json_path() -> PathBuf {
    user_home_dir().join(".claude.json")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopConfigPlatform {
    MacOs,
    Windows,
    Linux,
}

fn resolve_claude_desktop_config_path(
    platform: DesktopConfigPlatform,
    home: &Path,
    appdata: Option<&Path>,
) -> PathBuf {
    match platform {
        DesktopConfigPlatform::MacOs => home
            .join("Library")
            .join("Application Support")
            .join("Claude")
            .join("claude_desktop_config.json"),
        DesktopConfigPlatform::Windows => appdata
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Claude")
            .join("claude_desktop_config.json"),
        DesktopConfigPlatform::Linux => home
            .join(".config")
            .join("Claude")
            .join("claude_desktop_config.json"),
    }
}

/// Returns the platform-specific Claude Desktop configuration path:
/// - macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`
/// - Windows: `%APPDATA%/Claude/claude_desktop_config.json`
/// - Linux: `~/.config/Claude/claude_desktop_config.json`
pub fn claude_desktop_config_path() -> PathBuf {
    let platform = if cfg!(target_os = "macos") {
        DesktopConfigPlatform::MacOs
    } else if cfg!(windows) {
        DesktopConfigPlatform::Windows
    } else {
        DesktopConfigPlatform::Linux
    };
    let home = user_home_dir();
    let appdata = non_empty_env_path("APPDATA");
    resolve_claude_desktop_config_path(platform, &home, appdata.as_deref())
}

fn resolve_cursor_user_data_dir(
    platform: DesktopConfigPlatform,
    home: &Path,
    appdata: Option<&Path>,
) -> PathBuf {
    match platform {
        DesktopConfigPlatform::MacOs => home
            .join("Library")
            .join("Application Support")
            .join("Cursor"),
        DesktopConfigPlatform::Windows => appdata
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Cursor"),
        DesktopConfigPlatform::Linux => home.join(".config").join("Cursor"),
    }
}

/// Returns the platform-specific Grok Build / Cursor desktop user-data directory:
/// - macOS: `~/Library/Application Support/Cursor`
/// - Windows: `%APPDATA%/Cursor`
/// - Linux: `~/.config/Cursor`
pub fn cursor_user_data_dir() -> PathBuf {
    let platform = if cfg!(target_os = "macos") {
        DesktopConfigPlatform::MacOs
    } else if cfg!(windows) {
        DesktopConfigPlatform::Windows
    } else {
        DesktopConfigPlatform::Linux
    };
    let home = user_home_dir();
    let appdata = non_empty_env_path("APPDATA");
    resolve_cursor_user_data_dir(platform, &home, appdata.as_deref())
}

fn resolve_app_data_dir(
    platform: DesktopConfigPlatform,
    home: &Path,
    appdata: Option<&Path>,
    app_name: &str,
) -> PathBuf {
    match platform {
        DesktopConfigPlatform::MacOs => home
            .join("Library")
            .join("Application Support")
            .join(app_name),
        DesktopConfigPlatform::Windows => appdata
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join(app_name),
        DesktopConfigPlatform::Linux => home.join(".config").join(app_name),
    }
}

fn resolve_codebuddy_extension_data_dir(
    platform: DesktopConfigPlatform,
    home: &Path,
    appdata: Option<&Path>,
) -> PathBuf {
    resolve_app_data_dir(platform, home, appdata, "CodeBuddyExtension")
}

/// Returns the platform-specific `CodeBuddyExtension` user-data directory:
/// - macOS: `~/Library/Application Support/CodeBuddyExtension`
/// - Windows: `%APPDATA%/CodeBuddyExtension`
/// - Linux: `~/.config/CodeBuddyExtension`
pub fn codebuddy_extension_data_dir() -> PathBuf {
    let platform = if cfg!(target_os = "macos") {
        DesktopConfigPlatform::MacOs
    } else if cfg!(windows) {
        DesktopConfigPlatform::Windows
    } else {
        DesktopConfigPlatform::Linux
    };
    let home = user_home_dir();
    let appdata = non_empty_env_path("APPDATA");
    resolve_codebuddy_extension_data_dir(platform, &home, appdata.as_deref())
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

fn is_forbidden_config_keys_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home_dir: &Path,
    gemini_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let forbidden_targets = [
        home_dir.join(".gemini").join("config").join("config.json"),
        gemini_home_dir.join("config").join("config.json"),
    ];

    for target in &forbidden_targets {
        if candidate_matches_exact(candidate_lex, candidate_canon, target, case_insensitive) {
            return true;
        }
    }
    false
}

fn is_forbidden_config_path_impl(
    path: &Path,
    home_dir: &Path,
    gemini_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon =
        normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    is_forbidden_config_keys_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        gemini_home_dir,
        case_insensitive,
    )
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

fn candidate_matches_exact(
    candidate_lex: &str,
    candidate_canon: &str,
    target: &Path,
    case_insensitive: bool,
) -> bool {
    let target_lex = normalized_cmp_key(target, case_insensitive);
    if candidate_lex == target_lex || candidate_canon == target_lex {
        return true;
    }
    let target_canon = normalized_cmp_key(&canonicalize_best_effort(target), case_insensitive);
    candidate_lex == target_canon || candidate_canon == target_canon
}

fn key_is_at_or_under_dir(candidate_key: &str, dir_key: &str) -> bool {
    candidate_key == dir_key
        || candidate_key
            .strip_prefix(dir_key)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn candidate_is_at_or_under_dir(
    candidate_lex: &str,
    candidate_canon: &str,
    dir: &Path,
    case_insensitive: bool,
) -> bool {
    let dir_lex = normalized_cmp_key(dir, case_insensitive);
    if key_is_at_or_under_dir(candidate_lex, &dir_lex)
        || key_is_at_or_under_dir(candidate_canon, &dir_lex)
    {
        return true;
    }
    let dir_canon = normalized_cmp_key(&canonicalize_best_effort(dir), case_insensitive);
    key_is_at_or_under_dir(candidate_lex, &dir_canon)
        || key_is_at_or_under_dir(candidate_canon, &dir_canon)
}

fn key_matches_root_file_prefix(candidate_key: &str, root_key: &str, file_prefix: &str) -> bool {
    let Some(rest) = candidate_key
        .strip_prefix(root_key)
        .and_then(|r| r.strip_prefix('/'))
    else {
        return false;
    };
    !rest.contains('/')
        && rest
            .to_ascii_lowercase()
            .starts_with(&file_prefix.to_ascii_lowercase())
}

fn candidate_matches_root_file_prefix(
    candidate_lex: &str,
    candidate_canon: &str,
    root: &Path,
    file_prefix: &str,
    case_insensitive: bool,
) -> bool {
    let root_lex = normalized_cmp_key(root, case_insensitive);
    if key_matches_root_file_prefix(candidate_lex, &root_lex, file_prefix)
        || key_matches_root_file_prefix(candidate_canon, &root_lex, file_prefix)
    {
        return true;
    }
    let root_canon = normalized_cmp_key(&canonicalize_best_effort(root), case_insensitive);
    key_matches_root_file_prefix(candidate_lex, &root_canon, file_prefix)
        || key_matches_root_file_prefix(candidate_canon, &root_canon, file_prefix)
}

fn key_matches_cursor_project_secret(candidate_key: &str, projects_key: &str) -> bool {
    let Some(rest) = candidate_key.strip_prefix(projects_key) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('/') else {
        return false;
    };
    let Some((slug, file)) = rest.split_once('/') else {
        return false;
    };
    !slug.is_empty()
        && !file.contains('/')
        && (file.eq_ignore_ascii_case("mcp-auth.json")
            || file.eq_ignore_ascii_case("mcp-approvals.json")
            || file.eq_ignore_ascii_case("mcp-disabled.json"))
}

fn key_matches_cursor_user_data_secret(candidate_key: &str, user_data_key: &str) -> bool {
    let Some(rest) = candidate_key
        .strip_prefix(user_data_key)
        .and_then(|r| r.strip_prefix('/'))
    else {
        return false;
    };
    let lower = rest.to_ascii_lowercase();
    if lower.starts_with("cookies")
        || lower.starts_with("trust tokens")
        || lower == "network persistent state"
    {
        return !lower.contains('/');
    }
    if let Some(gs_file) = lower.strip_prefix("user/globalstorage/") {
        return !gs_file.contains('/') && gs_file.starts_with("state.vscdb");
    }
    if let Some(ws_rest) = lower.strip_prefix("user/workspacestorage/")
        && let Some((hash, file)) = ws_rest.split_once('/')
    {
        return !hash.is_empty() && !file.contains('/') && file.starts_with("state.vscdb");
    }
    false
}

fn is_grok_forbidden_write_path_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home_dir: &Path,
    cursor_home_dir: &Path,
    grok_home_dir: &Path,
    extra_user_data_dir: Option<&Path>,
    case_insensitive: bool,
) -> bool {
    let cursor_roots = [home_dir.join(".cursor"), cursor_home_dir.to_path_buf()];
    for cursor_root in &cursor_roots {
        for file_name in [
            "auth.json",
            "cli-config.json",
            "argv.json",
            "agent-cli-state.json",
            "statsig-cache.json",
        ] {
            if candidate_matches_exact(
                candidate_lex,
                candidate_canon,
                &cursor_root.join(file_name),
                case_insensitive,
            ) {
                return true;
            }
        }
        for dir_name in ["acp-sessions", "chats", "ai-tracking"] {
            if candidate_is_at_or_under_dir(
                candidate_lex,
                candidate_canon,
                &cursor_root.join(dir_name),
                case_insensitive,
            ) {
                return true;
            }
        }
        let projects_dir = cursor_root.join("projects");
        let projects_lex = normalized_cmp_key(&projects_dir, case_insensitive);
        if key_matches_cursor_project_secret(candidate_lex, &projects_lex)
            || key_matches_cursor_project_secret(candidate_canon, &projects_lex)
        {
            return true;
        }
        let projects_canon =
            normalized_cmp_key(&canonicalize_best_effort(&projects_dir), case_insensitive);
        if key_matches_cursor_project_secret(candidate_lex, &projects_canon)
            || key_matches_cursor_project_secret(candidate_canon, &projects_canon)
        {
            return true;
        }
    }

    let grok_roots = [home_dir.join(".grok"), grok_home_dir.to_path_buf()];
    for grok_root in &grok_roots {
        for file_name in [
            "managed_config.toml",
            "requirements.toml",
            "trace-credentials.json",
        ] {
            if candidate_matches_exact(
                candidate_lex,
                candidate_canon,
                &grok_root.join(file_name),
                case_insensitive,
            ) {
                return true;
            }
        }
    }

    let mut user_data_dirs = vec![
        resolve_cursor_user_data_dir(DesktopConfigPlatform::MacOs, home_dir, None),
        resolve_cursor_user_data_dir(DesktopConfigPlatform::Windows, home_dir, None),
        resolve_cursor_user_data_dir(DesktopConfigPlatform::Linux, home_dir, None),
    ];
    if let Some(extra) = extra_user_data_dir {
        user_data_dirs.push(extra.to_path_buf());
    }
    for ud_dir in &user_data_dirs {
        let ud_lex = normalized_cmp_key(ud_dir, case_insensitive);
        if key_matches_cursor_user_data_secret(candidate_lex, &ud_lex)
            || key_matches_cursor_user_data_secret(candidate_canon, &ud_lex)
        {
            return true;
        }
        let ud_canon = normalized_cmp_key(&canonicalize_best_effort(ud_dir), case_insensitive);
        if key_matches_cursor_user_data_secret(candidate_lex, &ud_canon)
            || key_matches_cursor_user_data_secret(candidate_canon, &ud_canon)
        {
            return true;
        }
    }

    false
}

/// Hard Zero-Interference Redline write-path check for Grok Build / Cursor sensitive files
/// against explicit `(home_dir, cursor_home_dir, grok_home_dir)` roots.
pub fn is_grok_forbidden_write_path_with_roots(
    path: &Path,
    home_dir: &Path,
    cursor_home_dir: &Path,
    grok_home_dir: &Path,
) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    if path_touches_macos_app_bundle(&candidate_lex)
        || path_touches_macos_app_bundle(&candidate_canon)
    {
        return true;
    }
    is_grok_forbidden_write_path_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        cursor_home_dir,
        grok_home_dir,
        None,
        case_insensitive,
    )
}

fn is_codebuddy_forbidden_write_path_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home_dir: &Path,
    codebuddy_home_dir: &Path,
    codebuddy_cn_home_dir: &Path,
    extra_ext_data_dir: Option<&Path>,
    case_insensitive: bool,
) -> bool {
    let roots = [
        home_dir.join(".codebuddy"),
        codebuddy_home_dir.to_path_buf(),
        home_dir.join(".codebuddycn"),
        codebuddy_cn_home_dir.to_path_buf(),
    ];
    for root in &roots {
        for dir_name in ["ide-acp", "ide-runs", "CodeBuddyExtension"] {
            if candidate_is_at_or_under_dir(
                candidate_lex,
                candidate_canon,
                &root.join(dir_name),
                case_insensitive,
            ) {
                return true;
            }
        }
        if candidate_matches_root_file_prefix(
            candidate_lex,
            candidate_canon,
            root,
            "codebuddy.db",
            case_insensitive,
        ) {
            return true;
        }
    }

    let mut ext_data_dirs = vec![
        resolve_codebuddy_extension_data_dir(DesktopConfigPlatform::MacOs, home_dir, None),
        resolve_codebuddy_extension_data_dir(DesktopConfigPlatform::Windows, home_dir, None),
        resolve_codebuddy_extension_data_dir(DesktopConfigPlatform::Linux, home_dir, None),
    ];
    if let Some(extra) = extra_ext_data_dir {
        ext_data_dirs.push(extra.to_path_buf());
    }
    for ext_dir in &ext_data_dirs {
        if candidate_is_at_or_under_dir(candidate_lex, candidate_canon, ext_dir, case_insensitive) {
            return true;
        }
    }

    for app_name in ["CodeBuddy", "CodeBuddy CN"] {
        for platform in [
            DesktopConfigPlatform::MacOs,
            DesktopConfigPlatform::Windows,
            DesktopConfigPlatform::Linux,
        ] {
            let auth_dir = resolve_app_data_dir(platform, home_dir, None, app_name)
                .join("Data")
                .join("Public")
                .join("auth");
            if candidate_is_at_or_under_dir(
                candidate_lex,
                candidate_canon,
                &auth_dir,
                case_insensitive,
            ) {
                return true;
            }
        }
    }

    false
}

fn is_zcode_forbidden_write_path_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home_dir: &Path,
    zcode_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let zcode_roots = [home_dir.join(".zcode"), zcode_home_dir.to_path_buf()];
    for root in &zcode_roots {
        let v2_dir = root.join("v2");
        for file_name in [
            "credentials.json",
            "provider_config.json",
            "setting.json",
            "credential-source",
            "credential-secret",
            "onboarding-record.json",
            "bot-config.v3.json",
            "bot-state.v3.json",
            "telemetry-state.json",
            "tasks-index.sqlite",
            "tasks-index.sqlite-wal",
            "tasks-index.sqlite-shm",
            "tasks-index.sqlite-journal",
        ] {
            if candidate_matches_exact(
                candidate_lex,
                candidate_canon,
                &v2_dir.join(file_name),
                case_insensitive,
            ) {
                return true;
            }
        }
        for sub_dir in [v2_dir.join("certs"), root.join("cli").join("db")] {
            if candidate_is_at_or_under_dir(candidate_lex, candidate_canon, &sub_dir, case_insensitive)
            {
                return true;
            }
        }
    }

    false
}

/// Hard Zero-Interference Redline write-path check for ZCode sensitive credentials, provider
/// configs, desktop settings, certificates, and SQLite databases against explicit roots.
pub fn is_zcode_forbidden_write_path_with_roots(
    path: &Path,
    home_dir: &Path,
    zcode_home_dir: &Path,
) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    if path_touches_macos_app_bundle(&candidate_lex)
        || path_touches_macos_app_bundle(&candidate_canon)
    {
        return true;
    }
    is_zcode_forbidden_write_path_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        zcode_home_dir,
        case_insensitive,
    )
}

fn is_qoder_forbidden_write_path_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home_dir: &Path,
    qoder_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let qoder_roots = [
        home_dir.join(".qoder"),
        home_dir.join(".qoder-cn"),
        qoder_home_dir.to_path_buf(),
    ];
    for root in &qoder_roots {
        for file_name in [".auth.json.lock", ".shared-login.json.lock"] {
            if candidate_matches_exact(
                candidate_lex,
                candidate_canon,
                &root.join(file_name),
                case_insensitive,
            ) {
                return true;
            }
        }
        if candidate_matches_exact(
            candidate_lex,
            candidate_canon,
            &root
                .join("shared_client")
                .join("cache")
                .join("machine_token.json"),
            case_insensitive,
        ) {
            return true;
        }
        let db_dir = root.join("shared_client").join("cache").join("db");
        if candidate_matches_root_file_prefix(
            candidate_lex,
            candidate_canon,
            &db_dir,
            "local.db",
            case_insensitive,
        ) {
            return true;
        }
        for sub_dir in [
            root.join("credentials"),
            root.join("shared_client").join("bin"),
        ] {
            if candidate_is_at_or_under_dir(candidate_lex, candidate_canon, &sub_dir, case_insensitive)
            {
                return true;
            }
        }
    }
    false
}

/// Hard Zero-Interference Redline write-path check for Qoder sensitive credentials,
/// lockfiles, shared-client tokens, binaries, and cache databases against explicit roots.
pub fn is_qoder_forbidden_write_path_with_roots(
    path: &Path,
    home_dir: &Path,
    qoder_home_dir: &Path,
) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    if path_touches_macos_app_bundle(&candidate_lex)
        || path_touches_macos_app_bundle(&candidate_canon)
    {
        return true;
    }
    is_qoder_forbidden_write_path_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        qoder_home_dir,
        case_insensitive,
    )
}

fn is_kimi_forbidden_write_path_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home_dir: &Path,
    kimi_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let kimi_roots = [
        home_dir.join(".kimi-code"),
        home_dir.join(".kimi"),
        kimi_home_dir.to_path_buf(),
    ];
    for root in &kimi_roots {
        for file_name in ["config.toml", "tui.toml"] {
            if candidate_matches_exact(
                candidate_lex,
                candidate_canon,
                &root.join(file_name),
                case_insensitive,
            ) {
                return true;
            }
        }
        for sub_dir in [root.join("credentials"), root.join("mcp-oauth")] {
            if candidate_is_at_or_under_dir(candidate_lex, candidate_canon, &sub_dir, case_insensitive)
            {
                return true;
            }
        }
    }
    false
}

/// Hard Zero-Interference Redline write-path check for Kimi Code CLI sensitive configs
/// (`config.toml`, `tui.toml`), credentials, and legacy OAuth directories against explicit roots.
pub fn is_kimi_forbidden_write_path_with_roots(
    path: &Path,
    home_dir: &Path,
    kimi_home_dir: &Path,
) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    if path_touches_macos_app_bundle(&candidate_lex)
        || path_touches_macos_app_bundle(&candidate_canon)
    {
        return true;
    }
    is_kimi_forbidden_write_path_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        kimi_home_dir,
        case_insensitive,
    )
}

fn is_pi_forbidden_write_path_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home_dir: &Path,
    pi_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let pi_roots = [
        home_dir.join(".pi").join("agent"),
        pi_home_dir.to_path_buf(),
    ];
    for root in &pi_roots {
        for file_name in [
            "auth.json",
            "settings.json",
            "models-store.json",
            "models.json",
        ] {
            if candidate_matches_exact(
                candidate_lex,
                candidate_canon,
                &root.join(file_name),
                case_insensitive,
            ) {
                return true;
            }
        }
        if candidate_is_at_or_under_dir(
            candidate_lex,
            candidate_canon,
            &root.join("install"),
            case_insensitive,
        ) {
            return true;
        }
    }
    // Shared `~/.agents/skills/` is strictly forbidden under Zero-Interference.
    if candidate_is_at_or_under_dir(
        candidate_lex,
        candidate_canon,
        &home_dir.join(".agents").join("skills"),
        case_insensitive,
    ) {
        return true;
    }
    false
}

/// Hard Zero-Interference Redline write-path check for Pi Coding Agent sensitive files
/// (`auth.json`, `settings.json`, `models-store.json`, `models.json`), managed `install/`,
/// and shared `~/.agents/skills/` against explicit roots.
pub fn is_pi_forbidden_write_path_with_roots(
    path: &Path,
    home_dir: &Path,
    pi_home_dir: &Path,
) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    if path_touches_macos_app_bundle(&candidate_lex)
        || path_touches_macos_app_bundle(&candidate_canon)
    {
        return true;
    }
    is_pi_forbidden_write_path_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        pi_home_dir,
        case_insensitive,
    )
}

/// Hard Zero-Interference Redline write-path check for CodeBuddy / CodeBuddy CN sensitive files
/// against explicit `(home_dir, codebuddy_home_dir, codebuddy_cn_home_dir)` roots.
pub fn is_codebuddy_forbidden_write_path_with_roots(
    path: &Path,
    home_dir: &Path,
    codebuddy_home_dir: &Path,
    codebuddy_cn_home_dir: &Path,
) -> bool {
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    if path_touches_macos_app_bundle(&candidate_lex)
        || path_touches_macos_app_bundle(&candidate_canon)
    {
        return true;
    }
    is_codebuddy_forbidden_write_path_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        codebuddy_home_dir,
        codebuddy_cn_home_dir,
        None,
        case_insensitive,
    )
}

fn is_forbidden_write_keys_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home_dir: &Path,
    gemini_home_dir: &Path,
    dsh_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    // 1. `~/.gemini/config/config.json` and `$GEMINI_HOME/config/config.json`
    if is_forbidden_config_keys_impl(
        candidate_lex,
        candidate_canon,
        home_dir,
        gemini_home_dir,
        case_insensitive,
    ) {
        return true;
    }

    // 2. Any path inside (or targeting) a macOS `.app/` bundle (e.g. `*.app/Contents/...`)
    if path_touches_macos_app_bundle(candidate_lex)
        || path_touches_macos_app_bundle(candidate_canon)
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
            if candidate_matches_exact(candidate_lex, candidate_canon, &target, case_insensitive) {
                return true;
            }
        }
    }

    // 4. `$DSH_HOME/profiles/*/cordis.yml` (user root cordis file; `cordis.patch.yml` is
    //    permitted here and guarded separately by the installer's fenced guard and asset redlines)
    for dsh_root in &dsh_roots {
        let profiles_dir = dsh_root.join("profiles");
        let profiles_lex = normalized_cmp_key(&profiles_dir, case_insensitive);
        if candidate_matches_profile_cordis_yml(candidate_lex, &profiles_lex)
            || candidate_matches_profile_cordis_yml(candidate_canon, &profiles_lex)
        {
            return true;
        }
        let profiles_canon =
            normalized_cmp_key(&canonicalize_best_effort(&profiles_dir), case_insensitive);
        if candidate_matches_profile_cordis_yml(candidate_lex, &profiles_canon)
            || candidate_matches_profile_cordis_yml(candidate_canon, &profiles_canon)
        {
            return true;
        }
    }

    // 5. Grok Build / Cursor auth, state, session DB, and managed config files
    if is_grok_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home_dir,
        &home_dir.join(".cursor"),
        &home_dir.join(".grok"),
        None,
        case_insensitive,
    ) {
        return true;
    }

    // 6. CodeBuddy CN session DBs, IDE ACP/runs, and CodeBuddyExtension auth
    if is_codebuddy_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home_dir,
        &home_dir.join(".codebuddy"),
        &home_dir.join(".codebuddycn"),
        None,
        case_insensitive,
    ) {
        return true;
    }

    // 7. ZCode credentials, provider/desktop settings, certs, and session/task SQLite DBs
    if is_zcode_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home_dir,
        &home_dir.join(".zcode"),
        case_insensitive,
    ) {
        return true;
    }

    // 8. Qoder credentials, lockfiles, shared-client tokens, binaries, and cache DBs
    if is_qoder_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home_dir,
        &home_dir.join(".qoder"),
        case_insensitive,
    ) {
        return true;
    }

    // 9. Kimi Code CLI config.toml, tui.toml, credentials, and legacy mcp-oauth
    if is_kimi_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home_dir,
        &home_dir.join(".kimi-code"),
        case_insensitive,
    ) {
        return true;
    }

    // 10. Pi Coding Agent auth.json, settings.json, models-store.json, models.json, install/, ~/.agents/skills/
    if is_pi_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home_dir,
        &home_dir.join(".pi").join("agent"),
        case_insensitive,
    ) {
        return true;
    }

    false
}

fn is_forbidden_write_path_impl(
    path: &Path,
    home_dir: &Path,
    gemini_home_dir: &Path,
    dsh_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    is_forbidden_write_keys_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        gemini_home_dir,
        dsh_home_dir,
        case_insensitive,
    )
}

/// If `path` is an existing symlink or Windows junction, returns `(parent, lex, slot_canon)`
/// where `slot_canon` canonicalizes only the parent directory and re-appends the final entry
/// name without following the final symlink/junction into its target.
fn existing_symlink_slot(path: &Path) -> Option<(Option<PathBuf>, PathBuf, PathBuf)> {
    let lex = lexical_normalize_path(path);
    let meta = std::fs::symlink_metadata(&lex).ok()?;
    if !crate::fs_util::is_link_or_junction(&meta) {
        return None;
    }
    let parent = lex.parent().map(|p| {
        if p.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            p.to_path_buf()
        }
    });
    let slot_canon = match (&parent, lex.file_name()) {
        (Some(p), Some(name)) => canonicalize_best_effort(p).join(name),
        _ => lex.clone(),
    };
    Some((parent, lex, slot_canon))
}

fn is_forbidden_symlink_slot_impl(
    path: &Path,
    home_dir: &Path,
    gemini_home_dir: &Path,
    dsh_home_dir: &Path,
    case_insensitive: bool,
) -> bool {
    let Some((parent, lex, slot_canon)) = existing_symlink_slot(path) else {
        return is_forbidden_write_path_impl(
            path,
            home_dir,
            gemini_home_dir,
            dsh_home_dir,
            case_insensitive,
        );
    };

    if let Some(ref parent_dir) = parent
        && is_forbidden_write_path_impl(
            parent_dir,
            home_dir,
            gemini_home_dir,
            dsh_home_dir,
            case_insensitive,
        )
    {
        return true;
    }

    let candidate_lex = normalized_cmp_key(&lex, case_insensitive);
    let candidate_canon = normalized_cmp_key(&slot_canon, case_insensitive);
    is_forbidden_write_keys_impl(
        &candidate_lex,
        &candidate_canon,
        home_dir,
        gemini_home_dir,
        dsh_home_dir,
        case_insensitive,
    )
}

/// Hard Zero-Interference Redline write-path check against explicit
/// `(home_dir, gemini_home, dsh_home)` roots.
///
/// Strictly blocks:
/// - `~/.gemini/config/config.json` and `$GEMINI_HOME/config/config.json`
/// - Any path inside a macOS `.app/` bundle (e.g. `*.app/Contents/...`)
/// - `$DSH_HOME/sessiongraph/index.db` (plus `-wal`, `-shm`, `-journal` sidecars)
/// - `$DSH_HOME/profiles/*/cordis.yml` (user root Cordis file; does not match `cordis.patch.yml`)
/// - Grok Build / Cursor auth, CLI state, session DBs, managed TOMLs, and VS Code `state.vscdb*`
/// - CodeBuddy CN `codebuddy.db*`, `ide-acp/`, `ide-runs/`, and `CodeBuddyExtension/Data/Public/auth`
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

/// Non-following Zero-Interference Redline check for a symlink or Windows junction slot
/// against explicit `(home_dir, gemini_home, dsh_home)` roots.
///
/// - If `path` does not exist or is not a symlink/junction, delegates to
///   [`is_forbidden_write_path_with_roots`].
/// - If `path` is an existing symlink/junction, checks its parent directory via
///   [`is_forbidden_write_path_with_roots`] and checks the lexical/non-following slot path
///   without dereferencing the final symlink into its target (unlinking/replacing a symlink
///   only modifies the parent directory entry, never the target).
pub fn is_forbidden_symlink_slot_with_roots(
    path: &Path,
    home_dir: &Path,
    gemini_home: &Path,
    dsh_home: &Path,
) -> bool {
    is_forbidden_symlink_slot_impl(
        path,
        home_dir,
        gemini_home,
        dsh_home,
        cfg!(any(windows, target_os = "macos")),
    )
}

fn is_forbidden_env_extra_keys_impl(
    candidate_lex: &str,
    candidate_canon: &str,
    home: &Path,
    case_insensitive: bool,
) -> bool {
    let ud_dir = cursor_user_data_dir();
    if is_grok_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home,
        &cursor_home(),
        &grok_home(),
        Some(&ud_dir),
        case_insensitive,
    ) {
        return true;
    }
    let ext_data_dir = codebuddy_extension_data_dir();
    if is_codebuddy_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home,
        &codebuddy_home(),
        &codebuddy_cn_home(),
        Some(&ext_data_dir),
        case_insensitive,
    ) {
        return true;
    }
    if is_zcode_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home,
        &zcode_home(),
        case_insensitive,
    ) {
        return true;
    }
    if is_qoder_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home,
        &qoder_home(),
        case_insensitive,
    ) {
        return true;
    }
    if is_kimi_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home,
        &kimi_home(),
        case_insensitive,
    ) {
        return true;
    }
    is_pi_forbidden_write_path_impl(
        candidate_lex,
        candidate_canon,
        home,
        &pi_home(),
        case_insensitive,
    )
}

/// Hard Zero-Interference Redline write-path check using environment-derived roots
/// (`user_home_dir()`, `gemini_home()`, `dsh_home()`, `cursor_home()`, `grok_home()`,
/// `codebuddy_home()`, `codebuddy_cn_home()`).
pub fn is_forbidden_write_path(path: &Path) -> bool {
    let home = user_home_dir();
    if is_forbidden_write_path_with_roots(path, &home, &gemini_home(), &dsh_home()) {
        return true;
    }
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    is_forbidden_env_extra_keys_impl(&candidate_lex, &candidate_canon, &home, case_insensitive)
}

/// Non-following Zero-Interference Redline check for a symlink or Windows junction slot
/// using environment-derived roots.
pub fn is_forbidden_symlink_slot(path: &Path) -> bool {
    let home = user_home_dir();
    if is_forbidden_symlink_slot_with_roots(path, &home, &gemini_home(), &dsh_home()) {
        return true;
    }
    let case_insensitive = cfg!(any(windows, target_os = "macos"));
    if let Some((parent, lex, slot_canon)) = existing_symlink_slot(path) {
        if let Some(ref parent_dir) = parent
            && is_forbidden_write_path(parent_dir)
        {
            return true;
        }
        let candidate_lex = normalized_cmp_key(&lex, case_insensitive);
        let candidate_canon = normalized_cmp_key(&slot_canon, case_insensitive);
        return is_forbidden_env_extra_keys_impl(
            &candidate_lex,
            &candidate_canon,
            &home,
            case_insensitive,
        );
    }
    let candidate_lex = normalized_cmp_key(path, case_insensitive);
    let candidate_canon = normalized_cmp_key(&canonicalize_best_effort(path), case_insensitive);
    is_forbidden_env_extra_keys_impl(&candidate_lex, &candidate_canon, &home, case_insensitive)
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

pub fn db_path() -> Result<PathBuf> {
    crate::database_path_for_home(&flock_home())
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

/// Root directory under `$FLOCK_HOME` holding cross-machine workspace projection data.
pub fn sandboxes_dir() -> PathBuf {
    flock_home().join("sandboxes")
}

/// Content-addressed BLAKE3 blob cache for workspace projections.
pub fn projection_blobs_dir() -> PathBuf {
    sandboxes_dir().join("blobs")
}

/// Root directory containing isolated remote workspace projection directories.
pub fn projection_sandboxes_root() -> PathBuf {
    sandboxes_dir().join("workspaces")
}

/// Origin-side pre-apply backup snapshots for workspace projections.
pub fn projection_backups_dir() -> PathBuf {
    backups_dir().join("projections")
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

pub fn admin_token_path() -> PathBuf {
    flock_home().join("admin.token")
}

/// Strips Windows extended-length verbatim path prefixes (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share` -> `\\server\share`) while leaving normal paths untouched.
pub fn strip_windows_verbatim_prefix(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest.to_string();
        }
    }
    path.to_string()
}

pub fn logs_dir() -> PathBuf {
    flock_home().join("logs")
}

pub fn command_log_db_path() -> PathBuf {
    logs_dir().join("logs.db")
}

pub fn daemon_log_path() -> PathBuf {
    logs_dir().join("flockd.log")
}

pub fn sessiongraph_db_path() -> PathBuf {
    flock_home().join("sessiongraph.db")
}

pub fn sessiongraph_config_path() -> PathBuf {
    flock_home().join("sessiongraph.json")
}

pub fn federation_config_path() -> PathBuf {
    flock_home().join("federation.json")
}

pub fn modules_config_path() -> PathBuf {
    flock_home().join("modules.toml")
}

pub fn modules_dir() -> PathBuf {
    flock_home().join("modules")
}

pub fn modules_npm_dir() -> PathBuf {
    modules_dir().join("npm")
}

pub fn modules_bin_dir() -> PathBuf {
    flock_home().join("bin")
}

pub fn launchd_plist_path() -> PathBuf {
    user_home_dir()
        .join("Library")
        .join("LaunchAgents")
        .join("ai.flock.daemon.plist")
}

fn read_token_file(flock_home: &Path, filename: &str) -> Option<String> {
    let path = flock_home.join(filename);
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn load_or_create_token_file(flock_home: &Path, filename: &str) -> Result<String> {
    if let Some(existing) = read_token_file(flock_home, filename) {
        return Ok(existing);
    }

    std::fs::create_dir_all(flock_home)?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let path = flock_home.join(filename);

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

/// Reads `$FLOCK_HOME/auth.token` (peer-scoped token), trimming whitespace, returning `None` if missing or empty.
pub fn read_auth_token(flock_home: &Path) -> Option<String> {
    read_token_file(flock_home, "auth.token")
}

/// Loads `$FLOCK_HOME/auth.token` if present and non-empty, or creates a new 32-byte random hex token with `0600` permissions on Unix.
pub fn load_or_create_auth_token(flock_home: &Path) -> Result<String> {
    load_or_create_token_file(flock_home, "auth.token")
}

/// Reads `$FLOCK_HOME/admin.token` (human/admin-only token), trimming whitespace, returning `None` if missing or empty.
pub fn read_admin_token(flock_home: &Path) -> Option<String> {
    read_token_file(flock_home, "admin.token")
}

/// Loads `$FLOCK_HOME/admin.token` if present and non-empty, or creates a new 32-byte random hex token with `0600` permissions on Unix.
///
/// SECURITY: `admin.token` MUST NEVER be written into AI harness MCP configs or forwarded to AI subprocesses.
pub fn load_or_create_admin_token(flock_home: &Path) -> Result<String> {
    load_or_create_token_file(flock_home, "admin.token")
}

/// Reads `$FLOCK_HOME/admin.token` if present, falling back to `$FLOCK_HOME/auth.token` for backward compatibility
/// when connecting to an older daemon that has not minted `admin.token` yet.
pub fn read_admin_or_auth_token(flock_home: &Path) -> Option<String> {
    read_admin_token(flock_home).or_else(|| read_auth_token(flock_home))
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
        assert_eq!(command_log_db_path(), home.join("logs").join("logs.db"));
        assert_eq!(daemon_log_path(), home.join("logs").join("flockd.log"));
        assert_eq!(sessiongraph_db_path(), home.join("sessiongraph.db"));
        assert_eq!(sessiongraph_config_path(), home.join("sessiongraph.json"));
        assert_eq!(
            launchd_plist_path(),
            user_home_dir().join("Library/LaunchAgents/ai.flock.daemon.plist")
        );
        assert_eq!(claude_json_path(), user_home_dir().join(".claude.json"));
        let fake_home = PathBuf::from("/tmp/claude-home-test");
        let fake_appdata = PathBuf::from(r"C:\Users\alice\AppData\Roaming");
        assert_eq!(
            resolve_claude_desktop_config_path(DesktopConfigPlatform::MacOs, &fake_home, None),
            fake_home
                .join("Library")
                .join("Application Support")
                .join("Claude")
                .join("claude_desktop_config.json")
        );
        assert_eq!(
            resolve_claude_desktop_config_path(
                DesktopConfigPlatform::Windows,
                &fake_home,
                Some(&fake_appdata),
            ),
            fake_appdata
                .join("Claude")
                .join("claude_desktop_config.json")
        );
        assert_eq!(
            resolve_claude_desktop_config_path(DesktopConfigPlatform::Windows, &fake_home, None),
            fake_home
                .join("AppData")
                .join("Roaming")
                .join("Claude")
                .join("claude_desktop_config.json")
        );
        assert_eq!(
            resolve_claude_desktop_config_path(DesktopConfigPlatform::Linux, &fake_home, None),
            fake_home
                .join(".config")
                .join("Claude")
                .join("claude_desktop_config.json")
        );
        assert_eq!(
            resolve_cursor_user_data_dir(DesktopConfigPlatform::MacOs, &fake_home, None),
            fake_home
                .join("Library")
                .join("Application Support")
                .join("Cursor")
        );
        assert_eq!(
            resolve_cursor_user_data_dir(
                DesktopConfigPlatform::Windows,
                &fake_home,
                Some(&fake_appdata),
            ),
            fake_appdata.join("Cursor")
        );
        assert_eq!(
            resolve_cursor_user_data_dir(DesktopConfigPlatform::Linux, &fake_home, None),
            fake_home.join(".config").join("Cursor")
        );
        assert_eq!(
            resolve_codebuddy_extension_data_dir(DesktopConfigPlatform::MacOs, &fake_home, None),
            fake_home
                .join("Library")
                .join("Application Support")
                .join("CodeBuddyExtension")
        );
        assert_eq!(
            resolve_codebuddy_extension_data_dir(
                DesktopConfigPlatform::Windows,
                &fake_home,
                Some(&fake_appdata),
            ),
            fake_appdata.join("CodeBuddyExtension")
        );
        assert_eq!(
            resolve_codebuddy_extension_data_dir(DesktopConfigPlatform::Linux, &fake_home, None),
            fake_home.join(".config").join("CodeBuddyExtension")
        );
        assert!(codebuddy_home().ends_with(".codebuddy") || std::env::var_os("CODEBUDDY_HOME").is_some());
        assert!(codebuddy_cn_home().ends_with(".codebuddycn") || std::env::var_os("CODEBUDDY_CN_HOME").is_some());
        assert!(
            qoder_home().ends_with(".qoder")
                || std::env::var_os("QODER_CONFIG_DIR").is_some()
                || std::env::var_os("QODER_HOME").is_some()
        );
        assert!(
            kimi_home().ends_with(".kimi-code")
                || std::env::var_os("KIMI_CODE_HOME").is_some()
                || std::env::var_os("KIMI_HOME").is_some()
        );
        assert!(
            pi_home().ends_with(Path::new(".pi").join("agent"))
                || std::env::var_os("PI_CODING_AGENT_DIR").is_some()
        );
        assert!(
            pi_sessions_dir().ends_with("sessions")
                || std::env::var_os("PI_CODING_AGENT_SESSION_DIR").is_some()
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
    fn test_admin_token_and_strip_windows_verbatim_prefix() {
        let tmp = std::env::temp_dir().join(format!("flock-core-admin-{}", Uuid::new_v4()));
        assert!(read_admin_token(&tmp).is_none());

        let auth = load_or_create_auth_token(&tmp).unwrap();
        assert_eq!(read_admin_or_auth_token(&tmp).as_deref(), Some(auth.as_str()));

        let admin = load_or_create_admin_token(&tmp).unwrap();
        assert_ne!(admin, auth);
        assert_eq!(read_admin_token(&tmp).as_deref(), Some(admin.as_str()));
        assert_eq!(read_admin_or_auth_token(&tmp).as_deref(), Some(admin.as_str()));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(tmp.join("admin.token")).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }

        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\C:\Users\cc\Desktop\repo"),
            r"C:\Users\cc\Desktop\repo"
        );
        assert_eq!(
            strip_windows_verbatim_prefix(r"\\?\UNC\server\share\proj"),
            r"\\server\share\proj"
        );
        assert_eq!(strip_windows_verbatim_prefix("/Users/admin/www/flock"), "/Users/admin/www/flock");
        assert_eq!(strip_windows_verbatim_prefix(r"C:\Users\cc"), r"C:\Users\cc");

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
    }

    #[test]
    fn test_windows_extra_cli_bin_dirs_includes_standard_user_and_runtime_dirs() {
        let tmp = std::env::temp_dir().join(format!("flock-win-dirs-{}", Uuid::new_v4()));
        let home = tmp.join("home");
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
        assert!(dirs.contains(&local.join("Flock").join("resources")));
        assert!(dirs.contains(&pf.join("nodejs")));
        assert!(dirs.contains(&pf86.join("nodejs")));
        assert!(dirs.contains(&appdata.join("fnm").join("aliases").join("default")));
        assert!(dirs.contains(&nvm));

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
        let allowed_sibling = home.join(".gemini").join("settings.json");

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
            &allowed_sibling,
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

            // Non-following symlink slot checks:
            // 1. Managed symlink in node_modules pointing into Flock.app is ALLOWED
            let flock_app_adapter = tmp
                .path()
                .join("Flock.app")
                .join("Contents")
                .join("Resources")
                .join("adapters")
                .join("dsh-plugin-flock");
            std::fs::create_dir_all(&flock_app_adapter).unwrap();
            let nm_dir = custom_dsh
                .join("profiles")
                .join("desktop")
                .join("node_modules");
            std::fs::create_dir_all(&nm_dir).unwrap();
            let managed_slot = nm_dir.join("dsh-plugin-flock");
            std::os::unix::fs::symlink(&flock_app_adapter, &managed_slot).unwrap();
            assert!(is_forbidden_write_path_with_roots(
                &managed_slot,
                &home,
                &custom_gemini,
                &custom_dsh,
            ));
            assert!(!is_forbidden_symlink_slot_with_roots(
                &managed_slot,
                &home,
                &custom_gemini,
                &custom_dsh,
            ));

            // 2. Dangling symlink in safe slot pointing into non-existent .app target is ALLOWED
            let dangling_slot = nm_dir.join("dsh-plugin-flock-dangling");
            std::os::unix::fs::symlink(
                tmp.path()
                    .join("Missing.app")
                    .join("Contents")
                    .join("Resources")
                    .join("adapters"),
                &dangling_slot,
            )
            .unwrap();
            assert!(!is_forbidden_symlink_slot_with_roots(
                &dangling_slot,
                &home,
                &custom_gemini,
                &custom_dsh,
            ));

            // 3. Symlink *inside* a .app bundle is STILL BLOCKED
            let app_nm = tmp
                .path()
                .join("Flock.app")
                .join("Contents")
                .join("Resources")
                .join("node_modules");
            std::fs::create_dir_all(&app_nm).unwrap();
            let inside_app_link = app_nm.join("dsh-plugin-flock");
            let safe_target = tmp.path().join("safe-target");
            std::fs::create_dir_all(&safe_target).unwrap();
            std::os::unix::fs::symlink(&safe_target, &inside_app_link).unwrap();
            assert!(is_forbidden_symlink_slot_with_roots(
                &inside_app_link,
                &home,
                &custom_gemini,
                &custom_dsh,
            ));

            // 4. Symlink whose parent directory is itself a symlink into .app is BLOCKED
            let link_to_app_nm = tmp.path().join("sneaky-nm-link");
            std::os::unix::fs::symlink(&app_nm, &link_to_app_nm).unwrap();
            assert!(is_forbidden_symlink_slot_with_roots(
                &link_to_app_nm.join("dsh-plugin-flock"),
                &home,
                &custom_gemini,
                &custom_dsh,
            ));

            // 5. Symlink placed at a forbidden slot (`cordis.yml` / `index.db`) pointing to safe target is BLOCKED
            let cordis_link = custom_dsh
                .join("profiles")
                .join("headless")
                .join("cordis.yml");
            std::fs::create_dir_all(cordis_link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&safe_target, &cordis_link).unwrap();
            assert!(is_forbidden_symlink_slot_with_roots(
                &cordis_link,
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

        // 5. Grok Build / Cursor sensitive files and allowed siblings
        let custom_cursor = tmp.path().join("custom-cursor");
        let custom_grok = tmp.path().join("custom-grok");
        for p in [
            home.join(".cursor").join("auth.json"),
            home.join(".cursor").join("cli-config.json"),
            home.join(".cursor").join("argv.json"),
            home.join(".cursor").join("agent-cli-state.json"),
            home.join(".cursor").join("statsig-cache.json"),
            home.join(".cursor").join("acp-sessions").join("s1").join("store.db"),
            home.join(".cursor").join("chats").join("abc").join("store.db"),
            home.join(".cursor").join("ai-tracking").join("events.db"),
            home.join(".cursor")
                .join("projects")
                .join("Users-admin-proj")
                .join("mcp-auth.json"),
            home.join(".cursor")
                .join("projects")
                .join("Users-admin-proj")
                .join("mcp-approvals.json"),
            home.join(".cursor")
                .join("projects")
                .join("Users-admin-proj")
                .join("mcp-disabled.json"),
            home.join(".grok").join("managed_config.toml"),
            home.join(".grok").join("requirements.toml"),
            home.join(".grok").join("trace-credentials.json"),
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb.backup"),
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("User")
                .join("workspaceStorage")
                .join("ws123")
                .join("state.vscdb"),
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("Cookies"),
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("Trust Tokens-journal"),
            home.join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("Network Persistent State"),
            PathBuf::from("/Applications/Grok Build.app/Contents/MacOS/Cursor"),
            PathBuf::from("/Applications/Cursor.app/Contents/Resources/app/product.json"),
        ] {
            assert!(
                is_forbidden_write_path_with_roots(&p, &home, &custom_gemini, &custom_dsh),
                "expected {} to be forbidden",
                p.display()
            );
        }
        assert!(is_grok_forbidden_write_path_with_roots(
            &custom_cursor.join("auth.json"),
            &home,
            &custom_cursor,
            &custom_grok,
        ));
        assert!(is_grok_forbidden_write_path_with_roots(
            &custom_grok.join("managed_config.toml"),
            &home,
            &custom_cursor,
            &custom_grok,
        ));
        // Allowed Cursor/Grok paths (MCP config & skills)
        assert!(!is_forbidden_write_path_with_roots(
            &home.join(".cursor").join("mcp.json"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));
        assert!(!is_forbidden_write_path_with_roots(
            &home.join(".cursor").join("skills").join("demo"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));

        // 6. CodeBuddy CN sensitive files and allowed siblings
        let custom_cb = tmp.path().join("custom-cb");
        let custom_cb_cn = tmp.path().join("custom-cb-cn");
        for root in [home.join(".codebuddy"), home.join(".codebuddycn")] {
            for p in [
                root.join("codebuddy.db"),
                root.join("codebuddy.db-wal"),
                root.join("codebuddy.db-shm"),
                root.join("codebuddy.db-journal"),
                root.join("ide-acp").join("session.json"),
                root.join("ide-runs").join("run1"),
                root.join("CodeBuddyExtension").join("Data").join("Public").join("auth"),
            ] {
                assert!(
                    is_forbidden_write_path_with_roots(&p, &home, &custom_gemini, &custom_dsh),
                    "expected {} to be forbidden",
                    p.display()
                );
            }
            for allowed in [
                root.join("mcp.json"),
                root.join("settings.json"),
                root.join("skills").join("demo"),
            ] {
                assert!(
                    !is_forbidden_write_path_with_roots(
                        &allowed,
                        &home,
                        &custom_gemini,
                        &custom_dsh
                    ),
                    "expected {} to be allowed",
                    allowed.display()
                );
            }
        }
        for p in [
            home.join("Library")
                .join("Application Support")
                .join("CodeBuddyExtension")
                .join("Data")
                .join("Public")
                .join("auth")
                .join("session.json"),
            home.join("AppData")
                .join("Roaming")
                .join("CodeBuddyExtension")
                .join("Data")
                .join("Public")
                .join("auth"),
            home.join(".config")
                .join("CodeBuddyExtension")
                .join("Data")
                .join("Public")
                .join("auth"),
            PathBuf::from("/Applications/CodeBuddy.app/Contents/MacOS/CodeBuddy"),
            PathBuf::from("/Applications/CodeBuddy CN.app/Contents/Resources/app/bin/code"),
        ] {
            assert!(
                is_forbidden_write_path_with_roots(&p, &home, &custom_gemini, &custom_dsh),
                "expected {} to be forbidden",
                p.display()
            );
        }
        assert!(is_codebuddy_forbidden_write_path_with_roots(
            &custom_cb.join("codebuddy.db-wal"),
            &home,
            &custom_cb,
            &custom_cb_cn,
        ));
        assert!(is_codebuddy_forbidden_write_path_with_roots(
            &custom_cb_cn.join("ide-runs").join("r1"),
            &home,
            &custom_cb,
            &custom_cb_cn,
        ));

        // 7. ZCode sensitive files and allowed siblings
        let custom_zcode = tmp.path().join("custom-zcode");
        for root in [home.join(".zcode"), custom_zcode.clone()] {
            let v2 = root.join("v2");
            for p in [
                v2.join("credentials.json"),
                v2.join("provider_config.json"),
                v2.join("setting.json"),
                v2.join("credential-source"),
                v2.join("credential-secret"),
                v2.join("tasks-index.sqlite"),
                v2.join("tasks-index.sqlite-wal"),
                v2.join("certs").join("zcode-network-ca.key"),
                root.join("cli").join("db").join("db.sqlite"),
                root.join("cli").join("db").join("db.sqlite-wal"),
            ] {
                assert!(
                    is_zcode_forbidden_write_path_with_roots(&p, &home, &custom_zcode),
                    "expected {} to be forbidden",
                    p.display()
                );
            }
            for allowed in [
                root.join("cli").join("config.json"),
                root.join("skills").join("demo").join("SKILL.md"),
            ] {
                assert!(
                    !is_zcode_forbidden_write_path_with_roots(&allowed, &home, &custom_zcode),
                    "expected {} to be allowed",
                    allowed.display()
                );
            }
        }
        assert!(is_forbidden_write_path_with_roots(
            Path::new("/Applications/ZCode.app/Contents/Resources/glm/zcode.cjs"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));

        // 8. Qoder sensitive files and allowed siblings
        let custom_qoder = tmp.path().join("custom-qoder");
        for root in [home.join(".qoder"), home.join(".qoder-cn"), custom_qoder.clone()] {
            for p in [
                root.join("credentials").join("auth.json"),
                root.join(".auth.json.lock"),
                root.join(".shared-login.json.lock"),
                root.join("shared_client")
                    .join("cache")
                    .join("machine_token.json"),
                root.join("shared_client").join("bin").join("Qoder"),
                root.join("shared_client")
                    .join("cache")
                    .join("db")
                    .join("local.db"),
                root.join("shared_client")
                    .join("cache")
                    .join("db")
                    .join("local.db-wal"),
            ] {
                assert!(
                    is_qoder_forbidden_write_path_with_roots(&p, &home, &custom_qoder),
                    "expected {} to be forbidden",
                    p.display()
                );
            }
            for allowed in [
                root.join("settings.json"),
                root.join("skills").join("demo").join("SKILL.md"),
            ] {
                assert!(
                    !is_qoder_forbidden_write_path_with_roots(&allowed, &home, &custom_qoder),
                    "expected {} to be allowed",
                    allowed.display()
                );
            }
        }
        assert!(is_forbidden_write_path_with_roots(
            Path::new("/Applications/Qoder.app/Contents/MacOS/Qoder"),
            &home,
            &custom_gemini,
            &custom_dsh,
        ));

        // 9. Kimi Code CLI sensitive files and allowed siblings
        let custom_kimi = tmp.path().join("custom-kimi");
        for root in [home.join(".kimi-code"), home.join(".kimi"), custom_kimi.clone()] {
            for p in [
                root.join("config.toml"),
                root.join("tui.toml"),
                root.join("credentials").join("mcp").join("flock-tokens.json"),
                root.join("mcp-oauth").join("token.json"),
            ] {
                assert!(
                    is_kimi_forbidden_write_path_with_roots(&p, &home, &custom_kimi),
                    "expected {} to be forbidden",
                    p.display()
                );
            }
            for allowed in [
                root.join("mcp.json"),
                root.join("skills").join("demo").join("SKILL.md"),
            ] {
                assert!(
                    !is_kimi_forbidden_write_path_with_roots(&allowed, &home, &custom_kimi),
                    "expected {} to be allowed",
                    allowed.display()
                );
            }
        }

        // 10. Pi Coding Agent sensitive files, install dir, shared ~/.agents/skills/, and allowed siblings
        let custom_pi = tmp.path().join("custom-pi");
        for root in [home.join(".pi").join("agent"), custom_pi.clone()] {
            for p in [
                root.join("auth.json"),
                root.join("settings.json"),
                root.join("models-store.json"),
                root.join("models.json"),
                root.join("install").join("current-version"),
                home.join(".agents").join("skills").join("shared").join("SKILL.md"),
            ] {
                assert!(
                    is_pi_forbidden_write_path_with_roots(&p, &home, &custom_pi),
                    "expected {} to be forbidden",
                    p.display()
                );
            }
            for allowed in [
                root.join("mcp.json"),
                root.join("skills").join("demo").join("SKILL.md"),
            ] {
                assert!(
                    !is_pi_forbidden_write_path_with_roots(&allowed, &home, &custom_pi),
                    "expected {} to be allowed",
                    allowed.display()
                );
            }
        }
    }

    #[test]
    fn local_workspace_rejects_foreign_and_malformed_paths() {
        let local = std::env::temp_dir();
        assert!(local_workspace_dir(local.to_str().unwrap()).is_some());
        assert!(local_workspace_dir(r"/C:\Users\cc\Desktop\flock").is_none());
        assert!(local_workspace_dir("C:/does-not-exist/flock").is_none());
        assert!(local_workspace_dir("/definitely-not-a-local-checkout/flock").is_none());
        assert!(local_workspace_dir(".").is_none());
        assert!(is_scratch_workspace(
            r"C:\Users\cc\.gemini\antigravity\brain\abc\scratch"
        ));
        assert!(is_scratch_workspace(
            "/Users/dev/.gemini/antigravity-cli/brain/abc/scratch/"
        ));
    }
}
