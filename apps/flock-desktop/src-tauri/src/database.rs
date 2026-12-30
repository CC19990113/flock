//! Local-only settings. Use the same CLI and home as the managed daemon,
//! including when the daemon is offline. No paths are passed to a shell.
use crate::{flock_home_dir, local_absolute, resolve_flock_binary};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Request {
    Status,
    Set { directory: PathBuf },
    Reset,
    Cancel,
}

fn command(bin: &Path, home: &Path, request: Request) -> Result<Command, String> {
    let mut cmd = Command::new(bin);
    cmd.env("FLOCK_HOME", home).args(["database", "--json"]);
    match request {
        Request::Status => cmd.arg("status"),
        Request::Cancel => cmd.arg("cancel"),
        Request::Reset => cmd.arg("reset"),
        Request::Set { directory } => {
            if !local_absolute(&directory) {
                return Err("Choose an absolute local folder.".into());
            }
            cmd.arg("set").arg(directory)
        }
    };
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    Ok(cmd)
}

#[tauri::command]
pub(crate) async fn database_location(request: Request) -> Result<serde_json::Value, String> {
    let bin = resolve_flock_binary().ok_or("Flock CLI not found")?;
    let mut cmd = command(&bin, &flock_home_dir(), request)?;
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "Database request timed out. Refresh the location before retrying.")?
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    serde_json::from_slice(&output.stdout).map_err(|_| "Unexpected response from Flock CLI".into())
}

#[cfg(target_os = "macos")]
fn picker() -> Command {
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.args([
        "-e",
        "try",
        "-e",
        "return POSIX path of (choose folder)",
        "-e",
        "on error number -128",
        "-e",
        "return \"\"",
        "-e",
        "end try",
    ]);
    cmd
}

#[cfg(windows)]
fn picker() -> Command {
    let mut cmd = Command::new(crate::updater::windows_powershell());
    cmd.creation_flags(0x0800_0000).args([
        "-NoProfile",
        "-STA",
        "-Command",
        r#"
        $ErrorActionPreference = 'Stop'
        [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
        Add-Type -AssemblyName System.Windows.Forms
        $picker = New-Object System.Windows.Forms.FolderBrowserDialog
        try {
            if ($picker.ShowDialog() -eq 'OK') { [Console]::Write($picker.SelectedPath) }
        } finally { $picker.Dispose() }
    "#,
    ]);
    cmd
}

#[cfg(not(any(windows, target_os = "macos")))]
fn picker() -> Command {
    let mut cmd = Command::new("zenity");
    cmd.args(["--file-selection", "--directory"]);
    cmd
}

#[tauri::command]
pub(crate) async fn choose_database_directory() -> Result<Option<PathBuf>, String> {
    let output = picker()
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("Enter the folder manually. Directory picker unavailable ({e})"))?;
    #[cfg(not(any(windows, target_os = "macos")))]
    if output.status.code() == Some(1) {
        return Ok(None);
    }
    if !output.status.success() {
        return Err("Could not open the directory picker. Enter the folder manually.".into());
    }
    let raw = std::str::from_utf8(&output.stdout).map_err(|e| e.to_string())?;
    let path = PathBuf::from(raw.trim_end_matches(['\n', '\r']));
    if path.as_os_str().is_empty() {
        return Ok(None);
    }
    if !local_absolute(&path) {
        return Err("Choose an absolute local folder.".into());
    }
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_actions_and_one_literal_directory_argument() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("中文 & one folder");
        let request: Request =
            serde_json::from_value(serde_json::json!({"action":"set","directory":dir})).unwrap();
        let cmd = command(Path::new("flock"), home.path(), request).unwrap();
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert_eq!(&args[..3], ["database", "--json", "set"]);
        assert_eq!(args[3], dir.as_os_str());
        assert_eq!(args.len(), 4);
        assert!(cmd
            .as_std()
            .get_envs()
            .any(|(k, v)| k == "FLOCK_HOME" && v == Some(home.path().as_os_str())));
        assert!(command(
            Path::new("flock"),
            home.path(),
            Request::Set {
                directory: "relative".into()
            }
        )
        .is_err());
        assert!(serde_json::from_str::<Request>(r#"{"action":"daemon"}"#).is_err());
    }
}
