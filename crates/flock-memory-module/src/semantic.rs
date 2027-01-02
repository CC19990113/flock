//! Optional embedding inference. An index entry is usable only for a current, visible note.
mod history;
mod jobs;
mod status;
pub use status::{RuntimeStatus, runtime_status};
pub use jobs::BackfillJobs;
pub(crate) use jobs::worker;
use crate::{
    embed::{self, EmbedPurpose, EmbedProvider, EmbeddingConfig, ModelCatalog},
    vault::{ContextQuery, VaultNote, VaultStore},
};
use flock_sessiongraph::embed::{cosine_similarity_quantized, quantize_i8};
use flock_sessiongraph::vault::{check_vault_path, scan_for_secrets};
pub use history::{
    HistoryProgress, HistoryWorkspacesMode, history_progress, history_progress_with_backend,
};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[cfg(test)]
use std::fs;
#[cfg(test)]
const CONFIG: &str = "embedding.json";
const CACHE: &str = ".embedding-v1.sqlite3";
const BATCH: usize = 16;
// A single on-disk contract for the CLI, background worker and HTTP server.
type Config = EmbeddingConfig;

impl EmbeddingConfig {
    fn load(root: &Path) -> Result<Option<Self>, String> {
        embed::load_optional_config(root).map_err(|e| e.to_string())
    }

    fn resolved_query_prefix(&self) -> String {
        self.query_prefix.clone().unwrap_or_else(|| catalog_prefix(&self.model, true))
    }

    fn resolved_passage_prefix(&self) -> String {
        self.passage_prefix.clone().unwrap_or_else(|| catalog_prefix(&self.model, self.bilingual_calibration))
    }

    fn onnx_generation(&self, fingerprint: &str) -> String {
        blake3::hash(format!("{}:{fingerprint}", self.generation()).as_bytes()).to_hex().to_string()
    }

    fn catalog_generation(&self) -> Option<String> {
        if self.provider != embed::EmbeddingProviderKind::Onnx {
            return None;
        }
        let catalog = ModelCatalog::default();
        let spec = catalog.resolve(&self.model).ok()?;
        if self.dimensions != spec.dimensions {
            return None;
        }
        Some(self.onnx_generation(&embed::onnx::catalog_fingerprint(spec)?))
    }

    fn progress_generation(&self) -> String {
        self.catalog_generation().unwrap_or_else(|| self.generation())
    }

    fn hash_generation(dimensions: usize) -> String {
        Self { dimensions, ..Default::default() }.generation()
    }

    fn generation(&self) -> String {
        // Preserve the pre-ONNX HTTP cache contract, including the resolved prefixes.
        let key = match self.provider {
            embed::EmbeddingProviderKind::Http => json!([
                1, self.endpoint, self.model, self.revision, self.dimensions,
                self.resolved_query_prefix(), self.resolved_passage_prefix()
            ]),
            embed::EmbeddingProviderKind::Hash => json!(["hash-v2", self.dimensions]),
            embed::EmbeddingProviderKind::Onnx => json!([
                if self.bilingual_calibration { "onnx-e5-zh-en-v1" } else { "onnx-v1" }, self.model, self.revision, self.dimensions,
                self.resolved_query_prefix(), self.resolved_passage_prefix()
            ]),
        };
        blake3::hash(key.to_string().as_bytes()).to_hex().to_string()
    }
}

fn valid_embedding(vector: &[f32], dimensions: usize) -> bool {
    vector.len() == dimensions
        && vector.iter().all(|x| x.is_finite())
        && vector.iter().any(|x| x.abs() > 1e-12)
}

const INTERACTIVE_TIMEOUT: Duration = Duration::from_millis(600);
const BATCH_TIMEOUT: Duration = Duration::from_secs(25);

pub type EmbeddingFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>>;

/// Providers must change the generation key when the model, dimensions or preprocessing change.
pub trait VectorBackend: Send + Sync {
    fn provider_name(&self) -> &str;
    fn model_id(&self) -> &str;
    fn dimensions(&self) -> usize;
    fn generation_key(&self) -> String;
    fn embed(&self, inputs: Vec<String>, timeout: Duration) -> EmbeddingFuture<'_>;
    fn embed_query(&self, inputs: Vec<String>, timeout: Duration) -> EmbeddingFuture<'_> {
        self.embed(inputs, timeout)
    }
    fn configuration(&self) -> Option<&EmbeddingConfig> { None }
    fn applies_prefixes(&self) -> bool {
        false
    }
    fn degraded_reason(&self) -> Option<&str> {
        None
    }
}

pub struct EmbedProviderBackend {
    config: EmbeddingConfig,
    provider: EmbedProvider,
    provider_name: String,
    model_id: String,
    dimensions: usize,
    generation: String,
    degraded_reason: Option<String>,
}

impl EmbedProviderBackend {
    pub async fn load(
        flock_home: &Path,
        config: &EmbeddingConfig,
    ) -> Result<Arc<Self>, String> {
        let resolved = embed::resolve_provider(flock_home, config)
            .await
            .map_err(|err| err.to_string())?;
        let provider = resolved.provider;
        // A degraded model and the requested model occupy different vector spaces,
        // even when both output the same number of dimensions.
        let (provider_name, generation) = match &provider {
            EmbedProvider::Hash(_) => ("hash", Config::hash_generation(provider.dim())),
            EmbedProvider::Http(_) => ("http", config.generation()),
            EmbedProvider::Onnx(model) => ("onnx", config.onnx_generation(model.fingerprint())),
        };
        Ok(Arc::new(Self {
            config: config.clone(),
            model_id: provider.model_id().to_owned(),
            dimensions: provider.dim(),
            provider,
            provider_name: provider_name.into(),
            generation,
            degraded_reason: resolved.degraded_reason,
        }))
    }
}

fn catalog_prefix(model: &str, query: bool) -> String {
    ModelCatalog::default().default_prefix(model, query).into()
}

impl VectorBackend for EmbedProviderBackend {
    fn configuration(&self) -> Option<&EmbeddingConfig> { Some(&self.config) }
    fn provider_name(&self) -> &str { &self.provider_name }
    fn model_id(&self) -> &str { &self.model_id }
    fn dimensions(&self) -> usize { self.dimensions }
    fn generation_key(&self) -> String { self.generation.clone() }
    fn applies_prefixes(&self) -> bool { true }
    fn embed(&self, inputs: Vec<String>, _timeout: Duration) -> EmbeddingFuture<'_> {
        Box::pin(async move {
            let refs = inputs.iter().map(String::as_str).collect::<Vec<_>>();
            self.provider
                .embed_batch(&refs, EmbedPurpose::Passage)
                .await
                .map_err(|err| err.to_string())
        })
    }
    fn embed_query(&self, inputs: Vec<String>, _timeout: Duration) -> EmbeddingFuture<'_> {
        Box::pin(async move {
            let refs = inputs.iter().map(String::as_str).collect::<Vec<_>>();
            self.provider
                .embed_batch(&refs, EmbedPurpose::Query)
                .await
                .map_err(|err| err.to_string())
        })
    }
    fn degraded_reason(&self) -> Option<&str> { self.degraded_reason.as_deref() }
}

pub async fn runtime_backend(
    flock_home: &Path,
    memory_dir: &Path,
) -> Result<Arc<EmbedProviderBackend>, String> {
    let config = Config::load(memory_dir)?.filter(|cfg| cfg.enabled).ok_or("Embeddings are disabled or unconfigured")?;
    EmbedProviderBackend::load(flock_home, &config).await
}

struct Vectorizer {
    cfg: Config,
    backend: Arc<dyn VectorBackend>,
    generation: String,
    present: bool,
}

impl Vectorizer {
    fn passage_prefix(&self) -> String {
        if self.backend.applies_prefixes() {
            String::new()
        } else {
            self.cfg.resolved_passage_prefix()
        }
    }

    fn query_prefix(&self) -> String {
        if self.backend.applies_prefixes() {
            String::new()
        } else {
            self.cfg.resolved_query_prefix()
        }
    }
}

