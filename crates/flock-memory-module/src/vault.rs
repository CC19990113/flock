//! SessionGraph Memory v2. Merge the read routes with ordinary Hub routes
//! and the write routes before the admin middleware. The combined router is
//! available to callers applying the same policy to all endpoints.
//!
//! The configured memory directory contains global/, shared/, workspaces/<name>/
//! and agents/<name>/. Each note is <type>/<id>.md with YAML frontmatter. MEMORY.md
//! at the root and each scope level is derived from those notes.
//!
//! A Vault ID is local to a scope and its key. SessionGraph v7 instead uses
//! a global memory_notes.id. A projection needs an explicit Vault identity
//! and a mapping to scoped IDs before it can reconcile updates and deletes.
//! The session indexer has no configured Vault root or ownership metadata.

pub mod conflicts;
mod journal;
pub mod learning;
pub mod migration;

use crate::{
    embed::{self, EmbeddingConfig, EmbeddingConfigUpdate, EmbeddingProviderKind, ModelCatalog, ModelManager},
    refiner::{self, FlockAgentConfig, LocalModelConfig, MemoryRefiner, RefinerConfigUpdate, RefinerFeatures, RefinerMode},
};
use crate::semantic::VectorBackend;
use crate::semantic;

/// Runtime paths backing the standalone Memory v2 HTTP routes.
#[derive(Clone)]
pub struct MemoryState {
    pub home: PathBuf,
    pub memory_dir: PathBuf,
    pub sessiongraph_db: PathBuf,
    pub model_manager: ModelManager,
}

impl std::fmt::Debug for MemoryState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryState")
            .field("home", &self.home)
            .field("memory_dir", &self.memory_dir)
            .field("sessiongraph_db", &self.sessiongraph_db)
            .finish()
    }
}

use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{ETAG, IF_MATCH},
    },
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use flock_core::now_unix_ms;
use flock_sessiongraph::vault::{self, MemoryMetadata, MemoryScope, MemoryType, MemoryVault};
pub use flock_sessiongraph::vault::{
    INDEX_MAX_BYTES as MEMORY_MAX_BYTES, INDEX_MAX_LINES as MEMORY_MAX_LINES,
};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::Value;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex},
};
use tempfile::TempPath;

pub const DEFAULT_STALENESS_DAYS: u64 = 30;
pub const CONTEXT_TOKEN_LIMIT: usize = 1_000;
const INDEX: &str = "MEMORY.md";
const SYNC_PENDING: &str =
    "Markdown published. SQLite memory sync failed, retry with SessionGraph index.";
const COMPACT: &str = "<!-- compact -->";
const DAY_MS: u64 = 86_400_000;
const SCOPES: [&str; 4] = ["global", "workspace", "agent", "shared"];
const KINDS: [&str; 4] = ["user", "feedback", "project", "reference"];

// A new store is derived for each request. Serialize the complete read/check/
// publish operation across all of them, including reads of the derived indexes.
static VAULT_LOCK: Mutex<()> = Mutex::new(());

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn default_days() -> u64 {
    DEFAULT_STALENESS_DAYS
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultNote {
    pub id: String,
    pub scope: String,
    #[serde(rename = "type", alias = "kind")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "body")]
    pub content: String,
    pub workspace: Option<String>,
    pub agent: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, alias = "isDraft", alias = "is_draft")]
    pub draft: bool,
    /// Unix milliseconds.
    #[serde(alias = "updatedAt")]
    pub updated_at: i64,
    #[serde(default = "default_days", alias = "stalenessDays")]
    pub staleness_days: u64,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub etag: String,
    #[serde(skip)]
    created_at_ms: u64,
    #[serde(skip)]
    source_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultUpsertRequest {
    #[serde(default = "new_id")]
    pub id: String,
    pub scope: String,
    #[serde(rename = "type", alias = "kind")]
    pub kind: String,
    #[serde(default)]
    pub title: String,
    #[serde(alias = "body")]
    pub content: String,
    pub workspace: Option<String>,
    pub agent: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, alias = "isDraft", alias = "is_draft")]
    pub draft: bool,
    #[serde(alias = "stalenessDays")]
    pub staleness_days: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VaultListQuery {
    pub id: Option<String>,
    pub offset: Option<usize>,
    pub scope: Option<String>,
    #[serde(rename = "type", alias = "kind")]
    pub kind: Option<String>,
    pub workspace: Option<String>,
    pub agent: Option<String>,
    pub query: Option<String>,
    #[serde(default, alias = "staleOnly")]
    pub stale_only: bool,
    #[serde(alias = "stalenessDays")]
    pub staleness_days: Option<u64>,
    pub limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VaultDeleteQuery {
    scope: Option<String>,
    workspace: Option<String>,
    agent: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryVaultSnapshot {
    pub notes: Vec<VaultNote>,
    pub total: usize,
    pub etag: String,
    #[serde(rename = "indexLines", alias = "index_lines")]
    pub index_lines: usize,
    #[serde(rename = "indexBytes", alias = "index_bytes")]
    pub index_bytes: usize,
    #[serde(alias = "stalenessDays")]
    pub staleness_days: u64,
    pub stale: bool,
    #[serde(alias = "memoryMd")]
    pub memory_md: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryVaultSaveResponse {
    pub note: VaultNote,
    pub etag: String,
    #[serde(rename = "indexLines")]
    pub index_lines: usize,
    #[serde(rename = "indexBytes")]
    pub index_bytes: usize,
    pub memory_md: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ConsolidateRequest {
    pub scope: Option<String>,
    #[serde(alias = "type")]
    pub kind: Option<String>,
    pub workspace: Option<String>,
    pub agent: Option<String>,
    pub query: Option<String>,
    pub id: Option<String>,
    #[serde(default, alias = "staleOnly")]
    pub stale_only: bool,
    #[serde(alias = "stalenessDays")]
    pub staleness_days: Option<u64>,
    #[serde(default, alias = "dryRun")]
    pub dry_run: bool,
    #[serde(
        default,
        alias = "pruneStale",
        alias = "prune_stale_drafts",
        alias = "pruneStaleDrafts"
    )]
    pub prune_stale: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConsolidateReport {
    /// Plan validator on preview, new snapshot validator after publication.
    pub etag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_etag: Option<String>,
    pub memory_md: String,
    pub would_remove: Vec<PathBuf>,
    #[serde(alias = "dryRun")]
    pub dry_run: bool,
    pub scanned: usize,
    pub duplicates: usize,
    pub merged: usize,
    pub removed: usize,
    #[serde(alias = "staleRemoved")]
    pub stale_removed: usize,
    #[serde(alias = "indexLines")]
    pub index_lines: usize,
    #[serde(alias = "indexBytes")]
    pub index_bytes: usize,
    pub warnings: Vec<String>,
    #[serde(skip)]
    vector_delete_keys: Vec<String>,
}

impl ConsolidateReport {
    // The planner counts proposed removals. Both public transports report
    // actual deletions and keep the preview in would_remove.
    pub fn for_response(mut self) -> Self {
        if self.dry_run {
            self.removed = 0;
            self.stale_removed = 0;
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ContextQuery {
    pub workspace: Option<String>,
    pub agent: Option<String>,
    pub query: Option<String>,
    pub limit: Option<usize>,
    #[serde(alias = "maxTokens")]
    pub max_tokens: Option<usize>,
}

// Separate extractor keeps the public ContextQuery literals source-compatible.
#[derive(Default, Deserialize)]
pub struct ContextOptions {
    #[serde(default)]
    pub adaptive: bool,
}

#[derive(Default, Deserialize)]
struct SearchOptions {
    #[serde(default)]
    history: bool,
}

fn context_budget(requested: Option<usize>) -> usize {
    requested
        .unwrap_or(CONTEXT_TOKEN_LIMIT)
        .min(CONTEXT_TOKEN_LIMIT)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextResponse {
    pub context: String,
    #[serde(alias = "noteIds")]
    pub note_ids: Vec<String>,
    pub tokens: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceRequest {
    pub action: String,
    pub days: Option<u64>,
    #[serde(alias = "maxMb", alias = "maxMB")]
    pub max_mb: Option<u64>,
    #[serde(default, alias = "dryRun")]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaintenanceReport {
    pub ok: bool,
    pub status: String,
    pub details: String,
    pub warnings: Vec<String>,
    #[serde(flatten)]
    pub request: MaintenanceRequest,
}

#[derive(Debug, Clone, Serialize)]
struct EmbeddingCountsResponse {
    total: usize,
    embedded: usize,
    pending: usize,
}

#[derive(Debug, Clone, Serialize)]
struct EmbeddingStatusResponse {
    provider: String,
    model: String,
    dimensions: usize,
    ready: bool,
    degraded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    degraded_reason: Option<String>,
    has_api_key: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    api_key_hint: Option<String>,
    download: embed::DownloadProgress,
    vault: EmbeddingCountsResponse,
    history: semantic::HistoryProgress,
    minimum_cosine: f64,
    context_minimum_cosine: f64,
    endpoint: Option<String>,
    mirror_url: Option<String>,
    local_model_dir: Option<String>,
    background: bool,
}

#[derive(Debug, Clone, Serialize)]
struct EmbeddingCatalogResponse {
    models: Vec<embed::ModelSpec>,
    mirrors: Vec<embed::MirrorPreset>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmbeddingBackfillRequest {
    target: EmbeddingBackfillTarget,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum EmbeddingBackfillTarget {
    Vault,
    History,
    All,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct RefinerLocalModelUpdate {
    endpoint: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    clear_api_key: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct RefinerUpdateRequest {
    mode: RefinerMode,
    features: RefinerFeatures,
    local_model: Option<RefinerLocalModelUpdate>,
    flock_agent: Option<FlockAgentConfig>,
}

async fn embedding_backend(
    state: &MemoryState,
) -> Result<(EmbeddingConfig, Arc<semantic::EmbedProviderBackend>)> {
    let config = embed::load_config(&state.memory_dir)
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    let backend = semantic::EmbedProviderBackend::load(&state.home, &config)
        .await
        .map_err(MemoryError::bad)?;
    Ok((config, backend))
}

async fn embedding_status(
    State(state): State<Arc<MemoryState>>,
) -> Result<Json<EmbeddingStatusResponse>> {
    let (config, backend) = embedding_backend(&state).await?;
    let (has_api_key, api_key_hint) = match config.provider {
        EmbeddingProviderKind::Http => embed::http::credential_status(&state.home, &config)
            .map_err(|err| MemoryError::bad(err.to_string()))?,
        _ => (false, None),
    };
    let progress = semantic::embedding_progress_with_backend(
        &VaultStore::from_state(&state),
        backend.as_ref(),
    );
    let degraded_reason = backend.degraded_reason().map(str::to_owned);
    let ready = degraded_reason.is_none()
        && (config.provider != EmbeddingProviderKind::Http || has_api_key);
    Ok(Json(EmbeddingStatusResponse {
        provider: match config.provider {
            EmbeddingProviderKind::Hash => "hash",
            EmbeddingProviderKind::Onnx => "onnx",
            EmbeddingProviderKind::Http => "http",
        }
        .into(),
        model: config.model,
        dimensions: config.dimensions,
        ready,
        degraded: degraded_reason.is_some(),
        degraded_reason,
        has_api_key,
        api_key_hint,
        download: state.model_manager.progress(),
        vault: EmbeddingCountsResponse {
            total: progress.vault.total,
            embedded: progress.vault.embedded,
            pending: progress.vault.pending,
        },
        history: progress.history,
        minimum_cosine: config.minimum_cosine,
        context_minimum_cosine: config
            .context_minimum_cosine
            .unwrap_or(config.minimum_cosine),
        endpoint: config.endpoint,
        mirror_url: config.mirror_url,
        local_model_dir: config
            .local_model_dir
            .map(|path| path.to_string_lossy().into_owned()),
        background: config.background,
    }))
}

async fn embedding_catalog(
    State(state): State<Arc<MemoryState>>,
) -> Result<Json<EmbeddingCatalogResponse>> {
    let catalog = ModelCatalog::default();
    let mut models = catalog.entries().to_vec();
    state
        .model_manager
        .populate_installed(&mut models)
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    Ok(Json(EmbeddingCatalogResponse {
        models,
        mirrors: embed::mirror_presets().to_vec(),
    }))
}

async fn embedding_config(
    State(state): State<Arc<MemoryState>>,
    payload: Payload<EmbeddingConfigUpdate>,
) -> Result<Response> {
    let Json(update) = payload.map_err(invalid_json)?;
    let current = embed::load_config(&state.memory_dir)
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    let next = current
        .updated(&update, &ModelCatalog::default())
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    embed::http::update_credentials(&state.home, &next, &update)
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    embed::save_config(&state.memory_dir, &next)
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    embedding_status(State(state)).await.map(|Json(value)| Json(value).into_response())
}

async fn embedding_download(
    State(state): State<Arc<MemoryState>>,
    payload: Payload<embed::DownloadRequest>,
) -> Result<Json<embed::DownloadProgress>> {
    let Json(request) = payload.map_err(invalid_json)?;
    let manager = state.model_manager.clone();
    let catalog = ModelCatalog::default();
    tokio::spawn(async move {
        let _ = manager.install(&catalog, &request).await;
    });
    Ok(Json(state.model_manager.progress()))
}

async fn embedding_model_delete(
    State(state): State<Arc<MemoryState>>,
    id: std::result::Result<Path<String>, PathRejection>,
) -> Result<Json<serde_json::Value>> {
    let Path(id) = id.map_err(|_| MemoryError::bad("invalid model id"))?;
    state
        .model_manager
        .delete_model(&id)
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    Ok(Json(json!({"deleted": true, "model_id": id})))
}

async fn embedding_backfill(
    State(state): State<Arc<MemoryState>>,
    payload: Payload<EmbeddingBackfillRequest>,
) -> Result<Json<serde_json::Value>> {
    let Json(request) = payload.map_err(invalid_json)?;
    let (_config, backend) = embedding_backend(&state).await?;
    let store = VaultStore::from_state(&state);
    let mut result = json!({});
    if matches!(request.target, EmbeddingBackfillTarget::Vault | EmbeddingBackfillTarget::All) {
        result["vault"] = semantic::backfill_with_backend(
            store.clone(),
            false,
            backend.clone(),
        )
        .await
        .map_err(MemoryError::internal)?;
    }
    if matches!(request.target, EmbeddingBackfillTarget::History | EmbeddingBackfillTarget::All) {
        result["history"] = semantic::backfill_with_backend(store, true, backend)
            .await
            .map_err(MemoryError::internal)?;
    }
    Ok(Json(result))
}

fn refiner_for(state: &MemoryState) -> MemoryRefiner {
    let refiner = MemoryRefiner::new(state.memory_dir.clone(), state.memory_dir.clone());
    let Some(raw) = std::env::var_os("FLOCK_ADDR") else {
        return refiner;
    };
    let raw = raw.to_string_lossy();
    let base = if raw.contains("://") {
        raw.into_owned()
    } else {
        format!("http://{raw}")
    };
    refiner.clone().with_flockd_url(&base).unwrap_or(refiner)
}

pub(crate) fn keep_refiner_advisory<T>(
    outcome: refiner::RefineOutcome<T>,
) -> Option<refiner::RefineOutcome<T>> {
    (outcome.source != refiner::RefineSource::Deterministic).then_some(outcome)
}

pub(crate) fn schedule_note_vector_sync(state: &MemoryState, note: &VaultNote) {
    if !state.memory_dir.join("embedding.json").is_file() {
        return;
    }
    let Some(handle) = tokio::runtime::Handle::try_current().ok() else {
        return;
    };
    let home = state.home.clone();
    let root = state.memory_dir.clone();
    let note = note.clone();
    handle.spawn(async move {
        let config = match embed::load_config(&root) {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!(%error, note = %note.id, "embedding sync deferred after note publish");
                return;
            }
        };
        let backend = match semantic::EmbedProviderBackend::load(&home, &config).await {
            Ok(backend) => backend,
            Err(error) => {
                tracing::warn!(%error, note = %note.id, "embedding backend unavailable after note publish");
                return;
            }
        };
        match semantic::sync_note_vector_with_backend(&root, &note, backend).await {
            semantic::SyncOutcome::Pending => {
                tracing::debug!(note = %note.id, "embedding sync pending after note publish");
            }
            semantic::SyncOutcome::Embedded | semantic::SyncOutcome::Skipped => {}
        }
    });
}

async fn refiner_config_get(
    State(state): State<Arc<MemoryState>>,
) -> Result<Json<refiner::RefinerConfigView>> {
    refiner_for(&state)
        .load_config()
        .await
        .map(Json)
        .map_err(|err| MemoryError::bad(err.to_string()))
}

async fn refiner_config_put(
    State(state): State<Arc<MemoryState>>,
    payload: Payload<RefinerUpdateRequest>,
) -> Result<Json<refiner::RefinerConfigView>> {
    let Json(request) = payload.map_err(invalid_json)?;
    let refiner = refiner_for(&state);
    let current = refiner
        .load_config()
        .await
        .map_err(|err| MemoryError::bad(err.to_string()))?;
    let local_update = request.local_model.unwrap_or_default();
    let local = LocalModelConfig {
        endpoint: local_update
            .endpoint
            .unwrap_or(current.local_model.endpoint),
        model: local_update.model.unwrap_or(current.local_model.model),
        timeout_secs: 30,
    };
    let agent = request.flock_agent.unwrap_or(current.flock_agent);
    let update = RefinerConfigUpdate {
        mode: request.mode,
        features: request.features,
        local_model: local,
        flock_agent: agent,
        api_key: local_update.api_key,
        clear_api_key: local_update.clear_api_key,
    };
    refiner
        .save_config(update)
        .await
        .map(Json)
        .map_err(|err| MemoryError::bad(err.to_string()))
}

async fn refiner_test(
    State(state): State<Arc<MemoryState>>,
) -> Result<Json<refiner::TestConnectionResult>> {
    Ok(Json(refiner_for(&state).test_connection().await))
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct MemoryError {
    pub status: StatusCode,
    pub message: String,
}

type Result<T> = std::result::Result<T, MemoryError>;

impl MemoryError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }
    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl From<vault::VaultError> for MemoryError {
    fn from(error: vault::VaultError) -> Self {
        Self::new(
            StatusCode::from_u16(error.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            error.to_string(),
        )
    }
}

impl From<io::Error> for MemoryError {
    fn from(error: io::Error) -> Self {
        if vault::is_file_conflict(&error) {
            return Self::conflict(error.to_string());
        }
        Self::internal(error.to_string())
    }
}

impl IntoResponse for MemoryError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"status":self.status.as_u16(), "error":self.message})),
        )
            .into_response()
    }
}

pub(crate) fn component(s: &str, field: &str) -> Result<()> {
    // Bound the input before allocating a case-folded device name or note ID.
    if s.len() > vault::MAX_COMPONENT_BYTES {
        return Err(MemoryError::bad(format!(
            "{field} exceeds {} UTF-8 bytes",
            vault::MAX_COMPONENT_BYTES
        )));
    }
    if s.is_empty() {
        return Err(MemoryError::bad(format!("invalid {field} path component")));
    }
    let stem = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(
        stem.as_str(),
        "CON" | "AUX" | "PRN" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    });
    if s.trim() != s
        || s.starts_with('.')
        || s.contains("..")
        || s.ends_with('.')
        || s.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') || "/\\:<>\"|?*".contains(c)
        })
        || device
        || s.eq_ignore_ascii_case("memory")
        || s.eq_ignore_ascii_case(INDEX)
        || (field == "id" && s.eq_ignore_ascii_case("consolidate"))
    {
        return Err(MemoryError::bad(format!("invalid {field} path component")));
    }
    Ok(())
}

fn validate(
    scope: Option<&str>,
    kind: Option<&str>,
    workspace: Option<&str>,
    agent: Option<&str>,
) -> Result<()> {
    if scope.is_some_and(|s| !SCOPES.contains(&s)) || kind.is_some_and(|k| !KINDS.contains(&k)) {
        return Err(MemoryError::bad("invalid vault scope or type"));
    }
    if let Some(value) = workspace {
        component(value, "workspace")?;
    }
    if let Some(value) = agent {
        component(value, "agent")?;
    }
    Ok(())
}

fn scope_dir(scope: &str) -> &str {
    match scope {
        "workspace" => "workspaces",
        "agent" => "agents",
        other => other,
    }
}

fn checked_limit(limit: Option<usize>) -> Result<usize> {
    let limit = limit.unwrap_or(200);
    if !(1..=200).contains(&limit) {
        return Err(MemoryError::bad("limit must be between 1 and 200"));
    }
    Ok(limit)
}

fn validate_note(
    id: &str,
    scope: &str,
    kind: &str,
    workspace: Option<&str>,
    agent: Option<&str>,
) -> Result<()> {
    component(id, "id")?;
    validate(Some(scope), Some(kind), workspace, agent)?;
    if (scope == "workspace") != workspace.is_some() || (scope == "agent") != agent.is_some() {
        return Err(MemoryError::bad(
            "named scope requires its workspace or agent",
        ));
    }
    Ok(())
}

impl VaultNote {
    fn path(&self, root: &FsPath) -> PathBuf {
        let mut dir = root.join(scope_dir(&self.scope));
        match self.scope.as_str() {
            "workspace" => dir.push(self.workspace.as_deref().unwrap_or_default()),
            "agent" => dir.push(self.agent.as_deref().unwrap_or_default()),
            _ => {}
        }
        dir.join(&self.kind).join(format!("{}.md", self.id))
    }
    fn age(&self, now: i64) -> u64 {
        now.saturating_sub(self.updated_at).max(0) as u64
    }
    fn context_rank(&self) -> (Option<usize>, bool, std::cmp::Reverse<i64>) {
        (
            SCOPES.iter().position(|s| *s == self.scope),
            self.stale,
            std::cmp::Reverse(self.updated_at),
        )
    }

    fn context_parts(&self) -> [&str; 7] {
        let title = if self.title.is_empty() {
            &self.id
        } else {
            &self.title
        };
        ["[", &self.scope, "] ", title, "\n", &self.content, "\n"]
    }

    fn context_size(&self) -> usize {
        self.context_parts().iter().map(|part| part.len()).sum()
    }

    fn matches_all_terms(&self, term: &str) -> bool {
        term.split_whitespace().take(32).all(|t| self.matches(t))
    }
    fn matches(&self, term: &str) -> bool {
        term.is_empty()
            || [&self.id, &self.title, &self.content]
                .into_iter()
                .chain(&self.tags)
                .any(|s| s.to_lowercase().contains(term))
    }

    pub(crate) fn key(&self) -> String {
        note_key(
            &self.scope,
            self.workspace.as_deref().or(self.agent.as_deref()),
            &self.id,
        )
    }

    pub(crate) fn render(&self) -> Result<String> {
        let metadata = MemoryMetadata {
            id: self.id.clone(),
            title: self.title.clone(),
            scope: MemoryScope::parse(&self.scope)
                .ok_or_else(|| MemoryError::bad("invalid scope"))?,
            scope_key: self.workspace.clone().or_else(|| self.agent.clone()),
            memory_type: MemoryType::parse(&self.kind)
                .ok_or_else(|| MemoryError::bad("invalid type"))?,
            tags: self.tags.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at.max(0) as u64,
            staleness_days: Some(self.staleness_days),
            source_refs: self.source_refs.clone(),
            draft: self.draft,
        };
        Ok(vault::encode_note(&metadata, &self.content)?)
    }

    fn refresh(&mut self) -> Result<()> {
        let text = self.render()?;
        if self.scope == "shared"
            && !flock_sync::filter::scan_bytes_for_secrets("shared/note.md", text.as_bytes())
                .is_empty()
        {
            return Err(MemoryError::bad(
                "shared note rejected by the content safety check",
            ));
        }
        self.etag = vault::etag_for_content(&text);
        Ok(())
    }

    pub(crate) fn parse(raw: &str, now: i64) -> Result<Self> {
        let (meta, content) = vault::parse_note(raw)
            .map_err(|_| MemoryError::conflict("invalid vault frontmatter"))?;
        let mut n = Self {
            id: meta.id,
            scope: meta.scope.as_str().into(),
            kind: meta.memory_type.as_str().into(),
            title: meta.title,
            content,
            workspace: (meta.scope == MemoryScope::Workspace)
                .then(|| meta.scope_key.clone())
                .flatten(),
            agent: (meta.scope == MemoryScope::Agent)
                .then_some(meta.scope_key)
                .flatten(),
            tags: meta.tags,
            draft: meta.draft,
            updated_at: i64::try_from(meta.updated_at_ms).unwrap_or(i64::MAX),
            created_at_ms: meta.created_at_ms,
            source_refs: meta.source_refs,
            staleness_days: meta.staleness_days.unwrap_or(DEFAULT_STALENESS_DAYS),
            stale: false,
            etag: vault::etag_for_content(raw),
        };
        validate_note(
            &n.id,
            &n.scope,
            &n.kind,
            n.workspace.as_deref(),
            n.agent.as_deref(),
        )?;
        n.stale = n.age(now) > n.staleness_days.saturating_mul(DAY_MS);
        Ok(n)
    }
}

fn note_key(scope: &str, name: Option<&str>, id: &str) -> String {
    format!("{scope}/{}/{id}", name.unwrap_or_default()).to_lowercase()
}

// Reject reparse points (including Windows directory junctions) before reading
// or replacing a component. The caller supplies a trusted configured home.
fn metadata(path: &FsPath) -> Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    #[cfg(windows)]
    let link = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let link = meta.is_symlink();
    if link || !(meta.is_file() || meta.is_dir()) {
        return Err(MemoryError::conflict(
            "vault refuses links and special files",
        ));
    }
    Ok(Some(meta))
}

fn check_path(root: &FsPath, path: &FsPath) -> Result<()> {
    vault::check_vault_path(root, path).map_err(|err| match err {
        vault::VaultError::InvalidPath(_) => MemoryError::conflict("unsafe vault path"),
        other => other.into(),
    })
}

fn directory_exists(path: &FsPath) -> Result<bool> {
    match metadata(path)? {
        None => Ok(false),
        Some(m) if m.is_dir() => Ok(true),
        Some(_) => Err(MemoryError::conflict("vault directory is blocked")),
    }
}

fn read_vault_file(root: &FsPath, path: &FsPath) -> Result<Vec<u8>> {
    check_path(root, path)?;
    vault::retry_sharing(|| fs::read(path)).map_err(Into::into)
}

type Notes = BTreeMap<String, VaultNote>;

fn visible_in_context(n: &VaultNote, q: &ContextQuery) -> bool {
    !n.draft
        && (n.workspace.is_none() || n.workspace == q.workspace)
        && (n.agent.is_none() || n.agent == q.agent)
}
fn context_notes_for<'a>(notes: &'a Notes, q: &ContextQuery, adaptive: bool) -> Vec<&'a VaultNote> {
    let term = q.query.as_deref().unwrap_or_default().to_lowercase();
    // Only expand whole task labels for fresh, published workspace rules.
    // Default context keeps literal substring semantics. Search uses adaptive matching.
    let topic = match (adaptive, term.trim()) {
        (true, "install dependencies" | "安装依赖" | "package manager" | "包管理器") => {
            Some("package_manager")
        }
        (true, "database" | "数据库") => Some("database"),
        (true, "reply language" | "回复语言") => Some("reply_language"),
        _ => None,
    };
    let mut selected: Vec<_> = notes
        .values()
        .filter(|n| {
            visible_in_context(n, q)
                && (n.matches(&term)
                    || (adaptive && n.matches_all_terms(&term))
                    || (!n.stale
                        && topic
                            .zip(q.workspace.as_deref())
                            .is_some_and(|(topic, workspace)| {
                                conflicts::published_topic(n, workspace).as_deref() == Some(topic)
                            })))
        })
        .collect();
    // Stable sort retains the scoped key order for equal timestamps.
    selected.sort_by_key(|n| n.context_rank());
    selected
}

