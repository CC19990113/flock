use crate::error::HubHttpError;
use crate::federation::{resolve_inbound_origin_node_id, FederationCallerContext};
use crate::state::HubState;
use axum::{
    body::Bytes,
    extract::{Extension, Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    Json,
};
use flock_core::{
    is_http_federation_url, now_unix_ms, projection_backups_dir, projection_blobs_dir,
    projection_sandboxes_root, CandidateManifestResponse, FlockError, ManifestEntryKind,
    ProjectionAckRequest, ProjectionApplyResult, ProjectionGcResult, ProjectionPreviewResult,
    ProjectionRole, ProjectionStatus, ProjectionStorageItem, ProjectionStorageSummary,
    RemoteHubRecord, Result, SeedCommitRequest, SeedCommitResponse, SeedManifestResponse,
    WorkspaceManifest, WorkspaceProjectionRecord, WorkspaceProjectionSummary,
};
use flock_sync::{
    apply_plan_with_base, attach_tombstones, compute_dir_size, diff_manifests,
    init_sandbox_git_baseline, materialize_manifest_to_dir, plan_apply,
    remove_sandbox_dir, resolve_sandbox_path, rollback_backup_with_meta, scan_workspace,
    unpack_tar_zst_verified, validate_blake3_hex, validate_manifest, validate_revision_id,
    validate_safe_id, BlobStore, ScanLimits,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use uuid::Uuid;

/// Paced chunk size when falling back to `rpc_to_hub` for Iroh and WSS relay peers (512 KiB).
pub const IROH_SYNC_CHUNK_BYTES: usize = 512 * 1024;

/// Max allowed compressed HTTP body for a single workspace blob or seed archive.
pub const MAX_WORKSPACE_ARCHIVE_HTTP_BYTES: usize = 256 * 1024 * 1024;

/// Max allowed JSON body for `seed/manifest` and `seed/commit` (supports 20k-entry manifests).
pub const MAX_WORKSPACE_MANIFEST_HTTP_BYTES: usize = 32 * 1024 * 1024;

const MAX_IROH_UPLOAD_CHUNKS: usize = 64;
const MAX_IROH_CHUNK_BYTES: usize = IROH_SYNC_CHUNK_BYTES + 64 * 1024;
const MAX_IROH_GLOBAL_BUFFER_BYTES: usize = 32 * 1024 * 1024;
const IROH_BUFFER_TTL_MS: i64 = 300_000;
const MAX_CANDIDATE_ZSTD_CACHE_BYTES: usize = 32 * 1024 * 1024;
const CANDIDATE_CACHE_TTL_MS: i64 = 120_000;

/// In-flight seed chunk accumulator for pure-Iroh chunked uploads (bounded, expiring, owner-keyed).
struct ChunkUploadEntry {
    owner_node_id: String,
    owner_token_id: Option<String>,
    total: usize,
    bytes: usize,
    updated_at: i64,
    chunks: HashMap<usize, Vec<u8>>,
}

#[derive(Default)]
struct ChunkUploadRegistry {
    total_bytes: usize,
    entries: HashMap<String, ChunkUploadEntry>,
}

impl ChunkUploadRegistry {
    fn prune_expired(&mut self, now_ms: i64) {
        let mut expired_bytes = 0usize;
        self.entries.retain(|_, entry| {
            if now_ms.saturating_sub(entry.updated_at) > IROH_BUFFER_TTL_MS {
                expired_bytes = expired_bytes.saturating_add(entry.bytes);
                false
            } else {
                true
            }
        });
        self.total_bytes = self.total_bytes.saturating_sub(expired_bytes);
    }

    fn remove(&mut self, key: &str) {
        if let Some(removed) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }
    }

    fn purge_owner(&mut self, token_id: Option<&str>, remote_node_id: Option<&str>) {
        let mut freed = 0usize;
        self.entries.retain(|_, entry| {
            let token_hit = token_id.is_some_and(|tid| entry.owner_token_id.as_deref() == Some(tid));
            let node_hit = remote_node_id.is_some_and(|nid| entry.owner_node_id == nid);
            if token_hit || node_hit {
                freed = freed.saturating_add(entry.bytes);
                false
            } else {
                true
            }
        });
        self.total_bytes = self.total_bytes.saturating_sub(freed);
    }
}

struct CandidateZstdCacheEntry {
    owner_node_id: String,
    owner_token_id: Option<String>,
    data: Arc<Vec<u8>>,
    bytes: usize,
    updated_at: i64,
}

#[derive(Default)]
struct CandidateZstdCache {
    total_bytes: usize,
    entries: HashMap<String, CandidateZstdCacheEntry>,
}

impl CandidateZstdCache {
    fn prune_expired(&mut self, now_ms: i64) {
        let mut freed = 0usize;
        self.entries.retain(|_, entry| {
            if now_ms.saturating_sub(entry.updated_at) > CANDIDATE_CACHE_TTL_MS {
                freed = freed.saturating_add(entry.bytes);
                false
            } else {
                true
            }
        });
        self.total_bytes = self.total_bytes.saturating_sub(freed);
    }

    fn insert(&mut self, key: String, entry: CandidateZstdCacheEntry, now_ms: i64) {
        self.prune_expired(now_ms);
        if entry.bytes > MAX_CANDIDATE_ZSTD_CACHE_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        while self.total_bytes.saturating_add(entry.bytes) > MAX_CANDIDATE_ZSTD_CACHE_BYTES {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.updated_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(entry.bytes);
        self.entries.insert(key, entry);
    }

    fn remove(&mut self, key: &str) {
        if let Some(removed) = self.entries.remove(key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }
    }

    fn purge_owner(&mut self, token_id: Option<&str>, remote_node_id: Option<&str>) {
        let mut freed = 0usize;
        self.entries.retain(|_, entry| {
            let token_hit = token_id.is_some_and(|tid| entry.owner_token_id.as_deref() == Some(tid));
            let node_hit = remote_node_id.is_some_and(|nid| entry.owner_node_id == nid);
            if token_hit || node_hit {
                freed = freed.saturating_add(entry.bytes);
                false
            } else {
                true
            }
        });
        self.total_bytes = self.total_bytes.saturating_sub(freed);
    }
}

fn chunk_buffers() -> &'static Mutex<ChunkUploadRegistry> {
    static BUFFERS: OnceLock<Mutex<ChunkUploadRegistry>> = OnceLock::new();
    BUFFERS.get_or_init(|| Mutex::new(ChunkUploadRegistry::default()))
}

fn candidate_zstd_cache() -> &'static Mutex<CandidateZstdCache> {
    static CACHE: OnceLock<Mutex<CandidateZstdCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(CandidateZstdCache::default()))
}

/// Immediately drops buffered chunk uploads and cached candidate blobs for a revoked caller.
pub fn purge_buffers_for_revoked_caller(token_id: Option<&str>, remote_node_id: Option<&str>) {
    if token_id.is_none() && remote_node_id.is_none() {
        return;
    }
    if let Ok(mut guard) = chunk_buffers().lock() {
        guard.purge_owner(token_id, remote_node_id);
    }
    if let Ok(mut guard) = candidate_zstd_cache().lock() {
        guard.purge_owner(token_id, remote_node_id);
    }
}

fn ensure_caller_token_still_active(
    cfg: &flock_core::FederationConfig,
    caller: FederationCallerContext<'_>,
) -> Result<()> {
    if let Some(tid) = caller.token_id.map(str::trim).filter(|s| !s.is_empty())
        && !cfg.inbound_tokens.iter().any(|t| t.id == tid)
    {
        return Err(FlockError::PermissionDenied(
            "federation token has been revoked".into(),
        ));
    }
    Ok(())
}

fn blob_store() -> Result<BlobStore> {
    let bs = BlobStore::new(projection_blobs_dir());
    bs.ensure_root()?;
    Ok(bs)
}

fn scan_limits_from_cfg(cfg: &flock_core::FederationConfig, scan_secrets: bool) -> ScanLimits {
    ScanLimits {
        max_file_bytes: cfg.projection_max_file_bytes,
        max_total_bytes: cfg.projection_max_bytes,
        max_file_count: cfg.projection_max_file_count,
        scan_secrets,
    }
}

fn ensure_projection_enabled(cfg: &flock_core::FederationConfig) -> Result<()> {
    if !cfg.workspace_projection_enabled {
        return Err(FlockError::PermissionDenied(
            "workspace projection is disabled on this node (enable workspace_projection_enabled in Federation settings)".to_string(),
        ));
    }
    Ok(())
}

fn verify_worker_projection_owner(
    rec: &WorkspaceProjectionRecord,
    origin_node_id: &str,
) -> Result<()> {
    if rec.role != ProjectionRole::Worker {
        return Err(FlockError::PermissionDenied(format!(
            "projection '{}' is not a worker sandbox",
            rec.id
        )));
    }
    if rec.origin_node_id != origin_node_id {
        return Err(FlockError::PermissionDenied(format!(
            "caller '{origin_node_id}' does not own projection '{}'",
            rec.id
        )));
    }
    Ok(())
}

