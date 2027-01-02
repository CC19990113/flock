use crate::process_logs::{process, stderr_summary};
use flock_core::{FlockError, ModuleId, Result};
use flock_store::{Diagnostic, LogLevel, record_diagnostic};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::task::AbortHandle;
use uuid::Uuid;

const SIDECAR_READY_TIMEOUT: Duration = Duration::from_secs(10);
const SIDECAR_HEALTH_TIMEOUT: Duration = Duration::from_secs(3);
const HEALTH_REQUEST_TIMEOUT: Duration = Duration::from_millis(750);
const SIDECAR_STOP_TIMEOUT: Duration = Duration::from_secs(2);

/// Connection details for a running loopback HTTP module sidecar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarEndpoint {
    pub base_url: String,
    pub token: String,
    pub port: u16,
    pub version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReadyEvent {
    #[serde(rename = "type")]
    event_type: String,
    port: u16,
    #[serde(default)]
    version: Option<String>,
}

/// Running loopback HTTP sidecar process whose lifetime is bound to `stdin`.
pub struct SidecarProcess {
    pub id: ModuleId,
    pub binary_path: PathBuf,
    pub endpoint: SidecarEndpoint,
    stdin: Option<ChildStdin>,
    child: Child,
    stderr_abort: AbortHandle,
}

impl SidecarProcess {
    /// Returns `true` if the child process is still running.
    pub fn is_alive(&mut self) -> bool {
        let pid = self.child.id();
        match self.child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                if let Some(pid) = pid {
                    record_diagnostic(Diagnostic::exited(self.id.as_str(), pid, status));
                }
                false
            }
            Err(_) => false,
        }
    }

    /// Gracefully stops the sidecar by closing `stdin`, falling back to `start_kill()`.
    pub async fn stop(mut self) {
        self.stderr_abort.abort();
        // Dropping stdin signals EOF to the sidecar for graceful shutdown.
        drop(self.stdin.take());
        let pid = self.child.id();
        let result = match tokio::time::timeout(SIDECAR_STOP_TIMEOUT, self.child.wait()).await {
            Ok(Ok(status)) => Some(status),
            _ => {
                let _ = self.child.start_kill();
                tokio::time::timeout(Duration::from_secs(2), self.child.wait())
                    .await
                    .ok()
                    .and_then(|result| result.ok())
            }
        };
        if let (Some(pid), Some(status)) = (pid, result) {
            record_diagnostic(Diagnostic::exited(self.id.as_str(), pid, status));
        }
    }
}

/// Spawns a standalone module binary in loopback HTTP sidecar mode:
/// `<bin> serve --port 0 --token <ephemeral-bearer>` (plus `--flock-home` and optional
/// `--sessiongraph-db` for `ModuleId::Memory`).
pub async fn spawn_sidecar(
    id: ModuleId,
    binary_path: &Path,
    flock_home: &Path,
    sessiongraph_db: Option<&Path>,
    client: &reqwest::Client,
) -> Result<SidecarProcess> {
    if id == ModuleId::Iroh {
        return Err(FlockError::InvalidRequest(
            "iroh uses its dedicated QUIC bridge sidecar".to_string(),
        ));
    }

    // Ephemeral per-spawn loopback bearer token; never logged or persisted.
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());

    let mut cmd = Command::new(binary_path);
    cmd.arg("serve")
        .arg("--port")
        .arg("0")
        .arg("--token")
        .arg(&token);
    if id == ModuleId::Memory {
        // Managed peer reviews use a private request-scoped Hub callback.
        // Never inherit a caller's operator or worker identity. An absent
        // callback must not fall through to a different local daemon.
        cmd.env_remove("FLOCK_ADMIN_TOKEN")
            .env_remove("FLOCK_AUTH_TOKEN")
            .env_remove("FLOCK_WORKER_PEER")
            // Older binaries ignore the managed flag and otherwise try the
            // default daemon even when the parent Hub uses a different port.
            .env("FLOCK_ADDR", "disabled")
            .env("FLOCK_MEMORY_MANAGED", "1");
        cmd.arg("--flock-home").arg(flock_home);
        if let Some(db) = sessiongraph_db {
            cmd.arg("--sessiongraph-db").arg(db);
        }
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let mut child = cmd.spawn().map_err(|e| {
        process(id.as_str(), 0, LogLevel::Error, &format!("spawn failed ({:?})", e.kind()));
        FlockError::Internal(format!(
            "spawn {} sidecar ({}) failed: {e}",
            id.as_str(),
            binary_path.display()
        ))
    })?;

    let pid = child.id().unwrap_or_default();
    process(id.as_str(), pid, LogLevel::Info, "spawned");
    let stdin = child.stdin.take().ok_or_else(|| {
        FlockError::Internal(format!("{} sidecar stdin unavailable", id.as_str()))
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        FlockError::Internal(format!("{} sidecar stdout unavailable", id.as_str()))
    })?;
    let stderr_handle = if let Some(stderr) = child.stderr.take() {
        let mod_name = id.as_str();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr);
            while let Some(line) = stderr_summary(&mut lines).await {
                process(mod_name, pid, LogLevel::Warn, line);
            }
        })
    } else {
        tokio::spawn(async {})
    };
    let stderr_abort = stderr_handle.abort_handle();

    let ready_res = async {
        let mut lines = BufReader::new(stdout).lines();
        let line = tokio::time::timeout(SIDECAR_READY_TIMEOUT, lines.next_line())
            .await
            .map_err(|_| {
                FlockError::Internal(format!(
                    "timed out waiting for {} sidecar ready event",
                    id.as_str()
                ))
            })?
            .map_err(|e| {
                FlockError::Internal(format!("read {} sidecar stdout failed: {e}", id.as_str()))
            })?
            .ok_or_else(|| {
                FlockError::Internal(format!("{} sidecar exited before ready", id.as_str()))
            })?;
        let ready: ReadyEvent = serde_json::from_str(line.trim()).map_err(|e| {
            FlockError::Internal(format!(
                "invalid ready JSON from {} sidecar: {e}",
                id.as_str()
            ))
        })?;
        if ready.event_type != "ready" || ready.port == 0 {
            return Err(FlockError::Internal(format!(
                "unexpected ready payload from {} sidecar",
                id.as_str()
            )));
        }
        Ok(ready)
    }
    .await;

    let ready = match ready_res {
        Ok(r) => r,
        Err(err) => {
            process(id.as_str(), pid, LogLevel::Error, "startup handshake failed");
            stderr_abort.abort();
            drop(stdin);
            let _ = child.start_kill();
            if let Ok(Ok(status)) = tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                record_diagnostic(Diagnostic::exited(id.as_str(), pid, status));
            }
            return Err(err);
        }
    };

    let endpoint = SidecarEndpoint {
        base_url: format!("http://127.0.0.1:{}", ready.port),
        token,
        port: ready.port,
        version: ready.version,
    };
    if let Err(err) = wait_for_health(client, &endpoint).await {
        process(id.as_str(), pid, LogLevel::Error, "startup health check failed");
        stderr_abort.abort();
        drop(stdin);
        let _ = child.start_kill();
        if let Ok(Ok(status)) = tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
            record_diagnostic(Diagnostic::exited(id.as_str(), pid, status));
        }
        return Err(FlockError::Internal(format!(
            "{} sidecar health check failed: {err}",
            id.as_str()
        )));
    }

    process(id.as_str(), pid, LogLevel::Info, "ready");
    Ok(SidecarProcess {
        id,
        binary_path: binary_path.to_path_buf(),
        endpoint,
        stdin: Some(stdin),
        child,
        stderr_abort,
    })
}

