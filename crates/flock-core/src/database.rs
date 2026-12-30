use crate::{FlockError, Result, is_link_or_junction};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

/// Per-home routing, read before opening SQLite. Only the store publishes changes.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabaseLocation {
    pub path: PathBuf,
    pub default_path: PathBuf,
    pub pending_path: Option<PathBuf>,
    pub fallback_reason: Option<String>,
    pub migration_error: Option<String>,
}

pub fn validate_database_path(path: &Path) -> Result<()> {
    let invalid = || {
        FlockError::InvalidRequest(format!(
            "Expected an absolute local path ending in flock.db: {}",
            path.display()
        ))
    };
    let raw = path.to_str().ok_or_else(invalid)?;
    if !path.is_absolute()
        || raw.chars().any(char::is_control)
        || path.components().any(|part| part == Component::ParentDir)
        || path.file_name() != Some("flock.db".as_ref())
    {
        return Err(invalid());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
        || raw[2..].contains(':')
        || raw[2..].split(['/', '\\']).any(|p| p.ends_with([' ', '.']))
    {
        return Err(invalid());
    }
    Ok(())
}

impl DatabaseLocation {
    pub fn load(home: &Path) -> Result<Option<Self>> {
        let config = home.join("database.json");
        match config.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(m) if !m.is_file() || is_link_or_junction(&m) || m.len() > 1024 * 1024 => {
                return Err(FlockError::Storage(format!("Invalid {}", config.display())));
            }
            Ok(_) => {}
        }
        let state: Self = serde_json::from_slice(&std::fs::read(&config)?)
            .map_err(|e| FlockError::Storage(format!("Cannot read {}: {e}", config.display())))?;
        validate_database_path(&state.path)?;
        validate_database_path(&state.default_path)?;
        if let Some(path) = &state.pending_path {
            validate_database_path(path)?;
        }
        Ok(Some(state))
    }
}

/// Resolve only the committed location. A broken configuration must never
/// redirect readers to a stale copy left behind after a migration.
pub fn database_path_for_home(home: &Path) -> Result<PathBuf> {
    Ok(DatabaseLocation::load(home)?.map_or_else(|| home.join("flock.db"), |s| s.path))
}
