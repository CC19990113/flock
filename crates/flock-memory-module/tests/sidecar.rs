use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_flock-memory")
}

struct HttpResp {
    status: u16,
    headers: HashMap<String, String>,
    body: String,
}

fn send_http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> HttpResp {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect sidecar");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let payload = body.unwrap_or("");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(payload);
    stream.write_all(req.as_bytes()).expect("write request");
    stream.flush().unwrap();

    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("read response");
    let (head, rest) = raw.split_once("\r\n\r\n").expect("http header separator");
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");
    let mut resp_headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            resp_headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    // Decode chunked transfer encoding if the server sent it.
    let body = if resp_headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(rest)
    } else {
        rest.to_owned()
    };
    HttpResp {
        status,
        headers: resp_headers,
        body,
    }
}

fn decode_chunked(mut input: &str) -> String {
    let mut out = String::new();
    loop {
        let Some((len_str, rest)) = input.split_once("\r\n") else {
            break;
        };
        let len = usize::from_str_radix(len_str.trim(), 16).unwrap_or(0);
        if len == 0 {
            break;
        }
        out.push_str(&rest[..len]);
        input = &rest[len + 2..];
    }
    out
}

fn read_ready_line(child: &mut Child) -> Value {
    let stdout = child.stdout.take().expect("child stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read ready line");
    assert!(n > 0, "expected ready JSON line on stdout");
    let value: Value = serde_json::from_str(line.trim()).expect("valid ready JSON");
    child.stdout = Some(reader.into_inner());
    value
}

#[test]
fn version_flags_report_expected_version() {
    for flag in ["--version", "-V"] {
        let out = Command::new(bin()).arg(flag).output().unwrap();
        assert!(out.status.success(), "{flag} failed");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            stdout.trim(),
            format!("flock-memory {}", env!("CARGO_PKG_VERSION"))
        );
    }
}