impl Vectorizer {
    fn load(root: &Path, backend: Arc<dyn VectorBackend>) -> Result<Self, String> {
        let config = Config::load(root)?;
        let present = config.is_some();
        let cfg = config.unwrap_or_default();
        if backend.configuration().is_some_and(|snapshot| !present || snapshot != &cfg) {
            return Err("embedding configuration changed before inference".into());
        }
        if !cfg.enabled {
            return Err("Embeddings are disabled".into());
        }
        let generation = backend.generation_key();
        if generation.is_empty() || !(1..=4096).contains(&backend.dimensions()) {
            return Err("invalid embedding backend".into());
        }
        Ok(Self { cfg, backend, generation, present })
    }

    fn check_generation(&self, root: &Path, history: Option<&str>) -> Result<(), String> {
        let current = Config::load(root)?;
        if current.is_some() != self.present
            || current.unwrap_or_default() != self.cfg
            || history.is_some_and(|key| self.cfg.history_generation(&self.generation) != key)
        {
            return Err("embedding configuration changed during inference".into());
        }
        Ok(())
    }

    async fn embed(&self, inputs: Vec<String>, timeout: Duration) -> Result<Vec<Vec<f32>>, String> {
        let count = inputs.len();
        let vectors = tokio::time::timeout(timeout, self.backend.embed(inputs, timeout))
            .await
            .map_err(|_| "embedding timed out")??;
        if self.backend.generation_key() != self.generation {
            return Err("embedding backend changed during inference".into());
        }
        if vectors.len() != count
            || vectors
                .iter()
                .any(|v| !valid_embedding(v, self.backend.dimensions()))
        {
            return Err("invalid embedding output".into());
        }
        Ok(vectors)
    }

    async fn embed_query(&self, inputs: Vec<String>, timeout: Duration) -> Result<Vec<Vec<f32>>, String> {
        let count = inputs.len();
        let vectors = tokio::time::timeout(timeout, self.backend.embed_query(inputs, timeout))
            .await
            .map_err(|_| "embedding timed out")??;
        if self.backend.generation_key() != self.generation {
            return Err("embedding backend changed during inference".into());
        }
        if vectors.len() != count
            || vectors.iter().any(|v| !valid_embedding(v, self.backend.dimensions()))
        {
            return Err("invalid embedding output".into());
        }
        Ok(vectors)
    }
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
        // Readers keep their snapshot while a hook removes or replaces a vector.
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| e.to_string())?;
        connection.execute_batch("CREATE TABLE IF NOT EXISTS vector (
            generation TEXT NOT NULL, note_key TEXT NOT NULL, etag TEXT NOT NULL, blob BLOB NOT NULL,
            norm REAL NOT NULL, PRIMARY KEY(generation,note_key)
        ) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS vector_note_key ON vector(note_key);").map_err(|e|e.to_string())?;
    }
    Ok(connection)
}

struct Candidate {
    key: String,
    etag: String,
    text: String,
}

fn eligible(note: &VaultNote, sensitive: fn(&str) -> bool) -> bool {
    !note.draft && !sensitive(&note.title) && !sensitive(&note.content)
}

fn candidate(note: &VaultNote, prefix: &str) -> Candidate {
    Candidate {
        key: note.key(),
        etag: note.etag.clone(),
        text: bounded(prefix, &format!("{}\n{}", note.title, note.content)),
    }
}

fn bounded(prefix: &str, text: &str) -> String {
    format!(
        "{prefix}{}",
        &text[..text.floor_char_boundary((8192 - prefix.len()).min(text.len()))]
    )
}

fn cache_exists(root: &Path) -> Result<bool, String> {
    let path = root.join(CACHE);
    check_vault_path(root, &path).map_err(|e| e.to_string())?;
    path.try_exists().map_err(|e| e.to_string())
}

// Keep eligibility identical for progress, backfill and inference. SQLite
// can read the blob length without copying the vector into the application.
// Parameter 1 is the expected i8 dimension. Only raw cache cleanup omits it.
pub(crate) fn usable_vectors<'db>(
    db: &'db Connection,
    select: &'static str,
) -> rusqlite::Result<rusqlite::Statement<'db>> {
    // Each signed byte has magnitude <= 127. Bound the squared norm
    // using the dimension so an infinite or oversized norm is never usable.
    db.prepare(&format!(
        "WITH usable AS (SELECT * FROM vector WHERE ?1 IS NULL OR
            (typeof(blob)='blob' AND length(blob)=?1 AND norm>1e-12
             AND norm*norm <= 127*127*?1 + 1e-6))
         {select}"
    ))
}

#[cfg(test)]
fn known(root: &Path, generation: &str) -> Result<HashMap<String, String>, String> {
    known_vectors(root, generation, None)
}

fn known_vectors(
    root: &Path, generation: &str, dimensions: Option<usize>,
) -> Result<HashMap<String, String>, String> {
    if !cache_exists(root)? {
        return Ok(HashMap::new());
    }
    let db = cache(root, false)?;
    let mut s = usable_vectors(&db, "SELECT note_key,etag FROM usable WHERE generation=?2")
        .map_err(|e| e.to_string())?;
    s.query_map(params![dimensions, generation], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncOutcome {
    Embedded,
    Pending,
    Skipped,
}

/// Best effort after publication. Missing current-generation rows are the worker's retry queue.
pub async fn sync_note_vector(root: &Path, note: &VaultNote) -> SyncOutcome {
    sync_note(root, note, None, scan_for_secrets).await
}

pub async fn sync_note_vector_with_backend(
    root: &Path,
    note: &VaultNote,
    backend: Arc<dyn VectorBackend>,
) -> SyncOutcome {
    sync_note(root, note, Some(backend), scan_for_secrets).await
}

async fn sync_note(
    root: &Path,
    note: &VaultNote,
    backend: Option<Arc<dyn VectorBackend>>,
    sensitive: fn(&str) -> bool,
) -> SyncOutcome {
    if !eligible(note, sensitive) {
        return SyncOutcome::Skipped;
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return SyncOutcome::Pending;
    }
    let store = VaultStore::new(root);
    let key = note.key();
    let tag = note.etag.clone();
    // Bound the entire hook, including contention for a Vault snapshot. A backend
    // failure or panic is isolated from the already successful Markdown write.
    let mut task = tokio::spawn(async move {
        let backend = match backend {
            Some(backend) => backend,
            None => match configured_backend(default_home(store.root()), store.root()).await? {
                Some(backend) => backend,
                None => return Ok(SyncOutcome::Skipped),
            }
        };
        let prepared = tokio::task::spawn_blocking(move || {
            let engine = Vectorizer::load(store.root(), backend)?;
            let item = store
                .with_published_notes(|notes| {
                    Ok(notes
                        .get(&key)
                        .filter(|n| n.etag == tag && eligible(n, sensitive))
                        .map(|n| candidate(n, &engine.passage_prefix())))
                })
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(item.map(|item| (store, engine, item)))
        })
        .await
        .map_err(|_| "could not read Vault snapshot")??;
        let Some((store, engine, item)) = prepared else {
            return Ok(SyncOutcome::Skipped);
        };
        engine.check_generation(store.root(), None)?;
        let vectors = engine
            .embed(vec![item.text.clone()], INTERACTIVE_TIMEOUT)
            .await?;
        let saved = save_notes(store, engine, vec![item], vectors).await?;
        Ok::<_, String>(if saved == 1 {
            SyncOutcome::Embedded
        } else {
            SyncOutcome::Skipped
        })
    });
    match tokio::time::timeout(Duration::from_secs(1), &mut task).await {
        Ok(Ok(Ok(outcome))) => outcome,
        _ => {
            task.abort();
            SyncOutcome::Pending
        }
    }
}

/// Remove a published note's vectors from every model generation.
pub fn delete_note_vector(root: &Path, note_key: &str) -> Result<usize, String> {
    if !cache_exists(root)? {
        return Ok(0);
    }
    cache(root, true)?
        .execute("DELETE FROM vector WHERE note_key=?1", [note_key])
        .map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultProgress {
    pub total: usize,
    pub embedded: usize,
    pub pending: usize,
}

struct VaultScan {
    progress: VaultProgress,
    batch: Vec<Candidate>,
    stale: HashMap<String, String>,
}

// A snapshot supplies both the retry queue and stale revisions. Keep the old
// etag on deletes so a concurrent sync cannot lose its newer revision.
fn scan_vault(
    store: &VaultStore,
    generation: Option<&str>,
    dimensions: Option<usize>,
    prefix: Option<&str>,
) -> Result<VaultScan, String> {
    let mut stale = generation
        .map(|g| known_vectors(store.root(), g, dimensions))
        .transpose()?
        .unwrap_or_default();
    store
        .with_published_notes(|notes| {
            let mut progress = VaultProgress::default();
            let mut pending = Vec::new();
            for (key, note) in notes {
                if !eligible(note, scan_for_secrets) {
                    continue;
                }
                progress.total += 1;
                if stale.get(key) == Some(&note.etag) {
                    stale.remove(key);
                    progress.embedded += 1;
                } else {
                    progress.pending += 1;
                    if prefix.is_some() {
                        pending.push(note);
                    }
                }
            }
            pending.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.key().cmp(&b.key()))
            });
            let batch = pending
                .into_iter()
                .take(BATCH)
                .map(|n| candidate(n, prefix.unwrap_or_default()))
                .collect();
            Ok(VaultScan {
                progress,
                batch,
                stale,
            })
        })
        .map_err(|e| e.to_string())
}

