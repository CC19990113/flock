use crate::Result;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub const DEFAULT_FLOCK_ADDR: &str = "127.0.0.1:47200";
pub const DEFAULT_MAX_AUTONOMOUS_HOPS: u32 = 8;
pub const DEFAULT_DEBOUNCE_MS: u64 = 2000;
pub const DEFAULT_MAX_RETRIES: u32 = 3;
pub const DEFAULT_RETRY_BACKOFF_MS: u64 = 3000;

/// Returns the user's home directory, respecting `HOME` on Unix and `USERPROFILE` /
/// `HOMEDRIVE`+`HOMEPATH` on Windows.
pub fn user_home_dir() -> PathBuf {
    if let Some(val) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let Some(val) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let (Some(drive), Some(path)) = (
        std::env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
        std::env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
    ) {
        let mut combined = PathBuf::from(drive);
        combined.push(path);
        return combined;
    }
    PathBuf::from(".")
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
}
