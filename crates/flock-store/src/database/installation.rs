use super::{existing, initial_location};
use flock_core::{
    DatabaseLocation, FlockError, Result, is_link_or_junction, validate_database_path,
};
use std::path::{Path, PathBuf};

pub(super) fn explicit_home(home: &Path) -> bool {
    !cfg!(windows)
        || std::env::var_os("FLOCK_HOME").is_some_and(|s| !s.is_empty())
        || home != flock_core::user_home_dir().join(".config").join("flock")
}

#[cfg(not(windows))]
pub(super) fn private_directory() -> Result<Option<PathBuf>> {
    Ok(None)
}

#[cfg(windows)]
pub(super) fn private_directory() -> Result<Option<PathBuf>> {
    use std::os::windows::process::CommandExt;
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let output =
        std::process::Command::new(root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                include_str!("windows-install.ps1"),
            ])
            .creation_flags(0x0800_0000)
            .output()?;
    if !output.status.success() {
        return Err(FlockError::Storage(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    let path = String::from_utf8(output.stdout).map_err(|e| FlockError::Storage(e.to_string()))?;
    Ok((!path.is_empty()).then(|| PathBuf::from(path)))
}

fn check_file(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && !is_link_or_junction(&m) => Ok(true),
        Ok(_) => Err(FlockError::Storage(format!(
            "Expected a regular file at {}",
            path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            for suffix in ["-wal", "-shm", "-journal"] {
                let sidecar = path.with_file_name(format!("flock.db{suffix}"));
                if sidecar.try_exists()? {
                    return Err(FlockError::Storage(format!(
                        "Missing {} but SQLite sidecars remain. Restore the database before starting.",
                        path.display()
                    )));
                }
            }
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

/// Only called for an unconfigured home. Never reevaluate the install
/// directory after a successful boot, including after an upgrade or reinstall.
pub(super) fn select_initial(
    home: &Path,
    explicit: bool,
    install: impl FnOnce() -> Result<Option<PathBuf>>,
) -> Result<DatabaseLocation> {
    let mut state = initial_location(home)?;
    if check_file(&state.path)? || explicit {
        return Ok(state);
    }
    let dir = match install() {
        Ok(Some(dir)) => dir,
        Ok(None) => return Ok(state),
        Err(e) => {
            state.fallback_reason = Some(format!(
                "Cannot prepare a private installation directory: {e}"
            ));
            return Ok(state);
        }
    };
    let candidate = dir.join("flock.db");
    validate_database_path(&candidate)?;
    if check_file(&candidate)? {
        // e.g. an interrupted first boot before publishing database.json.
        existing(&candidate)?;
    } else {
        let probe = || -> std::io::Result<()> {
            let meta = dir.symlink_metadata()?;
            if !meta.is_dir() || is_link_or_junction(&meta) || meta.permissions().readonly() {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            tempfile::NamedTempFile::new_in(&dir)?;
            Ok(())
        };
        if let Err(e) = probe() {
            state.fallback_reason = Some(format!("Cannot write to {}: {e}", dir.display()));
            return Ok(state);
        }
    }
    state.default_path = candidate.clone();
    state.path = candidate;
    Ok(state)
}
