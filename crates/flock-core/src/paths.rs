use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_FLOCK_ADDR: &str = "127.0.0.1:47200";
pub const DEFAULT_MAX_AUTONOMOUS_HOPS: u32 = 8;
pub const DEFAULT_DEBOUNCE_MS: u64 = 2000;

/// Returns the user's home directory, respecting `HOME` on Unix.
pub fn user_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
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