#[test]
fn standalone_cli_round_trips_without_flockd_or_sessiongraph_db() {
    let dir = tempdir().unwrap();
    let mem_dir = dir.path().join("memory");
    let home = dir.path().join("home");

    // Save two notes (one published, one draft).
    let save1 = Command::new(bin())
        .args([
            "--flock-home",
            home.to_str().unwrap(),
            "--memory-dir",
            mem_dir.to_str().unwrap(),
            "save",
            "--id",
            "note-one",
            "--scope",
            "global",
            "--type",
            "project",
            "--title",
            "Standalone Memory",
            "--content",
            "Works without flockd",
            "--tag",
            "alpha",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        save1.status.success(),
        "save stderr: {}",
        String::from_utf8_lossy(&save1.stderr)
    );
    let saved_json: Value = serde_json::from_slice(&save1.stdout).unwrap();
    let etag = saved_json["etag"].as_str().unwrap().to_owned();
    assert!(!etag.is_empty());

    // List
    let list = Command::new(bin())
        .args([
            "--memory-dir",
            mem_dir.to_str().unwrap(),
            "list",
            "--scope",
            "global",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(list.status.success());
    let listed: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(listed["total"], 1);
    assert_eq!(listed["notes"][0]["id"], "note-one");

    // Context
    let ctx = Command::new(bin())
        .args([
            "--memory-dir",
            mem_dir.to_str().unwrap(),
            "context",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(ctx.status.success());
    let ctx_json: Value = serde_json::from_slice(&ctx.stdout).unwrap();
    assert!(
        ctx_json["context"]
            .as_str()
            .unwrap()
            .contains("Works without flockd")
    );

    // Consolidate --dry-run
    let dry = Command::new(bin())
        .args([
            "--memory-dir",
            mem_dir.to_str().unwrap(),
            "consolidate",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(dry.status.success());
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["dry_run"], true);
    assert_eq!(dry_json["scanned"], 1);

    // Delete with If-Match
    let del = Command::new(bin())
        .args([
            "--memory-dir",
            mem_dir.to_str().unwrap(),
            "delete",
            "note-one",
            "--if-match",
            &etag,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(del.status.success());
    let del_json: Value = serde_json::from_slice(&del.stdout).unwrap();
    assert_eq!(del_json["deleted"], true);

    assert_eq!(del_json["warnings"], json!([]));

    // Standalone vault never creates sessiongraph.db.
    assert!(!home.join("sessiongraph.db").exists());
    assert!(!mem_dir.join("sessiongraph.db").exists());
}

#[test]
fn sidecar_rejects_empty_token() {
    let dir = tempdir().unwrap();
    let out = Command::new(bin())
        .env_remove("FLOCK_MODULE_TOKEN")
        .args([
            "serve",
            "--port",
            "0",
            "--flock-home",
            dir.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("bearer token"));
}

#[test]
fn sidecar_captures_a_draft_without_a_preview_request() {
    use flock_memory_module::vault::VaultStore;
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};

    let dir = tempdir().unwrap();
    let index = dir.path().join("sessiongraph.db");
    SessionGraphEngine::new(SessionGraphConfig::isolated(&index))
        .index(Default::default())
        .unwrap();
    rusqlite::Connection::open(index).unwrap().execute_batch(
        "INSERT INTO session(id, source, workspace, created_at, last_at, source_path, source_mtime, source_size)
         VALUES ('codex-1', 'chatgpt', '/dev/repo', 1, 2, 'log', 2, 10);
         INSERT INTO entry(session_id, seq, time, kind, text)
         VALUES ('codex-1', 1, 2, 'user', 'Remember that tests run offline')",
    ).unwrap();
    let mut child = Command::new(bin())
        .env("FLOCK_MODULE_TOKEN", "test-auto-capture")
        .args(["serve", "--port", "0", "--flock-home"])
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert_eq!(read_ready_line(&mut child)["type"], "ready");
    let store = VaultStore::from_home(dir.path());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(snapshot) = store.snapshot(&Default::default())
            && let [note] = snapshot.notes.as_slice()
        {
            assert!(note.draft);
            assert_eq!(note.content, "Remember that tests run offline");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no automatic draft after startup"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[test]
fn sidecar_ready_auth_etag_roundtrip_and_stdin_eof_shutdown() {
    let dir = tempdir().unwrap();
    let token = "test-loopback-bearer";
    let mut child = Command::new(bin())
        .env("FLOCK_MODULE_TOKEN", token)
        .args([
            "serve",
            "--port",
            "0",
            "--flock-home",
            dir.path().to_str().unwrap(),
            "--memory-dir",
            dir.path().join("custom-memory").to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sidecar");

    let ready = read_ready_line(&mut child);
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["version"], env!("CARGO_PKG_VERSION"));
    let port = ready["port"].as_u64().expect("bound port") as u16;
    assert!(port > 0);

    let auth = format!("Bearer {token}");

    // 1. Auth rejection on /health and /api/v1/sessiongraph/vault
    let no_auth = send_http(port, "GET", "/health", &[], None);
    assert_eq!(no_auth.status, 401);
    let bad_auth = send_http(
        port,
        "GET",
        "/api/v1/sessiongraph/vault",
        &[("Authorization", "Bearer wrong-token")],
        None,
    );
    assert_eq!(bad_auth.status, 401);

    // 2. Authorized /health
    let health = send_http(port, "GET", "/health", &[("Authorization", &auth)], None);
    assert_eq!(health.status, 200);
    let health_json: Value = serde_json::from_str(&health.body).unwrap();
    assert_eq!(
        health_json,
        json!({"ok": true, "module": "memory", "version": env!("CARGO_PKG_VERSION")})
    );

    // 3. Create note via POST
    let create_body = json!({
        "id": "sidecar-note",
        "scope": "global",
        "type": "project",
        "title": "Sidecar Note",
        "content": "Initial content"
    })
    .to_string();
    let created = send_http(
        port,
        "POST",
        "/api/v1/sessiongraph/vault",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        Some(&create_body),
    );
    assert_eq!(created.status, 200, "{}", created.body);
    let created_json: Value = serde_json::from_str(&created.body).unwrap();
    let first_etag = created_json["etag"].as_str().unwrap().to_owned();
    assert_eq!(created.headers["etag"], format!("\"{first_etag}\""));

    // 4. GET vault returns note and matching ETag
    let listed = send_http(
        port,
        "GET",
        "/api/v1/sessiongraph/vault",
        &[("Authorization", &auth)],
        None,
    );
    assert_eq!(listed.status, 200);
    assert_eq!(listed.headers["etag"], format!("\"{first_etag}\""));
    let listed_json: Value = serde_json::from_str(&listed.body).unwrap();
    assert_eq!(listed_json["total"], 1);

    // 5. Update with matching If-Match succeeds, old If-Match returns 412
    let update_body = json!({
        "id": "sidecar-note",
        "scope": "global",
        "type": "project",
        "title": "Sidecar Note",
        "content": "Updated content"
    })
    .to_string();
    let updated = send_http(
        port,
        "POST",
        "/api/v1/sessiongraph/vault",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
            ("If-Match", &format!("\"{first_etag}\"")),
        ],
        Some(&update_body),
    );
    assert_eq!(updated.status, 200, "{}", updated.body);
    let updated_json: Value = serde_json::from_str(&updated.body).unwrap();
    let second_etag = updated_json["etag"].as_str().unwrap().to_owned();
    assert_ne!(first_etag, second_etag);

    let stale = send_http(
        port,
        "POST",
        "/api/v1/sessiongraph/vault",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
            ("If-Match", &format!("\"{first_etag}\"")),
        ],
        Some(&update_body),
    );
    assert_eq!(stale.status, 412);

    // 6. GET context
    let ctx = send_http(
        port,
        "GET",
        "/api/v1/sessiongraph/context?maxTokens=500",
        &[("Authorization", &auth)],
        None,
    );
    assert_eq!(ctx.status, 200);
    let ctx_json: Value = serde_json::from_str(&ctx.body).unwrap();
    assert!(
        ctx_json["context"]
            .as_str()
            .unwrap()
            .contains("Updated content")
    );

    // 7. POST consolidate dry_run
    let consolidate = send_http(
        port,
        "POST",
        "/api/v1/sessiongraph/vault/consolidate",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"dry_run":true}"#),
    );
    assert_eq!(consolidate.status, 200);
    let consolidate_json: Value = serde_json::from_str(&consolidate.body).unwrap();
    assert_eq!(consolidate_json["scanned"], 1);

    // 8. POST maintenance (prune_drafts dry_run against custom --memory-dir)
    let maint = send_http(
        port,
        "POST",
        "/api/v1/sessiongraph/maintenance",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"action":"prune_drafts","days":0,"dry_run":true}"#),
    );
    assert_eq!(maint.status, 200);
    let maint_json: Value = serde_json::from_str(&maint.body).unwrap();
    assert_eq!(maint_json["status"], "dry_run");

    // 9. DELETE with stale ETag -> 412, then valid ETag -> 200
    let del_stale = send_http(
        port,
        "DELETE",
        "/api/v1/sessiongraph/vault/sidecar-note",
        &[
            ("Authorization", &auth),
            ("If-Match", &format!("\"{first_etag}\"")),
        ],
        None,
    );
    assert_eq!(del_stale.status, 412);

    let del_ok = send_http(
        port,
        "DELETE",
        "/api/v1/sessiongraph/vault/sidecar-note",
        &[
            ("Authorization", &auth),
            ("If-Match", &format!("\"{second_etag}\"")),
        ],
        None,
    );
    assert_eq!(del_ok.status, 200, "{}", del_ok.body);
    let del_json: Value = serde_json::from_str(&del_ok.body).unwrap();
    assert_eq!(del_json["deleted"], true);

    // 10. Closing stdin (EOF) triggers clean shutdown.
    drop(child.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break s;
        }
        assert!(
            Instant::now() < deadline,
            "sidecar did not exit on stdin EOF"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(status.success(), "sidecar exited with {status}");
}

#[cfg(unix)]
#[test]
fn sigterm_exits_with_parent_pipe_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(bin())
        .args(["serve", "--port", "0"])
        .env("FLOCK_HOME", dir.path())
        .env("FLOCK_MODULE_TOKEN", "test")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    read_ready_line(&mut child);
    assert!(
        Command::new("kill")
            .arg("-TERM")
            .arg(child.id().to_string())
            .status()
            .unwrap()
            .success()
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() > deadline {
            drop(child.stdin.take());
            let _ = child.wait();
            panic!("SIGTERM waited for the parent to close stdin");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
