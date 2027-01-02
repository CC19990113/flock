//! Standalone Flock Memory v2 module (`flock-memory`).
//!
//! Provides both a standalone CLI for managing the Markdown Vault
//! (`global/`, `shared/`, `workspaces/<name>/`, `agents/<name>/`) and a
//! loopback-only HTTP sidecar server exposing the exact Memory v2 REST API
//! contract with bearer authentication, ETag / `If-Match` optimistic
//! concurrency, Auto-Dream consolidation, startup context building, and
//! SessionGraph SQLite maintenance routes.

pub mod embed;
pub mod refiner;
pub mod semantic;
pub mod server;
pub mod vault;

/// Module version matching the workspace version freeze.
pub const MODULE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Logical module identifier reported by `/health`.
pub const MODULE_NAME: &str = "memory";

/// Embedding and refinement share one JSON file across CLI and sidecar
/// processes. Its contents are replaced atomically, so lock a stable sibling
/// for the entire read/modify/replace operation. Never remove the lock file.
fn lock_credentials(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    lock_settings(dir, ".credentials.lock")
}

fn lock_settings(dir: &std::path::Path, name: &str) -> std::io::Result<std::fs::File> {
    use flock_sessiongraph::vault::check_vault_path;
    use std::{fs, io};

    let path = dir.join(name);
    check_vault_path(dir, &path).map_err(io::Error::other)?;
    fs::create_dir_all(dir)?;
    check_vault_path(dir, &path).map_err(io::Error::other)?;
    if path.try_exists()? && !fs::symlink_metadata(&path)?.is_file() {
        return Err(io::Error::other("invalid settings lock file"));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    file.lock()?;
    Ok(file)
}
