use flock_store::FlockStore;
use std::process::Command;

#[test]
fn local_database_commands_work_without_daemon_and_only_move_on_reopen() {
    let home = tempfile::tempdir().unwrap();
    let disk = tempfile::tempdir().unwrap();
    let command = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_flock"))
            .env("FLOCK_HOME", home.path())
            .args(["database", "--json"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };
    assert_eq!(command(&["status"])["initialized"], false);
    assert!(!home.path().join("flock.db").exists());
    let store = FlockStore::open(home.path()).unwrap();
    let target = disk.path().join("flock.db");
    let dir = disk.path().to_str().unwrap();
    assert_eq!(
        command(&["set", dir])["pendingPath"],
        serde_json::json!(target)
    );
    assert_eq!(command(&["status"])["source"], "home");
    assert!(command(&["cancel"])["pendingPath"].is_null());
    command(&["set", dir]);
    assert!(!target.exists());
    drop(store);
    drop(FlockStore::open(home.path()).unwrap());
    assert_eq!(command(&["status"])["source"], "custom");
    assert_eq!(command(&["status"])["path"], serde_json::json!(target));
}
