//! Optional embedding inference. An index entry is usable only for a current, visible note.
mod history;
use crate::{
    embed::{self, EmbedPurpose, EmbedProvider, EmbeddingConfig, ModelCatalog},
    vault::{VaultNote, VaultStore},
};
use flock_sessiongraph::embed::{cosine_similarity_quantized, quantize_i8};
use flock_sessiongraph::vault::{check_vault_path, scan_for_secrets};
pub use history::{
    HistoryProgress, HistoryWorkspacesMode, history_progress, history_progress_with_backend,
};
use reqwest::{Client, Url};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const CONFIG: &str = "embedding.json";
const CACHE: &str = ".embedding-v1.sqlite3";
const BATCH: usize = 16;
const DEFAULT_MINIMUM_COSINE: f64 = 0.5;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    model: String,
    #[serde(default)]
    revision: String,
    #[serde(default)]
    dimensions: usize,
    #[serde(default)]
    minimum_cosine: Option<f64>,
    #[serde(default)]
    history_workspaces: Vec<String>,
    #[serde(default)]
    all_history_workspaces: bool,
    #[serde(default)]
    background: bool,
    #[serde(default)]
    context_minimum_cosine: Option<f64>,
    #[serde(default)]
    query_prefix: Option<String>,
    #[serde(default)]
    passage_prefix: Option<String>,
    #[serde(default)]
    mirror_url: Option<String>,
    #[serde(default)]
    local_model_dir: Option<PathBuf>,
}
impl Config {
    fn resolved_query_prefix(&self) -> String {
        self.query_prefix
            .clone()
            .unwrap_or_else(|| catalog_prefix(&self.model, true))
    }

    fn resolved_passage_prefix(&self) -> String {
        self.passage_prefix
            .clone()
            .unwrap_or_else(|| catalog_prefix(&self.model, false))
    }

    fn load(root: &Path) -> Result<Option<Self>, String> {
        let Some(config) = Self::read(root)? else {
            return Ok(None);
        };
        if config.provider.as_deref().unwrap_or("http") == "http" {
            config.url()?;
        }
        if config.model.trim().is_empty()
            || config.revision.trim().is_empty()
            || config.minimum_cosine.is_none()
            || !(1..=4096).contains(&config.dimensions)
        {
            return Err("invalid embedding model, dimensions or minimum_cosine".into());
        }
        Ok(Some(config))
    }

    fn read(root: &Path) -> Result<Option<Self>, String> {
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
        let mut config: Self = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
            .map_err(|_| "invalid embedding.json fields")?;
        if config.all_history_workspaces {
            config.history_workspaces.clear();
        } else {
            config.history_workspaces.sort();
            config.history_workspaces.dedup();
            if !config
                .history_workspaces
                .iter()
                .all(|w| history::valid_workspace(w))
            {
                return Err("history_workspaces requires exact absolute paths".into());
            }
        }
        let minimum = config.minimum_cosine.unwrap_or(DEFAULT_MINIMUM_COSINE);
        if !(0.0..1.0).contains(&minimum)
            || config
                .context_minimum_cosine
                .is_some_and(|x| x < minimum || x >= 1.0)
            || config.query_prefix.as_ref().is_some_and(|p| p.len() > 128)
            || config.passage_prefix.as_ref().is_some_and(|p| p.len() > 128)
        {
            return Err("invalid embedding prefixes or minimum_cosine".into());
        }
        Ok(Some(config))
    }
    fn url(&self) -> Result<Url, String> {
        let endpoint = self.endpoint.as_deref().ok_or("missing embedding endpoint")?;
        let url = Url::parse(endpoint).map_err(|_| "invalid embedding endpoint URL")?;
        // URL parsing normalizes dot segments and discards empty userinfo.
        let authority = self
            .endpoint
            .as_deref()
            .unwrap_or_default()
            .split_once("://")
            .and_then(|(_, rest)| rest.strip_suffix("/v1/embeddings"));
        if self.provider.as_deref().is_some_and(|p| p != "http")
            || authority.is_none_or(|a| {
                a.is_empty() || a.contains(['@', '/', '\\']) || a.contains(char::is_whitespace)
            })
            || !(url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url)))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/v1/embeddings"
        {
            return Err("expected HTTPS or loopback HTTP at /v1/embeddings".into());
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
                self.resolved_query_prefix(),
                self.resolved_passage_prefix(),
                self.mirror_url,
                self.local_model_dir
            ])
            .to_string()
            .as_bytes(),
        )
        .to_hex()
        .to_string()
    }
    async fn embed(&self, inputs: Vec<String>, timeout: Duration) -> Result<Vec<Vec<f32>>, String> {
        let url = self.url()?;
        if !is_loopback(&url) && inputs.iter().any(|input| scan_for_secrets(input)) {
            return Err("embedding input filtered".into());
        }
        let len = inputs.len();
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout)
            .connect_timeout(Duration::from_millis(250))
            .build()
            .map_err(|_| "could not build embedding client")?;
        let mut response = client
            .post(url)
            .json(&json!({"model":self.model,"input":inputs,"encoding_format":"float"}))
            .send()
            .await
            .map_err(|_| "embedding service unavailable")?
            .error_for_status()
            .map_err(|_| "embedding request failed")?;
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
                || !valid_embedding(&item.embedding, self.dimensions)
            {
                return Err("invalid embedding dimensions, index or values".into());
            }
            vectors[item.index] = Some(item.embedding);
        }
        Ok(vectors.into_iter().flatten().collect())
    }
}
fn valid_embedding(vector: &[f32], dimensions: usize) -> bool {
    vector.len() == dimensions
        && vector.iter().all(|x| x.is_finite())
        && vector.iter().any(|x| x.abs() > 1e-12)
}

fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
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
    fn applies_prefixes(&self) -> bool {
        false
    }
    fn degraded_reason(&self) -> Option<&str> {
        None
    }
}

pub struct HttpConfigBackend(Config);

impl HttpConfigBackend {
    pub fn load(root: &Path) -> Result<Option<Self>, String> {
        Config::load(root).map(|cfg| cfg.map(Self))
    }
}

impl VectorBackend for HttpConfigBackend {
    fn provider_name(&self) -> &str {
        "http"
    }
    fn model_id(&self) -> &str {
        &self.0.model
    }
    fn dimensions(&self) -> usize {
        self.0.dimensions
    }
    fn generation_key(&self) -> String {
        self.0.generation()
    }
    fn embed(&self, inputs: Vec<String>, timeout: Duration) -> EmbeddingFuture<'_> {
        Box::pin(self.0.embed(inputs, timeout))
    }
}

pub struct EmbedProviderBackend {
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
        let provider_name = match config.provider {
            embed::EmbeddingProviderKind::Hash => "hash",
            embed::EmbeddingProviderKind::Onnx => "onnx",
            embed::EmbeddingProviderKind::Http => "http",
        };
        Ok(Arc::new(Self {
            provider: resolved.provider,
            provider_name: provider_name.into(),
            model_id: config.model.clone(),
            dimensions: config.dimensions,
            generation: backend_generation(config),
            degraded_reason: resolved.degraded_reason,
        }))
    }
}

fn backend_generation(config: &EmbeddingConfig) -> String {
    blake3::hash(
        json!([
            1,
            config.endpoint,
            config.model,
            config.revision,
            config.dimensions,
            config
                .query_prefix
                .clone()
                .unwrap_or_else(|| catalog_prefix(&config.model, true)),
            config
                .passage_prefix
                .clone()
                .unwrap_or_else(|| catalog_prefix(&config.model, false))
        ])
        .to_string()
        .as_bytes(),
    )
    .to_hex()
    .to_string()
}

fn catalog_prefix(model: &str, query: bool) -> String {
    ModelCatalog::default().default_prefix(model, query).into()
}

impl VectorBackend for EmbedProviderBackend {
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
    let config = embed::load_config(memory_dir).map_err(|err| err.to_string())?;
    EmbedProviderBackend::load(flock_home, &config).await
}

struct Vectorizer {
    cfg: Config,
    backend: Arc<dyn VectorBackend>,
    generation: String,
    managed: bool,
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
    fn http(cfg: Config) -> Self {
        let generation = cfg.generation();
        Self {
            backend: Arc::new(HttpConfigBackend(cfg.clone())),
            cfg,
            generation,
            managed: true,
        }
    }