fn current_total_projection_bytes(store: &flock_store::FlockStore) -> u64 {
    let blobs = compute_dir_size(&projection_blobs_dir());
    let sandboxes = store
        .list_workspace_projections()
        .unwrap_or_default()
        .into_iter()
        .filter(|r| r.role == ProjectionRole::Worker)
        .filter_map(|r| r.sandbox_path)
        .map(|p| compute_dir_size(&PathBuf::from(p)))
        .sum::<u64>();
    blobs.saturating_add(sandboxes)
}

/// A hub can retain an unreachable HTTP address after failing over to WSS.
/// In that case send manifests and chunks over the authenticated relay link.
pub(crate) async fn use_http_transport(state: &HubState, hub: &RemoteHubRecord) -> bool {
    let has_http = is_http_federation_url(&hub.url)
        || hub.fallback_urls.iter().any(|u| is_http_federation_url(u));
    has_http && !state.federation.get_active_conn_for_hub(hub).await.is_some_and(|conn| {
        conn.connected_url.as_deref().is_some_and(|url| flock_core::relay_origin(url).is_some())
    })
}

pub(crate) fn b64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub(crate) fn b64_decode(input: &str) -> Result<Vec<u8>> {
    let val = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let (quads, remainder) = clean.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(FlockError::InvalidRequest("invalid base64 length".into()));
    }
    let mut out = Vec::with_capacity(quads.len() * 3);
    for quad in quads {
        let a = val(quad[0])
            .ok_or_else(|| FlockError::InvalidRequest("invalid base64 byte".into()))?;
        let b = val(quad[1])
            .ok_or_else(|| FlockError::InvalidRequest("invalid base64 byte".into()))?;
        let c = if quad[2] == b'=' {
            None
        } else {
            Some(
                val(quad[2])
                    .ok_or_else(|| FlockError::InvalidRequest("invalid base64 byte".into()))?,
            )
        };
        let d = if quad[3] == b'=' {
            None
        } else {
            Some(
                val(quad[3])
                    .ok_or_else(|| FlockError::InvalidRequest("invalid base64 byte".into()))?,
            )
        };
        let n = (a << 18) | (b << 12) | (c.unwrap_or(0) << 6) | d.unwrap_or(0);
        out.push(((n >> 16) & 0xff) as u8);
        if c.is_some() {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if d.is_some() {
            out.push((n & 0xff) as u8);
        }
    }
    Ok(out)
}

// =========================================================================
// Shared Worker-Side Core Logic (called by HTTP routes & Iroh RPC handlers)
// =========================================================================

pub async fn handle_worker_seed_manifest(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    projection_id: &str,
    manifest: WorkspaceManifest,
    expected_head_revision: Option<&str>,
) -> Result<SeedManifestResponse> {
    let cfg = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg)?;
    ensure_caller_token_still_active(&cfg, caller)?;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        "",
        cfg.allow_unbound_node_identity,
        "workspace_seed_manifest",
    )?;
    let proj_id = validate_safe_id(projection_id, "projection_id")?;
    if manifest.projection_id != proj_id {
        return Err(FlockError::InvalidRequest(
            "manifest.projection_id does not match URL projection_id".into(),
        ));
    }
    validate_manifest(
        &manifest,
        cfg.projection_max_file_bytes,
        cfg.projection_max_bytes,
        cfg.projection_max_file_count,
    )?;

    let existing = state.store.get_workspace_projection(&proj_id)?;
    if let Some(ref rec) = existing {
        verify_worker_projection_owner(rec, &origin_node_id)?;
        // Strict CAS: once a worker projection has a committed head_revision, callers MUST supply matching expected_head_revision.
        if let Some(ref actual_head) = rec.head_revision
            && expected_head_revision != Some(actual_head.as_str())
        {
            return Err(FlockError::InvalidRequest(format!(
                "CAS conflict on projection '{proj_id}': expected head {:?}, current head is '{actual_head}'",
                expected_head_revision
            )));
        }
    } else if expected_head_revision.is_some() {
        return Err(FlockError::NotFound(format!(
            "projection '{proj_id}' does not exist for CAS update"
        )));
    }

    let current_total = current_total_projection_bytes(&state.store);
    if current_total.saturating_add(manifest.total_bytes) > cfg.projection_max_total_bytes {
        return Err(FlockError::InvalidRequest(format!(
            "projection quota exceeded: current {current_total} + {} > limit {}",
            manifest.total_bytes, cfg.projection_max_total_bytes
        )));
    }

    let bs = blob_store()?;
    let available = bs.list_blobs();
    let base_manifest: Option<WorkspaceManifest> = existing
        .as_ref()
        .and_then(|r| r.base_manifest_json.as_deref())
        .and_then(|s| serde_json::from_str(s).ok());
    let diff = diff_manifests(base_manifest.as_ref(), &manifest, &available);
    let needs_full_archive = existing.is_none() && !diff.missing_blobs.is_empty();

    let now = now_unix_ms();
    let ttl_ms = (cfg.projection_sandbox_ttl_secs as i64).saturating_mul(1000);
    let sandbox_path =
        resolve_sandbox_path(&projection_sandboxes_root(), &origin_node_id, &proj_id)?;
    let rec = WorkspaceProjectionRecord {
        id: proj_id.clone(),
        role: ProjectionRole::Worker,
        peer_hub_id: None,
        origin_node_id,
        origin_workspace: None,
        sandbox_path: Some(sandbox_path.to_string_lossy().to_string()),
        status: ProjectionStatus::Syncing,
        base_revision: existing.as_ref().and_then(|r| r.base_revision.clone()),
        head_revision: existing.as_ref().and_then(|r| r.head_revision.clone()),
        candidate_revision: Some(manifest.revision.clone()),
        base_manifest_json: existing.as_ref().and_then(|r| r.base_manifest_json.clone()),
        candidate_manifest_json: Some(serde_json::to_string(&manifest)?),
        file_count: manifest.total_files,
        size_bytes: manifest.total_bytes,
        conflict_summary_json: None,
        last_backup_dir: None,
        last_error: None,
        confirmed: true,
        created_at: existing.as_ref().map(|r| r.created_at).unwrap_or(now),
        updated_at: now,
        expires_at: Some(now.saturating_add(ttl_ms)),
        origin_acked_at: None,
    };
    state.store.upsert_workspace_projection(&rec)?;

    Ok(SeedManifestResponse {
        projection_id: proj_id,
        current_head_revision: rec.head_revision,
        missing_blobs: diff.missing_blobs,
        needs_full_archive,
    })
}

pub async fn handle_worker_seed_blob(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    projection_id: &str,
    digest: &str,
    zstd_body: &[u8],
) -> Result<Value> {
    let cfg = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg)?;
    ensure_caller_token_still_active(&cfg, caller)?;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        "",
        cfg.allow_unbound_node_identity,
        "workspace_seed_blob",
    )?;
    let proj_id = validate_safe_id(projection_id, "projection_id")?;
    let hex = validate_blake3_hex(digest)?;
    let rec = state
        .store
        .get_workspace_projection(&proj_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{proj_id}'")))?;
    verify_worker_projection_owner(&rec, &origin_node_id)?;

    // Ensure the digest is actually declared in the staged candidate manifest.
    let cand_manifest: WorkspaceManifest = rec
        .candidate_manifest_json
        .as_deref()
        .ok_or_else(|| FlockError::InvalidRequest("no staged manifest for projection".into()))
        .and_then(|s| serde_json::from_str(s).map_err(Into::into))?;
    let decl_entry = cand_manifest
        .entries
        .iter()
        .find(|e| e.kind == ManifestEntryKind::Regular && e.blake3.as_deref() == Some(hex.as_str()))
        .ok_or_else(|| {
            FlockError::PermissionDenied(format!(
                "blob '{hex}' is not referenced by staged manifest for '{proj_id}'"
            ))
        })?;

    let bs = blob_store()?;
    let max_blob = decl_entry.size.min(cfg.projection_max_file_bytes);
    let raw_len = bs.put_zstd_bytes(&hex, zstd_body, max_blob)?;
    if raw_len != decl_entry.size {
        return Err(FlockError::InvalidRequest(format!(
            "blob '{hex}' size mismatch against manifest: declared {}, actual {raw_len}",
            decl_entry.size
        )));
    }
    let cfg_post = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg_post)?;
    ensure_caller_token_still_active(&cfg_post, caller)?;
    Ok(json!({ "ok": true, "blake3": hex, "bytes": raw_len }))
}

pub async fn handle_worker_seed_archive(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    projection_id: &str,
    archive_bytes: &[u8],
) -> Result<Value> {
    let cfg = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg)?;
    ensure_caller_token_still_active(&cfg, caller)?;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        "",
        cfg.allow_unbound_node_identity,
        "workspace_seed_archive",
    )?;
    let proj_id = validate_safe_id(projection_id, "projection_id")?;
    let rec = state
        .store
        .get_workspace_projection(&proj_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{proj_id}'")))?;
    verify_worker_projection_owner(&rec, &origin_node_id)?;

    let cand_manifest: WorkspaceManifest = rec
        .candidate_manifest_json
        .as_deref()
        .ok_or_else(|| FlockError::InvalidRequest("no staged manifest for projection".into()))
        .and_then(|s| serde_json::from_str(s).map_err(Into::into))?;

    let bs = blob_store()?;
    let unpacked = unpack_tar_zst_verified(
        archive_bytes,
        &cand_manifest,
        &bs,
        cfg.projection_max_file_bytes,
        cfg.projection_max_bytes,
    )?;
    Ok(json!({ "ok": true, "unpacked_bytes": unpacked }))
}