impl SidecarEndpoint {
    /// Check the read-only health endpoint, including the response body.
    pub(super) async fn check_health(&self, client: &reqwest::Client) -> Result<()> {
        #[derive(Deserialize)]
        struct Health {
            ok: bool,
        }

        let health = async {
            client
                .get(format!("{}/health", self.base_url))
                .bearer_auth(&self.token)
                .timeout(HEALTH_REQUEST_TIMEOUT)
                .send()
                .await?
                .error_for_status()?
                .json::<Health>()
                .await
        }
        .await
        .map_err(|e| FlockError::Internal(format!("sidecar health check failed: {e}")))?;
        if !health.ok {
            return Err(FlockError::Internal("sidecar reported unhealthy".into()));
        }
        Ok(())
    }
}

async fn wait_for_health(client: &reqwest::Client, endpoint: &SidecarEndpoint) -> Result<()> {
    let deadline = tokio::time::Instant::now() + SIDECAR_HEALTH_TIMEOUT;
    loop {
        let result = tokio::time::timeout_at(deadline, endpoint.check_health(client))
            .await
            .map_err(|_| FlockError::Internal("sidecar health check timed out".into()))?;
        if result.is_ok() || tokio::time::Instant::now() >= deadline {
            return result;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn sidecar_spawns_checks_health_and_exits_on_stdin_eof() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock-worktree");
        let exited_marker = dir.path().join("exited");
        let py = format!(
            r#"#!/usr/bin/env python3
import http.server, json, sys, threading

args = sys.argv[1:]
token = args[args.index("--token") + 1]

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/health" and self.headers.get("Authorization") == f"Bearer {{token}}":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{{"ok":true}}')
        else:
            self.send_response(401)
            self.end_headers()
    def log_message(self, *a): pass

srv = http.server.HTTPServer(("127.0.0.1", 0), H)
port = srv.server_address[1]
t = threading.Thread(target=srv.serve_forever, daemon=True)
t.start()
print(json.dumps({{"type": "ready", "port": port, "version": "0.4.0-beta.7"}}), flush=True)
sys.stdin.read()
srv.shutdown()
with open({marker:?}, "w") as f:
    f.write("clean")
"#,
            marker = exited_marker.to_string_lossy()
        );
        std::fs::write(&script, py).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let client = reqwest::Client::new();
        let mut proc = spawn_sidecar(ModuleId::Worktree, &script, dir.path(), None, &client)
            .await
            .unwrap();
        assert!(proc.is_alive());
        assert!(proc.endpoint.port > 0);
        assert_eq!(proc.endpoint.version.as_deref(), Some("0.4.0-beta.7"));
        assert!(!proc.endpoint.token.is_empty());

        proc.stop().await;
        assert_eq!(std::fs::read_to_string(&exited_marker).unwrap(), "clean");
    }
}