    fn load(root: &Path, backend: Option<Arc<dyn VectorBackend>>) -> Result<Option<Self>, String> {
        let Some(backend) = backend else {
            return Config::load(root).map(|cfg| cfg.map(Self::http));
        };
        let cfg = Config::read(root)?.unwrap_or_default();
        let generation = backend.generation_key();
        if generation.is_empty() || !(1..=4096).contains(&backend.dimensions()) {
            return Err("invalid embedding backend".into());
        }
        Ok(Some(Self {
            cfg,
            backend,
            generation,
            managed: false,
        }))
    }

    fn check_generation(&self, root: &Path, history: Option<&str>) -> Result<(), String> {
        let current = if self.managed {
            Config::load(root)?.ok_or("embedding configuration removed during inference")?
        } else {
            Config::read(root)?.unwrap_or_default()
        };
        if current.generation() != self.cfg.generation()
            || history.is_some_and(|key| current.history_generation(&self.generation) != key)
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

fn known(root: &Path, generation: &str) -> Result<HashMap<String, String>, String> {
    if !cache_exists(root)? {
        return Ok(HashMap::new());
    }
    let db = cache(root, false)?;
    let mut s = db
        .prepare("SELECT note_key,etag FROM vector WHERE generation=?1")
        .map_err(|e| e.to_string())?;
    s.query_map([generation], |r| Ok((r.get(0)?, r.get(1)?)))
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
        let prepared = tokio::task::spawn_blocking(move || {
            let Some(engine) = Vectorizer::load(store.root(), backend)? else {
                return Ok(None);
            };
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
    prefix: Option<&str>,
) -> Result<VaultScan, String> {
    let mut stale = generation
        .map(|g| known(store.root(), g))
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
    let scan = scan_vault(store, Some(generation), None)?;
    remove_stale(store.root(), generation, scan.stale)
}

pub fn vault_progress(store: &VaultStore) -> VaultProgress {
    let generation = Config::load(store.root())
        .ok()
        .flatten()
        .map(|c| c.generation());
    vault_counts(store, generation.as_deref())
}

pub fn vault_progress_with_backend(
    store: &VaultStore,
    backend: &dyn VectorBackend,
) -> VaultProgress {
    vault_counts(store, Some(&backend.generation_key()))
}

fn vault_counts(store: &VaultStore, generation: Option<&str>) -> VaultProgress {
    scan_vault(store, generation, None)
        .or_else(|_| scan_vault(store, None, None))
        .map(|s| s.progress)
        .unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmbeddingProgress {
    pub vault: VaultProgress,
    pub history: HistoryProgress,
}

pub fn embedding_progress(store: &VaultStore) -> EmbeddingProgress {
    let Ok(Some(cfg)) = Config::load(store.root()) else {
        return EmbeddingProgress {
            vault: vault_counts(store, None),
            history: HistoryProgress::default(),
        };
    };
    let generation = cfg.generation();
    EmbeddingProgress {
        vault: vault_counts(store, Some(&generation)),
        history: history::counts(store, &cfg, &generation),
    }
}

pub fn embedding_progress_with_backend(
    store: &VaultStore,
    backend: &dyn VectorBackend,
) -> EmbeddingProgress {
    EmbeddingProgress {
        vault: vault_progress_with_backend(store, backend),
        history: history_progress_with_backend(store, backend),
    }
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
                match batch(store.clone(), Vectorizer::http(cfg), false).await {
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
                && cfg.history_enabled()
                && store.index_path().is_some_and(Path::is_file)
            {
                match batch(store.clone(), Vectorizer::http(cfg), true).await {
                    Ok(v) => more = v["more"] == true,
                    Err(_) => failed = true,
                }
            }
        }
        let delay = if failed {
            tracing::warn!("Embedding batch failed. Retrying in {retry}s");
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
    let Some(config) = Config::load(store.root())? else {
        return Err("configure embedding.json in the Vault first".into());
    };
    batch(store, Vectorizer::http(config), history).await
}

pub async fn backfill_with_backend(
    store: VaultStore,
    history: bool,
    backend: Arc<dyn VectorBackend>,
) -> Result<Value, String> {
    let engine = Vectorizer::load(store.root(), Some(backend))?.ok_or("missing backend")?;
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
        let store = store.clone();
        move || {
            let scan = scan_vault(&store, Some(&generation), Some(&prefix))?;
            remove_stale(store.root(), &generation, scan.stale)?;
            Ok::<_, String>((scan.progress.pending, scan.batch))
        }
    })
    .await
    .map_err(|_| "could not read Vault snapshot")??;
    if pending == 0 {
        return Ok(json!({"generation":generation,"embedded":0,"pending":0}));
    }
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
    fn fallback(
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
    workspaces: Vec<String>,
    all_history_workspaces: bool,
    generation: String,
    values: Vec<f32>,
    minimum_cosine: f64,
    retrieval: RetrievalMeta,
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
    query_with_mode(root, text, false, None).await
}
pub async fn context_query_with_meta(
    root: &Path,
    text: Option<&str>,
) -> (Option<QueryVector>, RetrievalMeta) {
    query_with_mode(root, text, true, None).await
}
/// Injected providers default to a minimum cosine of 0.5 when omitted from embedding.json.
/// Context retrieval still requires explicit context_minimum_cosine.
pub async fn query_with_backend(
    root: &Path,
    text: Option<&str>,
    backend: Arc<dyn VectorBackend>,
) -> (Option<QueryVector>, RetrievalMeta) {
    query_with_mode(root, text, false, Some(backend)).await
}
pub async fn context_query_with_backend(
    root: &Path,
    text: Option<&str>,
    backend: Arc<dyn VectorBackend>,
) -> (Option<QueryVector>, RetrievalMeta) {
    query_with_mode(root, text, true, Some(backend)).await
}

async fn query_with_mode(
    root: &Path,
    text: Option<&str>,
    context: bool,
    backend: Option<Arc<dyn VectorBackend>>,
) -> (Option<QueryVector>, RetrievalMeta) {
    let engine = match Vectorizer::load(root, backend) {
        Ok(Some(engine)) => engine,
        Ok(None) => {
            return (
                None,
                RetrievalMeta::fallback("none", "", Some("unconfigured".into())),
            );
        }
        Err(_) => {
            return (
                None,
                RetrievalMeta::fallback("none", "", Some("invalid_config".into())),
            );
        }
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
        engine.cfg.minimum_cosine.unwrap_or(DEFAULT_MINIMUM_COSINE)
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
    let present = cache(root, false).and_then(|db| {
        db.prepare("SELECT 1 FROM vector WHERE generation IN (?1,?2) LIMIT 1")
            .and_then(|mut s| {
                s.exists(params![
                    generation,
                    if context {
                        generation
                    } else {
                        &history_generation
                    }
                ])
            })
            .map_err(|e| e.to_string())
    });
    match present {
        Ok(true) => {}
        Ok(false) => return fallback("no_cached_vectors"),
        Err(_) => return fallback("cache_unavailable"),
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
    let retrieval = RetrievalMeta {
        mode: RetrievalMode::Hybrid,
        provider: provider.into(),
        model_id: model_id.into(),
        degraded_reason: engine.backend.degraded_reason().map(str::to_owned),
    };
    let vector = QueryVector {
        root: root.to_owned(),
        history_generation,
        workspaces: engine.cfg.history_workspaces,
        all_history_workspaces: engine.cfg.all_history_workspaces,
        generation: engine.generation,
        values,
        minimum_cosine,
        retrieval: retrieval.clone(),
    };
    (Some(vector), retrieval)
}

impl QueryVector {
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
        if self.root != root {
            return fallback(lexical, "root_mismatch");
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
            return fallback(lexical, "cache_unavailable");
        };
        hits.sort_by(|(a, x), (b, y)| y.total_cmp(x).then_with(|| a.key().cmp(&b.key())));
        let mut combined: HashMap<_, _> = lexical_hits(lexical)
            .map(|hit| (hit.note.key(), hit))
            .collect();
        for (i, (note, score)) in hits.into_iter().take(80).enumerate() {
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
        HttpConfigBackend::load(root)
            .unwrap()
            .unwrap()
            .generation_key()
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
        assert_eq!(delete_note_vector(root, &archived.key()).unwrap(), 2);
        assert_eq!(delete_note_vector(root, &archived.key()).unwrap(), 0);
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
        save(&store, "live", "new", false);
        assert_eq!(
            vault_progress_with_backend(&store, mock.as_ref()).pending,
            1
        );
        assert_eq!(
            prune_stale_vectors(&store, &mock.generation_key()).unwrap(),
            3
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
