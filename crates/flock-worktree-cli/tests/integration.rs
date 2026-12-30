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
    let body_bytes = body
        .map(|v| serde_json::to_vec(v).unwrap())
        .unwrap_or_default();
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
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
    assert_eq!(
        stdout.trim(),
        format!("flock-worktree {}", env!("CARGO_PKG_VERSION"))
    );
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

    // The stored path and lookup key can have different spellings of the same checkout.
    let registry = wt_home.join("registry.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    let original = saved["entries"][0]["path"].take();
    let path = Path::new(&wt_path);
    let alias = path.join("..").join(path.file_name().unwrap());
    saved["entries"][0]["path"] = json!(alias);
    std::fs::write(&registry, serde_json::to_vec(&saved).unwrap()).unwrap();
    let (code, stdout, stderr) = run_cli(&wt_home, &["status", &wt_path, "--json"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let by_path: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(by_path["id"], created["id"]);
    saved["entries"][0]["path"] = original;
    std::fs::write(&registry, serde_json::to_vec(&saved).unwrap()).unwrap();

    // commit in worktree and merge (ff)
    commit_file(Path::new(&wt_path), "a.txt", "alpha\n", "add a");
    let (code, stdout, stderr) = run_cli(
        &wt_home,
        &[
            "merge",
            "feat-a",
            "--target",
            "main",
            "--strategy",
            "ff",
            "--json",
        ],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let merged: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["into_branch"], "main");
    assert!(repo.join("a.txt").exists());

    // Explicit zero retention makes a just-merged checkout eligible.
    let (code, stdout, stderr) = run_cli(
        &wt_home,
        &[
            "gc",
            "--repo",
            repo.to_str().unwrap(),
            "--ttl-secs",
            "0",
            "--dry-run",
            "--json",
        ],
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
    assert_eq!(ready["version"], env!("CARGO_PKG_VERSION"));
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
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));

    // POST /worktrees/create
    let create_req = json!({
        "repo_root": repo,
        "name": "http-wt",
        "no_artifacts": true
    });
    let (st, body) = http_request(
        port,
        "POST",
        "/worktrees/create",
        Some(token),
        Some(&create_req),
    );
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

    // The branch advanced after inspection. Even force must honor the old HEAD.
    for (root, branch, head) in [
        (
            json!(repo),
            created["branch"].clone(),
            inspected["head_oid"].clone(),
        ),
        (json!(repo), json!("different"), merged["head_oid"].clone()),
        (
            json!(tmp.path()),
            created["branch"].clone(),
            merged["head_oid"].clone(),
        ),
    ] {
        let (st, body) = http_request(
            port,
            "POST",
            "/worktrees/remove",
            Some(token),
            Some(
                &json!({"path":wt_path, "expected_repo_root":root, "expected_branch":branch,
                "expected_head_oid":head, "force":true}),
            ),
        );
        assert_eq!(st, 409, "{body}");
        assert!(Path::new(&wt_path).exists());
    }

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
        assert!(
            Instant::now() < deadline,
            "sidecar did not exit on stdin EOF"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn registry_rejects_duplicate_names_before_mutating_git_and_preserves_switched_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("registry");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_temp_repo(&repo);
    let first = tmp.path().join("first");
    let second = tmp.path().join("second");
    let create = |branch, dest: &Path| {
        run_cli(
            &home,
            &[
                "create",
                "--repo",
                repo.to_str().unwrap(),
                "--name",
                "same",
                "--branch",
                branch,
                "--path",
                dest.to_str().unwrap(),
            ],
        )
    };
    assert_eq!(create("one", &first).0, 0);
    assert_ne!(create("two", &second).0, 0);
    assert!(!second.exists());
    assert!(
        Command::new("git")
            .current_dir(&first)
            .args(["switch", "-qc", "different"])
            .status()
            .unwrap()
            .success()
    );
    assert_ne!(run_cli(&home, &["remove", "same"]).0, 0);
    assert!(first.exists());
}

#[test]
fn squash_uses_source_branch_even_when_a_tag_shares_the_name() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("registry");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_temp_repo(&repo);
    let path = tmp.path().join("topic");
    assert_eq!(
        run_cli(
            &home,
            &[
                "create",
                "--repo",
                repo.to_str().unwrap(),
                "--name",
                "topic",
                "--path",
                path.to_str().unwrap()
            ]
        )
        .0,
        0
    );
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["tag", "flock/topic"])
            .status()
            .unwrap()
            .success()
    );
    commit_file(&path, "new", "text", "new");
    assert_eq!(
        run_cli(&home, &["merge", "topic", "--strategy", "squash"]).0,
        0
    );
    assert!(repo.join("new").exists());
}