pub async fn handle_worker_seed_commit(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    projection_id: &str,
    req: SeedCommitRequest,
) -> Result<SeedCommitResponse> {
    let cfg = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg)?;
    ensure_caller_token_still_active(&cfg, caller)?;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        "",
        cfg.allow_unbound_node_identity,
        "workspace_seed_commit",
    )?;
    let proj_id = validate_safe_id(projection_id, "projection_id")?;
    let mut rec = state
        .store
        .get_workspace_projection(&proj_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{proj_id}'")))?;
    verify_worker_projection_owner(&rec, &origin_node_id)?;

    validate_manifest(
        &req.manifest,
        cfg.projection_max_file_bytes,
        cfg.projection_max_bytes,
        cfg.projection_max_file_count,
    )?;
    if req.manifest.projection_id != proj_id {
        return Err(FlockError::InvalidRequest(
            "manifest.projection_id mismatch".into(),
        ));
    }
    if rec.candidate_revision.as_deref() != Some(req.manifest.revision.as_str()) {
        return Err(FlockError::InvalidRequest(format!(
            "commit manifest revision '{}' does not match staged candidate {:?}",
            req.manifest.revision, rec.candidate_revision
        )));
    }
    // Strict CAS check (rejects omitted expected_head_revision when head already committed).
    if let Some(ref actual_head) = rec.head_revision
        && req.expected_head_revision.as_deref() != Some(actual_head.as_str())
    {
        return Err(FlockError::InvalidRequest(format!(
            "CAS conflict committing projection '{proj_id}': expected {:?}, got '{actual_head}'",
            req.expected_head_revision
        )));
    }

    // Acquire short exclusive lock during sandbox materialization.
    let lock_holder = format!("seed-commit-{}", Uuid::new_v4().simple());
    if state
        .store
        .try_acquire_projection_lock(&proj_id, &lock_holder, 120_000)?
        .is_none()
    {
        return Err(FlockError::InvalidRequest(format!(
            "projection '{proj_id}' is currently locked by another running task"
        )));
    }
    let bs = blob_store()?;
    let result = (|| -> Result<SeedCommitResponse> {
        // Verify all required blobs exist, match declared sizes, and stay within quota.
        let mut materialized_total = 0u64;
        for entry in &req.manifest.entries {
            if entry.kind == ManifestEntryKind::Regular {
                let h = entry.blake3.as_deref().unwrap_or("");
                let actual_sz = bs.blob_size(h)?;
                if actual_sz != entry.size {
                    return Err(FlockError::InvalidRequest(format!(
                        "blob '{h}' actual size {actual_sz} != declared {} for '{}'",
                        entry.size, entry.path
                    )));
                }
                materialized_total = materialized_total.saturating_add(actual_sz);
                if materialized_total > cfg.projection_max_bytes {
                    return Err(FlockError::InvalidRequest(format!(
                        "materialized size ({materialized_total}) exceeds projection_max_bytes ({})",
                        cfg.projection_max_bytes
                    )));
                }
            }
        }
        let sandbox_root = projection_sandboxes_root();
        let target_dir = resolve_sandbox_path(&sandbox_root, &origin_node_id, &proj_id)?;
        let staging_dir =
            sandbox_root.join(format!(".staging-{proj_id}-{}", Uuid::new_v4().simple()));
        materialize_manifest_to_dir(&req.manifest, &bs, &target_dir, &staging_dir)?;
        if req.init_git_baseline
            && let Err(err) = init_sandbox_git_baseline(&target_dir, &req.manifest.revision)
        {
            tracing::warn!(projection_id = %proj_id, error = %err, "sandbox git init baseline skipped");
        }
        let disk_bytes = compute_dir_size(&target_dir);
        let now = now_unix_ms();
        let ttl_ms = (cfg.projection_sandbox_ttl_secs as i64).saturating_mul(1000);
        let manifest_json = serde_json::to_string(&req.manifest)?;
        rec.sandbox_path = Some(target_dir.to_string_lossy().to_string());
        rec.status = ProjectionStatus::Ready;
        rec.base_revision = Some(req.manifest.revision.clone());
        rec.head_revision = Some(req.manifest.revision.clone());
        rec.candidate_revision = None;
        rec.base_manifest_json = Some(manifest_json);
        rec.candidate_manifest_json = None;
        rec.file_count = req.manifest.total_files;
        rec.size_bytes = disk_bytes;
        rec.last_error = None;
        rec.updated_at = now;
        rec.expires_at = Some(now.saturating_add(ttl_ms));
        // Check revocation before committing materialized sandbox to DB (sync check via try_read avoids blocking runtime).
        if let Some(tid) = caller.token_id.map(str::trim).filter(|s| !s.is_empty()) {
            let still_valid = state.federation.is_inbound_token_active_sync(tid);
            if still_valid == Some(false) {
                return Err(FlockError::PermissionDenied(
                    "federation token has been revoked".into(),
                ));
            }
        }
        // Atomic SQLite CAS commit prevents two concurrent commits from clobbering each other.
        state
            .store
            .commit_worker_projection_cas(&rec, req.expected_head_revision.as_deref())?;
        Ok(SeedCommitResponse {
            projection_id: proj_id.clone(),
            revision: req.manifest.revision.clone(),
            file_count: req.manifest.total_files,
            size_bytes: disk_bytes,
        })
    })();
    let _ = state
        .store
        .release_projection_lock(&proj_id, Some(&lock_holder));
    result
}

fn ingest_candidate_files(
    bs: &BlobStore,
    sb_path: &std::path::Path,
    manifest: &WorkspaceManifest,
) -> Result<()> {
    for entry in &manifest.entries {
        if entry.kind == ManifestEntryKind::Regular
            && let Some(h) = entry.blake3.as_deref()
            && !bs.has_blob(h)
        {
            bs.ingest_manifest_entry(sb_path, entry)?;
        }
    }
    Ok(())
}

pub async fn handle_worker_candidate_manifest(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    projection_id: &str,
) -> Result<CandidateManifestResponse> {
    let cfg = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg)?;
    ensure_caller_token_still_active(&cfg, caller)?;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        "",
        cfg.allow_unbound_node_identity,
        "workspace_candidate_manifest",
    )?;
    let proj_id = validate_safe_id(projection_id, "projection_id")?;
    let mut rec = state
        .store
        .get_workspace_projection(&proj_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{proj_id}'")))?;
    verify_worker_projection_owner(&rec, &origin_node_id)?;

    let sb_path = PathBuf::from(
        rec.sandbox_path
            .as_deref()
            .ok_or_else(|| FlockError::NotFound("sandbox path missing".into()))?,
    );
    if !sb_path.is_dir() {
        return Err(FlockError::NotFound(format!(
            "sandbox directory missing for '{proj_id}'"
        )));
    }
    let base_manifest: Option<WorkspaceManifest> = rec
        .base_manifest_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let base_rev = base_manifest.as_ref().map(|m| m.revision.clone());

    let mut scan = scan_workspace(
        &sb_path,
        &proj_id,
        base_rev.as_deref(),
        &scan_limits_from_cfg(&cfg, false),
    )?;
    if let Some(ref bm) = base_manifest {
        attach_tombstones(bm, &mut scan.manifest);
    }

    // Ingest new/modified sandbox files into worker blob store so origin can fetch them.
    ingest_candidate_files(&blob_store()?, &sb_path, &scan.manifest)?;

    let diff = diff_manifests(base_manifest.as_ref(), &scan.manifest, &BTreeSet::new());
    let now = now_unix_ms();
    rec.candidate_revision = Some(scan.manifest.revision.clone());
    rec.candidate_manifest_json = Some(serde_json::to_string(&scan.manifest)?);
    rec.file_count = scan.manifest.total_files;
    rec.size_bytes = compute_dir_size(&sb_path);
    rec.status = if diff.added.is_empty() && diff.modified.is_empty() && diff.deleted.is_empty() {
        ProjectionStatus::Ready
    } else {
        ProjectionStatus::DiffPending
    };
    rec.updated_at = now;
    state.store.upsert_workspace_projection(&rec)?;

    Ok(CandidateManifestResponse {
        projection_id: proj_id,
        base_revision: base_rev,
        manifest: scan.manifest,
        diff,
    })
}

async fn authorize_worker_candidate_blob(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    projection_id: &str,
    digest: &str,
) -> Result<(String, String, String)> {
    let cfg = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg)?;
    ensure_caller_token_still_active(&cfg, caller)?;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        "",
        cfg.allow_unbound_node_identity,
        "workspace_candidate_blob",
    )?;
    let proj_id = validate_safe_id(projection_id, "projection_id")?;
    let hex = validate_blake3_hex(digest)?;
    let rec = state
        .store
        .get_workspace_projection(&proj_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{proj_id}'")))?;
    verify_worker_projection_owner(&rec, &origin_node_id)?;

    let cand: WorkspaceManifest = rec
        .candidate_manifest_json
        .as_deref()
        .ok_or_else(|| FlockError::NotFound("no candidate manifest generated yet".into()))
        .and_then(|s| serde_json::from_str(s).map_err(Into::into))?;
    let allowed = cand
        .entries
        .iter()
        .any(|e| e.kind == ManifestEntryKind::Regular && e.blake3.as_deref() == Some(hex.as_str()));
    if !allowed {
        return Err(FlockError::PermissionDenied(format!(
            "blob '{hex}' does not belong to candidate manifest for '{proj_id}'"
        )));
    }
    Ok((origin_node_id, proj_id, hex))
}

