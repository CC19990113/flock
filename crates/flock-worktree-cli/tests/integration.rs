use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_flock-worktree")
}

fn init_temp_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .current_dir(dir)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed: {status}");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Flock Test"]);
    run(&["config", "user.email", "test@example.invalid"]);
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "init"]);
}

fn commit_file(dir: &Path, name: &str, content: &str, msg: &str) {
    std::fs::write(dir.join(name), content).unwrap();
    let add = Command::new("git")
        .current_dir(dir)
        .args(["add", name])
        .status()
        .unwrap();
    assert!(add.success());
    let commit = Command::new("git")
        .current_dir(dir)
        .args(["commit", "-m", msg])
        .status()
        .unwrap();
    assert!(commit.success());
}

fn run_cli(wt_home: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin_path())
        .env("FLOCK_WORKTREE_HOME", wt_home)
        .args(args)
        .output()
        .expect("run flock-worktree");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn http_request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect sidecar");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let body_bytes = body.map(|v| serde_json::to_vec(v).unwrap()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n"
    );
    if let Some(tok) = token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_bytes.len()
        ));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    if !body_bytes.is_empty() {
        stream.write_all(&body_bytes).unwrap();
    }
    stream.flush().unwrap();

    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let (head, body_str) = raw.split_once("\r\n\r\n").expect("valid http response");
    let status_line = head.lines().next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");
    (status, body_str.to_string())
}