fn remove_stale(
    root: &Path,
    generation: &str,
    stale: HashMap<String, String>,
) -> Result<usize, String> {
    if stale.is_empty() {
        return Ok(0);
    }
    let db = cache(root, true)?;
    let prune = || -> rusqlite::Result<usize> {
        let tx = db.unchecked_transaction()?;
        let mut removed = 0;
        for (key, tag) in stale {
            removed += tx.execute(
                "DELETE FROM vector WHERE generation=?1 AND note_key=?2 AND etag=?3",
                params![generation, key, tag],
            )?;
        }
        tx.commit()?;
        Ok(removed)
    };
    prune().map_err(|e| e.to_string())
}

pub fn prune_stale_vectors(store: &VaultStore, generation: &str) -> Result<usize, String> {
    if !cache_exists(store.root())? {
        return Ok(0);
    }
    let scan = scan_vault(store, Some(generation), None, None)?;
    remove_stale(store.root(), generation, scan.stale)
}

pub fn vault_progress(store: &VaultStore) -> VaultProgress {
    let generation = Config::load(store.root())
        .ok()
        .flatten()
        .map(|c| (c.progress_generation(), c.dimensions));
    vault_counts(store, generation.as_ref().map(|(key, dim)| (key.as_str(), *dim)))
}

pub fn vault_progress_with_backend(
    store: &VaultStore,
    backend: &dyn VectorBackend,
) -> VaultProgress {
    vault_counts(store, Some((&backend.generation_key(), backend.dimensions())))
}

