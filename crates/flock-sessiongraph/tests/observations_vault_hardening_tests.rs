use std::path::{Path, PathBuf};

use flock_sessiongraph::{
    DiscoveredPayload, DiscoveredSession, IndexRequest, ParseLimits, ParsedEntry, ParsedSession,
    ScanOutcome, SessionGraphConfig, SessionGraphEngine, SessionGraphQuery, SessionSourceScanner,
    sync_vault,
    vault::{MemoryMetadata, MemoryNote, MemoryScope, MemoryType, MemoryVault},
};
use rusqlite::Connection;
use tempfile::tempdir;

struct Sessions(Vec<DiscoveredSession>);

impl SessionSourceScanner for Sessions {
    fn source_id(&self) -> &'static str {
        "fixture"
    }

    fn scan(&self, _: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.0.clone()
    }

    fn scan_with_health(&self, cfg: &SessionGraphConfig) -> ScanOutcome<DiscoveredSession> {
        ScanOutcome::from_parts(self.scan(cfg), vec![], Some(PathBuf::from("fixture")))
    }

    fn parse(&self, _: &DiscoveredSession, _: &ParseLimits) -> Result<ParsedSession, String> {
        unreachable!("preparsed sessions")
    }
}

fn session(id: &str, revision: i64, text: &str) -> DiscoveredSession {
    let path = format!("fixture/{id}");
    let entry = |seq, kind, text: &str| ParsedEntry {
        seq,
        time: revision * 100 + seq,
        turn: Some(1),
        kind,
        text: text.to_owned(),
        clipped: false,
    };
    DiscoveredSession {
        source: "fixture",
        source_path: path.clone(),
        session_dir: PathBuf::from("fixture"),
        file_path: PathBuf::from(path),
        workspace_fallback: String::new(),
        id_fallback: id.to_owned(),
        mtime: revision,
        size: text.len() as i64,
        payload: DiscoveredPayload::Preparsed(ParsedSession {
            id: id.to_owned(),
            cwd: format!("/work/{id}"),
            created_at: 1,
            last_at: revision * 100 + 3,
            title: None,
            parent_session: None,
            origin: None,
            agent_preset: None,
            turns: 1,
            entries: vec![
                entry(1, "user", text),
                entry(2, "tool_result", "error[E0308]: mismatch in src/plot.rs"),
                entry(3, "assistant", "Resolved the mismatch."),
            ],
        }),
    }
}

fn engine(path: &Path, sessions: Vec<DiscoveredSession>) -> SessionGraphEngine {
    SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(path),
        vec![Box::new(Sessions(sessions))],
    )
}

fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn hits(db: &Connection, table: &str, term: &str) -> i64 {
    db.query_row(
        &format!("SELECT count(*) FROM {table} WHERE {table} MATCH ?1"),
        [term],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn index_produces_searchable_observation_with_evidence() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let engine = engine(&path, vec![session("garden", 1, "Fix orchard layout")]);
    let report = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(report.added, 1);
    let db = Connection::open(&path).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM observations"), 1);
    assert_eq!(count(&db, "SELECT count(*) FROM observations_fts"), 1);
    let id: String = db
        .query_row(
            "SELECT o.id FROM observations o JOIN observations_fts f ON f.rowid=o.rowid
         WHERE observations_fts MATCH 'orchard' AND o.session_id='garden'
         AND o.source='fixture' AND o.workspace='/work/garden' AND o.obs_type='bugfix'
         AND o.title='Fix orchard layout' AND o.subtitle LIKE '%orchard%'
         AND o.narrative='Resolved the mismatch.' AND o.created_at_ms=103
         AND o.evidence_seq_start=1 AND o.evidence_seq_end=3
         AND json_extract(o.facts_json,'$[0]') LIKE '%mismatch%'
         AND json_extract(o.files_read_json,'$[0]')='src/plot.rs'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // Only the derived observation category contains this word.
    assert_eq!(hits(&db, "observations_fts", "bugfix"), 1);
    assert_eq!(hits(&db, "digest_fts", "bugfix"), 0);
    assert_eq!(hits(&db, "entry_fts", "bugfix"), 0);
    drop(db);
    let result = engine
        .query(SessionGraphQuery {
            operation: Some("memory_index".into()),
            query: Some("bugfix".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(result["level"], "L1");
    let observations = result["observations"].as_array().unwrap();
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0]["id"], id);
    assert_eq!(observations[0]["sessionId"], "garden");
    assert_eq!(observations[0]["type"], "bugfix");
}

type ObservationRow = (String, String, i64, i64, String, String);

fn observation_rows(path: &Path) -> Vec<ObservationRow> {
    let db = Connection::open(path).unwrap();
    db.prepare(
        "SELECT id, title, evidence_seq_start, evidence_seq_end, facts_json, files_read_json
        FROM observations ORDER BY id",
    )
    .unwrap()
    .query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

#[test]
fn updates_shrink_chunks_and_clean_up_replaced_and_removed_sessions() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let mut first = session("a", 1, "Fix clover");
    if let DiscoveredPayload::Preparsed(s) = &mut first.payload {
        s.entries[1].text = "c".repeat(6000);
        s.entries[2].text = "Cobalt restored".into();
    }
    let other = session("b", 1, "Add tulips");
    let initial = engine(&path, vec![first, other.clone()]);
    initial.index(IndexRequest::default()).unwrap();
    let before = observation_rows(&path);
    assert_eq!(before.len(), 4);
    let db = Connection::open(&path).unwrap();
    assert_eq!(hits(&db, "observations_fts", "cobalt"), 1);
    drop(db);
    let unchanged = initial.index(IndexRequest::default()).unwrap();
    assert_eq!((unchanged.skipped, unchanged.updated), (2, 0));
    assert_eq!(observation_rows(&path), before);

    let updated = engine(&path, vec![session("a", 2, "Add lavender"), other.clone()]);
    assert_eq!(updated.index(IndexRequest::default()).unwrap().updated, 1);
    let db = Connection::open(&path).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM observations"), 2);
    assert_eq!(count(&db, "SELECT count(*) FROM observations_fts"), 2);
    for term in ["clover", "cobalt"] {
        assert_eq!(hits(&db, "observations_fts", term), 0);
    }
    assert_eq!(hits(&db, "observations_fts", "lavender"), 1);
    assert_eq!(hits(&db, "observations_fts", "tulips"), 1);
    drop(db);

    let mut replacement = session("c", 3, "Inspect juniper");
    replacement.source_path = "fixture/a".into();
    let changed = engine(&path, vec![replacement, other]);
    changed.index(IndexRequest::default()).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM observations WHERE session_id='a'"
        ),
        0
    );
    assert_eq!(hits(&db, "observations_fts", "lavender"), 0);
    assert_eq!(hits(&db, "observations_fts", "juniper"), 1);
    drop(db);

    let removed = engine(&path, vec![session("b", 1, "Add tulips")]);
    assert_eq!(removed.index(IndexRequest::default()).unwrap().removed, 1);
    let db = Connection::open(&path).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM observations"), 1);
    assert_eq!(hits(&db, "observations_fts", "juniper"), 0);
    assert_eq!(hits(&db, "observations_fts", "tulips"), 1);
}

#[test]
fn rejected_observation_rolls_back_the_whole_incremental_write() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    engine(&path, vec![session("a", 1, "Fix clover")])
        .index(IndexRequest::default())
        .unwrap();
    let before = observation_rows(&path);
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_observation BEFORE INSERT ON observations
         BEGIN SELECT RAISE(ABORT, 'observation rejected'); END;",
        )
        .unwrap();
    let updated = engine(&path, vec![session("a", 2, "Add lavender")]);
    let err = updated.index(IndexRequest::default()).unwrap_err();
    assert!(err.to_string().contains("observation rejected"), "{err}");
    assert_eq!(observation_rows(&path), before);
    let db = Connection::open(&path).unwrap();
    assert_eq!(count(&db, "SELECT source_mtime FROM session"), 1);
    for table in ["entry_fts", "digest_fts", "observations_fts"] {
        assert_eq!(hits(&db, table, "clover"), 1);
        assert_eq!(hits(&db, table, "lavender"), 0);
    }
}

#[test]
fn scoped_force_preserves_other_observations_and_their_fts() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let first = engine(
        &path,
        vec![session("a", 1, "Fix clover"), session("b", 1, "Add tulips")],
    );
    first.index(IndexRequest::default()).unwrap();
    let before = observation_rows(&path);
    engine(
        &path,
        vec![
            session("a", 2, "Add lavender"),
            session("b", 2, "Add poppies"),
        ],
    )
    .index(IndexRequest {
        force: true,
        workspace_filter: Some("/work/a".into()),
        ..Default::default()
    })
    .unwrap();
    let after = observation_rows(&path);
    assert_eq!(after.len(), 2);
    assert_eq!(before[1], after[1]);
    let db = Connection::open(&path).unwrap();
    assert_eq!(hits(&db, "observations_fts", "tulips"), 1);
    assert_eq!(hits(&db, "observations_fts", "poppies"), 0);
    assert_eq!(hits(&db, "observations_fts", "lavender"), 1);
}

