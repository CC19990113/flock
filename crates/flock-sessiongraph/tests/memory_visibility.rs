use flock_sessiongraph::{
    SessionGraphQuery, memory_index, sync_vault,
    vault::{MemoryMetadata, MemoryScope, MemoryType, MemoryVault},
};
use rusqlite::Connection;

#[test]
fn vault_index_finds_a_chinese_word_inside_a_sentence() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sessiongraph.db");
    let vault = MemoryVault::new(dir.path().join("memory")).unwrap();
    let meta = MemoryMetadata::new(
        "db",
        "Storage",
        MemoryScope::Workspace,
        Some("app"),
        MemoryType::Project,
        1234,
    );
    vault.save(&meta, "项目数据库统一用 SQLite", None).unwrap();
    sync_vault(&db, vault.root()).unwrap();
    let conn = Connection::open(db).unwrap();
    let search = |q: &str, ws: &str| {
        memory_index(
            &conn,
            &SessionGraphQuery {
                query: Some(q.into()),
                workspace: Some(ws.into()),
                ..Default::default()
            },
        )
        .unwrap()["memoryNotes"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(search("SQLite", "app"), 1);
    assert_eq!(search("数据库", "app"), 1);
    assert_eq!(search("数据库", "other"), 0);
    assert_eq!(search("数据库 SQLite", "app"), 1);
    assert_eq!(search("数据库 mysql", "app"), 0);
}
#[test]
fn draft_replaces_published_projection_and_deleted_files_stop_matching_before_sync() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("sessiongraph.db");
    let vault = MemoryVault::new(dir.path().join("memory")).unwrap();
    let mut meta = MemoryMetadata::new(
        "db",
        "Storage",
        MemoryScope::Workspace,
        Some("app"),
        MemoryType::Project,
        1234,
    );
    let save = |m: &MemoryMetadata| {
        vault.save(m, "orchard", None).unwrap();
        sync_vault(&db, vault.root()).unwrap()
    };
    save(&meta);
    let conn = Connection::open(&db).unwrap();
    let count = || {
        memory_index(
            &conn,
            &SessionGraphQuery {
                query: Some("orchard".into()),
                ..Default::default()
            },
        )
        .unwrap()["memoryNotes"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(count(), 1);
    meta.draft = true;
    save(&meta);
    let index = vault.root().join("workspaces/app/MEMORY.md");
    assert!(!std::fs::read_to_string(index).unwrap().contains("db.md"));
    assert_eq!(
        conn.query_row(
            "select count(*) from memory_notes_fts where memory_notes_fts match 'orchard'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(count(), 0);
    meta.draft = false;
    save(&meta);
    assert_eq!(count(), 1);
    std::fs::remove_file(vault.root().join("workspaces/app/project/db.md")).unwrap();
    assert_eq!(count(), 0);
}