fn vault_counts(store: &VaultStore, space: Option<(&str, usize)>) -> VaultProgress {
    let (generation, dimensions) = space.unzip();
    scan_vault(store, generation, dimensions, None)
        .or_else(|_| scan_vault(store, None, None, None))
        .map(|s| s.progress)
        .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbeddingProgress {
    pub vault: VaultProgress,
    pub history: HistoryProgress,
}

pub fn embedding_progress(store: &VaultStore) -> EmbeddingProgress {
    let cfg = Config::load(store.root()).ok().flatten();
    progress_snapshot(store, cfg.as_ref(), None)
}

pub fn embedding_progress_with_backend(
    store: &VaultStore,
    backend: &dyn VectorBackend,
) -> EmbeddingProgress {
    let cfg = Config::load(store.root()).ok().flatten();
    progress_snapshot(store, cfg.as_ref(), Some(backend))
}

fn progress_snapshot(
    store: &VaultStore,
    cfg: Option<&Config>,
    backend: Option<&dyn VectorBackend>,
) -> EmbeddingProgress {
    let space = backend
        .map(|b| (b.generation_key(), b.dimensions()))
        .or_else(|| cfg.map(|c| (c.progress_generation(), c.dimensions)));
    let space = space.as_ref().map(|(key, dim)| (key.as_str(), *dim));
    EmbeddingProgress {
        vault: vault_counts(store, space),
        history: cfg.zip(space).map_or_else(HistoryProgress::default, |(cfg, (key, dim))| {
            history::counts(store, cfg, key, dim)
        }),
    }
}

fn default_home(root: &Path) -> &Path {
    if root.file_name().is_some_and(|name| name == "memory") {
        root.parent().unwrap_or(root)
    } else {
        root
    }
}

async fn configured_backend(home: &Path, root: &Path) -> Result<Option<Arc<dyn VectorBackend>>, String> {
    let Some(config) = Config::load(root)? else { return Ok(None); };
    if !config.enabled { return Err("Embeddings are disabled".into()); }
    Ok(Some(EmbedProviderBackend::load(home, &config).await?))
}

/// Process a single resumable batch. The sidecar drains batches in its own worker.
pub async fn backfill(store: VaultStore, history: bool) -> Result<Value, String> {
    backfill_in(default_home(store.root()), store.clone(), history).await
}

pub async fn backfill_in(home: &Path, store: VaultStore, history: bool) -> Result<Value, String> {
    let backend = configured_backend(home, store.root()).await?
        .ok_or("configure embedding.json in the Vault first")?;
    if let Some(reason) = backend.degraded_reason() {
        return Err(format!("Requested model unavailable: {reason}"));
    }
    backfill_with_backend(store, history, backend).await
}

pub async fn backfill_with_backend(
    store: VaultStore,
    history: bool,
    backend: Arc<dyn VectorBackend>,
) -> Result<Value, String> {
    let engine = Vectorizer::load(store.root(), backend)?;
    batch(store, engine, history).await
}

async fn batch(store: VaultStore, engine: Vectorizer, history: bool) -> Result<Value, String> {
    if history {
        return history::backfill(store, engine, scan_for_secrets).await;
    }
    let generation = engine.generation.clone();
    let (pending, batch) = tokio::task::spawn_blocking({
        let generation = generation.clone();
        let prefix = engine.passage_prefix();
        let dimensions = engine.backend.dimensions();
        let store = store.clone();
        move || {
            let scan = scan_vault(&store, Some(&generation), Some(dimensions), Some(&prefix))?;
            remove_stale(store.root(), &generation, scan.stale)?;
            Ok::<_, String>((scan.progress.pending, scan.batch))
        }
    })
    .await
    .map_err(|_| "could not read Vault snapshot")??;
    if pending == 0 {
        return Ok(json!({"generation":generation,"embedded":0,"pending":0}));
    }
    engine.check_generation(store.root(), None)?;
    let vectors = engine
        .embed(
            batch.iter().map(|c| c.text.clone()).collect(),
            BATCH_TIMEOUT,
        )
        .await?;
    let embedded = save_notes(store, engine, batch, vectors).await?;
    Ok(json!({"generation":generation,"embedded":embedded,"pending":pending-embedded}))
}

async fn save_notes(
    store: VaultStore,
    engine: Vectorizer,
    batch: Vec<Candidate>,
    vectors: Vec<Vec<f32>>,
) -> Result<usize, String> {
    tokio::task::spawn_blocking(move || {
        let root = store.root();
        engine.check_generation(root, None)?;
        let generation = engine.generation;
        store
            .with_published_notes(|notes| {
                let db = cache(root, true).map_err(crate::vault::MemoryError::internal)?;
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
                update().map_err(|e| crate::vault::MemoryError::internal(e.to_string()))
            })
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|_| "could not save embedding batch")?
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalMode {
    Hybrid,
    LexicalFallback,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct RetrievalMeta {
    pub mode: RetrievalMode,
    pub provider: String,
    pub model_id: String,
    pub degraded_reason: Option<String>,
}

impl RetrievalMeta {
    pub(crate) fn fallback(
        provider: impl Into<String>,
        model_id: impl Into<String>,
        reason: Option<String>,
    ) -> Self {
        Self {
            mode: RetrievalMode::LexicalFallback,
            provider: provider.into(),
            model_id: model_id.into(),
            degraded_reason: reason,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ScoreBreakdown {
    /// One-based rank after keeping the first occurrence of each lexical key.
    /// Semantic-only hits have no lexical rank.
    pub lexical_rank: Option<usize>,
    pub semantic_score: Option<f64>,
    pub rrf_score: f64,
}

// Live results borrow the caller's notes. Deserializing JSON needs owned storage.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FusedNoteValue<N> {
    pub note: N,
    pub score_breakdown: ScoreBreakdown,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct FusionResultValue<N> {
    pub notes: Vec<FusedNoteValue<N>>,
    pub retrieval: RetrievalMeta,
}

pub type FusedNote<'a> = FusedNoteValue<&'a VaultNote>;
pub type FusionResult<'a> = FusionResultValue<&'a VaultNote>;
pub type OwnedFusedNote = FusedNoteValue<VaultNote>;
pub type OwnedFusionResult = FusionResultValue<VaultNote>;

fn lexical_hits(lexical: Vec<&VaultNote>) -> impl Iterator<Item = FusedNote<'_>> {
    let mut seen = HashSet::with_capacity(lexical.len());
    lexical
        .into_iter()
        .filter(move |note| seen.insert(note.key()))
        .enumerate()
        .map(|(i, note)| FusedNote {
            note,
            score_breakdown: ScoreBreakdown {
                lexical_rank: Some(i + 1),
                semantic_score: None,
                rrf_score: 1.0 / (61 + i) as f64,
            },
        })
}

pub fn lexical_fallback_result<'a>(
    lexical: Vec<&'a VaultNote>,
    provider: impl Into<String>,
    model_id: impl Into<String>,
    reason: Option<String>,
) -> FusionResult<'a> {
    FusionResult {
        notes: lexical_hits(lexical).collect(),
        retrieval: RetrievalMeta::fallback(provider, model_id, reason),
    }
}

pub struct QueryVector {
    root: PathBuf,
    history_generation: String,
    config: Option<Config>,
    generation: String,
    values: Vec<f32>,
    minimum_cosine: f64,
    pub(crate) retrieval: RetrievalMeta,
}

pub async fn query(root: &Path, text: Option<&str>) -> Option<QueryVector> {
    query_with_meta(root, text).await.0
}
pub async fn context_query(root: &Path, text: Option<&str>) -> Option<QueryVector> {
    context_query_with_meta(root, text).await.0
}
pub async fn query_with_meta(
    root: &Path,
    text: Option<&str>,
) -> (Option<QueryVector>, RetrievalMeta) {
    query_in(default_home(root), root, text, false).await
}
pub async fn context_query_with_meta(
    root: &Path,
    text: Option<&str>,
) -> (Option<QueryVector>, RetrievalMeta) {
    query_in(default_home(root), root, text, true).await
}
/// Injected providers default to a minimum cosine of 0.5 when omitted from embedding.json.
/// Context retrieval still requires explicit context_minimum_cosine.
pub async fn query_with_backend(
    root: &Path,
    text: Option<&str>,
    backend: Arc<dyn VectorBackend>,
) -> (Option<QueryVector>, RetrievalMeta) {
    query_with_mode(root, text, false, backend, None).await
}
pub async fn context_query_with_backend(
    root: &Path,
    text: Option<&str>,
    backend: Arc<dyn VectorBackend>,
) -> (Option<QueryVector>, RetrievalMeta) {
    query_with_mode(root, text, true, backend, None).await
}

#[derive(Clone, Copy)]
struct QueryScope<'a> {
    store: &'a VaultStore,
    query: &'a ContextQuery,
    history_workspace: Option<&'a str>,
}

impl QueryScope<'_> {
    /// Probe only partitions the request can use. Never hold a Vault lock
    /// across inference. Ranking checks visibility and revision again.
    async fn has_vectors(
        self, cfg: &Config, generation: &str, dimensions: usize, context: bool, http: bool,
    ) -> Result<bool, String> {
        let store = self.store.clone();
        let query = self.query.clone();
        let workspace = self.history_workspace.filter(|ws| {
            cfg.all_history_workspaces || cfg.history_workspaces.iter().any(|w| w == ws)
        }).map(str::to_owned);
        let history_generation = cfg.history_generation(generation);
        let generation = generation.to_owned();
        tokio::task::spawn_blocking(move || {
            let db = cache(store.root(), false)?;
            if let Some(workspace) = workspace
                && history::has_current_vectors(&db, &store, &history_generation, &workspace, dimensions)
            {
                return Ok(true);
            }
            // Before sending text to an external provider, also exclude stale
            // cache entries left by direct edits outside the application.
            if http {
                return store.has_visible_vector(&db, &generation, &query, context, dimensions);
            }
            let mut cached = usable_vectors(&db,
                "SELECT 1 FROM usable WHERE generation=?2 AND note_key GLOB ?3 LIMIT 1",
            ).map_err(|e| e.to_string())?;
            for prefix in query.vector_prefixes() {
                let pattern = format!("{}*", prefix.replace('[', "[[]"));
                if cached.exists(params![dimensions, generation, pattern]).map_err(|e| e.to_string())? {
                    return Ok(true);
                }
            }
            Ok(false)
        }).await.map_err(|_| "could not check query scope".to_owned())?
    }
}

// Catalog file digests determine the native vector space before reading the
// weights. Include the matching Hash space in case loading the model fails.
// The resolved provider is checked again after a potentially slow cold start.
async fn onnx_candidates(
    scope: QueryScope<'_>, cfg: &Config, generation: &str, context: bool,
) -> Result<bool, String> {
    if !cache_exists(scope.store.root())? {
        return Ok(false);
    }
    if scope.has_vectors(cfg, generation, cfg.dimensions, context, false).await? {
        return Ok(true);
    }
    let hash = Config::hash_generation(cfg.dimensions);
    scope.has_vectors(cfg, &hash, cfg.dimensions, context, false).await
}

pub(crate) async fn scoped_query(
    home: &Path, store: &VaultStore, query: &ContextQuery,
    history_workspace: Option<&str>, context: bool,
) -> (Option<QueryVector>, RetrievalMeta) {
    let scope = QueryScope { store, query, history_workspace };
    configured_query(home, store.root(), query.query.as_deref(), context, Some(scope)).await
}

pub async fn query_in(
    home: &Path, root: &Path, text: Option<&str>, context: bool,
) -> (Option<QueryVector>, RetrievalMeta) {
    configured_query(home, root, text, context, None).await
}

async fn configured_query(
    home: &Path, root: &Path, text: Option<&str>, context: bool, scope: Option<QueryScope<'_>>,
) -> (Option<QueryVector>, RetrievalMeta) {
    let fallback = |reason: &str| (None, RetrievalMeta::fallback("none", "", Some(reason.into())));
    if text.is_none_or(|s| s.trim().is_empty()) {
        return fallback("empty_query");
    }
    let config = match Config::load(root) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return fallback("unconfigured"),
        Err(_) => return fallback("invalid_config"),
    };
    if !config.enabled {
        return fallback("disabled");
    }
    if context && config.context_minimum_cosine.is_none() {
        return fallback("context_disabled");
    }
    if let (Some(scope), Some(generation)) = (scope, config.catalog_generation()) {
        let skipped = |reason: &str| {
            (None, RetrievalMeta::fallback("onnx", &config.model, Some(reason.into())))
        };
        if text.is_some_and(|s| scan_for_secrets(s.trim())) {
            return skipped("secret_filtered");
        }
        match onnx_candidates(scope, &config, &generation, context).await {
            Ok(true) => {}
            Ok(false) => return skipped("no_cached_vectors"),
            Err(_) => return skipped("cache_unavailable"),
        }
    }
    let Ok(backend) = EmbedProviderBackend::load(home, &config).await else {
        return fallback("provider_unavailable");
    };
    query_with_mode(root, text, context, backend, scope).await
}

async fn query_with_mode(
    root: &Path,
    text: Option<&str>,
    context: bool,
    backend: Arc<dyn VectorBackend>,
    scope: Option<QueryScope<'_>>,
) -> (Option<QueryVector>, RetrievalMeta) {
    let engine = match Vectorizer::load(root, backend) {
        Ok(engine) => engine,
        Err(_) => return (None, RetrievalMeta::fallback("none", "", Some("invalid_config".into()))),
    };
    let provider = engine.backend.provider_name();
    let model_id = engine.backend.model_id();
    let fallback = |reason: &str| {
        (
            None,
            RetrievalMeta::fallback(provider, model_id, Some(reason.into())),
        )
    };
    let text = text.unwrap_or_default().trim();
    if text.is_empty() {
        return fallback("empty_query");
    }
    if scan_for_secrets(text) {
        return fallback("secret_filtered");
    }
    let minimum_cosine = if context {
        let Some(threshold) = engine.cfg.context_minimum_cosine else {
            return fallback("context_disabled");
        };
        threshold
    } else {
        engine.cfg.minimum_cosine
    };
    let path = root.join(CACHE);
    if check_vault_path(root, &path).is_err() {
        return fallback("cache_unavailable");
    }
    if !path.is_file() {
        return fallback("no_cached_vectors");
    }
    let generation = &engine.generation;
    let history_generation = engine.cfg.history_generation(generation);
    let present = match scope {
        Some(scope) => scope.has_vectors(
            &engine.cfg, generation, engine.backend.dimensions(), context, provider == "http",
        ).await,
        None => cache(root, false).and_then(|db| {
            usable_vectors(&db, "SELECT 1 FROM usable WHERE generation IN (?2,?3) LIMIT 1")
                .and_then(|mut s| s.exists(params![engine.backend.dimensions(), generation, if context { generation } else { &history_generation }]))
                .map_err(|e| e.to_string())
        }),
    };
    match present {
        Ok(true) => {}
        Ok(false) => return fallback("no_cached_vectors"),
        Err(_) => return fallback("cache_unavailable"),
    }
    if engine.check_generation(root, Some(&history_generation)).is_err() {
        return fallback("configuration_changed");
    }
    let result = engine
        .embed_query(
            vec![bounded(&engine.query_prefix(), text)],
            INTERACTIVE_TIMEOUT,
        )
        .await;
    let Some(values) = result.ok().and_then(|mut v| v.pop()) else {
        return fallback("provider_unavailable");
    };
    if engine.check_generation(root, Some(&history_generation)).is_err() {
        return fallback("configuration_changed");
    }
    let retrieval = RetrievalMeta {
        mode: RetrievalMode::Hybrid,
        provider: provider.into(),
        model_id: model_id.into(),
        degraded_reason: engine.backend.degraded_reason().map(str::to_owned),
    };
    let vector = QueryVector {
        root: root.to_owned(),
        history_generation,
        config: engine.present.then_some(engine.cfg),
        generation: engine.generation,
        values,
        minimum_cosine,
        retrieval: retrieval.clone(),
    };
    (Some(vector), retrieval)
}

impl QueryVector {
    // A prepared query can wait for a Vault snapshot while the operator
    // pauses inference, changes the provider or narrows history access.
    fn settings_current(&self) -> bool {
        Config::load(&self.root).is_ok_and(|current| current == self.config)
    }

    pub(crate) fn belongs_to(&self, root: &Path) -> bool {
        self.root == root
    }

    fn cached_similarity(&self, blob: &[u8], norm: f64) -> Option<f64> {
        if blob.len() != self.values.len() || !norm.is_finite() || norm <= 1e-12 {
            return None;
        }
        let score = cosine_similarity_quantized(&self.values, blob, norm);
        score.is_finite().then_some(score)
    }

    pub(crate) fn fuse<'a>(
        &self,
        root: &Path,
        lexical: Vec<&'a VaultNote>,
        visible: impl Iterator<Item = &'a VaultNote>,
    ) -> Vec<&'a VaultNote> {
        self.fuse_with_explain(root, lexical, visible)
            .notes
            .into_iter()
            .map(|n| n.note)
            .collect()
    }

    pub fn fuse_with_explain<'a>(
        &self,
        root: &Path,
        lexical: Vec<&'a VaultNote>,
        visible: impl Iterator<Item = &'a VaultNote>,
    ) -> FusionResult<'a> {
        let fallback = |notes, reason: &str| {
            lexical_fallback_result(
                notes,
                &self.retrieval.provider,
                &self.retrieval.model_id,
                Some(reason.into()),
            )
        };
        if !self.belongs_to(root) {
            return fallback(lexical, "root_mismatch");
        }
        if !self.settings_current() {
            return fallback(lexical, "configuration_changed");
        }
        let candidates: HashMap<_, _> = visible.map(|n| (n.key(), n)).collect();
        let compute = || -> rusqlite::Result<(Vec<_>, bool)> {
            let db = cache(root, false).map_err(|_| rusqlite::Error::InvalidQuery)?;
            // Probe the composite key for this request instead of reading
            // every other workspace's vector across the entire generation.
            let keys = json!(candidates.keys().collect::<Vec<_>>()).to_string();
            let mut stmt = usable_vectors(&db,
                "SELECT note_key,etag,blob,norm FROM usable WHERE generation=?2
                 AND note_key IN (SELECT value FROM json_each(?3))",
            )?;
            let mut rows = stmt.query(params![self.values.len(), &self.generation, keys])?;
            let mut hits = Vec::new();
            let mut compared = false;
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let Some(note) = candidates.get(&key) else {
                    continue;
                };
                if row.get::<_, String>(1)? != note.etag {
                    continue;
                }
                let blob: Vec<u8> = row.get(2)?;
                let Some(score) = self.cached_similarity(&blob, row.get(3)?) else {
                    continue;
                };
                compared = true;
                if score >= self.minimum_cosine {
                    hits.push((*note, score));
                }
            }
            Ok((hits, compared))
        };
        let Ok((mut hits, compared)) = compute() else {
            return fallback(lexical, "cache_unavailable");
        };
        if !compared {
            return fallback(lexical, "no_cached_vectors");
        }
        hits.sort_by(|(a, x), (b, y)| y.total_cmp(x).then_with(|| a.key().cmp(&b.key())));
        let mut combined: HashMap<_, _> = lexical_hits(lexical)
            .map(|hit| (hit.note.key(), hit))
            .collect();
        // Search reports the full hit count and applies its limit after fusion.
        // A shorter vector list silently lost semantic-only matches on later pages.
        for (i, (note, score)) in hits.into_iter().enumerate() {
            let hit = combined.entry(note.key()).or_insert(FusedNote {
                note,
                score_breakdown: ScoreBreakdown {
                    lexical_rank: None,
                    semantic_score: None,
                    rrf_score: 0.0,
                },
            });
            hit.score_breakdown.semantic_score = Some(score);
            hit.score_breakdown.rrf_score += 0.85 / (61 + i) as f64;
        }
        let mut notes: Vec<_> = combined.into_values().collect();
        notes.sort_by(|a, b| {
            let (x, y) = (&a.score_breakdown, &b.score_breakdown);
            y.rrf_score
                .total_cmp(&x.rrf_score)
                .then_with(|| {
                    x.lexical_rank
                        .unwrap_or(usize::MAX)
                        .cmp(&y.lexical_rank.unwrap_or(usize::MAX))
                })
                .then_with(|| a.note.key().cmp(&b.note.key()))
        });
        FusionResult {
            notes,
            retrieval: self.retrieval.clone(),
        }
    }
}