#[test]
fn old_v7_backfills_once_and_does_not_revive_pruned_observations() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let mut item = session("a", 1, "Fix clover");
    if let DiscoveredPayload::Preparsed(s) = &mut item.payload {
        s.last_at = 300;
    }
    let engine = engine(&path, vec![item]);
    engine.index(IndexRequest::default()).unwrap();
    let before = observation_rows(&path);
    assert_eq!(before.len(), 1);
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "DELETE FROM observations;
         DELETE FROM meta WHERE key='observations_backfilled_v1';",
        )
        .unwrap();
    assert_eq!(engine.index(IndexRequest::default()).unwrap().skipped, 1);
    assert_eq!(observation_rows(&path), before);
    let db = Connection::open(&path).unwrap();
    assert_eq!(hits(&db, "observations_fts", "bugfix"), 1);
    assert_eq!(count(&db, "SELECT created_at_ms FROM observations"), 103);
    drop(db);
    assert_eq!(
        flock_sessiongraph::prune_older_than(&path, 200)
            .unwrap()
            .observations,
        1
    );
    engine.index(IndexRequest::default()).unwrap();
    assert!(observation_rows(&path).is_empty());
    let db = Connection::open(&path).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM session_digest"), 1);
    assert_eq!(hits(&db, "observations_fts", "clover"), 0);
}

#[test]
fn missing_digests_regenerate_observations_across_batches() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let engine = engine(
        &path,
        (0..65)
            .map(|i| session(&format!("s{i}"), 1, "Fix clover"))
            .collect(),
    );
    engine.index(IndexRequest::default()).unwrap();
    let before = observation_rows(&path);
    assert_eq!(before.len(), 65);
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            // One existing observation must survive a digest-only repair.
            "DELETE FROM digest_fts; DELETE FROM session_digest;
             DELETE FROM observations WHERE session_id != 's0';",
        )
        .unwrap();
    assert_eq!(engine.index(IndexRequest::default()).unwrap().skipped, 65);
    assert_eq!(observation_rows(&path), before);
    let db = Connection::open(&path).unwrap();
    for table in ["digest_fts", "observations_fts"] {
        assert_eq!(hits(&db, table, "clover"), 65);
    }
}

#[derive(Clone, Default)]
struct Warnings(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl tracing::Subscriber for Warnings {
    fn enabled(&self, meta: &tracing::Metadata<'_>) -> bool {
        *meta.level() == tracing::Level::WARN
    }
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = String::new();
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                fields.push_str(&format!("{}={value:?} ", field.name()));
            },
        );
        self.0.lock().unwrap().push(fields);
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn note(vault: &MemoryVault, id: &str, key: Option<&str>, body: &str) -> MemoryNote {
    let scope = if key.is_some() {
        MemoryScope::Workspace
    } else {
        MemoryScope::Global
    };
    let metadata = MemoryMetadata::new(id, "Garden", scope, key, MemoryType::Project, 1);
    vault.save(&metadata, body, None).unwrap()
}

// Probe the volume hosting this fixture, including case-sensitive APFS volumes.
fn case_sensitive(vault: &MemoryVault) -> bool {
    let probe = vault.root().join("CaseProbe");
    std::fs::write(&probe, b"").unwrap();
    let sensitive = !vault.root().join("caseprobe").try_exists().unwrap();
    std::fs::remove_file(probe).unwrap();
    if !sensitive {
        eprintln!("SKIP double-file case fixture on case-insensitive volume");
    }
    sensitive
}

