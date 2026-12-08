use crate::paths::InstallerPaths;
use chrono::Utc;
use flock_core::fs_util::atomic_write_bytes as core_atomic_write_bytes;
use flock_core::{FlockError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AntigravityStash {
    pub applied_at: i64,
    pub dest_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DshDesktopStash {
    pub applied_at: i64,
    pub symlink_path: String,
    pub symlink_target: String,
    pub cordis_patch_path: String,
    pub cordis_existed: bool,
    pub cordis_had_trailing_newline: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompanionSettingsStash {
    pub settings_path: String,
    pub existed_before: bool,
    #[serde(default)]
    pub parent_existed_before: bool,
    #[serde(default)]
    pub array_existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigFileStash {
    pub applied_at: i64,
    pub harness_id: String,
    pub config_path: String,
    pub existed_before: bool,
    #[serde(default)]
    pub parent_key_existed_before: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_settings: Option<CompanionSettingsStash>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StashState {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity: Option<AntigravityStash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsh_desktop: Option<DshDesktopStash>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub config_harnesses: BTreeMap<String, ConfigFileStash>,
    /// Generic per-adapter opaque stash payloads (used by pluggable `HarnessInstallerAdapter`s).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapters: BTreeMap<String, serde_json::Value>,
}

impl Default for StashState {
    fn default() -> Self {
        Self {
            version: 2,
            antigravity: None,
            dsh_desktop: None,
            config_harnesses: BTreeMap::new(),
            adapters: BTreeMap::new(),
        }
    }
}

pub fn load_stash(paths: &InstallerPaths) -> Result<StashState> {
    let path = paths.stash_path();
    if !path.exists() {
        return Ok(StashState::default());
    }
    let raw = fs::read_to_string(&path)?;
    serde_json::from_str(&raw)
        .map_err(|e| FlockError::Storage(format!("failed to parse {}: {e}", path.display())))
}

pub fn save_stash(paths: &InstallerPaths, stash: &StashState) -> Result<()> {
    let path = paths.stash_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(stash)?;
    atomic_write_bytes(&path, format!("{json}\n").as_bytes(), None)
}

/// Creates a unique timestamped directory under `$FLOCK_HOME/backups/<ts>/`.
pub fn allocate_backup_dir(paths: &InstallerPaths) -> Result<PathBuf> {
    let base = paths.backups_dir();
    fs::create_dir_all(&base)?;
    let ts = Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string();
    let mut candidate = base.join(&ts);
    let mut counter = 1u32;
    while candidate.exists() {
        candidate = base.join(format!("{ts}-{counter}"));
        counter += 1;
    }
    fs::create_dir_all(&candidate)?;
    Ok(candidate)
}

/// Atomically writes `bytes` to `dest` via a sibling temp file + rename.
/// Preserves existing permissions if `preserve_mode_from` is provided or `dest` already exists.
pub fn atomic_write_bytes(
    dest: &Path,
    bytes: &[u8],
    preserve_mode_from: Option<&Path>,
) -> Result<()> {
    core_atomic_write_bytes(dest, bytes, preserve_mode_from, false)
}