#[derive(Clone, Copy)]
enum ContextBudget {
    Search,
    Text(usize),
    Mcp(usize),
}

impl ContextBudget {
    fn rank(self, n: &VaultNote) -> u8 {
        vault::adaptive_context_rank(&n.scope, &n.kind, n.stale, || match self {
            Self::Search => true,
            Self::Text(bytes) => n.context_size() <= bytes,
            // MCP ranks here only when more notes exist than the count cap.
            // The Hub handles byte-only pressure and the final truncation.
            Self::Mcp(bytes) => vault::McpContextNote {
                id: &n.id,
                scope: &n.scope,
                kind: &n.kind,
                title: &n.title,
                content: &n.content,
            }
            .fits(bytes, true),
        })
    }
}

fn select_context(
    notes: &mut Vec<&VaultNote>,
    limit: usize,
    budget: ContextBudget,
    adaptive: bool,
) -> bool {
    let more = notes.len() > limit;
    if adaptive
        && !matches!(budget, ContextBudget::Search)
        && (more
            || matches!(budget, ContextBudget::Text(bytes)
                if notes.iter().map(|n| n.context_size()).sum::<usize>() > bytes))
    {
        notes.sort_by_cached_key(|n| budget.rank(n));
    }
    notes.truncate(limit);
    more
}

type Indexes = BTreeMap<PathBuf, String>;

#[derive(Default)]
struct Image {
    scanned_at: i64,
    notes: Notes,
    named_dirs: BTreeSet<String>,
    indexes: Indexes,
    // Keep the digest of non-UTF-8 derived files for optimistic replacement.
    damaged_indexes: BTreeMap<PathBuf, String>,
    warnings: Vec<String>,
}

enum IfMatch<'a> {
    Any,
    Tags(Vec<&'a str>),
}

impl<'a> IfMatch<'a> {
    fn parse(value: &'a str) -> Result<Self> {
        let invalid = || MemoryError::bad("invalid If-Match header");
        let mut rest = value.trim();
        if rest == "*" {
            return Ok(Self::Any);
        }
        let mut tags = Vec::new();
        loop {
            // A comma inside a quoted entity tag is data, never a separator.
            if let Some(quoted) = rest.strip_prefix('"') {
                let (tag, tail) = quoted.split_once('"').ok_or_else(invalid)?;
                if tag.is_empty() || tag.bytes().any(|b| b <= b' ' || b == 0x7f) {
                    return Err(invalid());
                }
                tags.push(tag);
                rest = tail.trim_start();
            } else {
                // Direct callers also supply the unquoted vault digest.
                let end = rest.find(',').unwrap_or(rest.len());
                let tag = rest[..end].trim_end();
                if tag.is_empty()
                    || !tag
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
                {
                    return Err(invalid());
                }
                tags.push(tag);
                rest = &rest[end..];
            }
            if rest.is_empty() {
                return Ok(Self::Tags(tags));
            }
            rest = rest.strip_prefix(',').ok_or_else(invalid)?.trim_start();
        }
    }
}

impl Image {
    fn check_aliases(&self, notes: &Notes) -> Result<()> {
        // Include empty scope directories and IDs across different note types.
        let mut dirs = self.named_dirs.clone();
        for n in notes.values() {
            if let Some(name) = n.workspace.as_ref().or(n.agent.as_ref()) {
                dirs.insert(format!("{}/{}", scope_dir(&n.scope), name));
            }
        }
        let names: Vec<_> = dirs.into_iter().chain(notes.keys().cloned()).collect();
        flock_sync::filter::check_path_collisions(&names).map_err(|_| {
            MemoryError::conflict("vault path differs only in case or Unicode normalization")
        })
    }

    fn read_index(&mut self, root: &FsPath, dir: &FsPath) -> Result<()> {
        let path = dir.join(INDEX);
        if let Some(meta) = metadata(&path)? {
            if !meta.is_file() {
                return Err(MemoryError::conflict("vault index is not a regular file"));
            }
            let raw = read_vault_file(root, &path)?;
            let text = String::from_utf8(raw).unwrap_or_else(|err| {
                self.damaged_indexes
                    .insert(dir.to_owned(), vault::etag_for_bytes(err.as_bytes()));
                self.warnings
                    .push("Ignored invalid UTF-8 in MEMORY.md. Run consolidate to rebuild.".into());
                String::new()
            });
            self.indexes.insert(dir.to_owned(), text);
        }
        Ok(())
    }
    fn read_scope(&mut self, root: &FsPath, dir: &FsPath, depth: u8, now: i64) -> Result<()> {
        check_path(root, dir)?;
        if !directory_exists(dir)? {
            return Ok(());
        }
        if depth > 0 {
            self.read_index(root, dir)?;
        }
        check_path(root, dir)?;
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if depth > 0 && path.file_name().is_some_and(|f| f == INDEX) {
                continue;
            }
            let Some(meta) = metadata(&path)? else {
                continue;
            };
            if depth == 1
                && !meta.is_dir()
                && path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| KINDS.contains(&name))
            {
                return Err(MemoryError::conflict("vault type directory is blocked"));
            }
            if depth > 0 && meta.is_dir() {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| MemoryError::bad("invalid directory"))?;
                component(name, "scope")?;
                if depth == 2 {
                    self.named_dirs.insert(
                        path.strip_prefix(root)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
                if depth == 1 && !KINDS.contains(&name) {
                    if KINDS.iter().any(|kind| name.eq_ignore_ascii_case(kind)) {
                        return Err(MemoryError::conflict(
                            "vault type directory differs only in case",
                        ));
                    }
                    continue;
                }
                self.read_scope(root, &path, depth - 1, now)?;
            } else if meta.is_file() && path.extension().is_some_and(|x| x == "md") {
                if depth != 0 {
                    self.warnings.push(format!(
                        "Ignored file outside a note type directory: {}",
                        path.strip_prefix(root).unwrap().display()
                    ));
                    continue;
                }
                let raw = read_vault_file(root, &path)?;
                let note = std::str::from_utf8(&raw)
                    .ok()
                    .and_then(|text| VaultNote::parse(text, now).ok());
                let Some(note) = note else {
                    // Leave the original file in place. save() checks the actual
                    // destination bytes, so this cannot turn into a blind overwrite.
                    self.warnings.push(format!(
                        "Skipped invalid vault note: {}",
                        path.strip_prefix(root).unwrap().display()
                    ));
                    continue;
                };
                // Never use a path supplied by an inconsistent file for a mutation.
                if path != note.path(root) || self.notes.insert(note.key(), note).is_some() {
                    return Err(MemoryError::conflict(
                        "mismatched vault path or duplicate note id",
                    ));
                }
            }
        }
        Ok(())
    }

    fn root_index(&self, root: &FsPath) -> &str {
        self.indexes.get(root).map_or("", String::as_str)
    }

    fn etag(&self, root: &FsPath) -> String {
        let mut manifest = String::new();
        for n in self.notes.values() {
            manifest.push_str(&n.etag);
        }
        // Include every derived index, even an unreadable one. Components
        // cannot contain newlines, and paths are independent of the host root.
        for (dir, index) in &self.indexes {
            let relative = dir.strip_prefix(root).expect("index inside vault");
            manifest.push('\n');
            manifest.push_str(&relative.to_string_lossy().replace('\\', "/"));
            manifest.push('\n');
            if let Some(digest) = self.damaged_indexes.get(dir) {
                manifest.push_str(digest);
            } else {
                // Include exact index bytes, even when only line endings change.
                manifest.push_str(blake3::hash(index.as_bytes()).to_hex().as_str());
            }
        }
        vault::etag_for_content(&manifest)
    }

    fn check_match(
        &self,
        root: &FsPath,
        note: Option<&VaultNote>,
        condition: Option<IfMatch<'_>>,
    ) -> Result<()> {
        if let Some(condition) = condition {
            let matches = match condition {
                IfMatch::Any => note.is_some(),
                IfMatch::Tags(tags) => {
                    let snapshot = self.etag(root);
                    tags.iter()
                        .any(|tag| *tag == snapshot || note.is_some_and(|n| *tag == n.etag))
                }
            };
            if !matches {
                return Err(MemoryError::new(
                    StatusCode::PRECONDITION_FAILED,
                    "If-Match failed (412). Refresh the ETag and retry. Concurrent changes on disk may return 409.",
                ));
            }
        }
        Ok(())
    }
}

