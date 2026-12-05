use crate::paths::InstallerPaths;
use chrono::Utc;
use flock_core::paths::now_unix_secs;
use flock_core::{FlockError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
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
}

impl Default for StashState {
    fn default() -> Self {
        Self {
            version: 2,
            antigravity: None,
            dsh_desktop: None,
            config_harnesses: BTreeMap::new(),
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
    let parent = dest.parent().ok_or_else(|| {
        FlockError::InvalidRequest(format!("destination has no parent: {}", dest.display()))
    })?;
    fs::create_dir_all(parent)?;

    let existing_perms = preserve_mode_from
        .and_then(|p| fs::metadata(p).ok())
        .or_else(|| fs::metadata(dest).ok())
        .map(|m| m.permissions());

    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("tmp");
    let pid = std::process::id();
    let tmp_path = parent.join(format!(".{file_name}.flock-tmp-{pid}-{}", now_unix_secs()));

    {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }

    if let Some(perms) = existing_perms {
        let _ = fs::set_permissions(&tmp_path, perms);
    }

    fs::rename(&tmp_path, dest)?;
    Ok(())
}