pub async fn handle_worker_candidate_blob(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    projection_id: &str,
    digest: &str,
) -> Result<Vec<u8>> {
    let (_, _, hex) = authorize_worker_candidate_blob(state, caller, projection_id, digest).await?;
    blob_store()?.get_zstd_bytes(&hex)
}

pub async fn handle_worker_ack(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    projection_id: &str,
    req: ProjectionAckRequest,
) -> Result<Value> {
    let cfg = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg)?;
    ensure_caller_token_still_active(&cfg, caller)?;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        "",
        cfg.allow_unbound_node_identity,
        "workspace_ack",
    )?;
    let proj_id = validate_safe_id(projection_id, "projection_id")?;
    let rec = state
        .store
        .get_workspace_projection(&proj_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{proj_id}'")))?;
    verify_worker_projection_owner(&rec, &origin_node_id)?;

    let now = now_unix_ms();
    let ttl_ms = (cfg.projection_sandbox_ttl_secs as i64).saturating_mul(1000);
    let expires_at = now.saturating_add(ttl_ms);

    // Promote candidate revision to base/head when origin finished applying so round-2 seeds/tasks match CAS.
    let mut promoted = false;
    let loop_holder = req.holder_task_id.as_deref()
        .filter(|id| crate::goal::remote_loop::is_loop(id));
    if loop_holder.is_some() && (!req.release_lock || req.promote_revision.is_none()) {
        return Err(FlockError::InvalidRequest("loop ACK must promote and release together".into()));
    }
    if let Some(ref promote_rev) = req.promote_revision {
        let safe_rev = validate_revision_id(promote_rev)?;
        promoted = state
            .store
            .promote_projection_for_holder(&proj_id, &safe_rev, now, expires_at, loop_holder)?;
        if loop_holder.is_some() && !promoted {
            return Err(FlockError::InvalidRequest("loop projection writer or revision changed".into()));
        }
    }
    if !promoted {
        state.store.touch_projection_ack(&proj_id, &origin_node_id, now, expires_at)?;
    }

    // NEVER drop an unrelated task's lock — only release when explicit holder_task_id matches.
    let mut lock_released = promoted && loop_holder.is_some();
    if !lock_released && req.release_lock
        && let Some(ref holder) = req.holder_task_id
    {
        lock_released = state.store.release_owned_projection_lock(&proj_id, holder)?;
    }

    Ok(json!({
        "ok": true,
        "projection_id": proj_id,
        "lock_released": lock_released,
        "promoted": promoted,
        "expires_at": expires_at,
    }))
}

