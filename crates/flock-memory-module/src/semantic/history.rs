//! Optional, resumable inference for selected workspaces or all valid historical digests.
//! The SessionGraph database remains read-only. A digest ID can be reused on rebuild.
use super::*;
use rusqlite::OptionalExtension;
use std::{
    collections::BTreeSet,
    sync::{LazyLock, Mutex},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryWorkspacesMode {
    #[default]
    Selected,
    All,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryProgress {
    pub enabled: bool,
    pub workspaces_mode: HistoryWorkspacesMode,
    pub workspaces: Vec<String>,
    pub total: usize,
    pub embedded: usize,
    pub pending: usize,
    pub running: bool,
}

// Count concurrent passes per Vault, including failures and cancelled futures.
static ACTIVE: LazyLock<Mutex<HashMap<PathBuf, usize>>> = LazyLock::new(Mutex::default);
struct Pass(PathBuf);

impl Pass {
    fn start(root: &Path) -> Self {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        *active.entry(root.to_owned()).or_default() += 1;
        Self(root.to_owned())
    }
}
impl Drop for Pass {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = active.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                active.remove(&self.0);
            }
        }
    }
}

pub(super) fn valid_workspace(workspace: &str) -> bool {
    !workspace.ends_with(['/', '\\']) && flock_sessiongraph::vault::project_id(workspace).is_some()
}

impl Config {
    pub(crate) fn history_enabled(&self) -> bool {
        self.all_history_workspaces || !self.history_workspaces.is_empty()
    }

    pub(super) fn history_generation(&self, generation: &str) -> String {
        // Preserve the existing selected-mode cache. All mode is independent of
        // today's workspace inventory so deleted partitions can still be swept.
        let key = if self.all_history_workspaces {
            json!(["history-v1", generation, "all"])
        } else {
            json!(["history-v1", generation, self.history_workspaces])
        };
        fingerprint(&key.to_string())
    }
}

pub fn history_progress(store: &VaultStore) -> HistoryProgress {
    let Ok(Some(cfg)) = Config::load(store.root()) else {
        return HistoryProgress::default();
    };
    counts(store, &cfg, &cfg.progress_generation(), cfg.dimensions)
}

pub fn history_progress_with_backend(
    store: &VaultStore,
    backend: &dyn VectorBackend,
) -> HistoryProgress {
    let Ok(Some(cfg)) = Config::load(store.root()) else {
        return HistoryProgress::default();
    };
    counts(store, &cfg, &backend.generation_key(), backend.dimensions())
}

pub(super) fn counts(store: &VaultStore, cfg: &Config, generation: &str, dimensions: usize) -> HistoryProgress {
    let mut progress = HistoryProgress {
        enabled: cfg.history_enabled(),
        workspaces_mode: if cfg.all_history_workspaces {
            HistoryWorkspacesMode::All
        } else {
            HistoryWorkspacesMode::Selected
        },
        workspaces: cfg.history_workspaces.clone(),
        ..HistoryProgress::default()
    };
    let running = || {
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(store.root())
    };
    progress.running = running();
    if !progress.enabled {
        return progress;
    }
    let Some(index) = store
        .index_path()
        .and_then(|p| flock_sessiongraph::query::open_index(p).ok())
    else {
        return progress;
    };
    let known = known_vectors(store.root(), &cfg.history_generation(generation), Some(dimensions)).unwrap_or_default();
    let scan = || -> rusqlite::Result<_> {
        let mut stmt = index.prepare(
            "SELECT id,workspace,digest_text FROM session_digest
             WHERE ?1 OR workspace IN (SELECT value FROM json_each(?2))",
        )?;
        let mut rows = stmt.query(params![
            cfg.all_history_workspaces,
            json!(cfg.history_workspaces).to_string()
        ])?;
        let mut workspaces = BTreeSet::new();
        let (mut total, mut embedded) = (0, 0);
        while let Some(r) = rows.next()? {
            let workspace: String = r.get(1)?;
            if cfg.all_history_workspaces && !workspaces.contains(&workspace) {
                if !valid_workspace(&workspace) {
                    continue;
                }
                workspaces.insert(workspace.clone());
            }
            let raw: String = r.get(2)?;
            if raw.trim().is_empty() || scan_for_secrets(&raw) {
                continue;
            }
            total += 1;
            let id: i64 = r.get(0)?;
            if known
                .get(&digest_key(&workspace, id))
                .is_some_and(|tag| *tag == fingerprint(&raw))
            {
                embedded += 1;
            }
        }
        Ok((workspaces, total, embedded))
    };
    if let Ok((workspaces, total, embedded)) = scan() {
        if cfg.all_history_workspaces {
            progress.workspaces = workspaces.into_iter().collect();
        }
        progress.total = total;
        progress.embedded = embedded;
        progress.pending = total - embedded;
    }
    progress.running = running();
    progress
}

