use crate::{flock_home_dir, plain_directory, regular_or_missing};
use flock_store::{
    flush_diagnostics, install_diagnostics, record_diagnostic, CommandLogStore, Diagnostic,
    FrontendReport, LogLevel, LogSource, TimelinePage, TimelineQuery,
};
use std::path::PathBuf;

fn log_path() -> Result<PathBuf, &'static str> {
    let dir = flock_home_dir().join("logs");
    if !plain_directory(&dir) && std::fs::create_dir(&dir).is_err() && !plain_directory(&dir) {
        return Err("Local logs unavailable");
    }
    if !["logs.db", "logs.db-wal", "logs.db-shm", "logs.db-journal"]
        .iter()
        .all(|file| regular_or_missing(&dir.join(file)))
    {
        return Err("Invalid local logs path");
    }
    Ok(dir.join("logs.db"))
}

pub fn init() {
    if let Ok(path) = log_path() {
        install_diagnostics(path, LogSource::Native, |_| {});
        native(LogLevel::Info, "desktop", "starting");
    }
}

pub fn native(level: LogLevel, component: &str, message: &str) {
    record_diagnostic(Diagnostic::new(
        LogSource::Native,
        level,
        component,
        message,
    ));
}

pub fn process(pid: u32, level: LogLevel, message: &str) {
    record_diagnostic(Diagnostic::process("flockd", pid, level, message));
}

pub fn exited(child: &std::process::Child, status: std::process::ExitStatus) {
    record_diagnostic(Diagnostic::exited("flockd", child.id(), status));
}

#[tauri::command]
pub fn report_frontend(report: FrontendReport) {
    record_diagnostic(report.into_diagnostic());
}

#[tauri::command]
pub async fn local_timeline(query: TimelineQuery) -> Result<TimelinePage, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        CommandLogStore::open_at_lazy(log_path()?)
            .timeline(&query)
            .map_err(|_| "Cannot read local logs")
    })
    .await
    .map_err(|_| "Local log reader unavailable")?
}

#[tauri::command]
pub async fn clear_local_diagnostics() -> Result<(), &'static str> {
    tauri::async_runtime::spawn_blocking(|| {
        flush_diagnostics();
        CommandLogStore::open_at_lazy(log_path()?)
            .clear_diagnostics()
            .map_err(|_| "Cannot clear local logs")
    })
    .await
    .map_err(|_| "Local log writer unavailable")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn offline_timeline_captures_native_frontend_and_owned_child() {
        // The global sink and panic hook belong to one process. Isolate both.
        if std::env::var_os("FLOCK_LOG_TEST_CHILD").is_none() {
            let dir = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "diagnostics::tests::offline_timeline_captures_native_frontend_and_owned_child",
                ])
                .env("FLOCK_HOME", dir.path())
                .env("FLOCK_LOG_TEST_CHILD", "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        init();
        let report = serde_json::from_value(serde_json::json!({
            "kind":"rejection","category":"Error","frames":[[14,8]]
        }))
        .unwrap();
        report_frontend(report);
        let state = crate::DaemonChild::default();
        // Only exercise the spawn guard. No readiness server needs a fixed port.
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let mut cmd = std::process::Command::new(flock_home_dir().join("missing"));
        assert!(state.try_spawn(&mut cmd, addr).is_err());
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.arg("--list").stdout(std::process::Stdio::null());
        let pid = state.try_spawn(&mut cmd, addr).unwrap();
        for _ in 0..200 {
            if !state.owns(pid) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        flush_diagnostics();
        let page = local_timeline(TimelineQuery::default()).await.unwrap();
        assert!(page.entries.iter().any(|e| e.source == "native"));
        assert!(page
            .entries
            .iter()
            .any(|e| e.source == "frontend" && e.component == "rejection"));
        assert!(page
            .entries
            .iter()
            .any(|e| e.component == "flockd" && e.level == "ERROR"));
        assert!(page
            .entries
            .iter()
            .any(|e| e.pid == pid && e.exit_code == Some(0)));
        clear_local_diagnostics().await.unwrap();
        assert!(local_timeline(TimelineQuery::default())
            .await
            .unwrap()
            .entries
            .is_empty());
    }
}