/// RPC chunk handler for Iroh and WSS relay uploads (authenticates & checks quotas BEFORE buffering).
pub async fn handle_worker_seed_blob_chunk_rpc(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    params: Value,
) -> Result<Value> {
    let cfg = state.federation.config_snapshot().await;
    ensure_projection_enabled(&cfg)?;
    ensure_caller_token_still_active(&cfg, caller)?;
    let origin_node_id = resolve_inbound_origin_node_id(
        caller,
        "",
        cfg.allow_unbound_node_identity,
        "workspace_seed_blob_chunk",
    )?;
    let raw_proj_id = params
        .get("projection_id")
        .and_then(Value::as_str)
        .ok_or_else(|| FlockError::InvalidRequest("missing projection_id".into()))?;
    let proj_id = validate_safe_id(raw_proj_id, "projection_id")?;
    let raw_digest = params
        .get("blake3")
        .and_then(Value::as_str)
        .ok_or_else(|| FlockError::InvalidRequest("missing blake3".into()))?;
    let digest = validate_blake3_hex(raw_digest)?;
    let rec = state
        .store
        .get_workspace_projection(&proj_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{proj_id}'")))?;
    verify_worker_projection_owner(&rec, &origin_node_id)?;

    // Ensure digest belongs to staged candidate manifest before allocating any memory.
    let cand_manifest: WorkspaceManifest = rec
        .candidate_manifest_json
        .as_deref()
        .ok_or_else(|| FlockError::InvalidRequest("no staged manifest for projection".into()))
        .and_then(|s| serde_json::from_str(s).map_err(Into::into))?;
    if !cand_manifest
        .entries
        .iter()
        .any(|e| e.kind == ManifestEntryKind::Regular && e.blake3.as_deref() == Some(digest.as_str()))
    {
        return Err(FlockError::PermissionDenied(format!(
            "blob '{digest}' is not referenced by staged manifest for '{proj_id}'"
        )));
    }

    let data_b64 = params
        .get("data_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| FlockError::InvalidRequest("missing data_b64".into()))?;
    let index = params.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    let total = params.get("total").and_then(Value::as_u64).unwrap_or(1) as usize;
    if total == 0 || total > MAX_IROH_UPLOAD_CHUNKS || index >= total {
        return Err(FlockError::InvalidRequest(
            "invalid chunk index or total exceeds limit".into(),
        ));
    }
    let chunk = b64_decode(data_b64)?;
    if chunk.len() > MAX_IROH_CHUNK_BYTES {
        return Err(FlockError::InvalidRequest(
            "chunk payload exceeds max allowed chunk size".into(),
        ));
    }

    let now = now_unix_ms();
    let key = format!("{origin_node_id}:{proj_id}:{digest}");
    let assembled = {
        let mut guard = chunk_buffers()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.prune_expired(now);
        if guard.total_bytes.saturating_add(chunk.len()) > MAX_IROH_GLOBAL_BUFFER_BYTES {
            return Err(FlockError::InvalidRequest(
                "global Iroh chunk buffer quota exceeded; retry later".into(),
            ));
        }
        let existing_total = guard.entries.get(&key).map(|e| e.total);
        if existing_total.is_some_and(|et| et != total) {
            guard.remove(&key);
            return Err(FlockError::InvalidRequest(
                "chunk total changed mid-upload; upload reset".into(),
            ));
        }
        let added_bytes = chunk.len();
        let (prev_chunk_len, entry_bytes, is_complete) = {
            let entry = guard.entries.entry(key.clone()).or_insert_with(|| ChunkUploadEntry {
                owner_node_id: origin_node_id.clone(),
                owner_token_id: caller.token_id.map(str::to_string),
                total,
                bytes: 0,
                updated_at: now,
                chunks: HashMap::new(),
            });
            let prev = entry
                .chunks
                .insert(index, chunk)
                .map(|old| old.len())
                .unwrap_or(0);
            entry.bytes = entry.bytes.saturating_sub(prev).saturating_add(added_bytes);
            entry.updated_at = now;
            (prev, entry.bytes, entry.chunks.len() >= entry.total)
        };
        guard.total_bytes = guard
            .total_bytes
            .saturating_sub(prev_chunk_len)
            .saturating_add(added_bytes);

        if !is_complete {
            None
        } else {
            let Some(mut completed) = guard.entries.remove(&key) else {
                return Err(FlockError::Internal("chunk upload entry vanished".into()));
            };
            guard.total_bytes = guard.total_bytes.saturating_sub(completed.bytes);
            let mut full = Vec::with_capacity(entry_bytes);
            for i in 0..completed.total {
                let Some(part) = completed.chunks.remove(&i) else {
                    return Err(FlockError::InvalidRequest("missing chunk part".into()));
                };
                full.extend_from_slice(&part);
            }
            Some(full)
        }
    };
    if let Some(zstd_bytes) = assembled {
        handle_worker_seed_blob(state, caller, &proj_id, &digest, &zstd_bytes).await
    } else {
        Ok(json!({ "ok": true, "pending": true, "index": index, "total": total }))
    }
}

/// RPC chunk handler for Iroh and WSS relay candidate downloads (caches compressed blob across slices).
pub async fn handle_worker_candidate_blob_chunk_rpc(
    state: &Arc<HubState>,
    caller: FederationCallerContext<'_>,
    params: Value,
) -> Result<Value> {
    let projection_id = params
        .get("projection_id")
        .and_then(Value::as_str)
        .ok_or_else(|| FlockError::InvalidRequest("missing projection_id".into()))?;
    let digest = params
        .get("blake3")
        .and_then(Value::as_str)
        .ok_or_else(|| FlockError::InvalidRequest("missing blake3".into()))?;
    let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let (origin_node_id, proj_id, hex) =
        authorize_worker_candidate_blob(state, caller, projection_id, digest).await?;

    let now = now_unix_ms();
    let cache_key = format!("{origin_node_id}:{proj_id}:{hex}");
    let cached = {
        let mut guard = candidate_zstd_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.prune_expired(now);
        if let Some(entry) = guard.entries.get_mut(&cache_key) {
            entry.updated_at = now;
            Some(Arc::clone(&entry.data))
        } else {
            None
        }
    };
    let zstd_arc = match cached {
        Some(arc) => arc,
        None => {
            let encoded = blob_store()?.get_zstd_bytes(&hex)?;
            let size = encoded.len();
            let arc = Arc::new(encoded);
            let mut guard = candidate_zstd_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.insert(
                cache_key.clone(),
                CandidateZstdCacheEntry {
                    owner_node_id: origin_node_id,
                    owner_token_id: caller.token_id.map(str::to_string),
                    data: Arc::clone(&arc),
                    bytes: size,
                    updated_at: now,
                },
                now,
            );
            arc
        }
    };

    let total_len = zstd_arc.len();
    let start = offset.min(total_len);
    let end = start.saturating_add(IROH_SYNC_CHUNK_BYTES).min(total_len);
    let slice = &zstd_arc[start..end];
    let done = end >= total_len;
    if done {
        let mut guard = candidate_zstd_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.remove(&cache_key);
    }
    Ok(json!({
        "blake3": hex,
        "offset": start,
        "next_offset": end,
        "total_len": total_len,
        "done": done,
        "data_b64": b64_encode(slice),
    }))
}

// =========================================================================
// Origin-Side Orchestration (HTTP streaming first, pure-Iroh chunk fallback)
// =========================================================================

pub async fn preview_local_workspace(
    state: &Arc<HubState>,
    workspace_path: &str,
    projection_id: Option<&str>,
) -> Result<ProjectionPreviewResult> {
    let cfg = state.federation.config_snapshot().await;
    let ws = PathBuf::from(workspace_path.trim());
    let proj_id = projection_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| validate_safe_id(s, "projection_id"))
        .transpose()?
        .unwrap_or_else(|| format!("proj-{}", &Uuid::new_v4().simple().to_string()[..12]));
    let scan = scan_workspace(&ws, &proj_id, None, &scan_limits_from_cfg(&cfg, true))?;
    let sample_paths: Vec<String> = scan
        .manifest
        .entries
        .iter()
        .take(30)
        .map(|e| e.path.clone())
        .collect();
    let requires_confirmation = !scan.secret_findings.is_empty()
        || state
            .store
            .get_workspace_projection(&proj_id)?
            .is_none_or(|r| !r.confirmed);
    Ok(ProjectionPreviewResult {
        projection_id: proj_id,
        workspace_path: ws.to_string_lossy().to_string(),
        total_files: scan.manifest.total_files,
        total_bytes: scan.manifest.total_bytes,
        denied_count: scan.denied_count,
        skipped_count: scan.skipped.len(),
        skipped_samples: scan.skipped.into_iter().take(20).collect(),
        secret_findings: scan.secret_findings,
        requires_confirmation,
        tree_hash: scan.manifest.tree_hash,
        sample_paths,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeedProjectionRequest {
    pub workspace_path: String,
    pub peer_hub_id: String,
    #[serde(default)]
    pub projection_id: Option<String>,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default = "default_true")]
    pub init_git_baseline: bool,
}

fn default_true() -> bool {
    true
}

fn resolve_hub(state: &HubState, hub_id_or_prefix: &str) -> Result<RemoteHubRecord> {
    let key = hub_id_or_prefix.trim();
    let hubs = state.store.list_remote_hubs()?;
    hubs.into_iter()
        .find(|h| h.id == key || h.peer_prefix == key || h.remote_node_id.as_deref() == Some(key))
        .ok_or_else(|| FlockError::NotFound(format!("unknown remote hub '{key}'")))
}

pub async fn seed_projection_to_remote(
    state: &Arc<HubState>,
    req: SeedProjectionRequest,
) -> Result<Value> {
    let cfg = state.federation.config_snapshot().await;
    let hub = resolve_hub(state, &req.peer_hub_id)?;
    let ws = PathBuf::from(req.workspace_path.trim());
    let proj_id = req
        .projection_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| validate_safe_id(s, "projection_id"))
        .transpose()?
        .unwrap_or_else(|| format!("proj-{}", &Uuid::new_v4().simple().to_string()[..12]));

    let existing = state.store.get_workspace_projection(&proj_id)?;
    let parent_rev = existing.as_ref().and_then(|r| r.head_revision.clone());
    let base_manifest: Option<WorkspaceManifest> = existing
        .as_ref()
        .and_then(|r| r.base_manifest_json.as_deref())
        .and_then(|s| serde_json::from_str(s).ok());

    let mut scan = scan_workspace(
        &ws,
        &proj_id,
        parent_rev.as_deref(),
        &scan_limits_from_cfg(&cfg, true),
    )?;
    if let Some(ref bm) = base_manifest {
        attach_tombstones(bm, &mut scan.manifest);
    }

    let needs_confirm =
        existing.as_ref().is_none_or(|r| !r.confirmed) || !scan.secret_findings.is_empty();
    if needs_confirm && !req.confirmed {
        let preview = ProjectionPreviewResult {
            projection_id: proj_id,
            workspace_path: ws.to_string_lossy().to_string(),
            total_files: scan.manifest.total_files,
            total_bytes: scan.manifest.total_bytes,
            denied_count: scan.denied_count,
            skipped_count: scan.skipped.len(),
            skipped_samples: scan.skipped.into_iter().take(20).collect(),
            secret_findings: scan.secret_findings,
            requires_confirmation: true,
            tree_hash: scan.manifest.tree_hash,
            sample_paths: scan
                .manifest
                .entries
                .iter()
                .take(30)
                .map(|e| e.path.clone())
                .collect(),
        };
        return Ok(json!({ "requires_confirmation": true, "preview": preview }));
    }

    // Freeze the exact scanned contents before the first network round trip.
    let bs = blob_store()?;
    let mut seed_hashes = BTreeSet::new();
    for entry in &scan.manifest.entries {
        if entry.kind == ManifestEntryKind::Regular {
            bs.ingest_manifest_entry(&ws, entry)?;
            if let Some(hash) = entry.blake3.as_deref() {
                seed_hashes.insert(hash);
            }
        }
    }

    let use_http = use_http_transport(state, &hub).await;
    let seed_resp_val = if use_http {
        let payload = json!({
            "manifest": scan.manifest,
            "expected_head_revision": parent_rev,
        });
        state
            .federation
            .http_post_hub(
                &state.http_client,
                &hub,
                &format!("/api/v1/federation/workspaces/{proj_id}/seed/manifest"),
                &payload,
                Duration::from_secs(30),
            )
            .await?
    } else {
        state
            .federation
            .rpc_to_hub(
                state,
                &hub,
                "workspace_seed_manifest",
                &format!("/api/v1/federation/workspaces/{proj_id}/seed/manifest"),
                &json!({
                    "projection_id": proj_id,
                    "manifest": scan.manifest,
                    "expected_head_revision": parent_rev,
                }),
                Duration::from_secs(30),
            )
            .await?
    };
    let seed_resp: SeedManifestResponse = serde_json::from_value(seed_resp_val)?;

    if use_http && seed_resp.needs_full_archive && scan.manifest.total_files > 0 {
        let archive = bs.pack_tar_zst(&scan.manifest)?;
        state
            .federation
            .http_post_bytes_hub(
                &state.http_client,
                &hub,
                &format!("/api/v1/federation/workspaces/{proj_id}/seed/archive"),
                archive,
                Duration::from_secs(180),
            )
            .await?;
    } else {
        for hash in &seed_resp.missing_blobs {
            if !seed_hashes.contains(hash.as_str()) {
                return Err(FlockError::InvalidRequest(
                    "requested blob outside seed manifest".into(),
                ));
            }
            let zbytes = bs.get_zstd_bytes(hash)?;
            if use_http {
                state
                    .federation
                    .http_post_bytes_hub(
                        &state.http_client,
                        &hub,
                        &format!("/api/v1/federation/workspaces/{proj_id}/seed/blobs/{hash}"),
                        zbytes,
                        Duration::from_secs(60),
                    )
                    .await?;
            } else {
                let chunks: Vec<&[u8]> = zbytes.chunks(IROH_SYNC_CHUNK_BYTES).collect();
                let total = chunks.len().max(1);
                if chunks.is_empty() {
                    state
                        .federation
                        .rpc_to_hub(
                            state,
                            &hub,
                            "workspace_seed_blob_chunk",
                            &format!("/api/v1/federation/workspaces/{proj_id}/seed/blobs/{hash}"),
                            &json!({
                                "projection_id": proj_id,
                                "blake3": hash,
                                "index": 0,
                                "total": 1,
                                "data_b64": "",
                            }),
                            Duration::from_secs(30),
                        )
                        .await?;
                } else {
                    for (idx, chunk) in chunks.into_iter().enumerate() {
                        state
                            .federation
                            .rpc_to_hub(
                                state,
                                &hub,
                                "workspace_seed_blob_chunk",
                                &format!("/api/v1/federation/workspaces/{proj_id}/seed/blobs/{hash}"),
                                &json!({
                                    "projection_id": proj_id,
                                    "blake3": hash,
                                    "index": idx,
                                    "total": total,
                                    "data_b64": b64_encode(chunk),
                                }),
                                Duration::from_secs(30),
                            )
                            .await?;
                    }
                }
            }
        }
    }

    let commit_req = SeedCommitRequest {
        manifest: scan.manifest.clone(),
        expected_head_revision: parent_rev,
        init_git_baseline: req.init_git_baseline,
    };
    let commit_val = if use_http {
        state
            .federation
            .http_post_hub(
                &state.http_client,
                &hub,
                &format!("/api/v1/federation/workspaces/{proj_id}/seed/commit"),
                &serde_json::to_value(&commit_req)?,
                Duration::from_secs(120),
            )
            .await?
    } else {
        state
            .federation
            .rpc_to_hub(
                state,
                &hub,
                "workspace_seed_commit",
                &format!("/api/v1/federation/workspaces/{proj_id}/seed/commit"),
                &json!({
                    "projection_id": proj_id,
                    "commit": commit_req,
                }),
                Duration::from_secs(120),
            )
            .await?
    };
    let commit_resp: SeedCommitResponse = serde_json::from_value(commit_val)?;

    let now = now_unix_ms();
    let rec = WorkspaceProjectionRecord {
        id: proj_id.clone(),
        role: ProjectionRole::Origin,
        peer_hub_id: Some(hub.id.clone()),
        origin_node_id: cfg.node_id.clone(),
        origin_workspace: Some(ws.to_string_lossy().to_string()),
        sandbox_path: None,
        status: ProjectionStatus::Ready,
        base_revision: Some(commit_resp.revision.clone()),
        head_revision: Some(commit_resp.revision.clone()),
        candidate_revision: None,
        base_manifest_json: Some(serde_json::to_string(&scan.manifest)?),
        candidate_manifest_json: None,
        file_count: commit_resp.file_count,
        size_bytes: scan.manifest.total_bytes,
        conflict_summary_json: None,
        last_backup_dir: existing.and_then(|r| r.last_backup_dir),
        last_error: None,
        confirmed: true,
        created_at: now,
        updated_at: now,
        expires_at: None,
        origin_acked_at: None,
    };
    state.store.upsert_workspace_projection(&rec)?;

    Ok(json!({
        "ok": true,
        "projection_id": proj_id,
        "revision": commit_resp.revision,
        "file_count": commit_resp.file_count,
        "size_bytes": commit_resp.size_bytes,
        "transferred_blobs": seed_resp.missing_blobs.len(),
        "used_full_archive": use_http && seed_resp.needs_full_archive,
        "secret_findings": scan.secret_findings,
    }))
}

pub async fn pull_candidate_for_projection(
    state: &Arc<HubState>,
    projection_id: &str,
) -> Result<(WorkspaceProjectionRecord, CandidateManifestResponse)> {
    let mut rec = state
        .store
        .get_workspace_projection(projection_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{projection_id}'")))?;
    if rec.role != ProjectionRole::Origin {
        return Err(FlockError::InvalidRequest(
            "only origin projections can pull remote candidates".into(),
        ));
    }
    let hub_id = rec
        .peer_hub_id
        .as_deref()
        .ok_or_else(|| FlockError::InvalidRequest("projection missing peer_hub_id".into()))?;
    let hub = resolve_hub(state, hub_id)?;
    let use_http = use_http_transport(state, &hub).await;

    let cand_val = if use_http {
        let (_, v) = state
            .federation
            .http_get_hub(
                &state.http_client,
                &hub,
                &format!("/api/v1/federation/workspaces/{projection_id}/candidate/manifest"),
                Duration::from_secs(60),
            )
            .await?;
        v
    } else {
        state
            .federation
            .rpc_to_hub(
                state,
                &hub,
                "workspace_candidate_manifest",
                &format!("/api/v1/federation/workspaces/{projection_id}/candidate/manifest"),
                &json!({ "projection_id": projection_id }),
                Duration::from_secs(60),
            )
            .await?
    };
    let cand: CandidateManifestResponse = serde_json::from_value(cand_val)?;
    let cfg = state.federation.config_snapshot().await;
    if cand.manifest.projection_id != projection_id {
        return Err(FlockError::InvalidRequest(
            "remote candidate manifest projection_id mismatch".into(),
        ));
    }
    if cand.base_revision != rec.base_revision {
        return Err(FlockError::InvalidRequest(format!(
            "remote candidate base_revision {:?} does not match origin base_revision {:?}",
            cand.base_revision, rec.base_revision
        )));
    }
    validate_manifest(
        &cand.manifest,
        cfg.projection_max_file_bytes,
        cfg.projection_max_bytes,
        cfg.projection_max_file_count,
    )?;

    let bs = blob_store()?;
    for entry in &cand.manifest.entries {
        if entry.kind == ManifestEntryKind::Regular
            && let Some(h) = entry.blake3.as_deref()
            && !bs.has_blob(h)
        {
            let zbytes = if use_http {
                state
                    .federation
                    .http_get_bytes_hub(
                        &state.http_client,
                        &hub,
                        &format!("/api/v1/federation/workspaces/{projection_id}/candidate/blobs/{h}"),
                        Duration::from_secs(60),
                    )
                    .await?
            } else {
                let mut full = Vec::new();
                let mut offset = 0usize;
                loop {
                    let res = state
                        .federation
                        .rpc_to_hub(
                            state,
                            &hub,
                            "workspace_candidate_blob_chunk",
                            &format!("/api/v1/federation/workspaces/{projection_id}/candidate/blobs/{h}"),
                            &json!({
                                "projection_id": projection_id,
                                "blake3": h,
                                "offset": offset,
                            }),
                            Duration::from_secs(30),
                        )
                        .await?;
                    let chunk_b64 = res
                        .get("data_b64")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let chunk = b64_decode(chunk_b64)?;
                    if full.len().saturating_add(chunk.len())
                        > cfg.projection_max_file_bytes as usize
                    {
                        return Err(FlockError::InvalidRequest(
                            "remote candidate chunk stream exceeded max_file_bytes".into(),
                        ));
                    }
                    full.extend_from_slice(&chunk);
                    if res.get("done").and_then(Value::as_bool).unwrap_or(true) {
                        break;
                    }
                    let next = res
                        .get("next_offset")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize;
                    if next <= offset {
                        return Err(FlockError::InvalidRequest(
                            "remote candidate chunk stream returned non-increasing offset"
                                .into(),
                        ));
                    }
                    offset = next;
                }
                full
            };
            let raw_len = bs.put_zstd_bytes(h, &zbytes, cfg.projection_max_file_bytes)?;
            if raw_len != entry.size {
                return Err(FlockError::InvalidRequest(format!(
                    "candidate blob '{h}' size mismatch: declared {}, actual {raw_len}",
                    entry.size
                )));
            }
        }
    }

    rec.candidate_revision = Some(cand.manifest.revision.clone());
    rec.candidate_manifest_json = Some(serde_json::to_string(&cand.manifest)?);
    rec.status = if cand.diff.added.is_empty()
        && cand.diff.modified.is_empty()
        && cand.diff.deleted.is_empty()
    {
        ProjectionStatus::Ready
    } else {
        ProjectionStatus::DiffPending
    };
    rec.updated_at = now_unix_ms();
    state.store.upsert_workspace_projection(&rec)?;
    // NOTE: Read-only pull/diff NEVER releases worker single-writer lock.
    Ok((rec, cand))
}

pub(crate) async fn notify_worker_promote_revision(
    state: &Arc<HubState>,
    rec: &WorkspaceProjectionRecord,
    promoted_rev: &str,
    holder: Option<&str>,
) -> Result<()> {
    let hub_id = rec.peer_hub_id.as_deref()
        .ok_or_else(|| FlockError::InvalidRequest("projection missing peer_hub_id".into()))?;
    let hub = resolve_hub(state, hub_id)?;
    let ack_req = ProjectionAckRequest {
        revision: Some(promoted_rev.to_string()),
        promote_revision: Some(promoted_rev.to_string()),
        holder_task_id: holder.map(str::to_string),
        release_lock: holder.is_some(),
    };
    let use_http = use_http_transport(state, &hub).await;
    let ack = if use_http {
        state
            .federation
            .http_post_hub(
                &state.http_client,
                &hub,
                &format!("/api/v1/federation/workspaces/{}/ack", rec.id),
                &serde_json::to_value(&ack_req).unwrap_or_default(),
                Duration::from_secs(15),
            )
            .await
    } else {
        state
            .federation
            .rpc_to_hub(
                state,
                &hub,
                "workspace_ack",
                &format!("/api/v1/federation/workspaces/{}/ack", rec.id),
                &json!({ "projection_id": rec.id, "ack": ack_req }),
                Duration::from_secs(15),
            )
            .await
    }?;
    if holder.is_some() && (ack["promoted"] != true || ack["lock_released"] != true) {
        return Err(FlockError::InvalidRequest("projection promotion or writer release not confirmed".into()));
    }
    Ok(())
}

pub fn compute_origin_apply_preview(
    state: &HubState,
    projection_id: &str,
) -> Result<ProjectionApplyResult> {
    let rec = state
        .store
        .get_workspace_projection(projection_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{projection_id}'")))?;
    let local_root = PathBuf::from(
        rec.origin_workspace
            .as_deref()
            .ok_or_else(|| FlockError::InvalidRequest("projection missing origin_workspace".into()))?,
    );
    let base: WorkspaceManifest = rec
        .base_manifest_json
        .as_deref()
        .ok_or_else(|| FlockError::InvalidRequest("projection missing base_manifest".into()))
        .and_then(|s| serde_json::from_str(s).map_err(Into::into))?;
    let cand: WorkspaceManifest = rec
        .candidate_manifest_json
        .as_deref()
        .ok_or_else(|| FlockError::NotFound("no candidate manifest pulled yet".into()))
        .and_then(|s| serde_json::from_str(s).map_err(Into::into))?;
    let bs = blob_store()?;
    let plan = plan_apply(&base, &cand, &local_root, &bs)?;
    Ok(ProjectionApplyResult {
        projection_id: rec.id,
        revision: cand.revision,
        applied: false,
        written_files: 0,
        deleted_files: 0,
        backup_dir: None,
        conflicts: plan.conflicts,
        diffs: plan.diffs,
    })
}

pub fn apply_origin_candidate(
    state: &HubState,
    projection_id: &str,
) -> Result<ProjectionApplyResult> {
    let mut rec = state
        .store
        .get_workspace_projection(projection_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{projection_id}'")))?;
    let local_root = PathBuf::from(
        rec.origin_workspace
            .as_deref()
            .ok_or_else(|| FlockError::InvalidRequest("projection missing origin_workspace".into()))?,
    );
    let base: WorkspaceManifest = rec
        .base_manifest_json
        .as_deref()
        .ok_or_else(|| FlockError::InvalidRequest("projection missing base_manifest".into()))
        .and_then(|s| serde_json::from_str(s).map_err(Into::into))?;
    let cand: WorkspaceManifest = rec
        .candidate_manifest_json
        .as_deref()
        .ok_or_else(|| FlockError::NotFound("no candidate manifest pulled yet".into()))
        .and_then(|s| serde_json::from_str(s).map_err(Into::into))?;
    let bs = blob_store()?;
    let plan = plan_apply(&base, &cand, &local_root, &bs)?;
    let result = apply_plan_with_base(
        &rec.id,
        &cand.revision,
        Some(&base),
        plan,
        &local_root,
        &bs,
        &projection_backups_dir(),
    )?;
    let now = now_unix_ms();
    if result.applied {
        rec.status = ProjectionStatus::Applied;
        rec.base_revision = Some(cand.revision.clone());
        rec.head_revision = Some(cand.revision.clone());
        rec.base_manifest_json = Some(serde_json::to_string(&cand)?);
        rec.conflict_summary_json = None;
        if let Some(ref bdir) = result.backup_dir {
            rec.last_backup_dir = Some(bdir.clone());
        }
        rec.last_error = None;
    } else {
        rec.status = ProjectionStatus::Conflict;
        rec.conflict_summary_json = Some(serde_json::to_string(&result.conflicts)?);
    }
    rec.updated_at = now;
    state.store.upsert_workspace_projection(&rec)?;
    Ok(result)
}

/// Applies the candidate on origin and notifies the remote worker to promote its revision so
/// round-2 seeds and Goal tasks stay CAS-aligned.
pub async fn apply_origin_candidate_and_promote(
    state: &Arc<HubState>,
    projection_id: &str,
) -> Result<ProjectionApplyResult> {
    let result = apply_origin_candidate(state, projection_id)?;
    if result.applied
        && let Ok(Some(rec)) = state.store.get_workspace_projection(projection_id)
    {
        let _ = notify_worker_promote_revision(state, &rec, &result.revision, None).await;
    }
    Ok(result)
}

pub fn rollback_origin_projection(state: &HubState, projection_id: &str) -> Result<Value> {
    let mut rec = state
        .store
        .get_workspace_projection(projection_id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown projection '{projection_id}'")))?;
    let local_root = PathBuf::from(
        rec.origin_workspace
            .as_deref()
            .ok_or_else(|| FlockError::InvalidRequest("missing origin_workspace".into()))?,
    );
    let bdir = PathBuf::from(
        rec.last_backup_dir
            .as_deref()
            .ok_or_else(|| FlockError::NotFound("no backup available for rollback".into()))?,
    );
    let outcome = rollback_backup_with_meta(&bdir, &local_root, Some(&projection_backups_dir()))?;
    if let Some(prev_rev) = outcome.pre_apply_revision {
        rec.base_revision = Some(prev_rev.clone());
        rec.head_revision = Some(prev_rev);
    }
    if let Some(prev_manifest) = outcome.pre_apply_manifest_json {
        rec.base_manifest_json = Some(prev_manifest);
    }
    rec.status = ProjectionStatus::Ready;
    rec.conflict_summary_json = None;
    rec.last_backup_dir = None;
    rec.updated_at = now_unix_ms();
    state.store.upsert_workspace_projection(&rec)?;
    Ok(json!({
        "ok": true,
        "projection_id": projection_id,
        "restored_files": outcome.restored_files,
        "restored_revision": rec.head_revision,
    }))
}

pub fn build_storage_summary(state: &HubState) -> Result<ProjectionStorageSummary> {
    let cfg = futures_util_fallback_cfg(state);
    let root_path = projection_sandboxes_root();
    let blob_path = projection_blobs_dir();
    let blob_cache_bytes = compute_dir_size(&blob_path);
    let recs = state.store.list_workspace_projections()?;
    let mut total_sandbox_bytes = 0u64;
    let mut items = Vec::with_capacity(recs.len());
    for r in recs {
        let local_path = match r.role {
            ProjectionRole::Worker => r.sandbox_path.clone(),
            ProjectionRole::Origin => r.origin_workspace.clone(),
        };
        let path_exists = local_path
            .as_deref()
            .is_some_and(|p| PathBuf::from(p).exists());
        let size_bytes = match r.role {
            ProjectionRole::Worker => {
                let sz = r
                    .sandbox_path
                    .as_deref()
                    .map(|p| compute_dir_size(&PathBuf::from(p)))
                    .unwrap_or(0);
                total_sandbox_bytes = total_sandbox_bytes.saturating_add(sz);
                sz
            }
            ProjectionRole::Origin => r.size_bytes,
        };
        let has_conflicts = r
            .conflict_summary_json
            .as_deref()
            .is_some_and(|s| s != "[]" && !s.trim().is_empty());
        items.push(ProjectionStorageItem {
            projection_id: r.id,
            role: r.role,
            peer_hub_id: r.peer_hub_id,
            origin_node_id: r.origin_node_id,
            origin_workspace: r.origin_workspace,
            local_path,
            path_exists,
            file_count: r.file_count,
            size_bytes,
            status: r.status,
            base_revision: r.base_revision,
            head_revision: r.head_revision,
            candidate_revision: r.candidate_revision,
            has_conflicts,
            last_backup_dir: r.last_backup_dir,
            last_error: r.last_error,
            updated_at: r.updated_at,
            expires_at: r.expires_at,
            origin_acked_at: r.origin_acked_at,
        });
    }
    Ok(ProjectionStorageSummary {
        root_path: root_path.to_string_lossy().to_string(),
        blob_cache_path: blob_path.to_string_lossy().to_string(),
        blob_cache_bytes,
        total_sandbox_bytes,
        total_bytes: blob_cache_bytes.saturating_add(total_sandbox_bytes),
        quota_total_bytes: cfg.projection_max_total_bytes,
        items,
    })
}

fn futures_util_fallback_cfg(state: &HubState) -> flock_core::FederationConfig {
    state.federation.config_snapshot_blocking()
}

/// Removes the sandbox directory FIRST (for worker rows) so failures never leave untracked orphans,
/// then deletes the DB row and GCs unreferenced blobs.
pub fn delete_projection_and_gc(
    state: &HubState,
    projection_id: &str,
) -> Result<ProjectionGcResult> {
    let mut deleted_sandboxes = Vec::new();
    let mut reclaimed = 0u64;
    if let Some(rec) = state.store.get_workspace_projection(projection_id)? {
        if rec.role == ProjectionRole::Worker
            && let Some(sp) = rec.sandbox_path
        {
            let p = PathBuf::from(&sp);
            let sz = compute_dir_size(&p);
            if remove_sandbox_dir(&projection_sandboxes_root(), &p)? {
                deleted_sandboxes.push(sp);
                reclaimed = reclaimed.saturating_add(sz);
            }
        }
        let _ = state.store.delete_workspace_projection(projection_id)?;
    }
    let keep = state.store.list_active_projection_blob_hashes()?;
    let (removed_blobs, blob_bytes) = blob_store()?.gc_unreferenced(&keep);
    reclaimed = reclaimed.saturating_add(blob_bytes);
    Ok(ProjectionGcResult {
        deleted_sandboxes,
        removed_blobs,
        reclaimed_bytes: reclaimed,
    })
}

pub fn run_projection_gc(state: &HubState) -> Result<ProjectionGcResult> {
    let now = now_unix_ms();
    let expired = state.store.list_expired_workspace_projections(now)?;
    let mut deleted_sandboxes = Vec::new();
    let mut reclaimed = 0u64;
    for rec in expired {
        let mut dir_removed_ok = true;
        if let Some(sp) = rec.sandbox_path {
            let p = PathBuf::from(&sp);
            let sz = compute_dir_size(&p);
            match remove_sandbox_dir(&projection_sandboxes_root(), &p) {
                Ok(true) => {
                    deleted_sandboxes.push(sp);
                    reclaimed = reclaimed.saturating_add(sz);
                }
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(projection_id = %rec.id, error = %err, "failed removing expired sandbox; keeping DB row for retry");
                    dir_removed_ok = false;
                }
            }
        }
        if dir_removed_ok {
            let _ = state.store.delete_workspace_projection(&rec.id);
        }
    }
    let keep = state.store.list_active_projection_blob_hashes()?;
    let (removed_blobs, blob_bytes) = blob_store()?.gc_unreferenced(&keep);
    reclaimed = reclaimed.saturating_add(blob_bytes);
    Ok(ProjectionGcResult {
        deleted_sandboxes,
        removed_blobs,
        reclaimed_bytes: reclaimed,
    })
}

pub fn spawn_projection_ttl_sweeper(state: Arc<HubState>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(600));
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Ok(res) = run_projection_gc(&state)
                && (!res.deleted_sandboxes.is_empty() || res.removed_blobs > 0)
            {
                tracing::info!(
                    deleted = res.deleted_sandboxes.len(),
                    removed_blobs = res.removed_blobs,
                    reclaimed_bytes = res.reclaimed_bytes,
                    "workspace projection TTL GC completed"
                );
            }
        }
    });
}