#[test]
fn case_collision_sync_and_rebuild_keep_the_first_path_then_promote_the_next() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let vault = MemoryVault::new(dir.path().join("memory")).unwrap();
    if !case_sensitive(&vault) {
        return;
    }
    // Reverse creation order to distinguish path order from directory iteration.
    let lower = note(&vault, "foo", None, "cinnamon");
    let upper = note(&vault, "Foo", None, "peppermint");
    note(&vault, "other", None, "marjoram");
    let warnings = Warnings::default();
    tracing::subscriber::with_default(warnings.clone(), || sync_vault(&path, vault.root()))
        .unwrap();
    let logs = warnings.0.lock().unwrap().join(" ");
    for part in ["kept_path", "skipped_path", "Foo.md", "foo.md", "case"] {
        assert!(logs.contains(part), "{logs}");
    }
    assert!(!logs.contains("cinnamon") && !logs.contains("peppermint"));
    let engine = engine(&path, vec![]);
    let verify = || {
        let db = Connection::open(&path).unwrap();
        assert_eq!(count(&db, "SELECT count(*) FROM memory_notes"), 2);
        assert_eq!(hits(&db, "memory_notes_fts", "peppermint"), 1);
        assert_eq!(hits(&db, "memory_notes_fts", "cinnamon"), 0);
        assert_eq!(hits(&db, "memory_notes_fts", "marjoram"), 1);
        db.query_row(
            "SELECT id,etag_sha256 FROM memory_notes WHERE rel_path='global/project/Foo.md'",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .unwrap()
    };
    let original = verify();
    assert_eq!(original.1, upper.etag);
    sync_vault(&path, vault.root()).unwrap();
    assert_eq!(verify(), original);
    for force in [false, true] {
        let report = engine
            .index_with_vault(
                IndexRequest {
                    force,
                    ..Default::default()
                },
                Some(vault.root()),
                |_| {},
            )
            .unwrap();
        assert!(report.failed.is_empty());
        assert_eq!(verify(), original);
    }
    std::fs::remove_file(upper.path).unwrap();
    sync_vault(&path, vault.root()).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(hits(&db, "memory_notes_fts", "cinnamon"), 1);
    assert_eq!(hits(&db, "memory_notes_fts", "peppermint"), 0);
    assert_eq!(hits(&db, "memory_notes_fts", "marjoram"), 1);
    assert_eq!(
        db.query_row(
            "SELECT etag_sha256 FROM memory_notes WHERE id=?1 AND rel_path='global/project/foo.md'",
            [original.0],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        lower.etag
    );
}

#[test]
fn case_collision_in_scope_key_keeps_the_first_directory() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let vault = MemoryVault::new(dir.path().join("memory")).unwrap();
    if !case_sensitive(&vault) {
        return;
    }
    note(&vault, "plant", Some("repo"), "cinnamon");
    note(&vault, "plant", Some("Repo"), "peppermint");
    sync_vault(&path, vault.root()).unwrap();
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM memory_notes WHERE scope_key='Repo'"
        ),
        1
    );
    assert_eq!(hits(&db, "memory_notes_fts", "cinnamon"), 0);
    assert_eq!(hits(&db, "memory_notes_fts", "peppermint"), 1);
}

#[test]
fn case_collision_skipped_file_edit_aborts_publication() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let vault = MemoryVault::new(dir.path().join("memory")).unwrap();
    if !case_sensitive(&vault) {
        return;
    }
    let lower = note(&vault, "foo", None, "cinnamon");
    note(&vault, "Foo", None, "peppermint");
    sync_vault(&path, vault.root()).unwrap();
    let engine = engine(&path, vec![session("a", 1, "Add lavender")]);
    let result = engine.index_with_vault(IndexRequest::default(), Some(vault.root()), |progress| {
        if progress.phase == "writing" && progress.current_session_id.is_some() {
            let content = std::fs::read_to_string(&lower.path).unwrap();
            std::fs::write(&lower.path, content.replace("cinnamon", "cardamom")).unwrap();
        }
    });
    assert!(result.unwrap_err().to_string().contains("vault changed"));
    let db = Connection::open(&path).unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM session"), 0);
    assert_eq!(hits(&db, "memory_notes_fts", "peppermint"), 1);
}

#[test]
fn different_types_and_malformed_notes_still_fail_closed() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sg.db");
    let vault = MemoryVault::new(dir.path().join("memory")).unwrap();
    let first = note(&vault, "garden", None, "original");
    sync_vault(&path, vault.root()).unwrap();
    let mut other = first.metadata.clone();
    other.memory_type = MemoryType::User;
    let duplicate = vault.save(&other, "other", None).unwrap();
    assert!(
        sync_vault(&path, vault.root())
            .unwrap_err()
            .contains("duplicate scoped vault note id")
    );
    std::fs::remove_file(duplicate.path).unwrap();
    if case_sensitive(&vault) {
        note(&vault, "Garden", None, "cinnamon");
    }
    let damaged = note(&vault, "damaged", None, "mint");
    std::fs::write(damaged.path, "malformed frontmatter").unwrap();
    assert!(sync_vault(&path, vault.root()).is_err());
    let report = engine(&path, vec![])
        .index_with_vault(IndexRequest::default(), Some(vault.root()), |_| {})
        .unwrap();
    assert_eq!(report.failed.len(), 1);
    let db = Connection::open(&path).unwrap();
    assert_eq!(hits(&db, "memory_notes_fts", "original"), 1);
}