fn digest_key(workspace: &str, id: i64) -> String {
    format!("{}:{id}", partition(workspace))
}
fn partition(workspace: &str) -> String {
    blake3::hash(workspace.as_bytes()).to_hex().to_string()
}

pub(super) fn has_current_vectors(
    cache: &Connection, store: &VaultStore, generation: &str, workspace: &str, dimensions: usize,
) -> bool {
    let Some(index) = store.index_path().and_then(|p| flock_sessiongraph::query::open_index(p).ok())
    else { return false };
    let probe = || -> rusqlite::Result<bool> {
        let mut stmt = usable_vectors(cache,
            "SELECT note_key,etag FROM usable WHERE generation=?2 AND note_key GLOB ?3",
        )?;
        let mut rows = stmt.query(params![dimensions, generation, format!("{}:*", partition(workspace))])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if let Some(id) = key.split_once(':').and_then(|(_, id)| id.parse().ok())
                && current(&index, workspace, id, &row.get::<_, String>(1)?)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    };
    probe().unwrap_or(false)
}
fn fingerprint(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}
fn current(db: &Connection, workspace: &str, id: i64, tag: &str) -> rusqlite::Result<bool> {
    db.prepare_cached("SELECT digest_text FROM session_digest WHERE workspace=?1 AND id=?2")?
        .query_row(params![workspace, id], |r| {
            Ok(fingerprint(&r.get::<_, String>(0)?) == tag)
        })
        .optional()
        .map(|v| v.unwrap_or(false))
}
struct Digest {
    id: i64,
    workspace: String,
    key: String,
    tag: String,
    text: String,
}
#[derive(Default)]
struct Batch {
    items: Vec<Digest>,
    cursor: Option<(i64, i64)>,
}

