use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};
use serde_json::Value;
use std::process::Command;

#[test]
fn consolidate_cli_syncs_existing_home_index_and_keeps_custom_vaults_separate() {
    use flock_sessiongraph::vault::{MemoryMetadata, MemoryScope, MemoryType, MemoryVault};
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("sessiongraph.db");
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_flock-memory"))
            .env_remove("FLOCK_MEMORY_DIR")
            .env_remove("FLOCK_SESSIONGRAPH_DB")
            .arg("--flock-home")
            .arg(home.path())
            .args(["consolidate", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    run(&[]);
    assert!(!path.exists());
    let vault = MemoryVault::new(home.path().join("memory")).unwrap();
    for (id, body, time) in [("one", "oldftsmarker", 1), ("two", "newftsmarker", 2)] {
        let meta = MemoryMetadata::new(
            id,
            "Storage",
            MemoryScope::Workspace,
            Some("repo"),
            MemoryType::Project,
            time,
        );
        vault.save(&meta, body, None).unwrap();
    }
    flock_sessiongraph::sync_vault(&path, vault.root()).unwrap();
    let hits = |term: &str| {
        rusqlite::Connection::open(&path)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM memory_notes_fts WHERE memory_notes_fts MATCH ?1",
                [term],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let preview = run(&["--dry-run"]);
    assert_eq!(hits("oldftsmarker"), 1);
    let report = run(&["--if-match", preview["etag"].as_str().unwrap()]);
    assert_eq!(report["removed"], 1);
    assert_eq!(hits("oldftsmarker"), 0);
    assert_eq!(hits("newftsmarker"), 1);
    let custom = home.path().join("other");
    let skipped = run(&["--memory-dir", custom.to_str().unwrap()]);
    assert!(
        skipped["warnings"]
            .to_string()
            .contains("--sessiongraph-db")
    );
    assert_eq!(hits("newftsmarker"), 1);
}

#[test]
fn conflicts_cli_restores_only_a_reviewed_revision() {
    let home = tempfile::tempdir().unwrap();
    let custom = home.path().join("custom");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_flock-memory"))
            .env_remove("FLOCK_MEMORY_DIR")
            .env_remove("FLOCK_SESSIONGRAPH_DB")
            .arg("--flock-home")
            .arg(home.path())
            .arg("--memory-dir")
            .arg(&custom)
            .args(args)
            .output()
            .unwrap()
    };
    for id in ["one", "two"] {
        assert!(
            run(&[
                "save",
                "--scope",
                "workspace",
                "--workspace",
                "repo",
                "--id",
                id,
                "--type",
                "project",
                "--title",
                "Storage",
                "--content",
                id
            ])
            .status
            .success()
        );
    }
    let review = |extra: &[&str]| {
        let mut args = vec!["conflicts", "--workspace", "repo"];
        args.extend(extra);
        let result = run(&args);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let plan = review(&[]);
    assert!(
        !run(&["conflicts", "--workspace", "repo", "--archive", "one"])
            .status
            .success()
    );
    let done = review(&[
        "--archive",
        "one",
        "--if-match",
        plan["etag"].as_str().unwrap(),
    ]);
    assert!(done["warnings"].to_string().contains("--sessiongraph-db"));
    let restored = review(&[
        "--restore",
        done["archived"][0]["etag"].as_str().unwrap(),
        "--if-match",
        done["etag"].as_str().unwrap(),
    ]);
    assert_eq!(restored["conflicts"][0].as_array().unwrap().len(), 2);
    assert_eq!(restored["archived"], serde_json::json!([]));
}

#[test]
fn explicit_workspace_and_review_are_required_for_cli_learning() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("sessiongraph.db");
    SessionGraphEngine::new(SessionGraphConfig::isolated(path.clone()))
        .index(Default::default())
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "INSERT INTO session(id, source, workspace, created_at, last_at, source_path, source_mtime, source_size)
         VALUES ('s1','codex','/one/repo',1,2,'local',1,1);
         INSERT INTO entry(session_id,seq,time,kind,text) VALUES ('s1',2,2,'user','Always use pnpm')"
    ).unwrap();
    drop(db);
    let run = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_flock-memory"))
            .env_remove("FLOCK_MEMORY_DIR")
            .env_remove("FLOCK_SESSIONGRAPH_DB")
            .arg("--flock-home")
            .arg(home.path())
            .args([
                "learn",
                "--source-workspace",
                "/one/repo",
                "--workspace",
                "repo",
            ])
            .args(extra)
            .output()
            .unwrap()
    };
    let preview = run(&[]);
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let plan: Value = serde_json::from_slice(&preview.stdout).unwrap();
    let id = plan["candidates"][0]["id"].as_str().unwrap();
    let tag = plan["etag"].as_str().unwrap();
    assert!(!run(&["--approve", id]).status.success());
    assert!(
        !run(&["--dismiss", id, "--approve", id, "--if-match", tag])
            .status
            .success()
    );
    assert!(!home.path().join("memory").exists());
    let result = run(&["--approve", id, "--if-match", tag]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["published"], id);
    assert!(!run(&["--approve", id, "--if-match", tag]).status.success());

    let cli = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_flock-memory"))
            .env_remove("FLOCK_MEMORY_DIR")
            .env_remove("FLOCK_SESSIONGRAPH_DB")
            .arg("--flock-home")
            .arg(home.path())
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    cli(&[
        "save",
        "--scope",
        "global",
        "--type",
        "reference",
        "--id",
        "guide",
        "--content",
        &"指南🌍".repeat(120),
        "--json",
    ]);
    let args = [
        "context",
        "--workspace",
        "repo",
        "--max-tokens",
        "96",
        "--json",
    ];
    assert_eq!(cli(&args)["note_ids"][0], "guide");
    let mut adaptive = args.to_vec();
    adaptive.push("--adaptive");
    let selected = cli(&adaptive);
    assert_eq!(selected["note_ids"][0], id);
    assert!(
        selected["context"]
            .as_str()
            .unwrap()
            .contains("Always use pnpm")
    );
    assert_eq!(selected["truncated"], true);
    assert_eq!(
        selected["tokens"],
        selected["context"].as_str().unwrap().len()
    );
    assert!(selected["tokens"].as_u64().unwrap() <= 96);
    for (workspace, name, content) in [
        ("repo", "long", "决定🌍".repeat(80)),
        ("elsewhere", "foreign", "other".into()),
    ] {
        cli(&[
            "save",
            "--scope",
            "workspace",
            "--workspace",
            workspace,
            "--type",
            "project",
            "--id",
            name,
            "--content",
            &content,
            "--json",
        ]);
    }
    adaptive.extend(["--limit", "1"]);
    let limited = cli(&adaptive);
    assert_eq!(limited["note_ids"], serde_json::json!([id]));
    assert_eq!(limited["truncated"], true);
    let text = limited["context"].as_str().unwrap();
    assert!(text.ends_with("Always use pnpm\n"));
    assert_eq!(limited["tokens"], text.len());

    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "INSERT INTO session(id, source, workspace, created_at, last_at, source_path, source_mtime, source_size)
         VALUES ('s2','dsh','/one/repo',3,4,'next',1,1);
         INSERT INTO entry(session_id,seq,time,kind,text) VALUES ('s2',1,4,'user','项目决定改用 yarn')"
    ).unwrap();
    drop(db);
    let next: Value = serde_json::from_slice(&run(&[]).stdout).unwrap();
    let new_id = next["candidates"][0]["id"].as_str().unwrap();
    let tag = next["etag"].as_str().unwrap();
    assert_eq!(next["related"]["package_manager"][0]["id"], id);
    assert!(!run(&["--replace", id, "--if-match", tag]).status.success());
    assert!(
        !run(&["--replace", id, "--dismiss", new_id, "--if-match", tag])
            .status
            .success()
    );
    let replaced = run(&["--approve", new_id, "--replace", id, "--if-match", tag]);
    assert!(
        replaced.status.success(),
        "{}",
        String::from_utf8_lossy(&replaced.stderr)
    );
    let done: Value = serde_json::from_slice(&replaced.stdout).unwrap();
    assert_eq!(done["replaced"], serde_json::json!([id]));
    let manager = |term: &str| cli(&["context", "--workspace", "repo", "--query", term, "--json"]);
    assert_eq!(manager("pnpm")["note_ids"], serde_json::json!([]));
    assert_eq!(manager("yarn")["note_ids"], serde_json::json!([new_id]));
    adaptive.extend(["--query", "安装依赖"]);
    assert_eq!(cli(&adaptive)["note_ids"], serde_json::json!([new_id]));
    let review = cli(&["conflicts", "--workspace", "repo"]);
    assert_eq!(review["archived"][0]["id"], id);
}