// =========================================================================
// Axum HTTP Route Handlers
// =========================================================================

fn fed_caller_from_ext(
    identity: &crate::auth::FederationCallerIdentity,
) -> FederationCallerContext<'_> {
    FederationCallerContext {
        token_id: Some(&identity.token_id),
        verified_node_id: identity.remote_node_id.as_deref(),
        scopes: Some(&identity.scopes),
    }
}

#[derive(Debug, Deserialize)]
pub struct SeedManifestHttpBody {
    pub manifest: WorkspaceManifest,
    #[serde(default)]
    pub expected_head_revision: Option<String>,
}

pub async fn fed_seed_manifest_route(
    State(state): State<Arc<HubState>>,
    Extension(identity): Extension<crate::auth::FederationCallerIdentity>,
    Path(id): Path<String>,
    Json(body): Json<SeedManifestHttpBody>,
) -> std::result::Result<Json<SeedManifestResponse>, HubHttpError> {
    let caller = fed_caller_from_ext(&identity);
    let resp = handle_worker_seed_manifest(
        &state,
        caller,
        &id,
        body.manifest,
        body.expected_head_revision.as_deref(),
    )
    .await?;
    Ok(Json(resp))
}

pub async fn fed_seed_blob_route(
    State(state): State<Arc<HubState>>,
    Extension(identity): Extension<crate::auth::FederationCallerIdentity>,
    Path((id, hash)): Path<(String, String)>,
    body: Bytes,
) -> std::result::Result<Json<Value>, HubHttpError> {
    let caller = fed_caller_from_ext(&identity);
    let resp = handle_worker_seed_blob(&state, caller, &id, &hash, &body).await?;
    Ok(Json(resp))
}

