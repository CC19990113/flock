//! Optional local inference. An index entry is usable only for a current, visible note.
mod history;
use crate::vault::{VaultNote, VaultStore};
use flock_sessiongraph::embed::{cosine_similarity_quantized, quantize_i8};
use flock_sessiongraph::vault::{check_vault_path, scan_for_secrets};
use reqwest::{Client, Url};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const CONFIG: &str = "embedding.json";
const CACHE: &str = ".embedding-v1.sqlite3";
const BATCH: usize = 16;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    endpoint: String,
    model: String,
    revision: String,
    dimensions: usize,
    minimum_cosine: f64,
    #[serde(default)]
    history_workspaces: Vec<String>,
    #[serde(default)]
    background: bool,
    #[serde(default)]
    context_minimum_cosine: Option<f64>,
    #[serde(default)]
    query_prefix: String,
    #[serde(default)]
    passage_prefix: String,
}
impl Config {
    fn load(root: &Path) -> Result<Option<Self>, String> {
        let path = root.join(CONFIG);
        check_vault_path(root, &path).map_err(|e| e.to_string())?;
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        if !meta.is_file() || meta.len() > 16384 {
            return Err("invalid embedding.json file".into());
        }
        let config: Self = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|_| "invalid embedding.json fields")?;
        config.url()?;
        if config
            .history_workspaces
            .iter()
            .any(|w| flock_sessiongraph::vault::project_id(w).is_none() || w.ends_with(['/', '\\']))
        {
            return Err("history_workspaces requires exact absolute paths".into());
        }
        if config.model.trim().is_empty()
            || config.revision.trim().is_empty()
            || !(1..=4096).contains(&config.dimensions)
            || !(0.0..1.0).contains(&config.minimum_cosine)
            || config
                .context_minimum_cosine
                .is_some_and(|x| x < config.minimum_cosine || x >= 1.0)
            || config.query_prefix.len() > 128
            || config.passage_prefix.len() > 128
        {
            return Err("invalid embedding model, dimensions, prefixes or minimum_cosine".into());
        }
        Ok(Some(config))
    }
    fn url(&self) -> Result<Url, String> {
        let url = Url::parse(&self.endpoint).map_err(|_| "invalid embedding endpoint URL")?;
        if !matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            || url.scheme() != "http"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/v1/embeddings"
        {
            return Err(
                "embedding endpoint must be HTTP at literal loopback /v1/embeddings".into(),
            );
        }
        Ok(url)
    }
    fn generation(&self) -> String {
        blake3::hash(
            json!([
                1,
                self.endpoint,
                self.model,
                self.revision,
                self.dimensions,
                self.query_prefix,
                self.passage_prefix
            ])
            .to_string()
            .as_bytes(),
        )
        .to_hex()
        .to_string()
    }
    async fn embed(&self, inputs: Vec<String>, timeout: Duration) -> Result<Vec<Vec<f32>>, String> {
        let len = inputs.len();
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .connect_timeout(Duration::from_millis(250))
            .build()
            .map_err(|_| "could not build local model client")?;
        let mut response = client
            .post(self.url()?)
            .json(&json!({"model":self.model,"input":inputs,"encoding_format":"float"}))
            .send()
            .await
            .map_err(|_| "local embedding service unavailable")?
            .error_for_status()
            .map_err(|_| "local embedding request failed")?;
        if response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return Err("embedding response too large".into());
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "incomplete embedding response")?
        {
            if raw.len() + chunk.len() > MAX_RESPONSE {
                return Err("embedding response too large".into());
            }
            raw.extend_from_slice(&chunk);
        }
        let response: EmbeddingResponse =
            serde_json::from_slice(&raw).map_err(|_| "invalid embedding response")?;
        if response.data.len() != len || response.model != self.model {
            return Err("embedding response model or count mismatch".into());
        }
        let mut vectors = vec![None; len];
        for item in response.data {
            if item.index >= len
                || vectors[item.index].is_some()
                || item.embedding.len() != self.dimensions
                || item.embedding.iter().any(|x| !x.is_finite())
                || !item.embedding.iter().any(|x| x.abs() > 1e-12)
            {
                return Err("invalid embedding dimensions, index or values".into());
            }
            vectors[item.index] = Some(item.embedding);
        }
        Ok(vectors.into_iter().flatten().collect())
    }
}
#[derive(Deserialize)]
struct EmbeddingResponse {
    model: String,
    data: Vec<Embedding>,
}
#[derive(Deserialize)]
struct Embedding {
    index: usize,
    embedding: Vec<f32>,
}