fn sorted(notes: &Notes) -> Vec<&VaultNote> {
    let mut values: Vec<_> = notes.values().collect();
    values.sort_by_key(|n| std::cmp::Reverse(n.updated_at));
    values
}

fn warnings(index: &str, dir: &FsPath) -> Option<String> {
    (index.lines().count() >= MEMORY_MAX_LINES * 4 / 5 || index.len() >= MEMORY_MAX_BYTES * 4 / 5)
        .then(|| {
            format!(
                "{} uses at least 80% of its budget. Run consolidate.",
                dir.join(INDEX).display()
            )
        })
}

fn link_label(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(
            ch,
            '\\' | '[' | ']' | '*' | '_' | '`' | '<' | '>' | '&' | '~'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn link_target(path: &FsPath) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for ch in path.to_string_lossy().chars() {
        match ch {
            '\\' => out.push('/'),
            '/' | '-' | '.' | '_' | '~' => out.push(ch),
            c if !c.is_ascii() || c.is_ascii_alphanumeric() => out.push(c),
            c => write!(&mut out, "%{:02X}", c as u8).unwrap(),
        }
    }
    out
}

fn render_index(
    dir: &FsPath,
    notes: &[&VaultNote],
    root: &FsPath,
    compact: bool,
) -> Result<String> {
    let mut text = String::new();
    if compact {
        text.push_str(COMPACT);
        text.push('\n');
    }
    for (i, n) in notes.iter().enumerate() {
        let file = n.path(root);
        let link = link_target(file.strip_prefix(dir).unwrap());
        if compact {
            // Group links on a line and reserve space for an overflow count.
            // Nothing is dropped from the underlying notes.
            let prefix = if i % 8 == 0 { "- " } else { " · " };
            let entry = format!("{prefix}[{}](<{link}>)", link_label(&n.id));
            if i >= (MEMORY_MAX_LINES - 2) * 8 || text.len() + entry.len() + 64 > MEMORY_MAX_BYTES {
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&format!("+ {} more notes in vault\n", notes.len() - i));
                break;
            }
            text.push_str(&entry);
            if i % 8 == 7 || i + 1 == notes.len() {
                text.push('\n');
            }
        } else {
            let title = if n.title.is_empty() { &n.id } else { &n.title };
            let title = link_label(&title.replace(['\r', '\n'], " "));
            text.push_str(&format!("- [{}] [{title}](<{link}>)\n", n.kind));
            if i >= MEMORY_MAX_LINES || text.len() > MEMORY_MAX_BYTES {
                return Err(MemoryError::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "MEMORY.md exceeds 200 lines or 25000 bytes. Run consolidate and retry.",
                ));
            }
        }
    }
    Ok(text)
}

/// Stage every replacement beside its destination. Validate all revisions
/// before publishing anything. Restore already published paths on I/O failure.
struct Change {
    path: PathBuf,
    prior: Option<Vec<u8>>,
    staged: Option<TempPath>,
    // Only roll back bytes that are still ours.
    replacement: Option<String>,
}
fn stage(root: &FsPath, path: &FsPath, bytes: &[u8]) -> vault::Result<TempPath> {
    let dir = path.parent().unwrap();
    vault::check_vault_path(root, path)?;
    fs::create_dir_all(dir)?;
    vault::check_vault_path(root, path)?;
    let mut file = tempfile::Builder::new()
        .prefix(".flock-stage-")
        .tempfile_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    // Large imports must not retain one file descriptor per staged note.
    Ok(file.into_temp_path())
}
fn apply_file(
    root: &FsPath,
    path: &FsPath,
    expected: Option<&[u8]>,
    mut staged: Option<TempPath>,
) -> vault::Result<()> {
    vault::publish_change(root, path, expected, || {
        let Some(file) = staged.take() else {
            #[cfg(test)]
            if tests::conflicts::fail_delete(path) {
                return Err(io::Error::other("injected final deletion failure"));
            }
            return fs::remove_file(path);
        };
        match file.persist(path) {
            Ok(_) => Ok(()),
            Err(err) => {
                staged = Some(err.path);
                Err(err.error)
            }
        }
    })
}

fn prior_bytes(path: &FsPath) -> Result<Option<Vec<u8>>> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(MemoryError::conflict("vault target is not a regular file"));
    }
    if meta.permissions().readonly() {
        return Err(MemoryError::internal("vault target is read-only"));
    }
    Ok(Some(vault::retry_sharing(|| fs::read(path))?))
}

