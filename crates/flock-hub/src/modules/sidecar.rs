use flock_core::{FlockError, ModuleId, Result};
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
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Gracefully stops the sidecar by closing `stdin`, falling back to `start_kill()`.
    pub async fn stop(mut self) {
        self.stderr_abort.abort();
        // Dropping stdin signals EOF to the sidecar for graceful shutdown.
        drop(self.stdin.take());
        match tokio::time::timeout(SIDECAR_STOP_TIMEOUT, self.child.wait()).await {
            Ok(Ok(_)) => {}
            _ => {
                let _ = self.child.start_kill();
                let _ = tokio::time::timeout(Duration::from_secs(2), self.child.wait()).await;
            }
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
        FlockError::Internal(format!(
            "spawn {} sidecar ({}) failed: {e}",
            id.as_str(),
            binary_path.display()
        ))
    })?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| FlockError::Internal(format!("{} sidecar stdin unavailable", id.as_str())))?;
    let stdout = child.stdout.take().ok_or_else(|| {
        FlockError::Internal(format!("{} sidecar stdout unavailable", id.as_str()))
    })?;
    let stderr_handle = if let Some(stderr) = child.stderr.take() {
        let mod_name = id.as_str();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::warn!(target: "flock_module_sidecar", module = mod_name, "{line}");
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
            stderr_abort.abort();
            drop(stdin);
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
            return Err(err);
        }
    };

    let base_url = format!("http://127.0.0.1:{}", ready.port);
    if let Err(err) = wait_for_health(client, &base_url, &token).await {
        stderr_abort.abort();
        drop(stdin);
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        return Err(FlockError::Internal(format!(
            "{} sidecar health check failed: {err}",
            id.as_str()
        )));
    }

    Ok(SidecarProcess {
        id,
        binary_path: binary_path.to_path_buf(),
        endpoint: SidecarEndpoint {
            base_url,
            token,
            port: ready.port,
            version: ready.version,
        },
        stdin: Some(stdin),
        child,
        stderr_abort,
    })
}

async fn wait_for_health(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
) -> Result<()> {
    let url = format!("{base_url}/health");
    let deadline = tokio::time::Instant::now() + SIDECAR_HEALTH_TIMEOUT;
    let mut last_err = String::from("no response");
    while tokio::time::Instant::now() < deadline {
        match client
            .get(&url)
            .bearer_auth(token)
            .timeout(Duration::from_millis(500))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => return Ok(()),
            Ok(resp) => last_err = format!("HTTP {}", resp.status()),
            Err(e) => last_err = e.to_string(),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(FlockError::Internal(last_err))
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