pub async fn fed_seed_archive_route(
    State(state): State<Arc<HubState>>,
    Extension(identity): Extension<crate::auth::FederationCallerIdentity>,
    Path(id): Path<String>,
    body: Bytes,
) -> std::result::Result<Json<Value>, HubHttpError> {
    let caller = fed_caller_from_ext(&identity);
    let resp = handle_worker_seed_archive(&state, caller, &id, &body).await?;
    Ok(Json(resp))
}

pub async fn fed_seed_commit_route(
    State(state): State<Arc<HubState>>,
    Extension(identity): Extension<crate::auth::FederationCallerIdentity>,
    Path(id): Path<String>,
    Json(req): Json<SeedCommitRequest>,
) -> std::result::Result<Json<SeedCommitResponse>, HubHttpError> {
    let caller = fed_caller_from_ext(&identity);
    let resp = handle_worker_seed_commit(&state, caller, &id, req).await?;
    Ok(Json(resp))
}

pub async fn fed_candidate_manifest_route(
    State(state): State<Arc<HubState>>,
    Extension(identity): Extension<crate::auth::FederationCallerIdentity>,
    Path(id): Path<String>,
) -> std::result::Result<Json<CandidateManifestResponse>, HubHttpError> {
    let caller = fed_caller_from_ext(&identity);
    let resp = handle_worker_candidate_manifest(&state, caller, &id).await?;
    Ok(Json(resp))
}