fn publish<'a>(
    root: &FsPath,
    mut changes: Vec<Change>,
    survivors: impl IntoIterator<Item = &'a VaultNote>,
) -> Result<()> {
    changes.sort_by_key(|c| c.staged.is_none());
    // Staging and syncing can be slow. Editors do not participate in our lock.
    for change in &changes {
        vault::check_vault_path(root, &change.path)?;
        if prior_bytes(&change.path)? != change.prior {
            return Err(MemoryError::conflict("vault changed during staging"));
        }
    }
    // An unchanged merge survivor has no staged write of its own.
    // Check these dependencies after staging, before any path is published.
    for note in survivors {
        let path = note.path(root);
        check_path(root, &path)?;
        let conflict = || MemoryError::conflict("vault survivor changed during staging");
        if !metadata(&path)?.is_some_and(|m| m.is_file()) {
            return Err(conflict());
        }
        let raw = vault::retry_sharing(|| fs::read(&path)).map_err(|err| match err {
            vault::VaultError::Io(e) if e.kind() == io::ErrorKind::NotFound => conflict(),
            other => other.into(),
        })?;
        if vault::etag_for_bytes(&raw) != note.etag {
            return Err(conflict());
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    journal::begin(root, &changes)?;
    for i in 0..changes.len() {
        let change = &mut changes[i];
        let result = apply_file(
            root,
            &change.path,
            change.prior.as_deref(),
            change.staged.take(),
        );
        #[cfg(test)]
        if i == 0
            && result.is_ok()
            && std::env::var_os("FLOCK_TEST_CRASH_ROOT").as_deref() == Some(root.as_os_str())
        {
            std::process::exit(77);
        }
        if let Err(err) = result {
            let mut failure = err;
            let mut rolled_back = true;
            for prev in changes[..i].iter().rev() {
                let restored = (|| {
                    vault::check_vault_path(root, &prev.path)?;
                    let file = prev
                        .prior
                        .as_deref()
                        .map(|raw| stage(root, &prev.path, raw))
                        .transpose()?;
                    apply_file(
                        root,
                        &prev.path,
                        prev.replacement.as_deref().map(str::as_bytes),
                        file,
                    )
                })();
                if let Err(err) = restored {
                    rolled_back = false;
                    failure = err;
                }
            }
            if rolled_back {
                journal::finish(root)?;
            }
            return Err(failure.into());
        }
    }
    journal::finish(root)
}

#[derive(Debug, Clone)]
pub struct VaultStore {
    root: PathBuf,
    index_path: Option<PathBuf>,
    room_db: Option<PathBuf>,
}

impl VaultStore {
    /// root is the memory directory itself, including for isolated callers.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            index_path: None,
            room_db: None,
        }
    }
    fn with_index(home: &FsPath, index_path: &FsPath) -> Self {
        Self {
            root: home.join("memory"),
            index_path: Some(index_path.to_owned()),
            room_db: Some(home.join("flock.db")),
        }
    }
    pub fn from_home(home: impl AsRef<FsPath>) -> Self {
        Self::with_index(home.as_ref(), &home.as_ref().join("sessiongraph.db"))
    }
    pub fn with_root_and_index(root: impl Into<PathBuf>, index_path: Option<PathBuf>) -> Self {
        Self {
            root: root.into(),
            room_db: None,
            index_path,
        }
    }
    pub fn from_state(state: &MemoryState) -> Self {
        Self {
            root: state.memory_dir.clone(),
            index_path: Some(state.sessiongraph_db.clone()),
            room_db: Some(state.home.join("flock.db")),
        }
    }

    // Markdown has already committed. Never report a failed save after that
    // point, or a client retry could overwrite a newer note.
    fn sync_after_publish(&self, warnings: &mut Vec<String>) {
        if let Some(path) = &self.index_path
            && let Err(error) = flock_sessiongraph::sync_vault(path, &self.root)
        {
            tracing::warn!(%error, "Markdown published, SQLite memory sync pending until next index");
            warnings.push(SYNC_PENDING.into());
        }
    }
    fn delete_note_vectors(&self, keys: impl IntoIterator<Item = String>) {
        if self.index_path.is_none() {
            return;
        }
        for key in keys {
            if let Err(error) = semantic::delete_note_vector(&self.root, &key) {
                tracing::warn!(%error, note_key = %key, "embedding vector cleanup deferred");
            }
        }
    }
    pub(crate) fn index_path(&self) -> Option<&FsPath> {
        self.index_path.as_deref()
    }
    pub fn has_index(&self) -> bool {
        self.index_path.is_some()
    }
    pub fn root(&self) -> &FsPath {
        &self.root
    }
    pub fn memory_md_path(&self) -> PathBuf {
        self.root.join(INDEX)
    }

    /// Replay an interrupted publish, then repair even an independently failed sync.
    pub fn recover(&self) -> Result<bool> {
        if !directory_exists(&self.root)? {
            return Err(MemoryError::bad("missing vault"));
        }
        let rolled_back = {
            let _guard = MemoryVault::new(&self.root)?.lock_for_recovery()?;
            journal::recover(&self.root)?
        };
        if let Some(db) = &self.index_path {
            flock_sessiongraph::sync_vault(db, &self.root).map_err(MemoryError::internal)?;
        }
        Ok(rolled_back)
    }
    fn with_image<T>(&self, write: bool, f: impl FnOnce(Image) -> Result<T>) -> Result<T> {
        let _lock = VAULT_LOCK
            .lock()
            .map_err(|_| MemoryError::internal("vault lock unavailable"))?;
        // Share the OS lock with direct MemoryVault writers. A preview never
        // creates a directory, lock file, temporary file or index.
        let lock_path = self.root.join(".vault.lock");
        let lock = if directory_exists(&self.root)? {
            metadata(&lock_path)?
        } else {
            None
        };
        if lock.as_ref().is_some_and(|m| !m.is_file()) {
            return Err(MemoryError::conflict("vault lock is not a regular file"));
        }
        let _file = if write {
            let lock = MemoryVault::new(&self.root)?.lock_for_recovery()?;
            journal::recover(&self.root)?;
            Some(lock)
        } else if lock.is_some() {
            check_path(&self.root, &lock_path)?;
            let file = fs::File::open(lock_path)?;
            file.lock_shared()?;
            Some(file)
        } else {
            None
        };
        if !write && metadata(&self.root.join(vault::PUBLISH_JOURNAL))?.is_some() {
            return Err(MemoryError::conflict(
                "interrupted vault publish; run flock-memory recover",
            ));
        }
        let now = now_unix_ms();
        let mut image = Image {
            scanned_at: now,
            ..Default::default()
        };
        if directory_exists(&self.root)? {
            image.read_index(&self.root, &self.root)?;
            for scope in SCOPES {
                image.read_scope(
                    &self.root,
                    &self.root.join(scope_dir(scope)),
                    if matches!(scope, "workspace" | "agent") {
                        2
                    } else {
                        1
                    },
                    now,
                )?;
            }
        }
        image.check_aliases(&image.notes)?;
        f(image)
    }

    fn indexes(&self, old: &Image, notes: &Notes, consolidate: bool) -> Result<Indexes> {
        // Include emptied directories so the last delete clears every old link.
        let mut groups: BTreeMap<PathBuf, Vec<&VaultNote>> = BTreeMap::new();
        groups.entry(self.root.clone()).or_default();
        for dir in old.indexes.keys() {
            groups.entry(dir.clone()).or_default();
        }
        for n in sorted(notes).into_iter().filter(|n| !n.draft) {
            let path = n.path(&self.root);
            for dir in path.ancestors().skip(2) {
                groups.entry(dir.to_owned()).or_default().push(n);
                if dir == self.root {
                    break;
                }
            }
        }
        let render = |compact| -> Result<Indexes> {
            groups
                .iter()
                .map(|(dir, entries)| {
                    let index = render_index(dir, entries, &self.root, compact)?;
                    Ok((dir.clone(), index))
                })
                .collect()
        };
        // A Windows editor may have converted the marker line to CRLF.
        if consolidate
            || old
                .indexes
                .values()
                .any(|s| s.lines().next() == Some(COMPACT))
        {
            return render(true);
        }
        match render(false) {
            // External imports may already exceed either limit, even if no
            // index exists. Allow repairs without deleting unrelated notes.
            // A normal insert or edit crossing the limit still gets 413.
            Err(err)
                if err.status == StatusCode::PAYLOAD_TOO_LARGE
                    && (notes.len() < old.notes.len()
                        || (notes.len() == old.notes.len()
                            && render_index(
                                &self.root,
                                &sorted(&old.notes),
                                &self.root,
                                false,
                            )
                            .is_err())) =>
            {
                render(true)
            }
            result => result,
        }
    }

    fn save<'a>(
        &self,
        old: &Image,
        next: &Notes,
        indexes: Indexes,
        survivors: impl IntoIterator<Item = &'a VaultNote>,
        history: &[conflicts::Revision<'_>],
    ) -> Result<()> {
        let mut changes = Vec::new();
        let mut add = |path: PathBuf, expected: Option<&str>, data: Option<String>| -> Result<()> {
            vault::check_vault_path(&self.root, &path)?;
            let mut parent = path.parent();
            while let Some(dir) = parent {
                if metadata(dir)?.is_some_and(|m| !m.is_dir()) {
                    return Err(MemoryError::conflict("vault directory is blocked"));
                }
                if dir == self.root {
                    break;
                }
                parent = dir.parent();
            }
            let prior = prior_bytes(&path)?;
            let actual = prior.as_deref().map(vault::etag_for_bytes);
            if expected != actual.as_deref() {
                return Err(MemoryError::conflict(
                    "vault changed on disk, reload and retry",
                ));
            }
            let staged = data
                .as_ref()
                .map(|s| stage(&self.root, &path, s.as_bytes()))
                .transpose()?;
            changes.push(Change {
                path,
                prior,
                staged,
                replacement: data,
            });
            Ok(())
        };
        let mut restored = None;
        for revision in history {
            match revision {
                conflicts::Revision::ImportReceipt(path, etag, data) => {
                    add(path.clone(), etag.as_deref(), data.clone())?;
                }
                conflicts::Revision::Archive(note) => {
                    let raw = read_vault_file(&self.root, &note.path(&self.root))?;
                    if vault::etag_for_bytes(&raw) != note.etag {
                        return Err(MemoryError::conflict("note changed before archiving"));
                    }
                    let data = String::from_utf8(raw)
                        .map_err(|_| MemoryError::conflict("invalid archive text"))?;
                    add(conflicts::path(&self.root, note), None, Some(data))?;
                }
                conflicts::Revision::Restore(note, raw) => {
                    add(conflicts::path(&self.root, note), Some(&note.etag), None)?;
                    restored = Some((&note.etag, raw));
                }
            }
        }
        for (key, n) in next {
            let before = old
                .notes
                .get(key)
                .filter(|p| p.path(&self.root) == n.path(&self.root));
            if before.is_none_or(|p| p.etag != n.etag) {
                let data = match restored {
                    Some((etag, raw)) if etag == &n.etag => raw.to_string(),
                    _ => n.render()?,
                };
                add(
                    n.path(&self.root),
                    before.map(|p| p.etag.as_str()),
                    Some(data),
                )?;
            }
        }
        for (dir, index) in indexes {
            let before = old.indexes.get(&dir);
            let damaged = old.damaged_indexes.get(&dir);
            if damaged.is_some() || before != Some(&index) {
                let hash = damaged
                    .cloned()
                    .or_else(|| before.map(|s| vault::etag_for_content(s)));
                add(dir.join(INDEX), hash.as_deref(), Some(index))?;
            }
        }
        for (key, n) in &old.notes {
            if next
                .get(key)
                .is_none_or(|p| p.path(&self.root) != n.path(&self.root))
            {
                add(n.path(&self.root), Some(&n.etag), None)?;
            }
        }
        publish(&self.root, changes, survivors)
    }

    pub fn snapshot(&self, q: &VaultListQuery) -> Result<MemoryVaultSnapshot> {
        if let Some(workspace) = q.workspace.as_deref().and_then(vault::project_id) {
            return self.snapshot(&VaultListQuery {
                workspace: Some(workspace),
                ..q.clone()
            });
        }
        validate(
            q.scope.as_deref(),
            q.kind.as_deref(),
            q.workspace.as_deref(),
            q.agent.as_deref(),
        )?;
        if let Some(id) = &q.id {
            component(id, "id")?;
        }
        let limit = checked_limit(q.limit)?;
        let term = q.query.as_deref().unwrap_or_default().to_lowercase();
        self.with_image(false, |image| {
            let now = image.scanned_at;
            let mut notes = Vec::new();
            let mut total = 0;
            let mut stale = false;
            let mut days = None;
            for n in sorted(&image.notes) {
                if q.id.as_ref().is_some_and(|v| v != &n.id)
                    || q.scope.as_ref().is_some_and(|v| v != &n.scope)
                    || q.kind.as_ref().is_some_and(|v| v != &n.kind)
                    || (q.workspace.is_some() && n.workspace != q.workspace)
                    || (q.agent.is_some() && n.agent != q.agent)
                    || !n.matches(&term)
                {
                    continue;
                }
                let d = q.staleness_days.unwrap_or(n.staleness_days);
                let expired = n.age(now) > d.saturating_mul(DAY_MS);
                if q.stale_only && !expired {
                    continue;
                }
                total += 1;
                stale |= expired;
                days = Some(days.unwrap_or(d).min(d));
                if total > q.offset.unwrap_or(0) && notes.len() < limit {
                    notes.push(VaultNote {
                        stale: expired,
                        staleness_days: d,
                        ..n.clone()
                    });
                }
            }
            let memory_md = image.root_index(&self.root).to_owned();
            let warnings = image
                .indexes
                .iter()
                .filter_map(|(dir, s)| warnings(s, dir.strip_prefix(&self.root).unwrap()))
                .chain(image.warnings.iter().cloned())
                .collect();
            Ok(MemoryVaultSnapshot {
                notes,
                total,
                stale,
                etag: image.etag(&self.root),
                index_lines: memory_md.lines().count(),
                index_bytes: memory_md.len(),
                staleness_days: days.or(q.staleness_days).unwrap_or(DEFAULT_STALENESS_DAYS),
                memory_md,
                warnings,
            })
        })
    }

    pub fn upsert(&self, req: VaultUpsertRequest, condition: Option<&str>) -> Result<VaultNote> {
        self.upsert_with_snapshot(req, condition)
            .map(|saved| saved.note)
    }

    pub fn upsert_with_snapshot(
        &self,
        mut req: VaultUpsertRequest,
        condition: Option<&str>,
    ) -> Result<MemoryVaultSaveResponse> {
        if let Some(key) = req.workspace.as_deref().and_then(vault::project_id) {
            req.workspace = Some(key);
        }
        validate_note(
            &req.id,
            &req.scope,
            &req.kind,
            req.workspace.as_deref(),
            req.agent.as_deref(),
        )?;
        let key = note_key(
            &req.scope,
            req.workspace.as_deref().or(req.agent.as_deref()),
            &req.id,
        );
        let condition = condition.map(IfMatch::parse).transpose()?;
        let mut vector_delete_keys = Vec::new();
        let mut saved = self.with_image(true, |old| {
            let mut before = old.notes.get(&key);
            // A conditional scope move requires an unambiguous source.
            if before.is_none() && matches!(condition, Some(IfMatch::Tags(_))) {
                let mut candidates = old.notes.values().filter(|n| n.id == req.id);
                let first = candidates.next();
                if candidates.next().is_none() {
                    before = first;
                }
            }
            if before.is_some_and(|n| {
                n.id != req.id
                    || (n.key() == key && (n.workspace != req.workspace || n.agent != req.agent))
            }) {
                return Err(MemoryError::conflict(
                    "note id or scope differs only in case",
                ));
            }
            old.check_match(&self.root, before, condition)?;
            req.tags.sort();
            req.tags.dedup();
            let updated_at =
                now_unix_ms().max(before.map_or(0, |n| n.updated_at.saturating_add(1)));
            let mut n = VaultNote {
                id: req.id,
                scope: req.scope,
                kind: req.kind,
                title: req.title.replace(['\r', '\n'], " "),
                content: req.content.replace("\r\n", "\n").replace('\r', "\n"),
                workspace: req.workspace,
                agent: req.agent,
                tags: req.tags,
                draft: req.draft,
                updated_at,
                created_at_ms: before.map_or(updated_at as u64, |n| n.created_at_ms),
                source_refs: before.map(|n| n.source_refs.clone()).unwrap_or_default(),
                staleness_days: req
                    .staleness_days
                    .or_else(|| before.map(|n| n.staleness_days))
                    .unwrap_or(DEFAULT_STALENESS_DAYS),
                stale: false,
                etag: String::new(),
            };

            n.refresh()?;
            let mut next = old.notes.clone();
            if let Some(prior) = before {
                if prior.key() != key || n.draft {
                    vector_delete_keys.push(prior.key());
                }
                next.remove(&prior.key());
            }
            next.insert(key, n.clone());
            old.check_aliases(&next)?;
            self.commit_note(&old, next, n, &[])
        })?;
        self.delete_note_vectors(vector_delete_keys);
        self.sync_after_publish(&mut saved.warnings);
        Ok(saved)
    }

    // Build the response from exactly the same image that is published while locked.
    fn commit_note(
        &self,
        old: &Image,
        notes: Notes,
        note: VaultNote,
        history: &[conflicts::Revision<'_>],
    ) -> Result<MemoryVaultSaveResponse> {
        let indexes = self.indexes(old, &notes, false)?;
        let image = Image {
            notes,
            indexes,
            warnings: old.warnings.clone(),
            ..Default::default()
        };
        let memory_md = image.root_index(&self.root).to_owned();
        let result = MemoryVaultSaveResponse {
            note,
            etag: image.etag(&self.root),
            index_lines: memory_md.lines().count(),
            index_bytes: memory_md.len(),
            warnings: image
                .indexes
                .iter()
                .filter_map(|(dir, s)| warnings(s, dir.strip_prefix(&self.root).unwrap()))
                .chain(image.warnings)
                .collect(),
            memory_md,
        };
        self.save(old, &image.notes, image.indexes, [], history)?;
        Ok(result)
    }

    pub fn delete(&self, id: &str, condition: Option<&str>) -> Result<VaultNote> {
        self.delete_with_snapshot(id, None, condition)
            .map(|saved| saved.note)
    }

    pub fn delete_with_snapshot(
        &self,
        id: &str,
        scope: Option<(&str, Option<&str>)>,
        condition: Option<&str>,
    ) -> Result<MemoryVaultSaveResponse> {
        let project = scope.and_then(|(s, name)| {
            if s == "workspace" {
                name.and_then(vault::project_id)
            } else {
                None
            }
        });
        let scope = project
            .as_deref()
            .map(|key| ("workspace", Some(key)))
            .or(scope);
        component(id, "id")?;
        let condition = condition.map(IfMatch::parse).transpose()?;
        let mut saved = self.with_image(true, |old| {
            let mut next = old.notes.clone();
            let folded = id.to_lowercase();
            let mut found = old.notes.values().filter(|n| {
                n.id.to_lowercase() == folded
                    && scope.is_none_or(|(s, name)| {
                        n.scope == s
                            && name.is_none_or(|key| {
                                n.workspace
                                    .as_ref()
                                    .or(n.agent.as_ref())
                                    .is_some_and(|v| v.to_lowercase() == key.to_lowercase())
                            })
                    })
            });
            let Some(note) = found.next() else {
                if condition.is_some() {
                    return Err(MemoryError::new(
                        StatusCode::PRECONDITION_FAILED,
                        "If-Match failed (412). The note no longer exists.",
                    ));
                }
                return Err(MemoryError::new(
                    StatusCode::NOT_FOUND,
                    "vault note not found",
                ));
            };
            if found.next().is_some() {
                return Err(MemoryError::conflict("ambiguous note id, specify a scope"));
            }
            if note.id != id
                || scope.and_then(|(_, name)| name).is_some_and(|key| {
                    note.workspace.as_deref().or(note.agent.as_deref()) != Some(key)
                })
            {
                return Err(MemoryError::conflict(
                    "note id or scope differs only in case",
                ));
            }
            old.check_match(&self.root, Some(note), condition)?;
            next.remove(&note.key());
            self.commit_note(&old, next, note.clone(), &[])
        })?;
        self.delete_note_vectors([saved.note.key()]);
        self.sync_after_publish(&mut saved.warnings);
        Ok(saved)
    }

    pub fn consolidate(&self, req: &ConsolidateRequest) -> Result<ConsolidateReport> {
        self.consolidate_if_match(req, None)
    }

    pub fn consolidate_if_match(
        &self,
        req: &ConsolidateRequest,
        condition: Option<&str>,
    ) -> Result<ConsolidateReport> {
        if let Some(workspace) = req.workspace.as_deref().and_then(vault::project_id) {
            return self.consolidate_if_match(
                &ConsolidateRequest {
                    workspace: Some(workspace),
                    ..req.clone()
                },
                condition,
            );
        }
        validate(
            req.scope.as_deref(),
            req.kind.as_deref(),
            req.workspace.as_deref(),
            req.agent.as_deref(),
        )?;
        if let Some(id) = &req.id {
            component(id, "id")?;
        }
        let condition = condition.map(IfMatch::parse).transpose()?;
        let mut report = self.with_image(!req.dry_run, |old| {
            self.consolidate_image(old, req, condition)
        })?;
        if !req.dry_run {
            self.delete_note_vectors(std::mem::take(&mut report.vector_delete_keys));
            self.sync_after_publish(&mut report.warnings);
        }
        Ok(report)
    }

    fn consolidate_image(
        &self,
        old: Image,
        req: &ConsolidateRequest,
        condition: Option<IfMatch<'_>>,
    ) -> Result<ConsolidateReport> {
        let term = req.query.as_deref().unwrap_or_default().to_lowercase();
        let mut report = ConsolidateReport {
            dry_run: req.dry_run,
            ..Default::default()
        };
        let mut next = Notes::new();
        let mut groups = BTreeMap::new();
        let mut survivors = BTreeSet::new();
        let mut history = Vec::new();
        for n in sorted(&old.notes) {
            let stale = req.staleness_days.map_or(n.stale, |days| {
                n.age(old.scanned_at) > days.saturating_mul(DAY_MS)
            });
            if req.scope.as_ref().is_some_and(|v| v != &n.scope)
                || req.kind.as_ref().is_some_and(|v| v != &n.kind)
                || req.id.as_ref().is_some_and(|v| v != &n.id)
                || (req.workspace.is_some() && n.workspace != req.workspace)
                || (req.agent.is_some() && n.agent != req.agent)
                || (req.stale_only && !stale)
                || !n.matches(&term)
            {
                next.insert(n.key(), n.clone());
                continue;
            }
            report.scanned += 1;
            if req.prune_stale && stale && n.draft {
                report.stale_removed += 1;
                continue;
            }
            // A titled entry is a revision of that topic. Untitled entries
            // require identical bodies. Never merge across scope or draft state.
            let title = n.title.trim();
            let topic = if title.is_empty() {
                &n.content[..]
            } else {
                title
            };
            let key = (
                &n.scope,
                &n.workspace,
                &n.agent,
                &n.kind,
                n.draft,
                title.is_empty(),
                topic,
            );
            let winner = groups.entry(key).or_insert_with(|| n.key());
            if let Some(kept) = next.get_mut(winner) {
                if n.workspace.is_some() && !n.draft && n.content != kept.content {
                    history.push(conflicts::Revision::Archive(n));
                }
                survivors.insert(winner.clone());
                report.duplicates += 1;
                let tags: BTreeSet<_> = kept.tags.iter().chain(&n.tags).cloned().collect();
                let merged: Vec<_> = tags.into_iter().collect();
                // Keep source order and the original revision time. Merging
                // metadata must not make a stale topic appear newly authored.
                let mut seen = BTreeSet::new();
                let sources: Vec<_> = kept
                    .source_refs
                    .iter()
                    .chain(&n.source_refs)
                    .filter(|s| seen.insert(s.as_str()))
                    .cloned()
                    .collect();
                if merged != kept.tags || sources != kept.source_refs {
                    kept.tags = merged;
                    kept.source_refs = sources;
                    kept.refresh()?;
                }
            } else {
                next.insert(winner.clone(), n.clone());
            }
        }
        report.merged = report.duplicates;
        report.would_remove = old
            .notes
            .iter()
            .filter(|(key, _)| !next.contains_key(*key))
            .map(|(_, n)| {
                n.path(&self.root)
                    .strip_prefix(&self.root)
                    .unwrap()
                    .to_owned()
            })
            .collect();
        report.removed = report.would_remove.len();
        // Hash the locked plan, not the wall clock. BTreeMap order is stable and
        // refreshed survivor versions include merged tags and source references.
        if req.dry_run || condition.is_some() {
            let snapshot = old.etag(&self.root);
            let filters = ConsolidateRequest {
                dry_run: false,
                ..req.clone()
            };
            let retained: Vec<_> = next.iter().map(|(key, n)| (key, &n.etag)).collect();
            let plan = vault::etag_for_content(
                &json!([
                    "consolidate-v1",
                    snapshot,
                    filters,
                    report.would_remove,
                    retained
                ])
                .to_string(),
            );
            // Snapshot-only clients can still preview or apply time-independent
            // requests. A snapshot alone cannot authorize age-based removals.
            if let Some(condition) = condition {
                let allow_snapshot = req.dry_run || !(req.prune_stale || req.stale_only);
                if !matches!(condition, IfMatch::Tags(tags) if tags.iter().any(|tag|
                    *tag == plan || (allow_snapshot && *tag == snapshot)))
                {
                    return Err(MemoryError::new(
                        StatusCode::PRECONDITION_FAILED,
                        "If-Match failed (412). Preview consolidation again and review would_remove.",
                    ));
                }
            }
            report.snapshot_etag = req.dry_run.then_some(snapshot);
            report.etag = plan;
        }
        let indexes = self.indexes(&old, &next, true)?;
        let index = &indexes[&self.root];
        report.index_lines = index.lines().count();
        report.index_bytes = index.len();
        report.warnings = warnings(index, FsPath::new("."))
            .into_iter()
            .chain(old.warnings.iter().cloned())
            .collect();
        if !history.is_empty() {
            let count = history.len();
            report.warnings.push(if req.dry_run {
                format!("Will archive {count} divergent workspace revisions. Review conflicts before applying.")
            } else {
                format!("Saved {count} workspace revisions in the local archive.")
            });
        }
        report.memory_md = index.clone();
        report.vector_delete_keys = old
            .notes
            .iter()
            .filter(|(key, note)| {
                next.get(*key)
                    .is_none_or(|replacement| replacement.draft || replacement.etag != note.etag)
            })
            .map(|(key, _)| key.clone())
            .collect();
        if !req.dry_run {
            let image = Image {
                notes: next,
                indexes,
                ..Default::default()
            };
            let etag = image.etag(&self.root);
            self.save(
                &old,
                &image.notes,
                image.indexes,
                survivors.iter().map(|key| &old.notes[key]),
                &history,
            )?;
            report.etag = etag;
        }
        Ok(report)
    }

    pub(crate) fn with_published_notes<T>(
        &self,
        select: impl FnOnce(&Notes) -> Result<T>,
    ) -> Result<T> {
        self.with_image(false, |image| select(&image.notes))
    }
    pub fn search(&self, q: &ContextQuery) -> Result<serde_json::Value> {
        self.search_ranked(q, None, false)
    }
    pub fn search_ranked(
        &self,
        q: &ContextQuery,
        semantic: Option<&crate::semantic::QueryVector>,
        history: bool,
    ) -> Result<serde_json::Value> {
        if q.query.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return Err(MemoryError::bad("query is required for Vault search"));
        }
        let mut response = self.with_context_notes(q, true, ContextBudget::Search, semantic, |notes, truncated| {
            let notes = notes.iter().map(|n| json!({
                "id": n.id, "scope": n.scope, "type": n.kind, "workspace": n.workspace,
                "agent": n.agent, "title": n.title, "updated_at": n.updated_at, "stale": n.stale
            })).collect::<Vec<_>>();
            Ok(json!({
                "kind": "vault", "retrieval": if semantic.is_some() { "hybrid" } else { "lexical" },
                "notes": notes, "truncated": truncated
            }))
        })?;
        if history {
            let workspace = q
                .workspace
                .as_deref()
                .filter(|ws| vault::project_id(ws).is_some() && !ws.ends_with(['/', '\\']))
                .ok_or_else(|| {
                    MemoryError::bad(
                        "history requires an exact absolute workspace without a trailing separator",
                    )
                })?;
            let evidence = self
                .index_path
                .as_ref()
                .and_then(|p| flock_sessiongraph::query::open_index(p).ok())
                .and_then(|db| {
                    let tx = db.unchecked_transaction().ok()?;
                    let scores = semantic.and_then(|vector| vector.history_scores(&tx, workspace));
                    let mut result = flock_sessiongraph::query::recall_workspace(
                        &tx,
                        workspace,
                        q.query.as_deref().unwrap_or_default(),
                        q.limit.unwrap_or(5),
                        scores.as_deref(),
                    )
                    .ok()?;
                    result["retrieval"] = json!(if scores.is_some() {
                        "hybrid"
                    } else {
                        "default"
                    });
                    Some(result)
                });
            response["history"] = evidence.unwrap_or_else(
                || json!({"cards":[],"degraded":true,"reason":"local history index unavailable"}),
            );
        }
        Ok(response)
    }

    pub fn search_ranked_with_retrieval(
        &self,
        q: &ContextQuery,
        semantic: Option<&crate::semantic::QueryVector>,
        retrieval: &crate::semantic::RetrievalMeta,
        history: bool,
    ) -> Result<serde_json::Value> {
        if q.query.as_deref().is_none_or(|s| s.trim().is_empty()) {
            return Err(MemoryError::bad("query is required for Vault search"));
        }
        let mut response = self.with_image(false, |image| {
            let mut lexical = context_notes_for(&image.notes, q, true);
            let mut breakdowns = BTreeMap::new();
            if let Some(vector) = semantic {
                let visible = image.notes.values().filter(|n| {
                    visible_in_context(n, q) && !n.stale
                });
                let fused = vector.fuse_with_explain(&self.root, lexical, visible);
                lexical = fused.notes.iter().map(|hit| hit.note).collect();
                for hit in fused.notes {
                    breakdowns.insert(hit.note.key(), hit.score_breakdown);
                }
            } else {
                for (index, note) in lexical.iter().enumerate() {
                    breakdowns.insert(
                        note.key(),
                        crate::semantic::ScoreBreakdown {
                            lexical_rank: Some(index + 1),
                            semantic_score: None,
                            rrf_score: 1.0 / (61 + index) as f64,
                        },
                    );
                }
            }
            let truncated = select_context(&mut lexical, checked_limit(q.limit)?, ContextBudget::Search, true);
            let notes = lexical
                .iter()
                .map(|n| {
                    json!({
                        "id": n.id,
                        "scope": n.scope,
                        "type": n.kind,
                        "workspace": n.workspace,
                        "agent": n.agent,
                        "title": n.title,
                        "updated_at": n.updated_at,
                        "stale": n.stale,
                        "score_breakdown": breakdowns.get(&n.key()),
                    })
                })
                .collect::<Vec<_>>();
            Ok(json!({
                "kind": "vault",
                "retrieval": retrieval,
                "notes": notes,
                "truncated": truncated,
            }))
        })?;
        if history {
            let workspace = q
                .workspace
                .as_deref()
                .filter(|ws| vault::project_id(ws).is_some() && !ws.ends_with(['/', '\\']))
                .ok_or_else(|| {
                    MemoryError::bad(
                        "history requires an exact absolute workspace without a trailing separator",
                    )
                })?;
            let evidence = self
                .index_path
                .as_ref()
                .and_then(|p| flock_sessiongraph::query::open_index(p).ok())
                .and_then(|db| {
                    let tx = db.unchecked_transaction().ok()?;
                    let scores = semantic.and_then(|vector| vector.history_scores(&tx, workspace));
                    let mut result = flock_sessiongraph::query::recall_workspace(
                        &tx,
                        workspace,
                        q.query.as_deref().unwrap_or_default(),
                        q.limit.unwrap_or(5),
                        scores.as_deref(),
                    )
                    .ok()?;
                    result["retrieval"] = json!(if scores.is_some() {
                        "hybrid"
                    } else {
                        "default"
                    });
                    Some(result)
                });
            response["history"] = evidence.unwrap_or_else(
                || json!({"cards":[],"degraded":true,"reason":"local history index unavailable"}),
            );
        }
        Ok(response)
    }
    fn with_context_notes<T>(
        &self,
        q: &ContextQuery,
        adaptive: bool,
        budget: ContextBudget,
        semantic: Option<&crate::semantic::QueryVector>,
        render: impl FnOnce(Vec<&VaultNote>, bool) -> Result<T>,
    ) -> Result<T> {
        let mut normalized = q.clone();
        normalized.query = q.query.as_deref().map(|s| s.trim().to_owned());
        if let Some(key) = q.workspace.as_deref().and_then(vault::project_id) {
            normalized.workspace = Some(key);
        }
        let q = &normalized;
        validate(None, None, q.workspace.as_deref(), q.agent.as_deref())?;
        let limit = checked_limit(q.limit)?;
        self.with_image(false, |image| {
            let mut notes = context_notes_for(&image.notes, q, adaptive);
            if let Some(semantic) = semantic
                && adaptive
            {
                let visible = image.notes.values().filter(|n| {
                    visible_in_context(n, q)
                        && !n.stale
                        && (matches!(budget, ContextBudget::Search)
                            || matches!(n.kind.as_str(), "user" | "feedback" | "project"))
                });
                notes = semantic.fuse(&self.root, notes, visible);
            }
            let more = select_context(&mut notes, limit, budget, adaptive);
            render(notes, more)
        })
    }

    pub fn context(&self, q: &ContextQuery) -> Result<ContextResponse> {
        self.context_with_budget(q, false)
    }

    pub fn context_with_budget(&self, q: &ContextQuery, adaptive: bool) -> Result<ContextResponse> {
        self.context_ranked(q, adaptive, None)
    }

    pub fn context_ranked(
        &self,
        q: &ContextQuery,
        adaptive: bool,
        semantic: Option<&crate::semantic::QueryVector>,
    ) -> Result<ContextResponse> {
        // A conservative upper bound of one token per UTF-8 byte avoids
        // assuming a particular model or an English chars/token ratio.
        let budget = context_budget(q.max_tokens);
        self.with_context_notes(
            q,
            adaptive,
            ContextBudget::Text(budget),
            semantic,
            |notes, mut truncated| {
                let mut context = String::new();
                let mut note_ids = Vec::new();
                'notes: for note in notes {
                    if context.len() == budget {
                        truncated = true;
                        break;
                    }
                    note_ids.push(note.id.clone());
                    for part in note.context_parts() {
                        let remaining = budget - context.len();
                        let end = part.floor_char_boundary(remaining.min(part.len()));
                        context.push_str(&part[..end]);
                        if end < part.len() {
                            truncated = true;
                            break 'notes;
                        }
                    }
                }
                Ok(ContextResponse {
                    tokens: context.len(),
                    context,
                    note_ids,
                    truncated,
                })
            },
        )
    }

    // days is the minimum age for normal pruning. A size target permits
    // further oldest-draft removals but can never evict published notes.
    fn prune(&self, req: &MaintenanceRequest) -> Result<(usize, u64, bool)> {
        self.with_image(!req.dry_run, |old| {
            let days = req
                .days
                .unwrap_or(DEFAULT_STALENESS_DAYS)
                .saturating_mul(DAY_MS);
            let cap = req.max_mb.map(|mb| mb.saturating_mul(1_048_576));
            let mut next = old.notes.clone();
            let mut bytes = 0u64;
            let mut sizes = BTreeMap::new();
            for (id, n) in &old.notes {
                let path = n.path(&self.root);
                check_path(&self.root, &path)?;
                let size = metadata(&path)?
                    .filter(|m| m.is_file())
                    .ok_or_else(|| MemoryError::conflict("vault note changed during pruning"))?
                    .len();
                sizes.insert(id.clone(), size);
                bytes = bytes.saturating_add(size);
            }
            let now = now_unix_ms();
            for n in sorted(&old.notes).into_iter().rev().filter(|n| n.draft) {
                if n.age(now) >= days || cap.is_some_and(|max| bytes > max) {
                    let id = n.key();
                    next.remove(&id);
                    bytes = bytes.saturating_sub(sizes[&id]);
                }
            }
            let count = old.notes.len() - next.len();
            if count > 0 {
                let indexes = self.indexes(&old, &next, false)?;
                if !req.dry_run {
                    self.save(&old, &next, indexes, [], &[])?;
                }
            }
            Ok((count, bytes, cap.is_some_and(|max| bytes > max)))
        })
    }
}