fn cache(root: &Path, writable: bool) -> Result<Connection, String> {
    let path = root.join(CACHE);
    for name in [
        CACHE,
        ".embedding-v1.sqlite3-journal",
        ".embedding-v1.sqlite3-wal",
        ".embedding-v1.sqlite3-shm",
    ] {
        check_vault_path(root, &root.join(name)).map_err(|e| e.to_string())?;
    }
    if writable && !path.exists() {
        let file = tempfile::NamedTempFile::new_in(root).map_err(|e| e.to_string())?;
        if let Err(e) = file.persist_noclobber(&path)
            && e.error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.error.to_string());
        }
    }
    let flags = if writable {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let connection = Connection::open_with_flags(path, flags).map_err(|e| e.to_string())?;
    connection
        .busy_timeout(Duration::from_millis(50))
        .map_err(|e| e.to_string())?;
    if writable {
        connection.execute_batch("CREATE TABLE IF NOT EXISTS vector (
            generation TEXT NOT NULL, note_key TEXT NOT NULL, etag TEXT NOT NULL, blob BLOB NOT NULL,
            norm REAL NOT NULL, PRIMARY KEY(generation,note_key)
        ) WITHOUT ROWID;").map_err(|e|e.to_string())?;
    }
    Ok(connection)
}

struct Candidate {
    key: String,
    etag: String,
    text: String,
}

fn bounded(prefix: &str, text: &str) -> String {
    format!(
        "{prefix}{}",
        &text[..text.floor_char_boundary((8192 - prefix.len()).min(text.len()))]
    )
}

fn known(root: &Path, generation: &str) -> Result<HashMap<String, String>, String> {
    let db = cache(root, false)?;
    let mut s = db
        .prepare("SELECT note_key,etag FROM vector WHERE generation=?1")
        .map_err(|e| e.to_string())?;
    s.query_map([generation], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())
}

/// The sidecar owns a single, cancellable worker. A failed service never
/// blocks normal writes. The next pass rechecks configuration and revisions.
pub(crate) async fn worker(store: VaultStore) {
    let mut retry = 5;
    let mut next_notes = tokio::time::Instant::now();
    loop {
        let mut more = false;
        let mut failed = false;
        if let Ok(Some(cfg)) = Config::load(store.root())
            && cfg.background
        {
            if tokio::time::Instant::now() >= next_notes {
                match batch(store.clone(), cfg, false).await {
                    Ok(v) => {
                        more = v["pending"].as_u64().unwrap_or(0) > 0;
                        if !more {
                            next_notes = tokio::time::Instant::now() + Duration::from_secs(60);
                        }
                    }
                    Err(_) => failed = true,
                }
            }
            if !failed
                && !more
                && let Ok(Some(cfg)) = Config::load(store.root())
                && cfg.background
                && !cfg.history_workspaces.is_empty()
                && store.index_path().is_some_and(Path::is_file)
            {
                match batch(store.clone(), cfg, true).await {
                    Ok(v) => more = v["more"] == true,
                    Err(_) => failed = true,
                }
            }
        }
        let delay = if failed {
            tracing::warn!("Local embedding batch failed. Retrying in {retry}s");
            let delay = Duration::from_secs(retry);
            retry = (retry * 2).min(300);
            delay
        } else {
            retry = 5;
            if more {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(60)
            }
        };

        tokio::time::sleep(delay).await;
    }
}

