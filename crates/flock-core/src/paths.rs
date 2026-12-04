use crate::Result;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const DEFAULT_FLOCK_ADDR: &str = "127.0.0.1:47200";
pub const DEFAULT_MAX_AUTONOMOUS_HOPS: u32 = 8;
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

/// Returns standard per-user / package-manager CLI binary directories to search
/// in addition to `PATH`.
pub fn extra_cli_bin_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        dirs.push(home.join(".local").join("bin"));
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            let appdata_path = PathBuf::from(appdata);
            dirs.push(appdata_path.join("npm"));
            dirs.push(appdata_path.join("pnpm"));
        }
        if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            let local_path = PathBuf::from(local_appdata);
            dirs.push(local_path.join("pnpm"));
            dirs.push(local_path.join("Microsoft").join("WinGet").join("Links"));
        }
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join(".opencode").join("bin"));
        dirs.push(home.join("scoop").join("shims"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join(".volta").join("bin"));
    }
    #[cfg(not(windows))]
    {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".opencode").join("bin"));
        dirs.push(home.join(".bun").join("bin"));
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
    }
    dirs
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
        let dirs = extra_cli_bin_dirs(&home);
        assert!(dirs.contains(&home.join(".local").join("bin")));
        assert!(dirs.contains(&home.join(".cargo").join("bin")));
        assert!(dirs.contains(&home.join(".bun").join("bin")));
        assert!(dirs.contains(&home.join(".opencode").join("bin")));
    }
}