impl MaintenanceReport {
    fn fail(&mut self, status: &str, details: impl Into<String>) {
        self.ok = false;
        self.status = status.to_owned();
        self.details = details.into();
        self.warnings.push(self.details.clone());
    }

    fn database(&mut self, db: &FsPath) -> Result<()> {
        if !metadata(db)?.is_some_and(|m| m.is_file()) {
            self.fail("missing", "SessionGraph index is missing");
            return Ok(());
        }
        for suffix in ["-wal", "-shm", "-journal", ".lock"] {
            let mut path = db.as_os_str().to_owned();
            path.push(suffix);
            metadata(FsPath::new(&path))?;
        }
        let mut header = [0u8; 16];
        if fs::File::open(db)?.read_exact(&mut header).is_err() || &header != b"SQLite format 3\0" {
            self.fail("invalid", "index has no valid SQLite header");
            return Ok(());
        }
        let days = self.request.days.unwrap_or(DEFAULT_STALENESS_DAYS);
        if self.request.max_mb.is_some() {
            self.warnings.push(
                "Index maintenance uses age retention only. max_mb applies to prune_drafts.".into(),
            );
        }
        if self.request.dry_run {
            // Opening SQLite can create WAL sidecars even on a read-only handle.
            self.status = "dry_run".into();
            self.details = format!(
                "{}: header checked, no SQLite operation executed (retention {days} days)",
                self.request.action
            );
            return Ok(());
        }
        let result = match self.request.action.as_str() {
            "quick_check" => flock_sessiongraph::db_quick_check(db).and_then(|check| {
                let details = check.messages.join(", ");
                if check.ok { Ok(details) } else { Err(details) }
            }),
            "vacuum" => flock_sessiongraph::vacuum_and_checkpoint(db)
                .map(|()| "Vacuum and WAL checkpoint complete".to_owned()),
            "prune" => {
                let age = i64::try_from(days.saturating_mul(DAY_MS)).unwrap_or(i64::MAX);
                let cutoff = now_unix_ms().saturating_sub(age);
                flock_sessiongraph::prune_older_than(db, cutoff).map(|stats| {
                    format!(
                        "Pruned {} sessions, {} entries, {} observations",
                        stats.sessions, stats.entries, stats.observations
                    )
                })
            }
            _ => unreachable!(),
        };
        match result {
            Ok(details) => {
                self.status = "ok".into();
                self.details = details;
            }
            Err(details) => {
                let status = if details.starts_with("SESSIONGRAPH_BUSY") {
                    "busy"
                } else if details.starts_with("SESSIONGRAPH_UNSUPPORTED_NEWER") {
                    "unsupported_newer"
                } else {
                    "failed"
                };
                self.fail(status, details);
            }
        }
        Ok(())
    }
}

pub fn run_maintenance(home: &FsPath, req: MaintenanceRequest) -> Result<MaintenanceReport> {
    run_maintenance_at(home, &home.join("sessiongraph.db"), req)
}

fn run_maintenance_at(
    home: &FsPath,
    db: &FsPath,
    req: MaintenanceRequest,
) -> Result<MaintenanceReport> {
    run_maintenance_for_paths(&home.join("memory"), db, req)
}

pub fn run_maintenance_for_paths(
    memory_dir: &FsPath,
    db: &FsPath,
    mut req: MaintenanceRequest,
) -> Result<MaintenanceReport> {
    req.action = req.action.replace('-', "_");
    let mut report = MaintenanceReport {
        ok: true,
        status: String::new(),
        details: String::new(),
        warnings: Vec::new(),
        request: req,
    };
    match report.request.action.as_str() {
        "quick_check" | "vacuum" | "prune" => {
            if let Err(err) = report.database(db) {
                report.fail("failed", err.message);
            }
        }
        "prune_drafts" => {
            let store = VaultStore::with_root_and_index(memory_dir, Some(db.to_owned()));
            match metadata(store.root()) {
                Ok(None) => report.fail("missing", "memory directory is missing"),
                Err(err) => report.fail("failed", err.message),
                Ok(Some(_)) => match store.prune(&report.request) {
                    Err(err) => report.fail("failed", err.message),
                    Ok((count, bytes, over)) => {
                        if count > 0 && !report.request.dry_run {
                            store.sync_after_publish(&mut report.warnings);
                        }
                        report.status = if report.request.dry_run {
                            "dry_run"
                        } else {
                            "ok"
                        }
                        .into();
                        let verb = if report.request.dry_run {
                            "Would prune"
                        } else {
                            "Pruned"
                        };
                        report.details =
                            format!("{verb} {count} drafts. Remaining note bytes: {bytes}");
                        if over {
                            report.ok = false;
                            report.status = "over_budget".into();
                            report
                                .warnings
                                .push("Published notes exceed max_mb and were retained".into());
                        }
                    }
                },
            }
        }
        _ => {
            return Err(MemoryError::bad(
                "action must be quick_check, vacuum, prune or prune_drafts",
            ));
        }
    }
    Ok(report)
}

/// Both GETs use the Hub's normal authentication layer.
pub fn memory_v2_read_router() -> Router<Arc<MemoryState>> {
    Router::new()
        .route("/api/v1/sessiongraph/vault", get(vault_get))
        .route("/api/v1/sessiongraph/vault-search", get(vault_search))
        .route("/api/v1/sessiongraph/context", get(context_get))
        .route("/internal/context/notes", get(context_notes))
        .route("/api/v1/memory/embedding/status", get(embedding_status))
        .route("/api/v1/memory/embedding/catalog", get(embedding_catalog))
        .route("/api/v1/memory/refiner/config", get(refiner_config_get))
}

/// Merge before applying require_admin_middleware, including for dry runs.
pub fn memory_v2_write_router() -> Router<Arc<MemoryState>> {
    Router::new()
        .route("/api/v1/sessiongraph/learning", post(learning::handler))
        .route("/api/v1/sessiongraph/conflicts", post(conflicts::handler))
        .route("/api/v1/sessiongraph/vault", post(vault_upsert))
        .route("/api/v1/sessiongraph/vault/{id}", delete(vault_delete))
        .route(
            "/api/v1/sessiongraph/vault/consolidate",
            post(vault_consolidate),
        )
        .route("/api/v1/sessiongraph/maintenance", post(maintenance))
        .route("/api/v1/memory/embedding/config", put(embedding_config))
        .route("/api/v1/memory/embedding/download", post(embedding_download))
        .route("/api/v1/memory/embedding/backfill", post(embedding_backfill))
        .route(
            "/api/v1/memory/embedding/models/{id}",
            delete(embedding_model_delete),
        )
        .route("/api/v1/memory/refiner/config", put(refiner_config_put))
        .route("/api/v1/memory/refiner/test", post(refiner_test))
}

pub fn memory_v2_router() -> Router<Arc<MemoryState>> {
    memory_v2_read_router().merge(memory_v2_write_router())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| MemoryError::internal("vault worker failed"))?
}
fn tagged<T: Serialize>(etag: &str, body: &T) -> Response {
    let mut res = Json(body).into_response();
    res.headers_mut().insert(
        ETAG,
        HeaderValue::from_str(&format!("\"{etag}\"")).expect("hex digest"),
    );
    res
}
fn condition(headers: &HeaderMap) -> Result<Option<String>> {
    let mut tags = Vec::new();
    for header in headers.get_all(IF_MATCH) {
        tags.push(
            header
                .to_str()
                .map_err(|_| MemoryError::bad("invalid If-Match header"))?,
        );
    }
    Ok((!tags.is_empty()).then(|| tags.join(",")))
}
type Payload<T> = std::result::Result<Json<T>, JsonRejection>;
type Params<T> = std::result::Result<Query<T>, QueryRejection>;
fn invalid_json(err: JsonRejection) -> MemoryError {
    MemoryError::new(
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            err.status()
        } else {
            StatusCode::BAD_REQUEST
        },
        "invalid JSON request or fields",
    )
}
fn invalid_query(_: QueryRejection) -> MemoryError {
    MemoryError::bad("invalid query parameters")
}

pub async fn vault_get(
    State(state): State<Arc<MemoryState>>,
    query: Params<VaultListQuery>,
) -> Result<Response> {
    let Query(q) = query.map_err(invalid_query)?;
    let store = VaultStore::from_state(&state);
    let snapshot = blocking(move || store.snapshot(&q)).await?;
    Ok(tagged(&snapshot.etag, &snapshot))
}
pub async fn vault_upsert(
    State(state): State<Arc<MemoryState>>,
    headers: HeaderMap,
    payload: Payload<VaultUpsertRequest>,
) -> Result<Response> {
    let Json(req) = payload.map_err(invalid_json)?;
    let cond = condition(&headers)?;
    let store = VaultStore::from_state(&state);
    let saved = blocking(move || store.upsert_with_snapshot(req, cond.as_deref())).await?;
    schedule_note_vector_sync(&state, &saved.note);
    Ok(tagged(&saved.etag, &saved))
}
pub async fn vault_delete(
    State(state): State<Arc<MemoryState>>,
    id: std::result::Result<Path<String>, PathRejection>,
    query: Params<VaultDeleteQuery>,
    headers: HeaderMap,
) -> Result<Response> {
    let Path(id) = id.map_err(|_| MemoryError::bad("invalid id"))?;
    let cond = condition(&headers)?;
    let store = VaultStore::from_state(&state);
    let Query(mut q) = query.map_err(invalid_query)?;
    if let Some(key) = q.workspace.as_deref().and_then(vault::project_id) {
        q.workspace = Some(key);
    }
    validate(
        q.scope.as_deref(),
        None,
        q.workspace.as_deref(),
        q.agent.as_deref(),
    )?;
    let saved = blocking(move || {
        let scope = match (
            q.scope.as_deref(),
            q.workspace.as_deref(),
            q.agent.as_deref(),
        ) {
            (None | Some("workspace"), Some(name), None) => Some(("workspace", Some(name))),
            (None | Some("agent"), None, Some(name)) => Some(("agent", Some(name))),
            (scope, None, None) => scope.map(|s| (s, None)),
            _ => return Err(MemoryError::bad("inconsistent vault scope selector")),
        };
        store.delete_with_snapshot(&id, scope, cond.as_deref())
    })
    .await?;
    let mut response = tagged(
        &saved.etag,
        &json!({"deleted":true,"id":saved.note.id,"etag":saved.etag}),
    );
    // DELETE's JSON has no warnings field. The Markdown deletion is final.
    if saved.warnings.iter().any(|warning| warning == SYNC_PENDING) {
        response
            .headers_mut()
            .insert("x-flock-memory-sync", HeaderValue::from_static("pending"));
    }
    Ok(response)
}
pub async fn vault_consolidate(
    State(state): State<Arc<MemoryState>>,
    headers: HeaderMap,
    payload: Payload<ConsolidateRequest>,
) -> Result<Response> {
    let Json(req) = payload.map_err(invalid_json)?;
    let store = VaultStore::from_state(&state);
    let cond = condition(&headers)?;
    let snapshot_store = store.clone();
    let refiner_req = req.clone();
    let report = blocking(move || store.consolidate_if_match(&req, cond.as_deref()))
        .await?
        .for_response();
    let mut body = serde_json::to_value(&report)
        .map_err(|_| MemoryError::internal("could not serialize consolidate report"))?;
    if report.dry_run {
        let snapshot = snapshot_store.snapshot(&VaultListQuery {
            scope: refiner_req.scope.clone(),
            kind: refiner_req.kind.clone(),
            workspace: refiner_req.workspace.clone(),
            agent: refiner_req.agent.clone(),
            query: refiner_req.query.clone(),
            id: refiner_req.id.clone(),
            stale_only: refiner_req.stale_only,
            staleness_days: refiner_req.staleness_days,
            ..Default::default()
        })?;
        let notes = snapshot
            .notes
            .into_iter()
            .filter(|note| !note.draft)
            .map(|note| refiner::RefineNote {
                id: note.id,
                content: note.content,
            })
            .collect();
        let outcome = refiner_for(&state)
            .refine_consolidate(
                &refiner::ConsolidateRefineInput { notes },
                refiner::ConsolidateDraftResponse::default,
            )
            .await;
        if let Some(advisory) = keep_refiner_advisory(outcome) {
            body["refiner"] = serde_json::to_value(advisory)
                .map_err(|_| MemoryError::internal("could not serialize refiner advice"))?;
        }
    }
    Ok(tagged(&report.etag, &body))
}
// The Hub budgets the serialized MCP envelope including IDs and escapes.
// Keep note boundaries until then, using the same selection as REST and CLI.
async fn context_notes(
    State(state): State<Arc<MemoryState>>,
    query: Params<ContextQuery>,
    options: Params<ContextOptions>,
) -> Result<Json<serde_json::Value>> {
    let Query(q) = query.map_err(invalid_query)?;
    let Query(options) = options.map_err(invalid_query)?;
    let store = VaultStore::from_state(&state);
    let semantic = if options.adaptive {
        match embedding_backend(&state).await {
            Ok((_, backend)) => crate::semantic::context_query_with_backend(
                store.root(),
                q.query.as_deref(),
                backend,
            )
            .await
            .0,
            Err(_) => None,
        }
    } else {
        None
    };
    blocking(move || {
        let budget = ContextBudget::Mcp(context_budget(q.max_tokens));
        store.with_context_notes(
            &q,
            options.adaptive,
            budget,
            semantic.as_ref(),
            |notes, more| Ok(Json(json!({"notes": notes, "more": more}))),
        )
    })
    .await
}