// Removed digests are absent from the backfill scan. Walk the cache independently
// in bounded pages, and never hold a cache write lock while reading SessionGraph.
fn prune_page(index: &Connection, cache: &Connection, generation: &str) -> rusqlite::Result<bool> {
    let mut stmt = cache.prepare(
        "SELECT note_key,etag FROM vector WHERE generation=?1
        AND note_key > COALESCE((SELECT cursor FROM history_gc WHERE generation=?1),'')
        ORDER BY note_key LIMIT 256",
    )?;
    let page = stmt
        .query_map([generation], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    // Resolve the globally unique id, then verify the hashed workspace. This
    // also handles removed workspaces and ids reused by a different partition.
    let mut lookup =
        index.prepare("SELECT workspace,digest_text FROM session_digest WHERE id=?1")?;
    let mut stale = Vec::new();
    for (key, tag) in &page {
        if let Some((prefix, id)) = key.split_once(':')
            && let Ok(id) = id.parse::<i64>()
            && lookup
                .query_row([id], |r| {
                    Ok(partition(&r.get::<_, String>(0)?) == prefix
                        && fingerprint(&r.get::<_, String>(1)?) == *tag)
                })
                .optional()?
                .unwrap_or(false)
        {
            continue;
        }
        stale.push((key, tag));
    }
    drop(lookup);
    let tx = cache.unchecked_transaction()?;
    for (key, tag) in stale {
        tx.execute(
            "DELETE FROM vector WHERE generation=?1 AND note_key=?2 AND etag=?3",
            params![generation, key, tag],
        )?;
    }
    if page.len() == 256 {
        tx.execute(
            "INSERT OR REPLACE INTO history_gc VALUES(?1,?2)",
            params![generation, page[255].0],
        )?;
    } else {
        tx.execute("DELETE FROM history_gc WHERE generation=?1", [generation])?;
    }
    tx.commit()?;
    Ok(page.len() == 256)
}

fn select(
    index: &Connection,
    cache: &Connection,
    cfg: &Config,
    generation: &str,
    dimensions: usize,
    passage_prefix: &str,
    sensitive: fn(&str) -> bool,
) -> rusqlite::Result<Batch> {
    cache.execute_batch(
        "CREATE TABLE IF NOT EXISTS history_progress(
            generation TEXT PRIMARY KEY, end_time INTEGER NOT NULL, id INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS history_gc(generation TEXT PRIMARY KEY, cursor TEXT NOT NULL);",
    )?;
    // Finish the current sweep before restarting at the newest digest.
    if cache
        .prepare("SELECT 1 FROM history_gc WHERE generation=?1")?
        .exists([generation])?
    {
        return Ok(Batch::default());
    }
    let (time, id) = cache
        .query_row(
            "SELECT end_time,id FROM history_progress WHERE generation=?1",
            [generation],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((i64::MAX, i64::MAX));
    let mut stmt = index.prepare(
        "SELECT id,workspace,digest_text,end_time FROM session_digest
        WHERE (end_time,id)<(?1,?2) AND (?3 OR workspace IN (SELECT value FROM json_each(?4)))
        ORDER BY end_time DESC,id DESC LIMIT 257",
    )?;
    let mut rows = stmt.query(params![
        time,
        id,
        cfg.all_history_workspaces,
        json!(cfg.history_workspaces).to_string()
    ])?;
    let mut known =
        usable_vectors(cache, "SELECT 1 FROM usable WHERE generation=?2 AND note_key=?3 AND etag=?4")?;
    let mut batch = Batch::default();
    for _ in 0..256 {
        let Some(r) = rows.next()? else {
            batch.cursor = None;
            return Ok(batch);
        };
        let id = r.get(0)?;
        let workspace: String = r.get(1)?;
        let raw: String = r.get(2)?;
        batch.cursor = Some((r.get(3)?, id));
        if cfg.all_history_workspaces && !valid_workspace(&workspace) {
            continue;
        }
        let key = digest_key(&workspace, id);
        let tag = fingerprint(&raw);
        if known.exists(params![dimensions, generation, key, tag])? || raw.trim().is_empty() || sensitive(&raw)
        {
            continue;
        }
        batch.items.push(Digest {
            id,
            workspace,
            key,
            tag,
            text: bounded(passage_prefix, &raw),
        });
        if batch.items.len() == BATCH {
            break;
        }
    }
    if rows.next()?.is_none() {
        batch.cursor = None
    }
    Ok(batch)
}

pub(super) async fn backfill(
    store: VaultStore,
    engine: Vectorizer,
    sensitive: fn(&str) -> bool,
) -> Result<Value, String> {
    let cfg = engine.cfg.clone();
    let passage_prefix = engine.passage_prefix();
    let dimensions = engine.backend.dimensions();
    if !cfg.history_enabled() {
        return Err(
            "set history_workspaces or all_history_workspaces before embedding historical digests"
                .into(),
        );
    }
    let path = store
        .index_path()
        .ok_or("no associated SessionGraph index")?
        .to_owned();
    let root = store.root().to_owned();
    let generation = cfg.history_generation(&engine.generation);
    let _pass = Pass::start(&root);
    let batch = tokio::task::spawn_blocking({
        let root = root.clone();
        let generation = generation.clone();
        let path = path.clone();
        move || {
            let db = flock_sessiongraph::query::open_index(&path).map_err(|e| e.to_string())?;
            let batch = select(
                &db,
                &cache(&root, true)?,
                &cfg,
                &generation,
                dimensions,
                &passage_prefix,
                sensitive,
            )
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(batch)
        }
    })
    .await
    .map_err(|_| "could not read digest batch")??;
    engine.check_generation(&root, Some(&generation))?;
    let vectors = if batch.items.is_empty() {
        vec![]
    } else {
        engine
            .embed(
                batch.items.iter().map(|d| d.text.clone()).collect(),
                BATCH_TIMEOUT,
            )
            .await?
    };
    tokio::task::spawn_blocking(move || {
        engine.check_generation(&root, Some(&generation))?;
        let db = flock_sessiongraph::query::open_index(&path).map_err(|e| e.to_string())?;
        let cache = cache(&root, true)?;
        let save = || -> rusqlite::Result<usize> {
            let mut verified = Vec::new();
            for (d, v) in batch.items.into_iter().zip(vectors) {
                if current(&db, &d.workspace, d.id, &d.tag)? {
                    verified.push((d, quantize_i8(&v)));
                }
            }
            let embedded = verified.len();
            let tx = cache.unchecked_transaction()?;
            for (d, (blob, norm)) in verified {
                tx.execute(
                    "INSERT OR REPLACE INTO vector VALUES(?1,?2,?3,?4,?5)",
                    params![generation, d.key, d.tag, blob, norm],
                )?;
            }
            if let Some((time, id)) = batch.cursor {
                tx.execute(
                    "INSERT OR REPLACE INTO history_progress VALUES(?1,?2,?3)",
                    params![generation, time, id],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM history_progress WHERE generation=?1",
                    [&generation],
                )?;
            }
            tx.commit()?;
            Ok(embedded)
        };
        let embedded = save().map_err(|e| e.to_string())?;
        let more = batch.cursor.is_some()
            || prune_page(&db, &cache, &generation).map_err(|e| e.to_string())?;
        Ok(json!({"generation":generation,"embedded":embedded,"more":more}))
    })
    .await
    .map_err(|_| "could not save digest batch")?
}

impl QueryVector {
    pub(crate) fn history_scores(
        &self,
        index: &Connection,
        workspace: &str,
    ) -> Option<Vec<(i64, f64)>> {
        let cfg = self.config.as_ref()?;
        if !valid_workspace(workspace)
            || (!cfg.all_history_workspaces && !cfg.history_workspaces.iter().any(|w| w == workspace))
            || !self.settings_current()
        {
            return None;
        }
        let db = cache(&self.root, false).ok()?;
        let mut stmt = usable_vectors(&db,
            "SELECT note_key,etag,blob,norm FROM usable WHERE generation=?2 AND note_key GLOB ?3",
        ).ok()?;
        let mut rows = stmt
            .query(params![
                self.values.len(), self.history_generation,
                format!("{}:*", partition(workspace))
            ])
            .ok()?;
        let mut hits = Vec::new();
        let mut current_below_threshold = false;
        while let Some(row) = rows.next().ok()? {
            let blob: Vec<u8> = row.get(2).ok()?;
            let Some(score) = self.cached_similarity(&blob, row.get(3).ok()?) else {
                continue;
            };
            // Verify ranked hits in score order below. For non-hits we only
            // need one current digest to distinguish no matches from no cache.
            if score < self.minimum_cosine && current_below_threshold {
                continue;
            }
            let key: String = row.get(0).ok()?;
            let Some(id) = key.split_once(':').and_then(|(_, id)| id.parse::<i64>().ok()) else {
                continue;
            };
            let tag = row.get::<_, String>(1).ok()?;
            if score >= self.minimum_cosine {
                hits.push((id, score, tag));
            } else {
                current_below_threshold = current(index, workspace, id, &tag).ok()?;
            }
        }
        hits.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut verified = vec![];
        for (id, score, tag) in hits {
            if current(index, workspace, id, &tag).ok()? {
                verified.push((id, score));
            }
            if verified.len() > 200 {
                break;
            }
        }
        (current_below_threshold || !verified.is_empty()).then_some(verified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantic::tests::Mock;
    use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};

    fn fixture() -> (tempfile::TempDir, VaultStore, Connection) {
        let home = tempfile::tempdir().unwrap();
        let store = VaultStore::from_home(home.path());
        fs::create_dir_all(store.root()).unwrap();
        let path = store.index_path().unwrap();
        SessionGraphEngine::new(SessionGraphConfig::isolated(path))
            .index(Default::default())
            .unwrap();
        let index = Connection::open(path).unwrap();
        (home, store, index)
    }

    fn configure(store: &VaultStore, all: bool, selected: Vec<&str>) -> Config {
        let cfg = json!({
            "endpoint":"http://localhost/v1/embeddings","model":"fixture","revision":"one",
            "dimensions":2,"minimum_cosine":0.8,"all_history_workspaces":all,
            "history_workspaces":selected
        });
        fs::write(store.root().join(CONFIG), cfg.to_string()).unwrap();
        Config::load(store.root()).unwrap().unwrap()
    }

    fn insert(db: &Connection, id: i64, workspace: &str, time: i64, text: &str) {
        db.execute(
            "INSERT INTO session_digest(id,source,session_id,chunk_idx,workspace,start_seq,
             end_seq,start_time,end_time,digest_text,vec_blob)
             VALUES(?1,'codex',?2,0,?3,1,2,0,?4,?5,X'')",
            params![id, format!("session{id}"), workspace, time, text],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn all_history_resumes_newest_first_and_sweeps_disappearing_workspaces() {
        let (_home, store, db) = fixture();
        let mock = Arc::new(Mock::default());
        let root = store.root();
        let cfg = configure(&store, true, vec!["ignored"]);
        let generation = cfg.history_generation(&mock.generation_key());
        for id in 1..=18 {
            let ws = if id % 2 == 0 { "/two" } else { "/one" };
            insert(&db, id, ws, id / 2, &format!("digest {id}"));
        }
        insert(&db, 19, "relative", 100, "invalid");
        insert(&db, 20, "/one", 100, "   ");
        insert(&db, 21, "/one", 1, "last tie");
        let progress = || history_progress_with_backend(&store, mock.as_ref());
        let pass = || backfill_with_backend(store.clone(), true, mock.clone());
        let before = embedding_progress(&store);
        assert_eq!(
            before.history,
            HistoryProgress {
                enabled: true,
                workspaces_mode: HistoryWorkspacesMode::All,
                workspaces: vec!["/one".into(), "/two".into()],
                total: 19,
                embedded: 0,
                pending: 19,
                running: false
            }
        );
        assert_eq!(json!(before)["history"]["workspaces_mode"], "all");
        assert_eq!(
            json!(before)["vault"],
            json!({"total":0,"embedded":0,"pending":0})
        );
        let first = pass().await.unwrap();
        assert_eq!(first["embedded"], 16);
        assert_eq!(first["more"], true);
        assert_eq!(progress().pending, 3);
        let expected: Vec<_> = (4..=18)
            .rev()
            .map(|i| format!("digest {i}"))
            .chain(["last tie".into()])
            .collect();
        assert_eq!(*mock.inputs.lock().unwrap(), expected);
        insert(&db, 22, "/two", 200, "arrived later");
        let second = pass().await.unwrap();
        assert_eq!(second["embedded"], 3);
        assert_eq!(second["more"], false);
        assert_eq!(
            &mock.inputs.lock().unwrap()[16..],
            ["digest 3", "digest 2", "digest 1"]
        );
        assert_eq!(progress().pending, 1);
        assert_eq!(pass().await.unwrap()["embedded"], 1);
        let (query, _) = query_with_backend(root, Some("fruit"), mock.clone()).await;
        let query = query.unwrap();
        assert_eq!(query.history_scores(&db, "/two").unwrap().len(), 10);
        assert_eq!(query.history_scores(&db, "/one").unwrap().len(), 10);
        assert!(query.history_scores(&db, "relative").is_none());
        let (below_threshold, _) = query_with_backend(root, Some("unrelated"), mock.clone()).await;
        let below_threshold = below_threshold.unwrap();
        assert_eq!(below_threshold.history_scores(&db, "/two"), Some(vec![]));
        db.execute("DELETE FROM session_digest WHERE workspace='/two'", [])
            .unwrap();
        assert!(query.history_scores(&db, "/two").is_none());
        assert!(below_threshold.history_scores(&db, "/two").is_none());
        db.execute(
            "UPDATE session_digest SET digest_text='changed' WHERE id=1",
            [],
        )
        .unwrap();
        db.execute("UPDATE session_digest SET digest_text='' WHERE id=3", [])
            .unwrap();
        assert_eq!(query.history_scores(&db, "/one").unwrap().len(), 8);
        assert_eq!(progress().workspaces, ["/one"]);
        assert_eq!(progress().pending, 1);
        assert_eq!(pass().await.unwrap()["embedded"], 1);
        assert_eq!(known(root, &generation).unwrap().len(), 9);
        assert_eq!(progress().embedded, 9);
        assert!(query.history_scores(&db, "/two").is_none());
        db.execute("DELETE FROM session_digest", []).unwrap();
        cache(root,true).unwrap().execute_batch(
            "WITH RECURSIVE n(x) AS (VALUES(100) UNION ALL SELECT x+1 FROM n WHERE x<400)
             INSERT OR IGNORE INTO vector SELECT generation,substr(note_key,1,65)||n.x,etag,blob,norm FROM vector,n;").unwrap();
        assert_eq!(pass().await.unwrap()["more"], true);
        assert_eq!(pass().await.unwrap()["more"], false);
        assert!(known(root, &generation).unwrap().is_empty());
        assert_eq!(progress().total, 0);
        assert!(progress().workspaces.is_empty());
    }

    #[tokio::test]
    async fn selected_workspaces_are_exact_and_failed_pass_clears_running() {
        let (_home, store, db) = fixture();
        let path = store.root().join(CONFIG);
        configure(&store, false, vec!["/two", "/one", "/one"]);
        assert_eq!(history_progress(&store).workspaces, ["/one", "/two"]);
        insert(&db, 1, "/one", 1, "eligible");
        let offline = Arc::new(Mock {
            unavailable: true,
            ..Default::default()
        });
        let result = backfill_with_backend(store.clone(), true, offline.clone()).await;
        assert_eq!(result.unwrap_err(), "offline");
        assert!(!history_progress(&store).running);
        let progress = history_progress_with_backend(&store, offline.as_ref());
        assert!(!progress.running);
        assert_eq!(progress.pending, 1);
        assert_eq!(progress.embedded, 0);

        let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for invalid in ["/one/", "/two\\"] {
            cfg["history_workspaces"] = json!(["/one", invalid]);
            fs::write(&path, cfg.to_string()).unwrap();
            assert!(Config::load(store.root()).is_err());
        }
    }

    #[tokio::test]
    async fn selected_scope_is_stable_and_running_is_scoped_to_a_pass() {
        let (_home, store, db) = fixture();
        let root = store.root();
        let single = configure(&store, false, vec!["/one"]);
        let key = single.generation();
        let old = fingerprint(&json!(["history-v1", key, ["/one"]]).to_string());
        assert_eq!(single.history_generation(&key), old);
        let selected = configure(&store, false, vec!["/two", "/one", "/one"]);
        let sorted = configure(&store, false, vec!["/one", "/two"]);
        assert_eq!(
            selected.history_generation(&key),
            sorted.history_generation(&key)
        );
        let all = configure(&store, true, vec!["/one", "/two"]);
        assert_ne!(
            all.history_generation(&key),
            selected.history_generation(&key)
        );
        configure(&store, false, vec!["/one"]);
        insert(&db, 1, "/one", 1, "visible");
        insert(&db, 2, "/two", 2, "excluded");
        let mock = Arc::new(Mock {
            stall: true,
            ..Default::default()
        });
        let task = tokio::spawn(backfill_with_backend(store.clone(), true, mock));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !history_progress(&store).running {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let (_other, other, _) = fixture();
        configure(&other, false, vec!["/one"]);
        assert!(!history_progress(&other).running);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let progress = history_progress(&store);
        assert!(!progress.running);
        assert_eq!(progress.pending, 1);
        assert_eq!(json!(progress.workspaces_mode), "selected");
        let mock = Arc::new(Mock::default());
        backfill_with_backend(store.clone(), true, mock.clone())
            .await
            .unwrap();
        assert_eq!(mock.inputs.lock().unwrap().as_slice(), ["visible"]);
        let (vector, _) = query_with_backend(root, Some("fruit"), mock).await;
        let vector = vector.unwrap();
        assert_eq!(vector.history_scores(&db, "/one").unwrap().len(), 1);
        assert!(vector.history_scores(&db, "/two").is_none());
        configure(&store, false, vec!["/two"]);
        assert!(vector.history_scores(&db, "/one").is_none());
    }

    #[tokio::test]
    async fn sensitive_digests_are_filtered_before_truncation_and_inference() {
        let (_home, store, db) = fixture();
        configure(&store, true, vec![]);
        let long = format!("{}omit this line", "ordinary text ".repeat(800));
        insert(&db, 1, "/one", 2, &long);
        insert(&db, 2, "/two", 1, "safe");
        let mock = Arc::new(Mock::default());
        let engine = Vectorizer::load(store.root(), mock.clone()).unwrap();
        let result = backfill(store, engine, |s| s.contains("omit this line"))
            .await
            .unwrap();
        assert_eq!(result["embedded"], 1);
        assert_eq!(mock.inputs.lock().unwrap().as_slice(), ["safe"]);
    }

    #[tokio::test]
    async fn injected_provider_needs_only_history_selection() {
        let (_home, store, db) = fixture();
        fs::write(
            store.root().join(CONFIG),
            json!({"provider":"hash","all_history_workspaces":true}).to_string(),
        )
        .unwrap();
        insert(&db, 1, "/one", 1, "visible");
        let mock = Arc::new(Mock::default());
        let result = backfill_with_backend(store.clone(), true, mock.clone())
            .await
            .unwrap();
        assert_eq!(result["embedded"], 1);
        assert_eq!(
            embedding_progress_with_backend(&store, mock.as_ref())
                .history
                .embedded,
            1
        );
        assert!(
            query_with_backend(store.root(), Some("query"), mock)
                .await
                .0
                .is_some()
        );
    }
}
