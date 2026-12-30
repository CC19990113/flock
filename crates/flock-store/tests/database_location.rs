use flock_core::{DatabaseLocation, database_path_for_home};
use flock_store::{FlockStore, database};
use rusqlite::Connection;
use std::fs;
use tempfile::tempdir;

#[test]
fn pending_move_waits_for_clones_and_copies_committed_wal_only() {
    let home = tempdir().unwrap();
    let disk = match std::env::var_os("FLOCK_TEST_DATABASE_VOLUME") {
        Some(volume) => tempfile::tempdir_in(volume).unwrap(),
        None => tempdir().unwrap(),
    };
    let dir = disk.path().join("项目 资料 #1");
    fs::create_dir(&dir).unwrap();
    let source = home.path().join("flock.db");
    let target = dir.join("flock.db");
    let store = FlockStore::open(home.path()).unwrap();
    let clone = store.clone();
    database::schedule(home.path(), Some(&dir)).unwrap();
    assert_eq!(database_path_for_home(home.path()).unwrap(), source);
    drop(store);
    drop(FlockStore::open(home.path()).unwrap());
    assert!(!target.exists());
    clone.set_paused(true).unwrap();
    let reader = Connection::open(&source).unwrap();
    drop(clone);
    reader
        .execute_batch(
            "PRAGMA wal_autocheckpoint=0; CREATE TABLE witness(n); INSERT INTO witness VALUES(42);",
        )
        .unwrap();
    assert!(home.path().join("flock.db-wal").metadata().unwrap().len() > 0);
    let reopened = FlockStore::open(home.path()).unwrap();
    assert_eq!(database_path_for_home(home.path()).unwrap(), target);
    assert!(reopened.is_paused().unwrap());
    assert_eq!(
        Connection::open(&target)
            .unwrap()
            .query_row("SELECT n FROM witness", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        42
    );
    assert!(source.exists());
    assert!(home.path().join("peers.toml").exists());
    assert!(!dir.join("peers.toml").exists());
    reopened.set_paused(false).unwrap();
    drop(reopened);
    assert!(!FlockStore::open(home.path()).unwrap().is_paused().unwrap());
    assert_eq!(database_path_for_home(home.path()).unwrap(), target);
}

#[test]
fn conflict_at_restart_keeps_source_and_can_be_cancelled_or_retried() {
    let home = tempdir().unwrap();
    let disk = tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    store.set_paused(true).unwrap();
    database::schedule(home.path(), Some(disk.path())).unwrap();
    let conflict = disk.path().join("flock.db");
    fs::write(&conflict, "unrelated").unwrap();
    drop(store);
    assert!(FlockStore::open(home.path()).unwrap().is_paused().unwrap());
    let failed = DatabaseLocation::load(home.path()).unwrap().unwrap();
    assert!(failed.migration_error.unwrap().contains("already exists"));
    assert_eq!(failed.path, home.path().join("flock.db"));
    assert_eq!(fs::read_to_string(&conflict).unwrap(), "unrelated");
    assert!(database::schedule(home.path(), Some(disk.path())).is_err());
    database::cancel(home.path()).unwrap();
    assert!(
        DatabaseLocation::load(home.path())
            .unwrap()
            .unwrap()
            .pending_path
            .is_none()
    );
    fs::rename(&conflict, disk.path().join("other")).unwrap();
    database::schedule(home.path(), Some(disk.path())).unwrap();
    assert!(FlockStore::open(home.path()).unwrap().is_paused().unwrap());
    assert_eq!(database_path_for_home(home.path()).unwrap(), conflict);
}

#[test]
fn missing_configured_database_never_recreates_or_falls_back() {
    let home = tempdir().unwrap();
    let disk = tempdir().unwrap();
    let path = disk.path().join("flock.db");
    let location = serde_json::json!({
        "path": path,
        "defaultPath": home.path().join("flock.db"),
    });
    fs::write(home.path().join("database.json"), location.to_string()).unwrap();

    assert!(FlockStore::open(home.path()).is_err());
    assert!(!path.exists());
    assert!(!home.path().join("flock.db").exists());
}

#[test]
fn read_only_database_reports_unavailable_and_never_switches() {
    let home = tempdir().unwrap();
    let disk = tempdir().unwrap();
    drop(FlockStore::open(home.path()).unwrap());
    let path = home.path().join("flock.db");
    let original = path.metadata().unwrap().permissions();
    let mut perms = original.clone();
    perms.set_readonly(true);
    fs::set_permissions(&path, perms).unwrap();
    assert!(database::status(home.path()).unwrap().unavailable.is_some());
    assert!(database::schedule(home.path(), Some(disk.path())).is_err());
    assert!(FlockStore::open(home.path()).is_err());
    fs::set_permissions(&path, original).unwrap();
    assert!(FlockStore::open(home.path()).is_ok());
}

#[test]
fn reset_requires_a_free_default_and_returns_the_latest_data() {
    let home = tempdir().unwrap();
    let disk = tempdir().unwrap();
    let source = home.path().join("flock.db");
    let store = FlockStore::open(home.path()).unwrap();
    database::schedule(home.path(), Some(disk.path())).unwrap();
    drop(store);
    let store = FlockStore::open(home.path()).unwrap();
    store.set_paused(true).unwrap();
    assert!(database::schedule(home.path(), None).is_err());
    // The owner has archived the old backup outside the destination.
    fs::rename(&source, home.path().join("archived.db")).unwrap();
    database::schedule(home.path(), None).unwrap();
    assert_eq!(database::status(home.path()).unwrap().source, "custom");
    drop(store);
    assert!(FlockStore::open(home.path()).unwrap().is_paused().unwrap());
    assert_eq!(database_path_for_home(home.path()).unwrap(), source);
    assert_eq!(database::status(home.path()).unwrap().source, "home");
    assert!(disk.path().join("flock.db").exists());
    assert!(home.path().join("archived.db").exists());
}

#[test]
fn preflight_rejects_aliases_relative_paths_sidecars_and_missing_folders() {
    let home = tempdir().unwrap();
    let disk = tempdir().unwrap();
    let _store = FlockStore::open(home.path()).unwrap();
    let schedule = |dir: &std::path::Path| database::schedule(home.path(), Some(dir));
    assert!(schedule(home.path()).is_err());
    assert!(schedule(std::path::Path::new("relative")).is_err());
    assert!(schedule(&disk.path().join("missing")).is_err());
    assert!(schedule(&disk.path().join("../other")).is_err());
    for suffix in ["-journal", "-shm", "-wal"] {
        let sidecar = disk.path().join(format!("flock.db{suffix}"));
        fs::write(&sidecar, "preserve").unwrap();
        assert!(schedule(disk.path()).is_err());
        assert_eq!(fs::read_to_string(&sidecar).unwrap(), "preserve");
        fs::rename(&sidecar, disk.path().join(suffix)).unwrap();
    }
    fs::hard_link(home.path().join("flock.db"), disk.path().join("flock.db")).unwrap();
    assert!(schedule(disk.path()).is_err());
    assert!(
        database::status(home.path())
            .unwrap()
            .location
            .pending_path
            .is_none()
    );
}

#[test]
fn invalid_routing_never_opens_the_retained_backup() {
    let home = tempdir().unwrap();
    let disk = tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    database::schedule(home.path(), Some(disk.path())).unwrap();
    drop(store);
    drop(FlockStore::open(home.path()).unwrap());
    let path = disk.path().join("flock.db");
    fs::rename(&path, disk.path().join("offline")).unwrap();
    assert!(database::status(home.path()).unwrap().unavailable.is_some());
    assert!(FlockStore::open(home.path()).is_err());
    assert!(!path.exists());
    for config in [
        "{",
        r#"{"path":"relative/flock.db","defaultPath":"relative/flock.db"}"#,
    ] {
        fs::write(home.path().join("database.json"), config).unwrap();
        assert!(database_path_for_home(home.path()).is_err());
        assert!(FlockStore::open(home.path()).is_err());
    }
}

#[test]
fn concurrent_cold_starts_publish_once_and_route_both_writers_to_the_same_database() {
    let home = tempdir().unwrap();
    let disk = tempdir().unwrap();
    drop(FlockStore::open(home.path()).unwrap());
    database::schedule(home.path(), Some(disk.path())).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let open = || {
            barrier.wait();
            FlockStore::open(home.path()).unwrap()
        };
        let first = scope.spawn(open);
        let second = open();
        let first = first.join().unwrap();
        first.set_paused(true).unwrap();
        assert!(second.is_paused().unwrap());
    });
    let status = database::status(home.path()).unwrap();
    assert_eq!(status.location.path, disk.path().join("flock.db"));
    assert!(status.location.migration_error.is_none());
}

#[test]
fn adapter_uses_active_database_and_holds_its_lease_without_applying_moves() {
    let home = tempdir().unwrap();
    let first = tempdir().unwrap();
    let second = tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    database::schedule(home.path(), Some(first.path())).unwrap();
    drop(store);
    let store = FlockStore::open(home.path()).unwrap();
    store.set_paused(true).unwrap();
    database::schedule(home.path(), Some(second.path())).unwrap();
    drop(store);

    let adapter = FlockStore::attach_adapter(home.path()).unwrap();
    assert!(adapter.is_paused().unwrap());
    assert!(!second.path().join("flock.db").exists());
    drop(FlockStore::open(home.path()).unwrap());
    assert!(!second.path().join("flock.db").exists());
    adapter.set_paused(false).unwrap();
    drop(adapter);

    assert!(!FlockStore::open(home.path()).unwrap().is_paused().unwrap());
    assert_eq!(
        database_path_for_home(home.path()).unwrap(),
        second.path().join("flock.db")
    );
}