#[test]
fn model_configuration_rejects_insecure_and_ambiguous_endpoints_before_inference() {
    let dir = tempfile::tempdir().unwrap();
    let valid = |endpoint: &str| {
        let cfg = json!({"endpoint": endpoint, "model":"fixture", "revision":"1",
            "dimensions": 2, "minimum_cosine": 0.9});
        fs::write(dir.path().join(CONFIG), cfg.to_string()).unwrap();
        Config::load(dir.path()).is_ok()
    };
    assert!(valid("http://127.0.0.1:11435/v1/embeddings"));
    assert!(valid("http://[::1]:11435/v1/embeddings"));
    assert!(valid("http://localhost/v1/embeddings"));
    assert!(valid("https://example.invalid/v1/embeddings"));
    for url in [
        "http://example.invalid/v1/embeddings",
        "https://user@example.invalid/v1/embeddings",
        "https://@example.invalid/v1/embeddings",
        "https://example.invalid/v1/embeddings#fragment",
        "https://example.invalid/x/../v1/embeddings",
        "https://example.invalid/v1/embeddings?query",
        "https://example.invalid/other",
        "http://192.0.2.1/v1/embeddings",
        "http://user@127.0.0.1/v1/embeddings",
        "http://127.0.0.1/v1/embeddings?target=remote",
        "http://127.0.0.1/other",
    ] {
        assert!(!valid(url), "{url}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    pub(super) struct Mock {
        pub inputs: Mutex<Vec<String>>,
        pub unavailable: bool,
        pub stall: bool,
        pub rotate: bool,
        pub malformed: bool,
        pub applies_prefixes: bool,
    }

    impl VectorBackend for Mock {
        fn provider_name(&self) -> &str {
            "hash"
        }
        fn model_id(&self) -> &str {
            "fixture"
        }
        fn dimensions(&self) -> usize {
            2
        }
        fn generation_key(&self) -> String {
            if self.rotate && !self.inputs.lock().unwrap().is_empty() {
                return "fixture-v2".into();
            }
            "fixture-v1".into()
        }
        fn applies_prefixes(&self) -> bool {
            self.applies_prefixes
        }
        fn embed(&self, inputs: Vec<String>, _: Duration) -> EmbeddingFuture<'_> {
            Box::pin(async move {
                if self.unavailable {
                    return Err("offline".into());
                }
                if self.malformed {
                    return Ok(vec![vec![f32::NAN, 0.0]]);
                }
                if self.stall {
                    std::future::pending::<()>().await;
                }
                let vectors = inputs
                    .iter()
                    .map(|text| {
                        if text.contains("unrelated") {
                            vec![0., 1.]
                        } else {
                            vec![1., 0.]
                        }
                    })
                    .collect();
                self.inputs.lock().unwrap().extend(inputs);
                Ok(vectors)
            })
        }
    }

    fn save(store: &VaultStore, id: &str, content: &str, draft: bool) -> VaultNote {
        let req = serde_json::from_value(json!({
            "scope":"global","type":"project","id":id,"title":id,"content":content,"draft":draft
        }))
        .unwrap();
        store.upsert(req, None).unwrap()
    }

    #[tokio::test]
    async fn sync_is_best_effort_and_only_publishes_current_vectors() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let store = VaultStore::new(root);
        let mock = Arc::new(Mock::default());
        let note = save(&store, "live", "orchard", false);
        assert_eq!(sync_note_vector(root, &note).await, SyncOutcome::Skipped);
        assert_eq!(
            sync_note_vector_with_backend(root, &note, mock.clone()).await,
            SyncOutcome::Embedded
        );
        assert_eq!(
            known(root, &mock.generation_key()).unwrap()[&note.key()],
            note.etag
        );
        let draft = save(&store, "draft", "private", true);
        assert_eq!(
            sync_note_vector_with_backend(root, &draft, mock.clone()).await,
            SyncOutcome::Skipped
        );
        assert_eq!(*mock.inputs.lock().unwrap(), ["live\norchard"]);
        let edited = save(&store, "live", "different", false);
        for backend in [
            Mock {
                unavailable: true,
                ..Default::default()
            },
            Mock {
                stall: true,
                ..Default::default()
            },
        ] {
            let sync = sync_note_vector_with_backend(root, &edited, Arc::new(backend));
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), sync)
                    .await
                    .unwrap(),
                SyncOutcome::Pending
            );
        }
        assert_eq!(
            sync_note_vector_with_backend(root, &note, mock.clone()).await,
            SyncOutcome::Skipped
        );
        fs::write(root.join(CONFIG), "invalid").unwrap();
        assert_eq!(sync_note_vector(root, &edited).await, SyncOutcome::Pending);
    }

    fn configure_http(root: &Path, endpoint: &str) -> String {
        let cfg = json!({"endpoint":endpoint,"provider":"http",
            "model":"fixture","revision":"one","dimensions":2,"minimum_cosine":0.8});
        fs::write(root.join(CONFIG), cfg.to_string()).unwrap();
        Config::load(root).unwrap().unwrap().generation()
    }

    fn prefix_config_for(model: &str, extra: Value) -> Config {
        let mut value = json!({
            "endpoint": "http://localhost/v1/embeddings",
            "provider": "http",
            "model": model,
            "revision": "one",
            "dimensions": 384,
            "minimum_cosine": 0.8
        });
        if let (Some(base), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
            base.extend(extra.clone());
        }
        serde_json::from_value(value).unwrap()
    }

    fn prefix_config(extra: Value) -> Config {
        prefix_config_for("multilingual-e5-small", extra)
    }

    #[test]
    fn config_prefixes_resolve_catalog_defaults_but_preserve_explicit_values() {
        let omitted = prefix_config(json!({}));
        let nulls = prefix_config(json!({"query_prefix": null, "passage_prefix": null}));
        let empty = prefix_config(json!({"query_prefix": "", "passage_prefix": ""}));
        let custom = prefix_config(json!({"query_prefix": "q: ", "passage_prefix": "p: "}));

        for config in [omitted, nulls] {
            assert_eq!(config.resolved_query_prefix(), "query: ");
            assert_eq!(config.resolved_passage_prefix(), "passage: ");
        }
        assert_eq!(empty.resolved_query_prefix(), "");
        assert_eq!(empty.resolved_passage_prefix(), "");
        assert_eq!(custom.resolved_query_prefix(), "q: ");
        assert_eq!(custom.resolved_passage_prefix(), "p: ");

        let bge = prefix_config_for("bge-small-zh-v1.5", json!({}));
        assert_eq!(bge.resolved_query_prefix(), "为这个句子生成表示以用于检索相关文章：");
        assert_eq!(bge.resolved_passage_prefix(), "");

        let unknown = prefix_config_for("unknown-model", json!({}));
        assert_eq!(unknown.resolved_query_prefix(), "");
        assert_eq!(unknown.resolved_passage_prefix(), "");
    }

    #[test]
    fn generation_changes_when_implicit_catalog_prefixes_replace_explicit_empty_values() {
        let implicit = prefix_config(json!({}));
        let explicit = prefix_config(json!({"query_prefix": "", "passage_prefix": ""}));
        assert_ne!(implicit.generation(), explicit.generation());
    }

    #[tokio::test]
    async fn embed_provider_backend_applies_catalog_prefixes_once_without_double_prefixing() {
        use axum::{Json, Router, http::StatusCode, routing::post};

        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let store = VaultStore::new(root);
        let note = save(&store, "live", "orchard", false);

        // When a backend declares `applies_prefixes() == true`, semantic must not prepend again.
        let cfg = json!({
            "endpoint": "http://localhost/v1/embeddings",
            "provider": "http",
            "model": "multilingual-e5-small",
            "revision": "one",
            "dimensions": 2,
            "minimum_cosine": 0.5
        });
        fs::write(root.join(CONFIG), cfg.to_string()).unwrap();
        let mock = Arc::new(Mock {
            applies_prefixes: true,
            ..Default::default()
        });
        assert_eq!(
            sync_note_vector_with_backend(root, &note, mock.clone()).await,
            SyncOutcome::Embedded
        );
        assert!(query_with_backend(root, Some("fruit"), mock.clone()).await.0.is_some());
        assert_eq!(*mock.inputs.lock().unwrap(), ["live\norchard", "fruit"]);

        // End-to-end EmbedProviderBackend + HttpProvider applies catalog prefixes exactly once.
        let dir2 = tempfile::tempdir().unwrap();
        let root2 = dir2.path();
        let store2 = VaultStore::new(root2);
        let note2 = save(&store2, "live", "orchard", false);
        let received = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let seen = received.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/embeddings", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/v1/embeddings",
            post(move |Json(body): Json<Value>| {
                let seen = seen.clone();
                async move {
                    let inputs = body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                        .collect();
                    seen.lock().unwrap().push(inputs);
                    (
                        StatusCode::OK,
                        Json(json!({"model": "multilingual-e5-small", "data": [{"index": 0, "embedding": [1.0, 0.0]}]})),
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let embed_cfg = embed::EmbeddingConfig {
            provider: embed::EmbeddingProviderKind::Http,
            endpoint: Some(endpoint.clone()),
            model: "multilingual-e5-small".into(),
            dimensions: 2,
            ..Default::default()
        };
        fs::write(
            root2.join(CONFIG),
            json!({
                "endpoint": endpoint,
                "provider": "http",
                "model": "multilingual-e5-small",
                "revision": embed_cfg.revision,
                "dimensions": 2,
                "minimum_cosine": 0.5
            })
            .to_string(),
        )
        .unwrap();
        let backend = EmbedProviderBackend::load(root2, &embed_cfg).await.unwrap();
        assert_eq!(
            sync_note_vector_with_backend(root2, &note2, backend.clone()).await,
            SyncOutcome::Embedded
        );
        assert!(query_with_backend(root2, Some("fruit"), backend).await.0.is_some());
        server.abort();
        assert_eq!(
            *received.lock().unwrap(),
            vec![
                vec!["passage: live\norchard".to_owned()],
                vec!["query: fruit".to_owned()],
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_cache_link_is_unavailable_even_when_target_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let store = VaultStore::new(root);
        let generation = configure_http(root, "http://localhost/v1/embeddings");
        let target = root.join("missing");
        std::os::unix::fs::symlink(&target, root.join(CACHE)).unwrap();
        assert!(delete_note_vector(root, "note").is_err());
        assert!(prune_stale_vectors(&store, &generation).is_err());
        assert!(known(root, &generation).is_err());
        let (query, meta) = query_with_meta(root, Some("fruit")).await;
        assert!(query.is_none());
        assert_eq!(meta.mode, RetrievalMode::LexicalFallback);
        assert_eq!(meta.degraded_reason.as_deref(), Some("cache_unavailable"));
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn failing_loopback_http_defers_sync_and_falls_back_to_lexical() {
        use axum::{Json, Router, http::StatusCode, routing::post};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let store = VaultStore::new(root);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        configure_http(
            root,
            &format!("http://{}/v1/embeddings", listener.local_addr().unwrap()),
        );
        let requests = Arc::new(AtomicUsize::new(0));
        let calls = requests.clone();
        let app = Router::new().route("/v1/embeddings", post(move || {
            let first = calls.fetch_add(1, Ordering::Relaxed) == 0;
            async move {
                // Seed a real current vector so the query must contact the provider.
                if first {
                    (StatusCode::OK, Json(json!({"model":"fixture","data":[{"index":0,"embedding":[1.0,0.0]}]})))
                } else {
                    (StatusCode::INTERNAL_SERVER_ERROR, Json(Value::Null))
                }
            }
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cached = save(&store, "cached", "orchard", false);
        assert_eq!(sync_note_vector(root, &cached).await, SyncOutcome::Embedded);
        let pending = save(&store, "pending", "pear", false);
        assert_eq!(sync_note_vector(root, &pending).await, SyncOutcome::Pending);
        let (query, meta) = query_with_meta(root, Some("fruit")).await;
        server.abort();
        assert_eq!(requests.load(Ordering::Relaxed), 3);
        assert!(query.is_none());
        assert_eq!(meta.mode, RetrievalMode::LexicalFallback);
        assert_eq!(
            meta.degraded_reason.as_deref(),
            Some("provider_unavailable")
        );
        assert_eq!(
            vault_progress(&store),
            VaultProgress {
                total: 2,
                embedded: 1,
                pending: 1
            }
        );
    }

    #[tokio::test]
    async fn progress_and_cleanup_track_eligible_notes_across_generations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let store = VaultStore::new(root);
        let generation = configure_http(root, "http://localhost/v1/embeddings");
        let note = save(&store, "live", "orchard", false);
        save(&store, "future", "later", true);
        assert_eq!(delete_note_vector(root, &note.key()).unwrap(), 0);
        assert_eq!(prune_stale_vectors(&store, &generation).unwrap(), 0);
        assert!(!root.join(CACHE).exists());
        assert_eq!(
            vault_progress(&store),
            VaultProgress {
                total: 1,
                embedded: 0,
                pending: 1
            }
        );
        let mock = Arc::new(Mock::default());
        let result = backfill_with_backend(store.clone(), false, mock.clone())
            .await
            .unwrap();
        assert_eq!(result["embedded"], 1);
        assert_eq!(vault_progress(&store).pending, 1);
        assert_eq!(
            vault_progress_with_backend(&store, mock.as_ref()).embedded,
            1
        );
        cache(root, true)
            .unwrap()
            .execute(
                "INSERT INTO vector SELECT ?1,note_key,etag,blob,norm FROM vector",
                [&generation],
            )
            .unwrap();
        assert_eq!(vault_progress(&store).embedded, 1);
        let db = cache(root, false).unwrap();
        let reader = db.unchecked_transaction().unwrap();
        assert_eq!(
            reader
                .query_row("SELECT count(*) FROM vector", [], |r| r.get::<_, usize>(0))
                .unwrap(),
            2
        );
        let archived = save(&store, "live", "orchard", true);
        // A standalone Vault has no SessionGraph index. Its own cache must
        // nevertheless drop both generations as soon as a note becomes a draft.
        assert_eq!(delete_note_vector(root, &archived.key()).unwrap(), 0);
        assert_eq!(reader.query_row("SELECT count(*) FROM vector", [], |r| r.get::<_, usize>(0)).unwrap(), 2);
        assert!(known(root, &generation).unwrap().is_empty());
        assert!(known(root, &mock.generation_key()).unwrap().is_empty());
        assert_eq!(vault_progress(&store).total, 0);
        drop(reader);
        save(&store, "live", "orchard", false);
        let current = save(&store, "current", "unchanged", false);
        save(&store, "removed", "old", false);
        save(&store, "archived", "old", false);
        backfill_with_backend(store.clone(), false, mock.clone())
            .await
            .unwrap();
        store.delete("removed", None).unwrap();
        save(&store, "archived", "old", true);
        assert_eq!(known(root, &mock.generation_key()).unwrap().len(), 2);
        // Simulate a direct Markdown edit outside the Memory service.
        let live = root.join("global/project/live.md");
        fs::write(&live, fs::read_to_string(&live).unwrap().replace("orchard", "new")).unwrap();
        assert_eq!(
            vault_progress_with_backend(&store, mock.as_ref()).pending,
            1
        );
        assert_eq!(
            prune_stale_vectors(&store, &mock.generation_key()).unwrap(),
            1
        );
        assert_eq!(
            known(root, &mock.generation_key()).unwrap(),
            HashMap::from([(current.key(), current.etag)])
        );
        assert_eq!(
            prune_stale_vectors(&store, &mock.generation_key()).unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn duplicate_lexical_keys_keep_first_note_and_gapless_rrf_ranks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let store = VaultStore::new(root);
        let a = save(&store, "alpha", "orchard", false);
        let b = save(&store, "beta", "orchard", false);
        let later_b = b.clone();
        let mock = Arc::new(Mock::default());
        backfill_with_backend(store, false, mock.clone())
            .await
            .unwrap();
        let vector = query_with_backend(root, Some("fruit"), mock)
            .await
            .0
            .unwrap();
        let lexical = vec![&b, &later_b, &a, &later_b];
        let result = vector.fuse_with_explain(root, lexical.clone(), [&b, &a].into_iter());
        assert_eq!(
            result,
            vector.fuse_with_explain(root, vec![&b, &a], [&a, &b].into_iter())
        );
        let [first, second] = result.notes.as_slice() else {
            panic!("expected two unique hits")
        };
        assert!(std::ptr::eq(first.note, &b));
        assert_eq!(first.score_breakdown.lexical_rank, Some(1));
        assert_eq!(first.score_breakdown.rrf_score, 1.0 / 61.0 + 0.85 / 62.0);
        assert_eq!(second.note, &a);
        assert_eq!(second.score_breakdown.lexical_rank, Some(2));
        assert_eq!(second.score_breakdown.rrf_score, 1.0 / 62.0 + 0.85 / 61.0);
        let fallback = lexical_fallback_result(lexical, "hash", "fixture", None);
        assert_eq!(fallback.notes.len(), 2);
        assert!(std::ptr::eq(fallback.notes[0].note, &b));
        assert_eq!(fallback.notes[1].score_breakdown.rrf_score, 1.0 / 62.0);
    }

    #[tokio::test]
    async fn changed_settings_discard_a_prepared_query_before_ranking() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let store = VaultStore::new(root);
        configure_http(root, "http://localhost/v1/embeddings");
        let note = save(&store, "tree", "orchard", false);
        let mock = Arc::new(Mock::default());
        backfill_with_backend(store, false, mock.clone()).await.unwrap();
        let (query, _) = query_with_backend(root, Some("fruit"), mock).await;
        let query = query.unwrap();
        let mut cfg = Config::load(root).unwrap().unwrap();
        cfg.enabled = false;
        embed::save_config(root, &cfg).unwrap();
        let result = query.fuse_with_explain(root, vec![], [&note].into_iter());
        assert!(result.notes.is_empty());
        assert_eq!(result.retrieval.degraded_reason.as_deref(), Some("configuration_changed"));
    }

    #[tokio::test]
    async fn semantic_only_results_keep_full_count_and_stable_order_beyond_eighty() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let store = VaultStore::new(root);
        let backend = Arc::new(Mock::default());
        for i in 0..97 {
            save(&store, &format!("tree-{i:02}"), "orchard", false);
        }
        for _ in 0..7 {
            backfill_with_backend(store.clone(), false, backend.clone()).await.unwrap();
        }
        let (vector, meta) = query_with_backend(root, Some("fruit"), backend).await;
        let search = |limit| {
            let q = ContextQuery {
                query: Some("fruit".to_owned()),
                limit: Some(limit),
                ..Default::default()
            };
            store.search_ranked_with_retrieval(&q, vector.as_ref(), &meta, false).unwrap()
        };
        let page = search(80);
        let all = search(200);
        assert_eq!(page["total"], 97);
        assert_eq!(page["truncated"], true);
        assert_eq!(all["total"], 97);
        assert_eq!(all["truncated"], false);
        let notes = all["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 97);
        assert_eq!(page["notes"].as_array().unwrap(), &notes[..80]);
        assert_eq!(notes[96]["id"], "tree-96");
        assert!(notes.iter().all(|n| n["score_breakdown"]["lexical_rank"].is_null()
            && n["score_breakdown"]["semantic_score"] == 1.0));
    }

    #[tokio::test]
    async fn fusion_explains_exact_scores_and_fallback_metadata() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let store = VaultStore::new(root);
        let mock = Arc::new(Mock::default());
        let a = save(&store, "alpha", "orchard", false);
        let b = save(&store, "beta", "orchard", false);
        let c = save(&store, "gamma", "unrelated", false);
        let d = save(&store, "delta", "orchard", false);
        let visible = [&d, &c, &b, &a];
        let lexical = vec![&c, &b];
        let (_, skipped) = query_with_meta(root, Some("fruit")).await;
        assert_eq!(skipped.degraded_reason.as_deref(), Some("unconfigured"));
        let (_, missing) = query_with_backend(root, Some("fruit"), mock.clone()).await;
        assert_eq!(
            missing.degraded_reason.as_deref(),
            Some("no_cached_vectors")
        );
        backfill_with_backend(store.clone(), false, mock.clone())
            .await
            .unwrap();
        let (query, meta) = query_with_backend(root, Some("fruit"), mock.clone()).await;
        assert_eq!(meta.mode, RetrievalMode::Hybrid);
        assert_eq!(meta.provider, "hash");
        assert_eq!(meta.model_id, "fixture");
        assert_eq!(meta.degraded_reason, None);
        let vector = query.unwrap();
        let result = vector.fuse_with_explain(root, lexical.clone(), visible.into_iter());
        assert_eq!(result.retrieval, meta);
        let ranked: Vec<_> = result.notes.iter().map(|hit| hit.note).collect();
        assert_eq!(ranked, [&b, &c, &a, &d]);
        assert_eq!(
            ranked,
            vector.fuse(root, lexical.clone(), visible.into_iter().rev())
        );
        assert_eq!(
            result.notes[0].score_breakdown,
            ScoreBreakdown {
                lexical_rank: Some(2),
                semantic_score: Some(1.0),
                rrf_score: 1.0 / 62.0 + 0.85 / 62.0
            }
        );
        assert_eq!(
            result.notes[1].score_breakdown,
            ScoreBreakdown {
                lexical_rank: Some(1),
                semantic_score: None,
                rrf_score: 1.0 / 61.0
            }
        );
        assert_eq!(
            result.notes[2].score_breakdown,
            ScoreBreakdown {
                lexical_rank: None,
                semantic_score: Some(1.0),
                rrf_score: 0.85 / 61.0
            }
        );
        let decoded: OwnedFusionResult = serde_json::from_value(json!(result)).unwrap();
        assert_eq!(json!(decoded), json!(result));
        let (_, disabled) = context_query_with_backend(root, Some("fruit"), mock).await;
        assert_eq!(
            disabled.degraded_reason.as_deref(),
            Some("context_disabled")
        );
        let offline = Arc::new(Mock {
            unavailable: true,
            ..Default::default()
        });
        let (query, meta) = query_with_backend(root, Some("fruit"), offline).await;
        assert!(query.is_none());
        assert_eq!(
            meta.degraded_reason.as_deref(),
            Some("provider_unavailable")
        );
        assert_eq!(json!(meta.mode), "lexical_fallback");
        let fallback = lexical_fallback_result(
            lexical.clone(),
            "hash",
            "fixture",
            meta.degraded_reason.clone(),
        );
        assert_eq!(fallback.retrieval, meta);
        assert_eq!(fallback.notes[1].score_breakdown.lexical_rank, Some(2));
        assert_eq!(fallback.notes[1].score_breakdown.rrf_score, 1.0 / 62.0);
        assert_eq!(fallback.notes[0].note, &c);
        let mismatch = vector.fuse_with_explain(&root.join("other"), lexical, visible.into_iter());
        assert_eq!(mismatch.retrieval.mode, RetrievalMode::LexicalFallback);
        fs::write(root.join(CONFIG), "invalid").unwrap();
        let (_, invalid) = query_with_meta(root, Some("fruit")).await;
        assert_eq!(invalid.degraded_reason.as_deref(), Some("invalid_config"));
    }

    // Exercise the sensitive-input branch without creating credential fixtures.
    #[tokio::test]
    async fn sensitive_note_is_skipped_before_calling_the_backend() {
        let home = tempfile::tempdir().unwrap();
        let store = VaultStore::new(home.path());
        let note = save(&store, "note", "omit this line", false);
        let mock = Arc::new(Mock::default());
        let result = sync_note(store.root(), &note, Some(mock.clone()), |s| {
            s.contains("omit this line")
        })
        .await;
        assert_eq!(result, SyncOutcome::Skipped);
        assert!(mock.inputs.lock().unwrap().is_empty());
        assert!(!store.root().join(CACHE).exists());
    }

    #[tokio::test]
    async fn sync_discards_invalid_vectors_and_model_changes_during_inference() {
        let home = tempfile::tempdir().unwrap();
        let store = VaultStore::new(home.path());
        let note = save(&store, "live", "orchard", false);
        for backend in [
            Mock {
                malformed: true,
                ..Default::default()
            },
            Mock {
                rotate: true,
                ..Default::default()
            },
        ] {
            let outcome =
                sync_note_vector_with_backend(store.root(), &note, Arc::new(backend)).await;
            assert_eq!(outcome, SyncOutcome::Pending);
            assert!(!store.root().join(CACHE).exists());
        }
    }
}
