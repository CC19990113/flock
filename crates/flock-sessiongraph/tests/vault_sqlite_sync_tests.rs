use std::{fs, path::PathBuf};

use flock_sessiongraph::{
    IndexReport, IndexRequest, SCHEMA_VERSION, SessionGraphConfig, SessionGraphEngine, sync_vault,
    vault::{MemoryMetadata, MemoryNote, MemoryScope, MemoryType, MemoryVault, encode_note},
};
use rusqlite::Connection;
use tempfile::TempDir;

struct Fixture {
    home: TempDir,
    vault: MemoryVault,
    path: PathBuf,
    engine: SessionGraphEngine,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("sessiongraph.db");
        let vault = MemoryVault::new(home.path().join("memory")).unwrap();
        let mut cfg = SessionGraphConfig::isolated(&path);
        cfg.memory_root = Some(vault.root().to_owned());
        cfg.flock_db_path = Some(home.path().join("flock.db"));
        let engine = SessionGraphEngine::with_scanners(cfg, vec![]);
        Self {
            home,
            vault,
            path,
            engine,
        }
    }

    fn add(&self, id: &str, scope: MemoryScope, key: Option<&str>, body: &str) -> MemoryNote {
        let mut m = MemoryMetadata::new(id, "主题", scope, key, MemoryType::Project, 42);
        m.source_refs.push("session-one".into());
        m.tags.push("标记".into());
        self.vault.save(&m, body, None).unwrap()
    }

    fn db(&self) -> Connection {
        assert!(self.path.is_file());
        Connection::open(&self.path).unwrap()
    }

    fn sync(&self) {
        sync_vault(&self.path, self.vault.root()).unwrap();
    }

    fn index(&self, force: bool) -> IndexReport {
        self.engine
            .index(IndexRequest {
                force,
                ..Default::default()
            })
            .unwrap()
    }

    fn count(&self) -> i64 {
        self.db()
            .query_row("SELECT count(*) FROM memory_notes", [], |r| r.get(0))
            .unwrap()
    }

    fn hits(&self, word: &str) -> i64 {
        self.db()
            .query_row(
                "SELECT count(*) FROM memory_notes_fts WHERE memory_notes_fts MATCH ?1",
                [word],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn scalar(&self, sql: &str) -> String {
        self.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

#[test]
fn same_id_in_all_scopes_and_distinct_keys_has_stable_readable_ids() {
    let f = Fixture::new();
    for (scope, key) in [
        (MemoryScope::Global, None),
        (MemoryScope::Shared, None),
        (MemoryScope::Agent, Some("repo")),
        (MemoryScope::Workspace, Some("repo")),
        (MemoryScope::Workspace, Some("团队")),
    ] {
        f.add("same", scope, key, "同步 测试");
    }
    assert!(f.index(false).failed.is_empty());
    assert_eq!(SCHEMA_VERSION, 7);
    assert_eq!(f.count(), 5);
    assert_eq!(f.hits("同步"), 5);
    let ids = "SELECT group_concat(id) FROM (SELECT id FROM memory_notes ORDER BY id)";
    let before = f.scalar(ids);
    assert!(before.contains("/workspace/团队/same"));
    assert!(before.contains("/global//same"));
    assert_eq!(
        f.scalar("SELECT rel_path FROM memory_notes WHERE scope='agent'"),
        "agents/repo/project/same.md"
    );
    assert_eq!(
        f.scalar("SELECT source_sessions_json FROM memory_notes LIMIT 1"),
        r#"["session-one"]"#
    );
    assert!(f.index(true).failed.is_empty());
    assert_eq!(f.scalar(ids), before);
    assert_eq!(f.hits("同步"), 5);
}

#[test]
fn edit_move_and_delete_update_contentless_fts_and_etag() {
    let f = Fixture::new();
    let first = f.add("entry", MemoryScope::Global, None, "旧词 obsolete");
    f.sync();
    let id = f.scalar("SELECT id FROM memory_notes");
    assert_eq!(f.hits("旧词"), 1);
    assert_eq!(f.hits("obsolete"), 1);
    let edited = f
        .vault
        .save(&first.metadata, "新词 replacement", Some(&first.etag))
        .unwrap();
    f.sync();
    assert_eq!(f.scalar("SELECT id FROM memory_notes"), id);
    assert_ne!(first.etag, edited.etag);
    assert_eq!(
        f.scalar("SELECT etag_sha256 FROM memory_notes"),
        edited.etag
    );
    assert_eq!(f.hits("旧词") + f.hits("obsolete"), 0);
    assert_eq!(f.hits("新词"), 1);
    assert_eq!(f.hits("replacement"), 1);
    f.vault
        .delete(
            MemoryScope::Global,
            None,
            MemoryType::Project,
            "entry",
            Some(&edited.etag),
        )
        .unwrap();
    f.add("entry", MemoryScope::Shared, None, "moved");
    f.sync();
    assert_eq!(f.count(), 1);
    assert_ne!(f.scalar("SELECT id FROM memory_notes"), id);
    assert_eq!(f.hits("replacement"), 0);
    f.vault
        .delete(
            MemoryScope::Shared,
            None,
            MemoryType::Project,
            "entry",
            None,
        )
        .unwrap();
    f.sync();
    assert_eq!(f.count(), 0);
    assert_eq!(f.hits("moved"), 0);
}

#[test]
fn unchanged_etag_even_after_crlf_conversion_causes_no_note_writes() {
    let f = Fixture::new();
    let note = f.add("same", MemoryScope::Global, None, "first\nsecond");
    f.sync();
    let db = f.db();
    for action in ["INSERT", "UPDATE", "DELETE"] {
        db.execute_batch(&format!(
            "CREATE TRIGGER reject_{action} BEFORE {action} ON memory_notes
             BEGIN SELECT RAISE(ABORT, 'unexpected note write'); END;"
        ))
        .unwrap();
    }
    let text = fs::read_to_string(&note.path).unwrap();
    fs::write(&note.path, text.replace('\n', "\r\n")).unwrap();
    let version = || {
        db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    f.sync();
    assert_eq!(version(), before);
    drop(db);
    assert!(f.index(false).failed.is_empty());
    assert_eq!(f.scalar("SELECT etag_sha256 FROM memory_notes"), note.etag);
}

#[test]
fn real_consolidation_reconciles_deletions_preview_leaves_disk_and_db_untouched() {
    let f = Fixture::new();
    let a = f.add("first", MemoryScope::Global, None, "matching");
    let b = f.add("second", MemoryScope::Global, None, "matching");
    f.sync();
    let snapshot = || {
        [
            &f.path,
            &a.path,
            &b.path,
            &f.vault.root().join("global/MEMORY.md"),
        ]
        .map(|p| {
            (
                fs::metadata(p).unwrap().modified().unwrap(),
                fs::read(p).unwrap(),
            )
        })
    };
    let before = snapshot();
    let report = f
        .vault
        .consolidate(MemoryScope::Global, None, true)
        .unwrap();
    assert_eq!(report.duplicate_groups, 1);
    assert_eq!(before, snapshot());
    assert_eq!(f.count(), 2);
    assert_eq!(
        f.vault
            .consolidate(MemoryScope::Global, None, false)
            .unwrap()
            .removed,
        1
    );
    f.sync();
    assert_eq!(f.count(), 1);
    assert_eq!(f.hits("matching"), 1);
}

#[test]
fn rebuild_recovers_missing_and_stale_rows_and_preserves_other_owners() {
    let f = Fixture::new();
    let a = f.add("one", MemoryScope::Shared, None, "original");
    f.add("two", MemoryScope::Global, None, "restored");
    f.sync();
    let other = MemoryVault::new(f.home.path().join("other")).unwrap();
    other.save(&a.metadata, "neighbor", None).unwrap();
    sync_vault(&f.path, other.root()).unwrap();
    f.db().execute_batch(
        "UPDATE memory_notes SET body='stale' WHERE body='original';
         DELETE FROM memory_notes WHERE body='restored';
         INSERT INTO memory_notes(id,scope,scope_key,note_type,body,rel_path,etag_sha256,updated_at_ms)
          SELECT id || '-foreign',scope,scope_key,note_type,'manual',rel_path,etag_sha256,0
          FROM memory_notes WHERE body='stale';"
    ).unwrap();
    assert!(f.index(true).failed.is_empty());
    assert_eq!(f.count(), 4);
    for word in ["original", "restored", "manual", "neighbor"] {
        assert_eq!(f.hits(word), 1);
    }
    fs::remove_file(a.path).unwrap();
    assert!(f.index(true).failed.is_empty());
    assert_eq!(f.count(), 3);
    assert_eq!(f.hits("original"), 0);
    assert_eq!(f.hits("manual") + f.hits("neighbor"), 2);
    other
        .delete(MemoryScope::Shared, None, MemoryType::Project, "one", None)
        .unwrap();
    sync_vault(&f.path, other.root()).unwrap();
    assert_eq!(f.count(), 2);
    assert_eq!(f.hits("manual"), 1);
}

#[test]
fn incomplete_scans_never_authorize_deletes_even_on_force() {
    let f = Fixture::new();
    let a = f.add("lost", MemoryScope::Global, None, "retain");
    let b = f.add("broken", MemoryScope::Agent, Some("worker"), "intact");
    let good = fs::read(&b.path).unwrap();
    f.sync();
    fs::remove_file(a.path).unwrap();
    for bytes in [
        b"---\ninvalid\n---".to_vec(),
        [good.as_slice(), &[0xff]].concat(),
    ] {
        fs::write(&b.path, bytes).unwrap();
        assert!(sync_vault(&f.path, f.vault.root()).is_err());
        for force in [false, true] {
            assert_eq!(f.index(force).failed.len(), 1);
            assert_eq!(f.count(), 2);
            assert_eq!(f.hits("retain") + f.hits("intact"), 2);
        }
    }
    fs::remove_file(&b.path).unwrap();
    fs::create_dir(&b.path).unwrap();
    assert_eq!(f.index(true).failed.len(), 1);
    assert_eq!(f.count(), 2);
    fs::remove_dir(&b.path).unwrap();
    fs::write(&b.path, good).unwrap();
    assert!(f.index(false).failed.is_empty());
    assert_eq!(f.count(), 1);
    assert_eq!(f.hits("retain"), 0);
}

#[test]
fn missing_vault_is_not_recreated_or_treated_as_empty() {
    let f = Fixture::new();
    f.add("note", MemoryScope::Global, None, "retained");
    f.sync();
    fs::rename(f.vault.root(), f.home.path().join("offline")).unwrap();
    f.index(true);
    assert!(!f.vault.root().exists());
    assert_eq!(f.hits("retained"), 1);
}

#[test]
fn imported_notes_beyond_the_header_limit_are_scanned_and_validated() {
    let f = Fixture::new();
    let mut note = f.add("zzz", MemoryScope::Global, None, "last");
    f.sync();
    for i in 0..200 {
        note.metadata.id = format!("extra{i}");
        fs::write(
            note.path.with_file_name(format!("extra{i}.md")),
            encode_note(&note.metadata, "imported").unwrap(),
        )
        .unwrap();
    }
    f.sync();
    assert_eq!(f.count(), 201);
    assert_eq!(f.hits("last"), 1);
    fs::remove_file(note.path.with_file_name("extra0.md")).unwrap();
    fs::write(note.path, "missing frontmatter").unwrap();
    assert!(sync_vault(&f.path, f.vault.root()).is_err());
    assert_eq!(f.count(), 201);
}

#[test]
fn unowned_exact_id_conflict_rolls_back_without_overwrite() {
    let f = Fixture::new();
    let note = f.add("collision", MemoryScope::Global, None, "original");
    f.sync();
    f.db()
        .execute_batch(
            "DELETE FROM meta WHERE key IN (SELECT id FROM memory_notes);
         UPDATE memory_notes SET body='manual';",
        )
        .unwrap();
    f.vault.save(&note.metadata, "changed", None).unwrap();
    assert!(
        sync_vault(&f.path, f.vault.root())
            .unwrap_err()
            .contains("unowned")
    );
    assert!(
        f.engine
            .index(IndexRequest {
                force: true,
                ..Default::default()
            })
            .is_err()
    );
    assert_eq!(f.hits("manual"), 1);
    assert_eq!(f.hits("changed"), 0);
    fs::remove_file(note.path).unwrap();
    f.sync();
    assert_eq!(f.hits("manual"), 1);
}

#[test]
fn failed_delete_rolls_back_upsert_fts_and_ownership_then_index_repairs() {
    let f = Fixture::new();
    let note = f.add("before", MemoryScope::Global, None, "beforeword");
    f.sync();
    fs::remove_file(note.path).unwrap();
    f.add("after", MemoryScope::Shared, None, "afterword");
    f.db()
        .execute_batch(
            "CREATE TRIGGER stop_delete BEFORE DELETE ON memory_notes
         BEGIN SELECT RAISE(ABORT, 'forced rollback'); END;",
        )
        .unwrap();
    assert!(
        sync_vault(&f.path, f.vault.root())
            .unwrap_err()
            .contains("forced rollback")
    );
    assert_eq!(f.hits("beforeword"), 1);
    assert_eq!(f.hits("afterword"), 0);
    assert_eq!(
        f.scalar("SELECT key FROM meta WHERE key GLOB 'vault:v1:*'"),
        f.scalar("SELECT id FROM memory_notes")
    );
    f.db().execute_batch("DROP TRIGGER stop_delete").unwrap();
    assert!(f.index(false).failed.is_empty());
    assert_eq!(f.hits("beforeword"), 0);
    assert_eq!(f.hits("afterword"), 1);
}

#[test]
fn blocked_scope_key_is_not_evidence_of_removal() {
    let f = Fixture::new();
    f.add("one", MemoryScope::Workspace, Some("repo"), "retained");
    f.sync();
    let key = f.vault.root().join("workspaces/repo");
    fs::rename(&key, f.home.path().join("saved-repo")).unwrap();
    fs::write(&key, "blocked").unwrap();
    assert!(sync_vault(&f.path, f.vault.root()).is_err());
    assert_eq!(f.index(true).failed.len(), 1);
    assert_eq!(f.hits("retained"), 1);
}

#[cfg(windows)]
#[test]
fn windows_root_aliases_share_one_source() {
    let f = Fixture::new();
    f.add("alias", MemoryScope::Global, None, "canonical");
    f.sync();
    let id = f.scalar("SELECT id FROM memory_notes");
    let plain = f.home.path().join("memory");
    let plain = plain.to_str().unwrap().trim_start_matches(r"\\?\");
    let verbatim = f.vault.root().to_str().unwrap();
    assert!(verbatim.starts_with(r"\\?\"));
    for alias in [
        plain.to_ascii_uppercase(),
        plain.replace('\\', "/"),
        format!(r"{plain}\"),
        verbatim.to_owned(),
        format!(r"{verbatim}\"),
    ] {
        sync_vault(&f.path, std::path::Path::new(&alias)).unwrap();
        assert_eq!(f.count(), 1, "{alias}");
        assert_eq!(f.scalar("SELECT id FROM memory_notes"), id);
    }
}

#[test]
fn literal_percent_sequences_never_decode_into_key_separators() {
    let f = Fixture::new();
    for (key, id) in [("a%2Fb", "c"), ("a", "b%2Fc"), ("a%252Fb", "c")] {
        f.add(id, MemoryScope::Workspace, Some(key), "literal");
    }
    for (key, id) in [("a/b", "c"), ("a", "b/c"), ("a", r"b\c")] {
        assert!(
            f.vault
                .note_path(MemoryScope::Workspace, Some(key), MemoryType::Project, id)
                .is_err()
        );
    }
    f.sync();
    assert_eq!(f.count(), 3);
    assert!(f.index(true).failed.is_empty());
    assert_eq!(f.hits("literal"), 3);
}

#[test]
fn corrupt_ownership_markers_cannot_authorize_removal_or_replacement() {
    let f = Fixture::new();
    let a = f.add("one", MemoryScope::Global, None, "keepone");
    let b = f.add("two", MemoryScope::Shared, None, "keeptwo");
    f.sync();
    f.db()
        .execute_batch(
            "UPDATE meta SET value='damaged' WHERE key IN (SELECT id FROM memory_notes);
         UPDATE memory_notes SET etag_sha256='damaged' WHERE scope='shared';",
        )
        .unwrap();
    assert!(sync_vault(&f.path, f.vault.root()).is_err());
    fs::remove_file(a.path).unwrap();
    fs::remove_file(b.path).unwrap();
    f.sync();
    assert_eq!(f.count(), 2);
    assert!(f.index(true).failed.is_empty());
    assert_eq!(f.hits("keepone") + f.hits("keeptwo"), 2);
}

#[test]
fn active_vault_writer_does_not_block_sync_or_authorize_deletion() {
    let f = Fixture::new();
    let note = f.add("locked", MemoryScope::Global, None, "retained");
    f.sync();
    let guard = f.vault.lock_writes().unwrap();
    fs::remove_file(note.path).unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let fixture = &f;
        scope.spawn(move || {
            let sync_failed = sync_vault(&fixture.path, fixture.vault.root()).is_err();
            let failed = fixture.index(true).failed.len();
            send.send((sync_failed, failed)).unwrap();
        });
        let result = recv.recv_timeout(std::time::Duration::from_secs(10));
        drop(guard);
        assert_eq!(result.unwrap(), (true, 1));
    });
    assert_eq!(f.hits("retained"), 1);
    f.sync();
    assert_eq!(f.count(), 0);
}