async fn vault_search(
    State(state): State<Arc<MemoryState>>,
    query: Params<ContextQuery>,
    options: Params<SearchOptions>,
) -> Result<Json<serde_json::Value>> {
    let Query(options) = options.map_err(invalid_query)?;
    let Query(q) = query.map_err(invalid_query)?;
    let store = VaultStore::from_state(&state);
    let (semantic, retrieval) = match embedding_backend(&state).await {
        Ok((_, backend)) => crate::semantic::query_with_backend(
            store.root(),
            q.query.as_deref(),
            backend,
        )
        .await,
        Err(_) => crate::semantic::query_with_meta(store.root(), q.query.as_deref()).await,
    };
    blocking(move || {
        store.search_ranked_with_retrieval(&q, semantic.as_ref(), &retrieval, options.history)
    })
        .await
        .map(Json)
}

pub async fn context_get(
    State(state): State<Arc<MemoryState>>,
    query: Params<ContextQuery>,
    options: Params<ContextOptions>,
) -> Result<Json<ContextResponse>> {
    let Query(q) = query.map_err(invalid_query)?;
    let Query(options) = options.map_err(invalid_query)?;
    let store = VaultStore::from_state(&state);
    let semantic = if options.adaptive {
        match embedding_backend(&state).await {
            Ok((_, backend)) => crate::semantic::context_query_with_backend(
                store.root(),
                q.query.as_deref(),
                backend,
            )
            .await
            .0,
            Err(_) => None,
        }
    } else {
        None
    };
    blocking(move || store.context_ranked(&q, options.adaptive, semantic.as_ref()))
        .await
        .map(Json)
}
pub async fn maintenance(
    State(state): State<Arc<MemoryState>>,
    payload: Payload<MaintenanceRequest>,
) -> Result<Json<MaintenanceReport>> {
    let Json(req) = payload.map_err(invalid_json)?;
    let memory_dir = state.memory_dir.clone();
    let db = state.sessiongraph_db.clone();
    blocking(move || run_maintenance_for_paths(&memory_dir, &db, req))
        .await
        .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) mod conflicts;
    mod learning;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use std::{convert::Infallible, time::SystemTime};
    use tempfile::tempdir;

    fn request(id: &str, scope: &str, kind: &str) -> VaultUpsertRequest {
        VaultUpsertRequest {
            id: id.into(),
            scope: scope.into(),
            kind: kind.into(),
            title: format!("标题 {id}: \"notes\"\nreview"),
            content: "\n正文\r\n---\n结尾".into(),
            workspace: (scope == "workspace").then(|| "repo".into()),
            agent: (scope == "agent").then(|| "worker".into()),
            tags: vec!["a, b".into(), "标签".into()],
            draft: false,
            staleness_days: Some(7),
        }
    }

    // Compare names, contents, file and directory mtimes, including SQLite sidecars.
    fn disk(dir: &FsPath) -> BTreeMap<PathBuf, (SystemTime, Vec<u8>)> {
        let mut snapshot = BTreeMap::new();
        snapshot.insert(
            dir.to_owned(),
            (fs::metadata(dir).unwrap().modified().unwrap(), vec![]),
        );
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::metadata(&path).unwrap();
            if meta.is_dir() {
                snapshot.extend(disk(&path));
            } else {
                // Windows denies even a read of an exclusively locked empty .vault.lock.
                let bytes = if meta.len() == 0 {
                    Vec::new()
                } else {
                    fs::read(&path).unwrap()
                };
                snapshot.insert(path, (meta.modified().unwrap(), bytes));
            }
        }
        snapshot
    }

    fn snapshot(store: &VaultStore) -> MemoryVaultSnapshot {
        store.snapshot(&VaultListQuery::default()).unwrap()
    }

    #[test]
    fn core_and_hub_share_note_bytes_etags_and_preconditions() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let core = MemoryVault::new(dir.path()).unwrap();
        let saved = store
            .upsert_with_snapshot(request("one", "workspace", "project"), None)
            .unwrap();
        let mut note = core
            .load(
                MemoryScope::Workspace,
                Some("repo"),
                MemoryType::Project,
                "one",
            )
            .unwrap();
        assert_eq!(note.etag, saved.note.etag);
        assert_eq!(note.body, saved.note.content);
        note.metadata.source_refs.push("source-one".into());
        let revision = core
            .save(&note.metadata, "direct edit", Some(&note.etag))
            .unwrap();
        let after = snapshot(&store);
        assert_eq!(after.notes[0].etag, revision.etag);
        assert_ne!(after.etag, saved.etag);
        assert_eq!(
            store.delete("one", Some(&saved.etag)).unwrap_err().status,
            StatusCode::PRECONDITION_FAILED
        );
        let updated = store
            .upsert(request("one", "workspace", "project"), Some(&revision.etag))
            .unwrap();
        assert_eq!(updated.source_refs, ["source-one"]);
    }

    #[test]
    fn every_scope_and_type_round_trips_and_clears_its_last_index_entry() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        for scope in SCOPES {
            for kind in KINDS {
                let mut req = request("one", scope, kind);
                let first = store.upsert(req.clone(), None).unwrap();
                let file = first.path(dir.path());
                let scope_index = file.parent().unwrap().parent().unwrap().join(INDEX);
                let raw = fs::read_to_string(&file).unwrap();
                assert!(raw.starts_with("---\n"));
                assert!(raw.contains(&format!("type: \"{kind}\"")));
                assert_eq!(snapshot(&store).notes, std::slice::from_ref(&first));
                assert!(fs::read_to_string(&scope_index).unwrap().contains("one.md"));
                req.content.push_str("\nmore\n");
                let updated = store.upsert(req, Some(&first.etag)).unwrap();
                assert_ne!(first.etag, updated.etag);
                assert_eq!(snapshot(&store).notes, std::slice::from_ref(&updated));
                assert_eq!(store.delete("one", Some(&updated.etag)).unwrap(), updated);
                assert!(!file.exists());
                assert!(fs::read_to_string(scope_index).unwrap().is_empty());
                assert!(snapshot(&store).memory_md.is_empty());
            }
        }
    }

    #[test]
    fn exact_snapshot_shape_and_filtered_totals_before_limit() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        for id in ["one", "two"] {
            let mut note = store
                .upsert(request(id, "workspace", "project"), None)
                .unwrap();
            note.updated_at = now_unix_ms() - 8 * DAY_MS as i64;
            fs::write(note.path(dir.path()), note.render().unwrap()).unwrap();
        }
        store
            .upsert(request("three", "global", "user"), None)
            .unwrap();
        let mut q:VaultListQuery=serde_json::from_value(json!({
            "kind":"project","scope":"workspace","workspace":"repo","query":"标签","limit":1,"staleOnly":true
        })).unwrap();
        let found = store.snapshot(&q).unwrap();
        assert_eq!(
            (
                found.total,
                found.notes.len(),
                found.staleness_days,
                found.stale
            ),
            (2, 1, 7, true)
        );
        assert!(found.notes[0].stale);
        let value = serde_json::to_value(found).unwrap();
        let keys: BTreeSet<_> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "notes",
                "total",
                "etag",
                "indexLines",
                "indexBytes",
                "staleness_days",
                "stale",
                "memory_md",
                "warnings"
            ])
        );
        q.staleness_days = Some(9);
        assert_eq!(store.snapshot(&q).unwrap().total, 0);
        q.limit = Some(201);
        assert_eq!(
            store.snapshot(&q).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn rejects_unsafe_components_and_mismatched_disk_paths() {
        let dir = tempdir().unwrap();
        let store = VaultStore::from_home(dir.path());
        for bad in [
            "",
            " ",
            "..",
            "..x",
            "a..b",
            "x/y",
            "x\\y",
            "x\n",
            "x.",
            "x ",
            "D:part",
            "NUL.txt",
            "aux",
            "CON",
            "con.in",
            "COM1",
            "Lpt9.md",
            "COM²",
            "MEMORY",
            "COM¹.log",
            "con .txt",
            "LPT³",
            "CONOUT$",
            "foo:bar",
            " x",
            "\0",
            &"x".repeat(241),
        ] {
            for field in ["id", "agent", "workspace"] {
                let mut req = request("ok", "global", "user");
                match field {
                    "id" => req.id = bad.into(),
                    "agent" => req.agent = Some(bad.into()),
                    _ => req.workspace = Some(bad.into()),
                }
                assert_eq!(
                    store.upsert(req, None).unwrap_err().status,
                    StatusCode::BAD_REQUEST
                );
            }
        }
        assert!(!store.root().exists());
        let mut n = store
            .upsert(request("note", "global", "user"), None)
            .unwrap();
        let file = n.path(store.root());
        n.id = "other".into();
        fs::write(&file, n.render().unwrap()).unwrap();
        let before = disk(dir.path());
        assert!(store.consolidate(&Default::default()).is_err());
        assert_eq!(before, disk(dir.path()));
    }

    #[test]
    fn simultaneous_if_match_writers_have_only_one_winner() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let first = store
            .upsert(request("one", "global", "user"), None)
            .unwrap();
        let results = std::thread::scope(|s| {
            let write = |body: &str| {
                let mut req = request("one", "global", "user");
                req.content = body.to_owned();
                VaultStore::new(dir.path()).upsert(req, Some(&first.etag))
            };
            let a = s.spawn(move || write("first"));
            let b = s.spawn(move || write("second"));
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            results.into_iter().find_map(|r| r.err()).unwrap().status,
            StatusCode::PRECONDITION_FAILED
        );
    }

    #[test]
    fn conditional_save_and_delete_publish_one_consistent_image() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let mut req = request("garden", "global", "user");
        let original = store.upsert(req.clone(), None).unwrap();
        req.title = "updated".into();
        let gate = std::sync::Barrier::new(2);
        let tag = format!("\"{}\"", original.etag);
        let results = std::thread::scope(|threads| {
            let writer = threads.spawn(|| {
                let other = VaultStore::new(dir.path());
                gate.wait();
                other.upsert_with_snapshot(req, Some(&tag))
            });
            let deleter = threads.spawn(|| {
                let other = VaultStore::new(dir.path());
                gate.wait();
                other.delete_with_snapshot("garden", None, Some(&tag))
            });
            [writer.join().unwrap(), deleter.join().unwrap()]
        });
        let winner = results.iter().find_map(|r| r.as_ref().ok()).unwrap();
        let loser = results.iter().find_map(|r| r.as_ref().err()).unwrap();
        assert_eq!(loser.status, StatusCode::PRECONDITION_FAILED);
        let actual = snapshot(&store);
        assert_eq!(actual.etag, winner.etag);
        assert_eq!(actual.memory_md, winner.memory_md);
        let scope = fs::read_to_string(dir.path().join("global/MEMORY.md")).unwrap();
        if actual.total == 0 {
            assert!(scope.is_empty() && actual.memory_md.is_empty());
            assert!(!original.path(dir.path()).exists());
        } else {
            assert_eq!(actual.notes, std::slice::from_ref(&winner.note));
            assert!(scope.contains("updated") && actual.memory_md.contains("updated"));
        }
        let before = disk(dir.path());
        assert_eq!(
            store.delete("garden", Some(&tag)).unwrap_err().status,
            StatusCode::PRECONDITION_FAILED
        );
        assert_eq!(disk(dir.path()), before);
    }

    #[test]
    fn invalid_notes_survive_index_repair_and_dry_run() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let saved = store
            .upsert(request("東京.笔记 v1", "global", "user"), None)
            .unwrap();
        let folder = dir.path().join("global/user");
        let broken = [
            ("bad", b"---\ntitle: [".as_slice()),
            ("invalid", b"---\nid: not-quoted\n---"),
            ("missing", b"no header"),
            ("binary", b"\xff"),
        ];
        for (id, data) in broken {
            fs::write(folder.join(format!("{id}.md")), data).unwrap();
        }
        let scoped_index = dir.path().join("global/MEMORY.md");
        for path in [&scoped_index, &store.memory_md_path()] {
            fs::write(path, [0xff, 0xfe]).unwrap();
        }
        let before = disk(dir.path());
        let snap = snapshot(&store);
        assert_eq!(snap.notes, [saved]);
        assert_eq!(snap.warnings.len(), 6);
        assert_eq!(
            store
                .upsert(request("bad", "global", "user"), None)
                .unwrap_err()
                .status,
            StatusCode::CONFLICT
        );
        let preview = store
            .consolidate(&ConsolidateRequest {
                dry_run: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(preview.warnings.len(), 6);
        assert_eq!(preview.snapshot_etag.as_ref(), Some(&snap.etag));
        assert_ne!(preview.etag, snap.etag);
        assert_eq!(disk(dir.path()), before);
        let applied = store
            .consolidate_if_match(&Default::default(), Some(&preview.etag))
            .unwrap();
        assert_eq!(preview.memory_md, applied.memory_md);
        assert_eq!(applied.etag, snapshot(&store).etag);
        assert!(
            fs::read_to_string(scoped_index)
                .unwrap()
                .contains("東京.笔记 v1")
        );
        assert_eq!(snapshot(&store).warnings.len(), 4);
        for (id, data) in broken {
            assert_eq!(fs::read(folder.join(format!("{id}.md"))).unwrap(), data);
        }
        store
            .upsert(request("another", "global", "user"), None)
            .unwrap();
        assert_eq!(snapshot(&store).total, 2);
    }

    #[test]
    fn external_revision_rejects_old_snapshot_and_note_etags() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let req = request("Foo", "workspace", "project");
        let first = store.upsert_with_snapshot(req.clone(), None).unwrap();
        let path = first.note.path(store.root());
        let mut editor = first.note.clone();
        editor.content = "edited on disk".into();
        let tmp = path.with_extension("staged");
        fs::write(&tmp, editor.render().unwrap()).unwrap();
        fs::rename(tmp, &path).unwrap();
        let before = disk(store.root());
        for tag in [&first.etag, &first.note.etag] {
            assert_eq!(
                store.upsert(req.clone(), Some(tag)).unwrap_err().status,
                StatusCode::PRECONDITION_FAILED
            );
            assert_eq!(
                store.delete("Foo", Some(tag)).unwrap_err().status,
                StatusCode::PRECONDITION_FAILED
            );
        }
        let current = snapshot(&store);
        assert_eq!(current.notes[0].content, editor.content);
        let mut alias = req;
        alias.workspace = Some("Repo".into());
        assert_eq!(
            store.upsert(alias, Some(&current.etag)).unwrap_err().status,
            StatusCode::CONFLICT
        );
        assert_eq!(
            store
                .delete_with_snapshot(
                    "Foo",
                    Some(("workspace", Some("Repo"))),
                    Some(&current.etag)
                )
                .unwrap_err()
                .status,
            StatusCode::CONFLICT
        );
        assert_eq!(disk(store.root()), before);
    }

    #[test]
    fn interrupted_publish_restores_old_snapshot_before_next_write() {
        if let Some(root) = std::env::var_os("FLOCK_TEST_CRASH_ROOT") {
            VaultStore::new(root)
                .upsert(request("interrupted", "workspace", "project"), None)
                .unwrap();
            panic!("did not interrupt");
        }
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        store
            .upsert(request("before", "workspace", "project"), None)
            .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("interrupted_publish_restores_old_snapshot_before_next_write")
            .env("FLOCK_TEST_CRASH_ROOT", dir.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(77));
        assert!(store.snapshot(&Default::default()).is_err());
        store
            .upsert(request("after", "workspace", "project"), None)
            .unwrap();
        let snap = snapshot(&store);
        assert_eq!(snap.total, 2);
        assert!(!snap.memory_md.contains("interrupted"));
        assert!(!disk(dir.path()).keys().any(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".flock-stage-")
        }));
    }

    #[test]
    fn changes_during_staging_do_not_overwrite_an_editor() {
        let dir = tempdir().unwrap();
        let first = dir.path().join("first.md");
        let second = dir.path().join("second.md");
        let changes = [&first, &second].map(|path| {
            fs::write(path, "old").unwrap();
            Change {
                path: path.clone(),
                prior: Some(b"old".to_vec()),
                staged: Some(stage(dir.path(), path, b"new").unwrap()),
                replacement: Some("new".into()),
            }
        });
        fs::write(&second, "external edit").unwrap();
        assert_eq!(
            publish(dir.path(), changes.into(), []).unwrap_err().status,
            StatusCode::CONFLICT
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), "old");
        assert_eq!(fs::read_to_string(&second).unwrap(), "external edit");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn held_index_rolls_back_note_and_prior_indexes_without_temps() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let mut req = request("garden", "workspace", "user");
        let original = store.upsert(req.clone(), None).unwrap();
        let files = || {
            disk(dir.path())
                .into_iter()
                .map(|(path, (_, bytes))| (path, bytes))
                .collect::<BTreeMap<_, _>>()
        };
        let before = files();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(dir.path().join("workspaces/repo/MEMORY.md"))
            .unwrap();
        req.title = "changed".into();
        let error = store.upsert(req.clone(), Some(&original.etag)).unwrap_err();
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert_eq!(files(), before);
        let reader = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(65));
            drop(held);
        });
        let saved = store.upsert(req, Some(&original.etag)).unwrap();
        reader.join().unwrap();
        assert_eq!(snapshot(&store).notes, [saved]);
        assert_eq!(
            files().keys().collect::<Vec<_>>(),
            before.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn byte_limit_accepts_exact_fit_and_rejects_one_more_without_changes() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let mut req = request("byte", "global", "reference");
        req.title = "X".into();
        store.upsert(req.clone(), None).unwrap();
        let space = MEMORY_MAX_BYTES + 1 - snapshot(&store).index_bytes;
        req.title = "界".repeat((space - 4) / 3) + &"a".repeat((space - 4) % 3) + "🌍";
        store.upsert(req.clone(), None).unwrap();
        let full = snapshot(&store);
        assert_eq!(full.index_bytes, 25_000);
        assert!(full.memory_md.contains(&req.title));
        assert!(!full.warnings.is_empty());
        let before = disk(dir.path());
        req.title.push('y');
        let err = store.upsert(req, None).unwrap_err();
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(err.message.contains("consolidate"));
        assert_eq!(disk(dir.path()), before);
    }

    #[test]
    fn edits_and_deletes_can_repair_imports_still_over_budget() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let mut n = store
            .upsert(request("first", "global", "project"), None)
            .unwrap();
        store
            .upsert(request("second", "global", "project"), None)
            .unwrap();
        // The imported title alone is over the byte limit. The old index
        // still fits, so an on-disk index size check would miss this.
        n.title = "文".repeat(8_400);
        fs::write(n.path(store.root()), n.render().unwrap()).unwrap();
        let mut edit = request("second", "global", "project");
        edit.content = "revised".into();
        store.upsert(edit, None).unwrap();
        let snap = snapshot(&store);
        assert!(snap.memory_md.starts_with(COMPACT));
        assert!(snap.index_bytes <= MEMORY_MAX_BYTES);
        assert_eq!(snap.total, 2);

        // Replace both indexes with a non-compact external CRLF index.
        for i in 0..201 {
            n.id = format!("item{i}");
            n.title = n.id.clone();
            fs::write(n.path(store.root()), n.render().unwrap()).unwrap();
        }
        for file in [
            store.memory_md_path(),
            store.root().join("global").join(INDEX),
        ] {
            fs::write(file, "- imported\r\n".repeat(203)).unwrap();
        }
        let before = snapshot(&store);
        assert_eq!((before.index_lines, before.index_bytes), (203, 203 * 12));
        store.delete("first", None).unwrap();
        let snap = snapshot(&store);
        assert_eq!(snap.total, 202);
        assert!(snap.memory_md.starts_with(COMPACT));
        assert!(snap.index_lines <= MEMORY_MAX_LINES && snap.index_bytes <= MEMORY_MAX_BYTES);
        assert!(!snap.memory_md.contains("first.md"));
    }

    #[test]
    fn full_index_compacts_and_stays_compact_across_reopen_upsert_and_delete() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let mut n = store
            .upsert(request("one", "global", "reference"), None)
            .unwrap();
        for i in 1..199 {
            n.id = format!("item{i}");
            n.title = format!("title {i}");
            fs::write(n.path(store.root()), n.render().unwrap()).unwrap();
        }
        store
            .upsert(request("last", "global", "reference"), None)
            .unwrap();
        assert_eq!(snapshot(&store).index_lines, 200);
        let extra = request("extra", "global", "reference");
        assert_eq!(
            store.upsert(extra.clone(), None).unwrap_err().status,
            StatusCode::PAYLOAD_TOO_LARGE
        );
        let report = store.consolidate(&Default::default()).unwrap();
        for file in [
            store.memory_md_path(),
            dir.path().join("global").join(INDEX),
        ] {
            let crlf = fs::read_to_string(&file).unwrap().replace('\n', "\r\n");
            fs::write(&file, crlf).unwrap();
        }
        let reopened = snapshot(&store);
        assert_eq!(reopened.index_lines, report.index_lines);
        assert_eq!(
            reopened.index_bytes,
            report.index_bytes + report.index_lines
        );
        assert!(report.index_lines < 200 && report.index_bytes <= 25_000);
        let store = VaultStore::new(dir.path());
        store.upsert(extra, None).unwrap();
        assert_eq!(snapshot(&store).total, 201);
        for path in [
            store.memory_md_path(),
            dir.path().join("global").join(INDEX),
        ] {
            let index = fs::read_to_string(path).unwrap();
            assert!(
                index.starts_with(COMPACT) && index.lines().count() <= 200 && index.len() <= 25_000
            );
        }
        store.delete("last", None).unwrap();
        let snap = snapshot(&store);
        assert!(snap.index_lines < 200 && snap.index_bytes <= 25_000);
        assert!(!snap.memory_md.contains("last.md"));
        assert!(snap.memory_md.contains("extra.md"));
    }

    #[test]
    fn oversized_import_compacts_without_losing_notes_or_exceeding_either_limit() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let mut n = store
            .upsert(request("first", "global", "project"), None)
            .unwrap();
        for i in 0..210 {
            n.id = format!("{i}-{}", "a".repeat(72));
            n.title = format!("topic {i}");
            fs::write(n.path(dir.path()), n.render().unwrap()).unwrap();
        }
        let oversized = "笔记".repeat(30) + "\n";
        for path in [
            store.memory_md_path(),
            dir.path().join("global").join(INDEX),
        ] {
            fs::write(path, oversized.repeat(211)).unwrap();
        }
        let full = snapshot(&store);
        assert!(full.index_lines > 200 && full.index_bytes > 25_000);
        let before = disk(dir.path());
        let plan = store
            .consolidate(&ConsolidateRequest {
                dry_run: true,
                prune_stale: false,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(before, disk(dir.path()));
        assert!(plan.index_lines <= 200 && plan.index_bytes <= 25_000);
        let report = store.consolidate(&Default::default()).unwrap();
        assert_eq!(report.removed, 0);
        assert_eq!(report.index_bytes, plan.index_bytes);
        let after = snapshot(&store);
        assert_eq!(after.total, 211);
        assert_eq!(after.notes.len(), 200);
        assert!(after.memory_md.contains("more notes"));
        let scoped = fs::read_to_string(dir.path().join("global").join(INDEX)).unwrap();
        assert!(scoped.len() <= 25_000 && scoped.lines().count() <= 200);
    }

    #[test]
    fn consolidation_expires_drafts_only_after_the_scan_time_boundary() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let mut draft = request("draft", "global", "user");
        draft.draft = true;
        let saved = store.upsert(draft, None).unwrap();
        let boundary = saved.updated_at + DAY_MS as i64;
        let req = ConsolidateRequest {
            dry_run: true,
            prune_stale: true,
            staleness_days: Some(1),
            ..Default::default()
        };
        for (scanned_at, expected) in [(boundary, 0), (boundary + 1, 1)] {
            let plan = store
                .with_image(false, |mut image| {
                    image.scanned_at = scanned_at;
                    store.consolidate_image(image, &req, None)
                })
                .unwrap();
            assert_eq!(plan.stale_removed, expected);
            assert_eq!(plan.would_remove.len(), expected);
        }
    }

    #[test]
    fn consolidation_rejects_drafts_expiring_after_preview_without_writes() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let core = MemoryVault::new(dir.path()).unwrap();
        let mut meta = MemoryMetadata::new(
            "draft",
            "draft",
            MemoryScope::Global,
            None::<&str>,
            MemoryType::User,
            42,
        );
        meta.draft = true;
        core.save(&meta, "pending", None).unwrap();
        let mut req = ConsolidateRequest {
            dry_run: true,
            prune_stale: true,
            staleness_days: Some(1),
            ..Default::default()
        };
        let preview = store
            .with_image(false, |mut image| {
                image.scanned_at = 42 + DAY_MS as i64;
                store.consolidate_image(image, &req, None)
            })
            .unwrap();
        assert!(preview.would_remove.is_empty());
        let expired = store.consolidate(&req).unwrap();
        assert_eq!(expired.snapshot_etag, preview.snapshot_etag);
        assert_ne!(expired.etag, preview.etag);
        assert_eq!(expired.would_remove.len(), 1);
        let before = disk(dir.path());
        req.dry_run = false;
        for tag in [&preview.etag, preview.snapshot_etag.as_ref().unwrap()] {
            let err = store.consolidate_if_match(&req, Some(tag)).unwrap_err();
            assert_eq!(err.status, StatusCode::PRECONDITION_FAILED);
            assert_eq!(disk(dir.path()), before);
        }
        let applied = store
            .consolidate_if_match(&req, Some(&expired.etag))
            .unwrap();
        assert_eq!(applied.would_remove, expired.would_remove);
    }

    #[test]
    fn consolidation_rechecks_an_unchanged_survivor_before_publishing() {
        for deleted in [true, false] {
            let dir = tempdir().unwrap();
            let store = VaultStore::new(dir.path());
            for id in ["one", "two"] {
                let mut r = request(id, "global", "user");
                r.title = "same".into();
                store.upsert(r, None).unwrap();
            }
            // Simulate an editor that does not participate in the file lock.
            store
                .with_image(true, |old| {
                    let winner = sorted(&old.notes)[0].path(store.root());
                    if deleted {
                        fs::remove_file(&winner).unwrap();
                    } else {
                        fs::write(&winner, "external edit").unwrap();
                    }
                    let files = || {
                        disk(store.root())
                            .into_iter()
                            .filter(|(p, _)| p.is_file())
                            .collect::<BTreeMap<_, _>>()
                    };
                    let before = files();
                    let err = store
                        .consolidate_image(old, &Default::default(), None)
                        .unwrap_err();
                    assert_eq!(err.status, StatusCode::CONFLICT);
                    assert_eq!(files(), before);
                    Ok(())
                })
                .unwrap();
        }
    }

    #[test]
    fn consolidation_filters_do_not_touch_other_scopes_or_types() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        for (scope, kind) in [
            ("global", "project"),
            ("global", "user"),
            ("workspace", "project"),
        ] {
            for suffix in ["old", "new"] {
                let mut req = request(&format!("{scope}-{kind}-{suffix}"), scope, kind);
                req.title = "same".into();
                store.upsert(req, None).unwrap();
            }
        }
        let mut req: ConsolidateRequest = serde_json::from_value(json!({
            "scope": "global", "kind": "project", "dry_run": true
        }))
        .unwrap();
        let before = disk(dir.path());
        let preview = store.consolidate(&req).unwrap();
        assert_eq!((preview.scanned, preview.removed), (2, 1));
        let changed = ConsolidateRequest {
            dry_run: false,
            query: Some(String::new()),
            ..req.clone()
        };
        assert_eq!(
            store
                .consolidate_if_match(&changed, Some(&preview.etag))
                .unwrap_err()
                .status,
            StatusCode::PRECONDITION_FAILED
        );
        assert_eq!(before, disk(dir.path()));
        req.dry_run = false;
        let applied = store
            .consolidate_if_match(&req, Some(&preview.etag))
            .unwrap();
        assert_eq!(applied.would_remove, preview.would_remove);
        assert_eq!(snapshot(&store).total, 5);
    }

    #[test]
    fn moving_between_scopes_clears_previous_indexes_and_rejects_stale_snapshot() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let old = store
            .upsert(request("move", "agent", "project"), None)
            .unwrap();
        let before = snapshot(&store);
        let moved = store
            .upsert(request("move", "workspace", "project"), Some(&before.etag))
            .unwrap();
        assert!(!old.path(store.root()).exists());
        assert!(moved.path(store.root()).exists());
        for parent in ["agents", "agents/worker"] {
            assert_eq!(
                fs::read_to_string(dir.path().join(parent).join(INDEX)).unwrap(),
                ""
            );
        }
        assert_eq!(
            store.delete("move", Some(&before.etag)).unwrap_err().status,
            StatusCode::PRECONDITION_FAILED
        );
        assert_eq!(snapshot(&store).notes, [moved]);
    }

    #[test]
    fn consolidate_plans_without_io_then_merges_tags_and_prunes_only_stale_drafts() {
        let dir = tempdir().unwrap();
        let store = VaultStore::from_home(dir.path());
        let mut req = ConsolidateRequest {
            dry_run: true,
            prune_stale: true,
            ..Default::default()
        };
        store.consolidate(&req).unwrap();
        assert!(!store.root().exists());
        for (id, age) in [("new", 1), ("old", 2), ("draft", 10), ("published", 11)] {
            let mut r = request(id, "workspace", "feedback");
            r.tags = vec![id.into()];
            r.draft = id == "draft";
            if age < 3 {
                r.title = "same topic".into();
            }
            r.content = id.into();
            let mut n = store.upsert(r, None).unwrap();
            n.updated_at = now_unix_ms() - age * DAY_MS as i64;
            fs::write(n.path(store.root()), n.render().unwrap()).unwrap();
        }
        let before_rows = indexed_notes(dir.path());
        assert_eq!(before_rows.len(), 3); // Draft stays in Markdown only.
        let before = disk(dir.path());
        let hashes = || {
            disk(store.root())
                .into_iter()
                .map(|(path, (_, bytes))| {
                    assert!(!path.file_name().unwrap().to_string_lossy().contains(".tmp"));
                    (path, vault::etag_for_bytes(&bytes))
                })
                .collect::<BTreeMap<_, _>>()
        };
        let before_hashes = hashes();
        let plan = store.consolidate(&req).unwrap();
        assert_eq!(hashes(), before_hashes);
        assert_eq!(
            (plan.scanned, plan.merged, plan.stale_removed, plan.removed),
            (4, 1, 1, 2)
        );
        assert_eq!(disk(dir.path()), before);
        req.dry_run = false;
        let done = store.consolidate(&req).unwrap();
        let snap = snapshot(&store);
        assert_eq!(done.index_bytes, plan.index_bytes);
        assert_eq!(done.would_remove, plan.would_remove);
        assert_eq!(done.etag, snap.etag);
        assert_eq!(done.memory_md, snap.memory_md);
        assert!(
            done.would_remove
                .iter()
                .all(|p| !store.root().join(p).exists())
        );
        assert_eq!(snap.total, 2);
        assert_eq!(snap.notes[0].content, "new");
        assert_eq!(snap.notes[0].tags, ["new", "old"]);
        let rows = indexed_notes(dir.path());
        assert_eq!(rows.len(), 2);
        let kept = "workspaces/repo/feedback/new.md";
        assert_eq!(rows[kept].1, snap.notes[0].etag);
        assert_ne!(rows[kept].1, before_rows[kept].1);
        assert!(rows.contains_key("workspaces/repo/feedback/published.md"));
        assert_eq!(snap.notes[1].id, "published");
        assert!(snap.notes[1].stale);
        assert!(!snap.memory_md.contains("draft.md"));
    }

    #[test]
    fn session_start_preserves_scope_order_and_utf8_budget() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        for scope in SCOPES {
            let mut req = request(scope, scope, "project");
            if scope == "shared" {
                req.content = "中文🌍".repeat(1_000);
            }
            store.upsert(req, None).unwrap();
        }
        let mut other = request("other", "workspace", "user");
        other.workspace = Some("elsewhere".into());
        store.upsert(other, None).unwrap();
        let mut q = ContextQuery {
            workspace: Some("repo".into()),
            agent: Some("worker".into()),
            max_tokens: Some(20_000),
            ..Default::default()
        };
        let full = store.context(&q).unwrap();
        assert_eq!(full.note_ids, SCOPES);
        assert!(full.truncated && full.context.contains("中文🌍"));
        assert!((997..=1000).contains(&full.context.len()));
        assert_eq!(full.tokens, full.context.len());
        let small = store.context(&Default::default()).unwrap();
        assert_eq!(small.note_ids, ["global", "shared"]);
        for budget in [0, 1, 10, 11, 12, 13, 14, 127, 997, 999] {
            q.max_tokens = Some(budget);
            let ctx = store.context(&q).unwrap();
            assert!(ctx.tokens <= budget && ctx.context.len() <= budget);
            assert!(full.context.starts_with(&ctx.context));
        }
        q.query = Some("global".into());
        q.max_tokens = None;
        let single = store.context(&q).unwrap();
        q.max_tokens = Some(single.context.len());
        let exact = store.context(&q).unwrap();
        assert!(!exact.truncated);
        assert_eq!(exact.context, single.context);
    }

    #[test]
    fn mixed_utf8_exact_1000_and_each_emoji_boundary() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path());
        let mut req = request("mix", "global", "user");
        req.title = "中".into();
        let header = "[global] 中\n";
        let prefix = "a".repeat(995 - header.len());
        req.content = format!("{prefix}🌍");
        store.upsert(req, None).unwrap();
        let full = format!("{header}{prefix}🌍\n");
        assert_eq!(full.len(), 1_000);
        for budget in [
            0,
            1,
            9,
            10,
            11,
            12,
            994,
            995,
            996,
            997,
            998,
            999,
            1000,
            1001,
            usize::MAX,
        ] {
            let q = ContextQuery {
                max_tokens: Some(budget),
                ..Default::default()
            };
            let actual = store.context(&q).unwrap();
            let end = full.floor_char_boundary(budget.min(1_000));
            assert_eq!(actual.context, &full[..end]);
            assert_eq!(actual.tokens, end);
            assert_eq!(actual.truncated, budget < 1_000);
            assert_eq!(actual.note_ids.is_empty(), budget == 0);
        }
    }

    #[test]
    fn extreme_limits_and_retention_values_do_not_wrap_or_mutate() {
        let dir = tempdir().unwrap();
        let store = VaultStore::from_home(dir.path());
        let mut draft = request("draft", "global", "project");
        draft.draft = true;
        store.upsert(draft, None).unwrap();
        let before = disk(dir.path());
        let req = MaintenanceRequest {
            action: "prune_drafts".into(),
            days: Some(u64::MAX),
            max_mb: Some(u64::MAX),
            dry_run: true,
        };
        let plan = run_maintenance(dir.path(), req).unwrap();
        assert!(plan.ok && plan.details.contains("0 drafts"));
        let list = VaultListQuery {
            limit: Some(usize::MAX),
            ..Default::default()
        };
        let context = ContextQuery {
            limit: Some(201),
            ..Default::default()
        };
        assert_eq!(
            store.snapshot(&list).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            store.context(&context).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(disk(dir.path()), before);
    }

    #[test]
    fn maintenance_dry_runs_leave_real_database_and_vault_untouched() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let store = VaultStore::from_home(home);
        let mut r = request("draft", "workspace", "project");
        r.draft = true;
        store.upsert(r, None).unwrap();
        store
            .upsert(request("keep", "global", "user"), None)
            .unwrap();
        let db = home.join("sessiongraph.db");
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        flock_sessiongraph::SessionGraphEngine::new(
            flock_sessiongraph::SessionGraphConfig::isolated(&db),
        )
        .index(Default::default())
        .unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE items(n INTEGER); INSERT INTO items VALUES (1);",
        )
        .unwrap();
        let before = disk(home);
        for action in ["quick_check", "vacuum", "prune", "prune_drafts"] {
            let req: MaintenanceRequest = serde_json::from_value(json!({
                "action":action,"days":0,"maxMb":1,"dryRun":true
            }))
            .unwrap();
            let report = run_maintenance(home, req).unwrap();
            assert_eq!(
                (report.request.days, report.request.max_mb),
                (Some(0), Some(1))
            );
            assert!(report.request.dry_run);
            if action == "prune_drafts" {
                assert_eq!(report.status, "dry_run");
                assert!(report.details.contains("1 draft"));
            } else {
                assert!(matches!(report.status.as_str(), "dry_run" | "unavailable"));
                assert_eq!(report.ok, report.status == "dry_run");
            }
            assert_eq!(disk(home), before);
        }
        let report = run_maintenance(
            home,
            MaintenanceRequest {
                action: "prune_drafts".into(),
                days: Some(0),
                max_mb: Some(0),
                dry_run: false,
            },
        )
        .unwrap();
        assert_eq!(report.status, "over_budget");
        let snap = snapshot(&store);
        assert_eq!(snap.total, 1);
        assert_eq!(snap.notes[0].id, "keep");
        assert!(!snap.memory_md.contains("draft.md"));
        drop(conn);
        for action in ["quick_check", "vacuum", "prune"] {
            let req = MaintenanceRequest {
                action: action.into(),
                days: None,
                max_mb: None,
                dry_run: false,
            };
            let report = run_maintenance(home, req).unwrap();
            if report.status == "unavailable" {
                assert!(!report.ok && !report.warnings.is_empty());
            } else {
                assert_eq!(report.status, "ok", "{}", report.details);
                assert!(report.ok);
                if action == "vacuum" {
                    let lock = rusqlite::Connection::open(&db).unwrap();
                    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
                    let busy = run_maintenance(home, report.request).unwrap();
                    assert!(!busy.ok);
                    assert_eq!(busy.status, "busy");
                }
            }
        }
        let conn = rusqlite::Connection::open(&db).unwrap();
        assert_eq!(
            conn.query_row("SELECT n FROM items", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn strict_maintenance_request_round_trips_in_flattened_report() {
        let report: MaintenanceReport = serde_json::from_value(json!({
            "action":"prune_drafts", "days":2, "dryRun":true, "maxMb":5,
            "ok":true, "status":"dry_run", "details":"preview", "warnings":[]
        }))
        .unwrap();
        assert!(report.request.dry_run);
        assert_eq!(report.request.max_mb, Some(5));
        let value = serde_json::to_value(report).unwrap();
        assert_eq!(value["dry_run"], true);
        assert_eq!(value["max_mb"], 5);
        assert!(serde_json::from_value::<MaintenanceReport>(value).is_ok());
    }

    #[test]
    fn missing_and_invalid_storage_never_report_success() {
        let dir = tempdir().unwrap();
        let before = disk(dir.path());
        for action in ["quick_check", "vacuum", "prune", "prune_drafts"] {
            let req = MaintenanceRequest {
                action: action.into(),
                days: Some(1),
                max_mb: Some(1),
                dry_run: true,
            };
            let report = run_maintenance(dir.path(), req).unwrap();
            assert!(!report.ok && !report.warnings.is_empty());
            assert_eq!(report.status, "missing");
        }
        assert_eq!(disk(dir.path()), before);
        fs::create_dir(dir.path().join("sessiongraph")).unwrap();
        fs::write(dir.path().join("sessiongraph.db"), b"invalid").unwrap();
        let report = run_maintenance(
            dir.path(),
            MaintenanceRequest {
                action: "quick_check".into(),
                days: None,
                max_mb: None,
                dry_run: false,
            },
        )
        .unwrap();
        assert!(!report.ok);
        assert_eq!(report.status, "invalid");
    }

    fn test_state(home: &FsPath) -> Arc<MemoryState> {
        let state = Arc::new(MemoryState {
            home: home.to_path_buf(),
            memory_dir: home.join("memory"),
            sessiongraph_db: home.join("sessiongraph.db"),
            model_manager: ModelManager::new(home),
        });
        assert_eq!(VaultStore::from_state(&state).root(), home.join("memory"));
        state
    }

    fn test_engine(home: &FsPath) -> flock_sessiongraph::SessionGraphEngine {
        flock_sessiongraph::SessionGraphEngine::new(
            flock_sessiongraph::SessionGraphConfig::isolated(home.join("sessiongraph.db")),
        )
    }

    // Axum re-exports the Service bound through ServiceExt. Drive exactly
    // one request with readiness, without a new direct tower dependency.
    async fn oneshot<S>(mut app: S, req: Request<Body>) -> Response
    where
        S: axum::ServiceExt<Request<Body>, Response = Response, Error = Infallible>,
    {
        std::future::poll_fn(|cx| app.poll_ready(cx)).await.unwrap();
        app.call(req).await.unwrap()
    }
    async fn http(
        app: &Router,
        method: &str,
        path: &str,
        payload: Value,
        tag: Option<&str>,
        status: u16,
    ) -> Value {
        let mut builder = Request::builder()
            .method(method)
            .uri(format!("/api/v1/sessiongraph/{path}"))
            .header("content-type", "application/json");
        if let Some(t) = tag {
            builder = builder.header(IF_MATCH, format!("\"{t}\""));
        }
        let response = oneshot(
            app.clone(),
            builder.body(Body::from(payload.to_string())).unwrap(),
        )
        .await;
        let (parts, body) = response.into_parts();
        let value: Value =
            serde_json::from_slice(&to_bytes(body, 1_000_000).await.unwrap()).unwrap();
        assert_eq!(parts.status.as_u16(), status, "{method} {path} {value}");
        if status >= 400 {
            assert_eq!(value["status"], status);
            assert!(value["error"].is_string());
        } else if path == "vault" || method == "DELETE" || path.starts_with("vault?") {
            assert_eq!(
                parts.headers[ETAG].to_str().unwrap(),
                format!("\"{}\"", value["etag"].as_str().unwrap())
            );
        }
        value
    }

    #[tokio::test]
    async fn scoped_ids_and_conditional_deletes_are_isolated() {
        let dir = tempdir().unwrap();
        let app = memory_v2_router().with_state(test_state(dir.path()));
        let global = json!({"id":"garden","scope":"global","type":"user","body":"flowers"});
        let workspace = json!({"id":"garden","scope":"workspace","workspace":"repo","type":"user","body":"tools"});
        let saved = http(&app, "POST", "vault", global, None, 200).await;
        let before = disk(dir.path());
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/sessiongraph/vault")
            .header("content-type", "application/json")
            .header(IF_MATCH, "*")
            .body(Body::from(workspace.to_string()))
            .unwrap();
        assert_eq!(
            oneshot(app.clone(), req).await.status(),
            StatusCode::PRECONDITION_FAILED
        );
        assert_eq!(disk(dir.path()), before);
        let other = http(&app, "POST", "vault", workspace, None, 200).await;
        let tag = other["note"]["etag"].as_str();
        http(&app, "DELETE", "vault/garden", Value::Null, None, 409).await;
        http(
            &app,
            "DELETE",
            "vault/garden?workspace=repo",
            Value::Null,
            tag,
            200,
        )
        .await;
        let before = disk(dir.path());
        http(
            &app,
            "DELETE",
            "vault/garden?workspace=repo",
            Value::Null,
            tag,
            412,
        )
        .await;
        http(
            &app,
            "DELETE",
            "vault/garden?workspace=repo",
            Value::Null,
            None,
            404,
        )
        .await;
        http(
            &app,
            "DELETE",
            "vault/garden?scope=global&agent=a",
            Value::Null,
            None,
            400,
        )
        .await;
        let remaining = http(&app, "GET", "vault", Value::Null, None, 200).await;
        assert_eq!(remaining["notes"], json!([saved["note"]]));
        assert_eq!(disk(dir.path()), before);
    }

    #[tokio::test]
    async fn split_routers_keep_admin_layer_off_gets_and_on_all_mutations() {
        async fn deny(_: axum::extract::Request, _: axum::middleware::Next) -> StatusCode {
            StatusCode::FORBIDDEN
        }
        let dir = tempdir().unwrap();
        let state = test_state(dir.path());
        // Mirror the order of route_layer, with_state, and merge in build_router.
        let admin: Router = Router::new()
            .merge(memory_v2_write_router())
            .route_layer(axum::middleware::from_fn(deny))
            .with_state(Arc::clone(&state));
        let app: Router = Router::new()
            .merge(memory_v2_read_router())
            .with_state(state)
            .merge(admin);
        let before = disk(dir.path());
        for (method, path, status) in [
            ("GET", "vault", 200),
            ("GET", "context", 200),
            ("POST", "conflicts", 403),
            ("POST", "vault", 403),
            ("DELETE", "vault/one", 403),
            ("POST", "vault/consolidate", 403),
            ("POST", "maintenance", 403),
            ("POST", "learning", 403),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(format!("/api/v1/sessiongraph/{path}"))
                .body(Body::empty())
                .unwrap();
            assert_eq!(
                oneshot(app.clone(), req).await.status().as_u16(),
                status,
                "{method} {path}"
            );
        }
        assert_eq!(disk(dir.path()), before);
    }

    fn indexed_notes(home: &FsPath) -> BTreeMap<String, (String, String)> {
        let path = home.join("sessiongraph.db");
        assert!(path.exists());
        let db = rusqlite::Connection::open(path).unwrap();
        db.prepare("SELECT rel_path, body, etag_sha256 FROM memory_notes")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn standalone_vault_never_creates_a_session_index() {
        let dir = tempdir().unwrap();
        let store = VaultStore::new(dir.path().join("memory"));
        store
            .upsert(request("one", "global", "user"), None)
            .unwrap();
        store.consolidate(&Default::default()).unwrap();
        store.delete("one", None).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(!store.root().join("sessiongraph.db").exists());
        assert!(!store.root().join("sessiongraph.db.lock").exists());
    }

    #[tokio::test]
    async fn vault_http_syncs_same_ids_edit_scoped_delete_and_conditional_move() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let state = test_state(home);
        let app = memory_v2_router().with_state(state.clone());
        let mut req =
            json!({"id":"one","scope":"global","kind":"user","title":"topic","body":"initial"});
        let global = http(&app, "POST", "vault", req.clone(), None, 200).await;
        assert_eq!(global["warnings"], json!([]));
        assert_eq!(
            indexed_notes(home)["global/user/one.md"].1,
            global["note"]["etag"]
        );
        req["scope"] = json!("shared");
        let shared = http(&app, "POST", "vault", req.clone(), None, 200).await;
        assert_eq!(indexed_notes(home).len(), 2);
        test_engine(home)
            .index_with_vault(Default::default(), Some(&state.memory_dir), |_| {})
            .unwrap();
        assert_eq!(indexed_notes(home).len(), 2);
        req["body"] = json!("updated");
        let edit = http(
            &app,
            "POST",
            "vault",
            req.clone(),
            shared["etag"].as_str(),
            200,
        )
        .await;
        let rows = indexed_notes(home);
        assert_eq!(rows["global/user/one.md"].0, "initial");
        assert_eq!(rows["shared/user/one.md"].0, "updated");
        assert_eq!(rows["shared/user/one.md"].1, edit["note"]["etag"]);
        assert_ne!(shared["note"]["etag"], edit["note"]["etag"]);
        http(&app, "DELETE", "vault/one", Value::Null, None, 409).await;
        assert_eq!(indexed_notes(home), rows);
        let deleted = http(
            &app,
            "DELETE",
            "vault/one?scope=global",
            Value::Null,
            edit["etag"].as_str(),
            200,
        )
        .await;
        assert_eq!(indexed_notes(home).len(), 1);
        let fts_scopes = |term: &str| {
            let db = rusqlite::Connection::open(home.join("sessiongraph.db")).unwrap();
            db.prepare(
                "SELECT n.scope FROM memory_notes_fts f
                        JOIN memory_notes n ON n.rowid=f.rowid
                        WHERE memory_notes_fts MATCH ?1",
            )
            .unwrap()
            .query_map([term], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
        };
        assert!(fts_scopes("initial").is_empty());
        assert_eq!(fts_scopes("updated"), ["shared"]);
        req["scope"] = json!("workspace");
        req["workspace"] = json!("repo");
        req["body"] = json!("relocated");
        let moved = http(&app, "POST", "vault", req, deleted["etag"].as_str(), 200).await;
        let rows = indexed_notes(home);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows["workspaces/repo/user/one.md"].1, moved["note"]["etag"]);
        assert!(fts_scopes("updated").is_empty());
        assert_eq!(fts_scopes("relocated"), ["workspace"]);
        http(
            &app,
            "DELETE",
            "vault/one",
            Value::Null,
            moved["etag"].as_str(),
            200,
        )
        .await;
        assert!(indexed_notes(home).is_empty());
        assert!(fts_scopes("relocated").is_empty());
    }

    #[tokio::test]
    async fn busy_writer_warns_and_next_hub_index_repairs_published_markdown() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let state = test_state(home);
        let store = VaultStore::from_state(&state);
        let lock = fs::File::create(home.join("sessiongraph.db.lock")).unwrap();
        lock.lock().unwrap();
        let saved = store
            .upsert_with_snapshot(request("recover", "global", "user"), None)
            .unwrap();
        assert!(saved.warnings.iter().any(|w| w.contains("SQLite")));
        assert_eq!(snapshot(&store).notes, std::slice::from_ref(&saved.note));
        assert!(!home.join("sessiongraph.db").exists());
        drop(lock);
        test_engine(home)
            .index_with_vault(Default::default(), Some(&state.memory_dir), |_| {})
            .unwrap();
        assert_eq!(
            indexed_notes(home)["global/user/recover.md"].1,
            saved.note.etag
        );
        // A forced query through the Hub must use the same root as direct index.
        fs::remove_file(saved.note.path(store.root())).unwrap();
        test_engine(home)
            .query_with_vault(
                flock_sessiongraph::SessionGraphQuery {
                    operation: Some("index".into()),
                    force: Some(true),
                    ..Default::default()
                },
                Some(&state.memory_dir),
            )
            .unwrap();
        assert!(indexed_notes(home).is_empty());
    }

    #[tokio::test]
    async fn router_oneshot_all_six_endpoints_and_json_preconditions() {
        let dir = tempdir().unwrap();
        let app = Router::new()
            .merge(memory_v2_router())
            .with_state(test_state(dir.path()));
        let mut note = json!({"id":"one","scope":"global","kind":"user","title":"title","body":"hello","stalenessDays":9});
        let first = http(&app, "POST", "vault", note.clone(), None, 200).await;
        let tag = first["etag"].as_str();
        let listed = http(
            &app,
            "GET",
            "vault?type=user&query=hello&stale_only=false&limit=1",
            Value::Null,
            None,
            200,
        )
        .await;
        assert_eq!(listed["notes"][0], first["note"]);
        assert_eq!(listed["etag"], first["etag"]);
        assert_eq!(
            first
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "note",
                "etag",
                "indexLines",
                "indexBytes",
                "memory_md",
                "warnings"
            ])
        );
        for key in ["indexBytes", "indexLines", "memory_md", "warnings"] {
            assert_eq!(listed[key], first[key]);
        }
        assert_eq!(listed["staleness_days"], 9);
        note["body"] = json!("changed");
        let current = http(&app, "POST", "vault", note.clone(), tag, 200).await;
        let before = disk(dir.path());
        let mut case_collision = note.clone();
        case_collision["id"] = json!("ONE");
        http(&app, "POST", "vault", case_collision, None, 409).await;
        http(
            &app,
            "DELETE",
            "vault/ONE",
            Value::Null,
            current["note"]["etag"].as_str(),
            409,
        )
        .await;
        http(&app, "GET", "context?limit=201", Value::Null, None, 400).await;
        http(
            &app,
            "POST",
            "maintenance",
            json!({"action":"prune","days":-1,"dryRun":true}),
            None,
            400,
        )
        .await;
        let error = http(&app, "POST", "vault", note, tag, 412).await;
        assert!(error["error"].as_str().unwrap().contains("ETag"));
        http(&app, "DELETE", "vault/one", Value::Null, tag, 412).await;
        let context = http(
            &app,
            "GET",
            "context?maxTokens=1000",
            Value::Null,
            None,
            200,
        )
        .await;
        assert!(context["context"].as_str().unwrap().contains("changed"));
        let plan = http(
            &app,
            "POST",
            "vault/consolidate",
            json!({"dry_run":true}),
            None,
            200,
        )
        .await;
        assert_eq!(plan["scanned"], 1);
        let report = http(
            &app,
            "POST",
            "maintenance",
            json!({"action":"prune","days":0,"max_mb":0,"dry_run":true}),
            None,
            200,
        )
        .await;
        assert_eq!(report["dry_run"], true);
        http(&app, "GET", "vault?limit=201", Value::Null, None, 400).await;
        http(&app, "GET", "vault?staleOnly=bad", Value::Null, None, 400).await;
        http(&app, "POST", "vault", json!({"id":""}), None, 400).await;
        http(
            &app,
            "POST",
            "maintenance",
            json!({"action":"unknown"}),
            None,
            400,
        )
        .await;
        assert_eq!(disk(dir.path()), before);
        let deleted = http(
            &app,
            "DELETE",
            "vault/one",
            Value::Null,
            current["etag"].as_str(),
            200,
        )
        .await;
        assert_eq!(deleted["deleted"], true);
        http(&app, "DELETE", "vault/one", Value::Null, None, 404).await;
    }
}