pub async fn fed_candidate_blob_route(
    State(state): State<Arc<HubState>>,
    Extension(identity): Extension<crate::auth::FederationCallerIdentity>,
    Path((id, hash)): Path<(String, String)>,
) -> std::result::Result<Response, HubHttpError> {
    let caller = fed_caller_from_ext(&identity);
    let bytes = handle_worker_candidate_blob(&state, caller, &id, &hash).await?;
    Ok(([(header::CONTENT_TYPE, "application/zstd")], bytes).into_response())
}

pub async fn fed_ack_route(
    State(state): State<Arc<HubState>>,
    Extension(identity): Extension<crate::auth::FederationCallerIdentity>,
    Path(id): Path<String>,
    Json(req): Json<ProjectionAckRequest>,
) -> std::result::Result<Json<Value>, HubHttpError> {
    let caller = fed_caller_from_ext(&identity);
    let resp = handle_worker_ack(&state, caller, &id, req).await?;
    Ok(Json(resp))
}

// Local Admin/UI Routes

pub async fn admin_list_projections_route(
    State(state): State<Arc<HubState>>,
) -> std::result::Result<Json<Vec<WorkspaceProjectionSummary>>, HubHttpError> {
    let list = state
        .store
        .list_workspace_projections()?
        .iter()
        .map(WorkspaceProjectionSummary::from)
        .collect();
    Ok(Json(list))
}

pub async fn admin_storage_summary_route(
    State(state): State<Arc<HubState>>,
) -> std::result::Result<Json<ProjectionStorageSummary>, HubHttpError> {
    Ok(Json(build_storage_summary(&state)?))
}

#[derive(Debug, Deserialize)]
pub struct PreviewBody {
    pub workspace_path: String,
    #[serde(default)]
    pub projection_id: Option<String>,
}

pub async fn admin_preview_route(
    State(state): State<Arc<HubState>>,
    Json(body): Json<PreviewBody>,
) -> std::result::Result<Json<ProjectionPreviewResult>, HubHttpError> {
    Ok(Json(
        preview_local_workspace(&state, &body.workspace_path, body.projection_id.as_deref())
            .await?,
    ))
}

pub async fn admin_seed_route(
    State(state): State<Arc<HubState>>,
    Json(req): Json<SeedProjectionRequest>,
) -> std::result::Result<Json<Value>, HubHttpError> {
    Ok(Json(seed_projection_to_remote(&state, req).await?))
}

#[derive(Debug, Default, Deserialize)]
pub struct DiffQuery {
    #[serde(default)]
    pub refresh: Option<bool>,
}

pub async fn admin_diff_route(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
    Query(q): Query<DiffQuery>,
) -> std::result::Result<Json<ProjectionApplyResult>, HubHttpError> {
    if q.refresh.unwrap_or(false) {
        let _ = pull_candidate_for_projection(&state, &id).await?;
    }
    Ok(Json(compute_origin_apply_preview(&state, &id)?))
}

pub async fn admin_apply_route(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
) -> std::result::Result<Json<ProjectionApplyResult>, HubHttpError> {
    Ok(Json(apply_origin_candidate_and_promote(&state, &id).await?))
}

pub async fn admin_rollback_route(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
) -> std::result::Result<Json<Value>, HubHttpError> {
    Ok(Json(rollback_origin_projection(&state, &id)?))
}

pub async fn admin_delete_projection_route(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
) -> std::result::Result<Json<ProjectionGcResult>, HubHttpError> {
    Ok(Json(delete_projection_and_gc(&state, &id)?))
}

pub async fn admin_gc_route(
    State(state): State<Arc<HubState>>,
) -> std::result::Result<Json<ProjectionGcResult>, HubHttpError> {
    Ok(Json(run_projection_gc(&state)?))
}

#[cfg(test)]
mod candidate_tests {
    use super::*;

    #[test]
    fn candidate_ingest_rejects_changes_after_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sandbox");
        std::fs::create_dir(&root).unwrap();
        let file = root.join("file.txt");
        std::fs::write(&file, b"before").unwrap();
        let manifest = scan_workspace(&root, "proj", None, &ScanLimits::default())
            .unwrap()
            .manifest;
        let store = BlobStore::new(tmp.path().join("blobs"));
        for changed in [b"edited".as_slice(), b"longer than scanned"] {
            std::fs::write(&file, changed).unwrap();
            assert!(ingest_candidate_files(&store, &root, &manifest).is_err());
            assert!(store.list_blobs().is_empty());
        }
        std::fs::write(&file, b"before").unwrap();
        ingest_candidate_files(&store, &root, &manifest).unwrap();
        let hash = manifest.entries[0].blake3.as_deref().unwrap();
        assert_eq!(store.get_raw_bytes_verified(hash).unwrap(), b"before");
    }
}