#[test]
fn cli_version_matches_freeze() {
    let tmp = tempfile::tempdir().unwrap();
    let (code, stdout, stderr) = run_cli(tmp.path(), &["--version"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "flock-worktree 0.4.0-beta.7");
}

#[test]
fn cli_lifecycle_create_list_status_merge_rm_and_gc() {
    let tmp = tempfile::tempdir().unwrap();
    let wt_home = tmp.path().join("wt-home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_temp_repo(&repo);

    // create
    let (code, stdout, stderr) = run_cli(
        &wt_home,
        &[
            "create",
            "--repo",
            repo.to_str().unwrap(),
            "--name",
            "feat-a",
            "--no-artifacts",
            "--json",
        ],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let created: Value = serde_json::from_str(&stdout).unwrap();
    let wt_path = created["path"].as_str().unwrap().to_string();
    assert!(Path::new(&wt_path).exists());

    // list
    let (code, stdout, stderr) = run_cli(
        &wt_home,
        &["list", "--repo", repo.to_str().unwrap(), "--json"],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let list: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["name"], "feat-a");

    // status (and inspect alias)
    let (code, stdout, stderr) = run_cli(&wt_home, &["inspect", "feat-a", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let status: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(status["exists"], true);
    assert_eq!(status["dirty"], false);

    // commit in worktree and merge (ff)
    commit_file(Path::new(&wt_path), "a.txt", "alpha\n", "add a");
    let (code, stdout, stderr) = run_cli(
        &wt_home,
        &["merge", "feat-a", "--target", "main", "--strategy", "ff", "--json"],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let merged: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["into_branch"], "main");
    assert!(repo.join("a.txt").exists());

    // gc dry-run should detect clean merged worktree
    let (code, stdout, stderr) = run_cli(
        &wt_home,
        &["gc", "--repo", repo.to_str().unwrap(), "--dry-run", "--json"],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let gc: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(gc["dry_run"], true);
    assert_eq!(gc["would_remove"].as_array().unwrap().len(), 1);

    // rm
    let (code, stdout, stderr) = run_cli(&wt_home, &["rm", "feat-a", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let removed: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(removed["removed"], true);
    assert!(!Path::new(&wt_path).exists());

    // list is now empty
    let (code, stdout, stderr) = run_cli(&wt_home, &["list", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let list_after: Vec<Value> = serde_json::from_str(&stdout).unwrap();
    assert!(list_after.is_empty());

    // squash merge strategy test
    let (code, stdout, stderr) = run_cli(
        &wt_home,
        &[
            "create",
            "--repo",
            repo.to_str().unwrap(),
            "--name",
            "feat-squash",
            "--no-artifacts",
            "--json",
        ],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let sq: Value = serde_json::from_str(&stdout).unwrap();
    let sq_path = sq["path"].as_str().unwrap().to_string();
    commit_file(Path::new(&sq_path), "s1.txt", "one\n", "commit 1");
    commit_file(Path::new(&sq_path), "s2.txt", "two\n", "commit 2");

    let (code, stdout, stderr) = run_cli(
        &wt_home,
        &[
            "merge",
            "feat-squash",
            "--target",
            "main",
            "--strategy",
            "squash",
            "--json",
        ],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let sq_res: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(sq_res["merged"], true);
    assert!(repo.join("s1.txt").exists());
    assert!(repo.join("s2.txt").exists());

    let (code, _, stderr) = run_cli(&wt_home, &["rm", "feat-squash", "--force", "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
}

#[test]
fn sidecar_rejects_empty_token() {
    let tmp = tempfile::tempdir().unwrap();
    let (code, _, stderr) = run_cli(tmp.path(), &["serve", "--port", "0", "--token", ""]);
    assert_ne!(code, 0);
    assert!(
        stderr.contains("non-empty") || stderr.contains("required"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn sidecar_auth_routes_and_stdin_eof_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let wt_home = tmp.path().join("wt-home");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    init_temp_repo(&repo);

    let token = "test-loopback-bearer";
    let mut child = Command::new(bin_path())
        .env("FLOCK_WORKTREE_HOME", &wt_home)
        .args(["serve", "--port", "0", "--token", token])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sidecar");

    let stdin = child.stdin.take().expect("child stdin");
    let stdout = child.stdout.take().expect("child stdout");
    let mut reader = BufReader::new(stdout);
    let mut ready_line = String::new();
    reader.read_line(&mut ready_line).expect("read ready line");
    let ready: Value = serde_json::from_str(ready_line.trim()).expect("ready JSON");
    assert_eq!(ready["type"], "ready");
    assert_eq!(ready["version"], "0.4.0-beta.7");
    let port = ready["port"].as_u64().expect("port") as u16;
    assert!(port > 0);

    // Unauthorized without token
    let (st, body) = http_request(port, "GET", "/health", None, None);
    assert_eq!(st, 401, "body: {body}");
    let err_json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(err_json["kind"], "unauthorized");

    // Unauthorized with wrong token
    let (st, _) = http_request(port, "GET", "/health", Some("wrong-token"), None);
    assert_eq!(st, 401);

    // Authorized health check
    let (st, body) = http_request(port, "GET", "/health", Some(token), None);
    assert_eq!(st, 200, "body: {body}");
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["module"], "worktree");
    assert_eq!(health["version"], "0.4.0-beta.7");

    // POST /worktrees/create
    let create_req = json!({
        "repo_root": repo,
        "name": "http-wt",
        "no_artifacts": true
    });
    let (st, body) = http_request(port, "POST", "/worktrees/create", Some(token), Some(&create_req));
    assert_eq!(st, 200, "body: {body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    let wt_path = created["path"].as_str().unwrap().to_string();

    // POST /worktrees/inspect
    let (st, body) = http_request(
        port,
        "POST",
        "/worktrees/inspect",
        Some(token),
        Some(&json!({"path": wt_path, "base_ref": "main"})),
    );
    assert_eq!(st, 200, "body: {body}");
    let inspected: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(inspected["exists"], true);

    // Commit and POST /worktrees/merge (missing target_branch -> 400)
    commit_file(Path::new(&wt_path), "h.txt", "http\n", "add h");
    let (st, body) = http_request(
        port,
        "POST",
        "/worktrees/merge",
        Some(token),
        Some(&json!({"path": wt_path})),
    );
    assert_eq!(st, 400, "body: {body}");

    let (st, body) = http_request(
        port,
        "POST",
        "/worktrees/merge",
        Some(token),
        Some(&json!({"path": wt_path, "target_branch": "main", "strategy": "merge"})),
    );
    assert_eq!(st, 200, "body: {body}");
    let merged: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(merged["merged"], true);

    // Removing primary repo -> 404 not_linked
    let (st, body) = http_request(
        port,
        "POST",
        "/worktrees/remove",
        Some(token),
        Some(&json!({"path": repo, "force": true, "keep_branch": false})),
    );
    assert_eq!(st, 404, "body: {body}");
    let err_rm: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(err_rm["kind"], "not_linked");

    // Remove linked worktree
    let (st, body) = http_request(
        port,
        "POST",
        "/worktrees/remove",
        Some(token),
        Some(&json!({"path": wt_path, "force": false, "keep_branch": false})),
    );
    assert_eq!(st, 200, "body: {body}");
    let removed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(removed["removed"], true);

    // Closing stdin triggers clean exit
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            assert!(status.success(), "sidecar exited with {status}");
            break;
        }
        assert!(Instant::now() < deadline, "sidecar did not exit on stdin EOF");
        std::thread::sleep(Duration::from_millis(25));
    }
}