/// Process one batch without retaining any Vault or SQLite lock across inference.
pub async fn backfill(store: VaultStore, history: bool) -> Result<Value, String> {
    let root = store.root().to_owned();
    let Some(config) = Config::load(&root)? else {
        return Err("configure embedding.json in the Vault first".into());
    };
    batch(store, config, history).await
}
async fn batch(store: VaultStore, config: Config, history: bool) -> Result<Value, String> {
    if history {
        return history::backfill(store, config).await;
    }
    let root = store.root().to_owned();
    let generation = config.generation();
    let (pending, batch) = tokio::task::spawn_blocking({
        let generation = generation.clone();
        let prefix = config.passage_prefix.clone();
        let store = store.clone();
        move || {
            let mut existing = known(store.root(), &generation).unwrap_or_default();
            let selected = store
                .with_published_notes(|notes| {
                    let mut eligible: Vec<_> = notes
                        .values()
                        .filter(|n| {
                            !n.draft
                                && existing.get(&n.key()) != Some(&n.etag)
                                && !scan_for_secrets(&n.title)
                                && !scan_for_secrets(&n.content)
                        })
                        .collect();
                    eligible.sort_by(|a, b| {
                        b.updated_at
                            .cmp(&a.updated_at)
                            .then_with(|| a.key().cmp(&b.key()))
                    });
                    existing.retain(|key, tag| {
                        notes.get(key).is_none_or(|n| n.draft || n.etag != *tag)
                    });
                    let batch = eligible
                        .iter()
                        .take(BATCH)
                        .map(|n| Candidate {
                            key: n.key(),
                            etag: n.etag.clone(),
                            text: bounded(&prefix, &format!("{}\n{}", n.title, n.content)),
                        })
                        .collect::<Vec<_>>();
                    Ok((eligible.len(), batch))
                })
                .map_err(|e| e.to_string())?;
            if !existing.is_empty() {
                let db = cache(store.root(), true)?;
                let prune = || -> rusqlite::Result<()> {
                    let tx = db.unchecked_transaction()?;
                    for (key, tag) in existing {
                        tx.execute(
                            "DELETE FROM vector WHERE generation=?1 AND note_key=?2 AND etag=?3",
                            params![generation, key, tag],
                        )?;
                    }
                    tx.commit()
                };
                prune().map_err(|e| e.to_string())?;
            }
            Ok::<_, String>(selected)
        }
    })
    .await
    .map_err(|_| "could not read Vault snapshot")??;
    if pending == 0 {
        return Ok(json!({"generation":generation,"embedded":0,"pending":0}));
    }
    let vectors = config
        .embed(
            batch.iter().map(|c| c.text.clone()).collect(),
            Duration::from_secs(25),
        )
        .await?;
    tokio::task::spawn_blocking(move || {
        if Config::load(&root)?.is_none_or(|c| c.generation() != generation) {
            return Err("embedding configuration changed during inference".into());
        }
        store
            .with_published_notes(|notes| {
                let db = cache(&root, true).map_err(crate::vault::MemoryError::internal)?;
                let update = || -> rusqlite::Result<usize> {
                    let tx = db.unchecked_transaction()?;
                    let mut embedded = 0;
                    for (c, vector) in batch.into_iter().zip(vectors) {
                        if notes
                            .get(&c.key)
                            .is_none_or(|n| n.draft || n.etag != c.etag)
                        {
                            continue;
                        }
                        let (blob, norm) = quantize_i8(&vector);
                        tx.execute(
                            "INSERT INTO vector VALUES(?1,?2,?3,?4,?5)
                         ON CONFLICT(generation,note_key) DO UPDATE SET
                         etag=excluded.etag, blob=excluded.blob, norm=excluded.norm",
                            params![generation, c.key, c.etag, blob, norm],
                        )?;
                        embedded += 1;
                    }
                    tx.commit()?;
                    Ok(embedded)
                };
                let embedded =
                    update().map_err(|e| crate::vault::MemoryError::internal(e.to_string()))?;
                Ok(json!({"generation":generation,"embedded":embedded,"pending":pending-embedded}))
            })
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "could not save embedding batch")?
}

pub struct QueryVector {
    root: PathBuf,
    history_generation: String,
    workspaces: Vec<String>,
    generation: String,
    values: Vec<f32>,
    minimum_cosine: f64,
}

pub async fn query(root: &Path, text: Option<&str>) -> Option<QueryVector> {
    query_with_mode(root, text, false).await
}
pub async fn context_query(root: &Path, text: Option<&str>) -> Option<QueryVector> {
    query_with_mode(root, text, true).await
}
async fn query_with_mode(root: &Path, text: Option<&str>, context: bool) -> Option<QueryVector> {
    let text = text?.trim();
    if text.is_empty() || scan_for_secrets(text) || !root.join(CACHE).is_file() {
        return None;
    }
    let config = match Config::load(root) {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(_) => {
            tracing::warn!("Invalid local embedding configuration; using lexical retrieval");
            return None;
        }
    };
    let minimum_cosine = if context {
        config.context_minimum_cosine?
    } else {
        config.minimum_cosine
    };
    let generation = config.generation();
    let history_generation = config.history_generation();
    let present = cache(root, false)
        .ok()?
        .query_row(
            "SELECT 1 FROM vector WHERE generation IN (?1,?2) LIMIT 1",
            params![
                generation,
                if context {
                    &generation
                } else {
                    &history_generation
                }
            ],
            |_| Ok(()),
        )
        .is_ok();
    if !present {
        return None;
    }
    let result = config
        .embed(
            vec![bounded(&config.query_prefix, text)],
            Duration::from_millis(600),
        )
        .await;
    let Ok(mut vectors) = result else {
        tracing::debug!("Local memory embedding unavailable; using lexical retrieval");
        return None;
    };
    Some(QueryVector {
        root: root.to_owned(),
        history_generation,
        workspaces: config.history_workspaces,
        generation,
        values: vectors.pop()?,
        minimum_cosine,
    })
}

impl QueryVector {
    pub(crate) fn fuse<'a>(
        &self,
        root: &Path,
        lexical: Vec<&'a VaultNote>,
        visible: impl Iterator<Item = &'a VaultNote>,
    ) -> Vec<&'a VaultNote> {
        if self.root != root {
            return lexical;
        }
        let candidates: HashMap<_, _> = visible.map(|n| (n.key(), n)).collect();
        let compute = || -> rusqlite::Result<Vec<_>> {
            let db = cache(root, false).map_err(|_| rusqlite::Error::InvalidQuery)?;
            let mut stmt =
                db.prepare("SELECT note_key,etag,blob,norm FROM vector WHERE generation=?1")?;
            let mut rows = stmt.query([&self.generation])?;
            let mut hits = Vec::new();
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let Some(note) = candidates.get(&key) else {
                    continue;
                };
                if row.get::<_, String>(1)? != note.etag {
                    continue;
                }
                let blob: Vec<u8> = row.get(2)?;
                if blob.len() != self.values.len() {
                    continue;
                }
                let score = cosine_similarity_quantized(&self.values, &blob, row.get(3)?);
                if score.is_finite() && score >= self.minimum_cosine {
                    hits.push((*note, score));
                }
            }
            Ok(hits)
        };
        let Ok(mut hits) = compute() else {
            return lexical;
        };
        hits.sort_by(|(a, x), (b, y)| y.total_cmp(x).then_with(|| a.key().cmp(&b.key())));
        let mut combined: HashMap<_, _> = lexical
            .into_iter()
            .enumerate()
            .map(|(i, n)| (n.key(), (n, 1.0 / (61 + i) as f64, i)))
            .collect();
        for (i, (n, _)) in hits.into_iter().take(80).enumerate() {
            combined.entry(n.key()).or_insert((n, 0.0, usize::MAX)).1 += 0.85 / (61 + i) as f64;
        }
        let mut ranked: Vec<_> = combined.into_values().collect();
        ranked.sort_by(|(a, s, i), (b, t, j)| {
            t.total_cmp(s)
                .then_with(|| i.cmp(j))
                .then_with(|| a.key().cmp(&b.key()))
        });
        ranked.into_iter().map(|(n, _, _)| n).collect()
    }
}

#[test]
fn model_configuration_rejects_remote_and_ambiguous_endpoints_before_inference() {
    let dir = tempfile::tempdir().unwrap();
    let valid = |endpoint: &str| {
        let cfg = json!({"endpoint": endpoint, "model":"fixture", "revision":"1",
            "dimensions": 2, "minimum_cosine": 0.9});
        fs::write(dir.path().join(CONFIG), cfg.to_string()).unwrap();
        Config::load(dir.path()).is_ok()
    };
    assert!(valid("http://127.0.0.1:11435/v1/embeddings"));
    assert!(valid("http://[::1]:11435/v1/embeddings"));
    for url in [
        "http://example.invalid/v1/embeddings",
        "http://localhost/v1/embeddings",
        "http://192.0.2.1/v1/embeddings",
        "http://user@127.0.0.1/v1/embeddings",
        "http://127.0.0.1/v1/embeddings?target=remote",
        "http://127.0.0.1/other",
    ] {
        assert!(!valid(url), "{url}");
    }
}
