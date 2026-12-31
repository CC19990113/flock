use serde_json::{Value, json};
use std::{fs, process::Command};

#[test]
fn reviewed_import_is_idempotent_and_rollback_preserves_subsequent_edits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("memory");
    let bundle = dir.path().join("bundle.json");
    let source = json!({
        "uri": "viking://user/test/memories/preferences/language.md", "project_path": "/one/app",
        "kind": "project", "title": "Datastore", "content": "Use SQLite",
        "created_at_ms": 101, "updated_at_ms": 123
    });
    fs::write(
        &bundle,
        json!({"version": 1, "notes": [source]}).to_string(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_flock-memory"))
            .env_remove("FLOCK_MEMORY_DIR")
            .env_remove("FLOCK_SESSIONGRAPH_DB")
            .arg("--flock-home")
            .arg(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let import = |extra: &[&str]| {
        let out = run(&[&["import-viking", bundle.to_str().unwrap()], extra].concat());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let plan = import(&[]);
    assert!(!root.exists());
    assert_eq!(plan["insert"], 1);
    let tag = plan["etag"].as_str().unwrap();
    let applied = import(&["--apply", tag]);
    assert_eq!(applied["insert"], 1);
    let draft_id = applied["targets"][0]["id"].as_str().unwrap();
    assert!(
        !fs::read_to_string(root.join("MEMORY.md"))
            .unwrap()
            .contains(draft_id)
    );
    let replay = import(&[]);
    assert_eq!(replay["unchanged"], 1);
    let dest = applied["targets"][0]["path"].as_str().unwrap();
    let dest = root.join(dest);
    let original = fs::read_to_string(&dest).unwrap();
    assert!(original.contains("draft: true"));
    assert!(original.contains("updated_at_ms: 123"));
    assert!(original.contains("viking://user/test/"));
    let out = run(&["context", "--workspace", "/one/app", "--json"]);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["context"],
        ""
    );
    fs::write(&dest, original.replace("Use SQLite", "Use PostgreSQL")).unwrap();
    assert!(
        !run(&["import-viking", bundle.to_str().unwrap(), "--rollback", tag])
            .status
            .success()
    );
    assert!(fs::read_to_string(&dest).unwrap().contains("PostgreSQL"));
    fs::write(&dest, &original).unwrap();
    assert_eq!(import(&["--rollback", tag])["removed"], 1);
    assert!(!dest.exists());
}

#[test]
fn rollback_only_removes_the_batchs_own_notes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("memory");
    let note = |id: &str| {
        json!({
            "uri": format!("viking://user/test/memories/preferences/{id}.md"),
            "project_path": "/one/app", "kind": "project", "title": id,
            "content": format!("Rule {id}"), "created_at_ms": 0, "updated_at_ms": 0
        })
    };
    let a = dir.path().join("a.json");
    let b = dir.path().join("b.json");
    fs::write(&a, json!({"version":1,"notes":[note("first")]}).to_string()).unwrap();
    fs::write(
        &b,
        json!({"version":1,"notes":[note("first"),note("second")]}).to_string(),
    )
    .unwrap();
    let run = |bundle: &std::path::Path, extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_flock-memory"))
            .env_remove("FLOCK_MEMORY_DIR")
            .env_remove("FLOCK_SESSIONGRAPH_DB")
            .arg("--flock-home")
            .arg(dir.path())
            .arg("import-viking")
            .arg(bundle)
            .args(extra)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let plan = run(&a, &[]);
    let saved = run(&a, &["--apply", plan["etag"].as_str().unwrap()]);
    let first = root.join(saved["targets"][0]["path"].as_str().unwrap());
    let original = fs::read(&first).unwrap();
    let plan = run(&b, &[]);
    let tag = plan["etag"].as_str().unwrap();
    assert_eq!(run(&b, &["--apply", tag])["insert"], 1);
    assert_eq!(run(&b, &["--apply", tag])["insert"], 0);
    assert_eq!(run(&b, &["--rollback", tag])["removed"], 1);
    assert_eq!(fs::read(&first).unwrap(), original);
    assert_eq!(run(&b, &["--rollback", tag])["removed"], 0);
}

#[test]
fn direct_bundle_cannot_promote_agent_memory_to_global() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = dir.path().join("agent.json");
    let mut note = json!({"uri":"viking://agent/test/memories/preferences/lang.md", "kind":"user",
        "title":"Language", "content":"Use English", "created_at_ms":0, "updated_at_ms":0});
    let preview = |note: &Value| {
        fs::write(&bundle, json!({"version":1,"notes":[note]}).to_string()).unwrap();
        Command::new(env!("CARGO_BIN_EXE_flock-memory"))
            .env_remove("FLOCK_MEMORY_DIR")
            .env_remove("FLOCK_SESSIONGRAPH_DB")
            .arg("--flock-home")
            .arg(dir.path())
            .arg("import-viking")
            .arg(&bundle)
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(!preview(&note));
    note["agent"] = json!("test");
    assert!(preview(&note));
    assert!(!dir.path().join("memory").exists());
}