#[test]
fn gc_only_collects_registered_checkouts_and_repairs_missing_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("registry");
    let other = tmp.path().join("separate");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_temp_repo(&repo);
    for (registry, name) in [
        (&home, "recent"),
        (&home, "ahead"),
        (&home, "gone"),
        (&other, "other"),
    ] {
        let (code, _, err) = run_cli(
            registry,
            &[
                "create",
                "--repo",
                repo.to_str().unwrap(),
                "--name",
                name,
                "--path",
                tmp.path().join(name).to_str().unwrap(),
                "--ttl-hours",
                if name == "recent" { "1" } else { "0" },
            ],
        );
        assert_eq!(code, 0, "{err}");
    }
    commit_file(&tmp.path().join("ahead"), "unique", "one", "ahead");
    std::fs::remove_dir_all(tmp.path().join("gone")).unwrap();
    let (code, out, err) = run_cli(&home, &["gc", "--merged-only", "--dry-run", "--json"]);
    assert_eq!(code, 0, "{err}");
    let result: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(result["would_remove"].as_array().unwrap().len(), 1);
    assert!(
        result["would_remove"][0]
            .as_str()
            .unwrap()
            .ends_with("gone")
    );
    let (code, _, err) = run_cli(&home, &["gc", "--json"]);
    assert_eq!(code, 0, "{err}");
    assert!(tmp.path().join("other").exists());
    assert!(tmp.path().join("recent").exists());
    assert!(!tmp.path().join("ahead").exists());
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["show-ref", "--verify", "--quiet", "refs/heads/flock/ahead"])
            .status()
            .unwrap()
            .success()
    );
    let (_, out, _) = run_cli(&home, &["list", "--json"]);
    let remaining: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(remaining.as_array().unwrap().len(), 1);
    assert!(out.contains("recent"));
    let (code, _, err) = run_cli(&home, &["gc", "--ttl-secs", "0", "--json"]);
    assert_eq!(code, 0, "{err}");
    assert!(!tmp.path().join("recent").exists());
    let (_, out, _) = run_cli(&home, &["list", "--json"]);
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), json!([]));
}

#[cfg(unix)]
#[test]
fn failed_squash_commit_restores_clean_target_and_keeps_source() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("registry");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_temp_repo(&repo);
    let path = tmp.path().join("topic");
    assert_eq!(
        run_cli(
            &home,
            &[
                "create",
                "--repo",
                repo.to_str().unwrap(),
                "--name",
                "topic",
                "--path",
                path.to_str().unwrap()
            ]
        )
        .0,
        0
    );
    commit_file(&path, "new", "text", "new");
    let hook = repo.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_ne!(
        run_cli(&home, &["merge", "topic", "--strategy", "squash"]).0,
        0
    );
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["status", "--porcelain"])
            .output()
            .unwrap()
            .stdout
            .is_empty()
    );
    assert!(!repo.join("new").exists());
    assert!(path.join("new").exists());
}

#[test]
fn corrupt_registry_is_rejected_before_git_is_mutated() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("registry");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&home).unwrap();
    init_temp_repo(&repo);
    for bad in ["{", "", "{}"] {
        std::fs::write(home.join("registry.json"), bad).unwrap();
        let (code, _, _) = run_cli(
            &home,
            &[
                "create",
                "--repo",
                repo.to_str().unwrap(),
                "--name",
                "new",
                "--path",
                tmp.path().join("new").to_str().unwrap(),
            ],
        );
        assert_ne!(code, 0);
        assert!(!tmp.path().join("new").exists());
        assert_eq!(
            std::fs::read_to_string(home.join("registry.json")).unwrap(),
            bad
        );
    }
}

#[test]
fn concurrent_creates_serialize_name_check_and_registration() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("registry");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_temp_repo(&repo);
    let children: Vec<_> = ["one", "two", "three", "four"]
        .into_iter()
        .enumerate()
        .map(|(i, branch)| {
            Command::new(bin_path())
                .env("FLOCK_WORKTREE_HOME", &home)
                .args([
                    "create",
                    "--repo",
                    repo.to_str().unwrap(),
                    "--name",
                    if i < 2 { "same" } else { branch },
                    "--branch",
                    branch,
                    "--path",
                    tmp.path().join(branch).to_str().unwrap(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let successful = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .filter(|out| out.status.success())
        .count();
    assert_eq!(successful, 3);
    let (_, out, _) = run_cli(&home, &["list", "--json"]);
    let list: Vec<Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list.iter().filter(|row| row["name"] == "same").count(), 1);
    assert_ne!(
        tmp.path().join("one").exists(),
        tmp.path().join("two").exists()
    );
}

#[test]
fn registry_save_failure_rolls_back_new_checkout_and_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("registry");
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    init_temp_repo(&repo);
    // A directory at the destination makes the final file rename fail.
    let path = home.join("registry.json");
    let (code, _, err) = run_cli(
        &home,
        &[
            "create",
            "--repo",
            repo.to_str().unwrap(),
            "--name",
            "rollback",
            "--path",
            path.to_str().unwrap(),
        ],
    );
    assert_ne!(code, 0);
    assert!(err.contains("commit registry"), "{err}");
    assert!(!path.exists());
    assert!(
        !Command::new("git")
            .current_dir(&repo)
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/flock/rollback"
            ])
            .status()
            .unwrap()
            .success()
    );
}
