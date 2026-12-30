use crate::auth::AuthRole;
use crate::error::HubHttpError;
use crate::routes::ApiResult;
use crate::state::HubState;
use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use flock_core::{
    CreateWorktreeRequest, FlockError, ModuleId, Result, WorktreeArtifactRecord,
    WorktreeCowBackend, WorktreeDiskUsage, WorktreeGcRequest, WorktreeGcResult, WorktreeGcSkipped,
    WorktreeMergeRequest, WorktreeMergeResult, WorktreeRecord, WorktreeStatusView, now_unix_ms,
    now_unix_secs, strip_windows_verbatim_prefix,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path as FsPath, PathBuf},
    process::Command,
    sync::Arc,
};

#[derive(Debug, Default, Deserialize)]
pub struct ListWorktreesQuery {
    pub repo_root: Option<String>,
    pub room_id: Option<String>,
    pub goal_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct WorktreeLookupQuery {
    pub repo_root: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct DeleteWorktreeQuery {
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub keep_branch: bool,
    pub repo_root: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SidecarWorktreeInfo {
    pub repo_root: String,
    pub name: String,
    pub path: String,
    pub branch: String,
    pub base_ref: String,
    pub cow_backend: WorktreeCowBackend,
    #[serde(default)]
    pub sparse_paths: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<WorktreeArtifactRecord>,
    pub created_at: u64,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub goal_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

fn default_disk_usage() -> WorktreeDiskUsage {
    WorktreeDiskUsage {
        logical_bytes: 0,
        physical_bytes: 0,
        estimated_saved_bytes: 0,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SidecarWorktreeInspect {
    pub exists: bool,
    pub dirty: bool,
    #[serde(default)]
    pub current_branch: Option<String>,
    #[serde(default)]
    pub head_oid: Option<String>,
    pub is_merged: bool,
    #[serde(default = "default_disk_usage")]
    pub disk: WorktreeDiskUsage,
}

impl Default for SidecarWorktreeInspect {
    fn default() -> Self {
        Self {
            exists: false,
            dirty: false,
            current_branch: None,
            head_oid: None,
            is_merged: false,
            disk: default_disk_usage(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SidecarWorktreeMergeResult {
    pub merged: bool,
    pub into_branch: String,
    pub head_oid: String,
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct SidecarWorktreeRemoveResult {
    pub removed: bool,
    pub path: String,
    #[serde(default)]
    pub branch: Option<String>,
    pub branch_deleted: bool,
}

#[derive(Debug, Deserialize)]
struct SidecarErrorBody {
    error: String,
    #[serde(default)]
    kind: String,
}

#[derive(Debug)]
pub(crate) enum SidecarCallError {
    Dirty(String),
    Unmerged(String),
    Flock(FlockError),
}

impl SidecarCallError {
    pub(crate) fn into_flock(self) -> FlockError {
        match self {
            Self::Dirty(msg) | Self::Unmerged(msg) => FlockError::InvalidRequest(msg),
            Self::Flock(err) => err,
        }
    }
}

fn map_sidecar_error(status: StatusCode, body: &[u8]) -> SidecarCallError {
    if let Ok(parsed) = serde_json::from_slice::<SidecarErrorBody>(body) {
        return match parsed.kind.as_str() {
            "dirty" => SidecarCallError::Dirty(parsed.error),
            "unmerged" => SidecarCallError::Unmerged(parsed.error),
            "invalid_name" | "invalid_path" | "invalid_ref" | "config" => {
                SidecarCallError::Flock(FlockError::InvalidRequest(parsed.error))
            }
            "not_linked" | "not_found" => {
                SidecarCallError::Flock(FlockError::NotFound(parsed.error))
            }
            "git" | "metadata" if status == StatusCode::BAD_REQUEST => {
                SidecarCallError::Flock(FlockError::InvalidRequest(parsed.error))
            }
            _ if status == StatusCode::NOT_FOUND => {
                SidecarCallError::Flock(FlockError::NotFound(parsed.error))
            }
            _ if status == StatusCode::BAD_REQUEST => {
                SidecarCallError::Flock(FlockError::InvalidRequest(parsed.error))
            }
            _ => SidecarCallError::Flock(FlockError::Internal(parsed.error)),
        };
    }

    let text = String::from_utf8_lossy(body).trim().to_string();
    let msg = if text.is_empty() {
        format!("worktree sidecar returned HTTP {}", status.as_u16())
    } else {
        text
    };
    match status {
        StatusCode::BAD_REQUEST => SidecarCallError::Flock(FlockError::InvalidRequest(msg)),
        StatusCode::NOT_FOUND => SidecarCallError::Flock(FlockError::NotFound(msg)),
        _ => SidecarCallError::Flock(FlockError::Internal(msg)),
    }
}

async fn sidecar_post_raw<B, R>(
    state: &Arc<HubState>,
    path: &str,
    body: &B,
) -> std::result::Result<R, SidecarCallError>
where
    B: Serialize,
    R: DeserializeOwned,
{
    let ep = state
        .modules
        .require_endpoint(ModuleId::Worktree)
        .await
        .map_err(SidecarCallError::Flock)?;
    let url = format!("{}{path}", ep.base_url);
    let resp = state
        .http_client
        .post(&url)
        .bearer_auth(&ep.token)
        .json(body)
        .send()
        .await
        .map_err(|err| {
            SidecarCallError::Flock(FlockError::Internal(format!(
                "worktree sidecar request to {path} failed: {err}"
            )))
        })?;
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|err| {
        SidecarCallError::Flock(FlockError::Internal(format!(
            "failed reading worktree sidecar response for {path}: {err}"
        )))
    })?;
    if !status.is_success() {
        return Err(map_sidecar_error(status, &bytes));
    }
    serde_json::from_slice(&bytes).map_err(|err| {
        SidecarCallError::Flock(FlockError::Internal(format!(
            "invalid JSON from worktree sidecar for {path}: {err}"
        )))
    })
}

pub(crate) async fn sidecar_create_worktree(
    state: &Arc<HubState>,
    req: &CreateWorktreeRequest,
) -> Result<SidecarWorktreeInfo> {
    sidecar_post_raw(state, "/worktrees/create", req)
        .await
        .map_err(SidecarCallError::into_flock)
}

pub(crate) async fn sidecar_inspect_worktree(
    state: &Arc<HubState>,
    path: &str,
    base_ref: Option<&str>,
) -> Result<SidecarWorktreeInspect> {
    #[derive(Serialize)]
    struct InspectPayload<'a> {
        path: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        base_ref: Option<&'a str>,
    }
    sidecar_post_raw(
        state,
        "/worktrees/inspect",
        &InspectPayload { path, base_ref },
    )
    .await
    .map_err(SidecarCallError::into_flock)
}

pub(crate) async fn sidecar_merge_worktree(
    state: &Arc<HubState>,
    path: &str,
    into_branch: &str,
    ff_only: bool,
) -> Result<SidecarWorktreeMergeResult> {
    #[derive(Serialize)]
    struct MergePayload<'a> {
        path: &'a str,
        target_branch: &'a str,
        strategy: &'a str,
    }
    sidecar_post_raw(
        state,
        "/worktrees/merge",
        &MergePayload {
            path,
            target_branch: into_branch,
            strategy: if ff_only { "ff" } else { "merge" },
        },
    )
    .await
    .map_err(SidecarCallError::into_flock)
}

pub(crate) async fn sidecar_remove_worktree_raw(
    state: &Arc<HubState>,
    path: &str,
    force: bool,
    keep_branch: bool,
) -> std::result::Result<SidecarWorktreeRemoveResult, SidecarCallError> {
    #[derive(Serialize)]
    struct RemovePayload<'a> {
        path: &'a str,
        force: bool,
        keep_branch: bool,
    }
    sidecar_post_raw(
        state,
        "/worktrees/remove",
        &RemovePayload {
            path,
            force,
            keep_branch,
        },
    )
    .await
}

pub(crate) async fn sidecar_remove_worktree(
    state: &Arc<HubState>,
    path: &str,
    force: bool,
    keep_branch: bool,
) -> Result<SidecarWorktreeRemoveResult> {
    sidecar_remove_worktree_raw(state, path, force, keep_branch)
        .await
        .map_err(SidecarCallError::into_flock)
}

pub(crate) fn record_from_sidecar_info(info: SidecarWorktreeInfo) -> WorktreeRecord {
    let trim_opt = |s: Option<String>| s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    WorktreeRecord {
        id: format!("wt-{}", uuid::Uuid::new_v4()),
        repo_root: info.repo_root,
        name: info.name,
        path: info.path,
        branch: info.branch,
        base_ref: info.base_ref,
        cow_backend: info.cow_backend,
        sparse_paths: info.sparse_paths,
        artifacts: info.artifacts,
        room_id: trim_opt(info.room_id),
        goal_id: trim_opt(info.goal_id),
        session_id: trim_opt(info.session_id),
        ttl_secs: info.ttl_secs,
        created_at: info.created_at.min(i64::MAX as u64) as i64,
        last_used_at: now_unix_ms(),
    }
}

pub(crate) fn status_view(
    record: WorktreeRecord,
    inspect: SidecarWorktreeInspect,
) -> WorktreeStatusView {
    WorktreeStatusView {
        record,
        exists: inspect.exists,
        dirty: inspect.dirty,
        current_branch: inspect.current_branch,
        head_oid: inspect.head_oid,
        is_merged: inspect.is_merged,
        disk: inspect.disk,
    }
}

pub async fn resolve_worktree_record(
    state: &Arc<HubState>,
    id_or_name: &str,
    repo_root: Option<&str>,
) -> Result<WorktreeRecord> {
    let key = id_or_name.trim();
    if key.is_empty() {
        return Err(FlockError::InvalidRequest(
            "worktree id or name cannot be empty".to_string(),
        ));
    }
    let repo_root = repo_root.map(str::trim);
    if repo_root.is_some_and(str::is_empty) {
        return Err(FlockError::InvalidRequest(
            "repo_root cannot be empty".to_string(),
        ));
    }
    if let Some(record) = state.store.get_worktree(key)? {
        return Ok(record);
    }
    if let Some(root) = repo_root {
        if let Some(record) = state.store.get_worktree_by_repo_and_name(root, key)? {
            return Ok(record);
        }
        if let Ok(canonical_root) = std::fs::canonicalize(root) {
            let canonical_root = strip_windows_verbatim_prefix(&canonical_root.to_string_lossy());
            if let Some(record) = state
                .store
                .get_worktree_by_repo_and_name(&canonical_root, key)?
            {
                return Ok(record);
            }
        }
        return Err(FlockError::NotFound(format!(
            "unknown worktree '{key}' in repository '{root}'"
        )));
    }
    let mut matches = state
        .store
        .list_worktrees(None, None, None)?
        .into_iter()
        .filter(|record| record.name == key);
    let record = matches
        .next()
        .ok_or_else(|| FlockError::NotFound(format!("unknown worktree '{key}'")))?;
    if matches.next().is_some() {
        return Err(FlockError::InvalidRequest(format!(
            "worktree name '{key}' is ambiguous, pass repo_root or use the worktree id"
        )));
    }
    Ok(record)
}

pub async fn create_worktree_for_repo(
    state: &Arc<HubState>,
    req: CreateWorktreeRequest,
) -> Result<WorktreeStatusView> {
    let info = sidecar_create_worktree(state, &req).await?;
    let record = record_from_sidecar_info(info);

    if let Err(err) = state.store.upsert_worktree(&record) {
        let cleanup = sidecar_remove_worktree(state, &record.path, true, false).await;
        return match cleanup {
            Ok(_) => Err(err),
            Err(cleanup_err) => Err(FlockError::Internal(format!(
                "failed to persist worktree record: {err}; cleanup failed: {cleanup_err}"
            ))),
        };
    }

    match inspect_record_status(state, record.clone()).await {
        Ok(view) => Ok(view),
        Err(err) => {
            let _ = state.store.delete_worktree(&record.id);
            let cleanup = sidecar_remove_worktree(state, &record.path, true, false).await;
            match cleanup {
                Ok(_) => Err(err),
                Err(cleanup_err) => Err(FlockError::Internal(format!(
                    "failed to inspect created worktree: {err}; cleanup failed: {cleanup_err}"
                ))),
            }
        }
    }
}

fn normalize_repo_filter(raw: Option<&str>) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FlockError::InvalidRequest(
            "repo_root cannot be empty".to_string(),
        ));
    }
    Ok(Some(
        std::fs::canonicalize(trimmed)
            .map(|p| strip_windows_verbatim_prefix(&p.to_string_lossy()))
            .unwrap_or_else(|_| trimmed.to_string()),
    ))
}

fn require_local_worktree_role(role: AuthRole) -> Result<()> {
    if role == AuthRole::Federation {
        return Err(FlockError::PermissionDenied(
            "worktree routes do not allow federation callers".to_string(),
        ));
    }
    Ok(())
}

pub async fn list_worktrees_route(
    Query(q): Query<ListWorktreesQuery>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<Value> {
    require_local_worktree_role(role)?;
    state.modules.require_endpoint(ModuleId::Worktree).await?;
    let repo_filter = normalize_repo_filter(q.repo_root.as_deref())?;
    let records = state.store.list_worktrees(
        repo_filter.as_deref(),
        q.room_id.as_deref(),
        q.goal_id.as_deref(),
    )?;
    let views = inspect_records(&state, records).await?;
    Ok(Json(json!({ "worktrees": views })))
}

pub async fn create_worktree_route(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Json(req): Json<CreateWorktreeRequest>,
) -> ApiResult<WorktreeStatusView> {
    require_local_worktree_role(role)?;
    if req.repo_root.trim().is_empty() {
        return Err(HubHttpError(FlockError::InvalidRequest(
            "repo_root cannot be empty".to_string(),
        )));
    }
    Ok(Json(create_worktree_for_repo(&state, req).await?))
}

pub async fn get_worktree_route(
    Path(id_or_name): Path<String>,
    Query(q): Query<WorktreeLookupQuery>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> ApiResult<WorktreeStatusView> {
    require_local_worktree_role(role)?;
    state.modules.require_endpoint(ModuleId::Worktree).await?;
    let record = resolve_worktree_record(&state, &id_or_name, q.repo_root.as_deref()).await?;
    let mut view = inspect_record_status(&state, record).await?;
    view.record.last_used_at = now_unix_ms();
    state
        .store
        .touch_worktree(&view.record.id, view.record.last_used_at)?;
    Ok(Json(view))
}

pub async fn merge_worktree_route(
    Path(id_or_name): Path<String>,
    Query(q): Query<WorktreeLookupQuery>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Json(req): Json<WorktreeMergeRequest>,
) -> ApiResult<WorktreeMergeResult> {
    require_local_worktree_role(role)?;
    state.modules.require_endpoint(ModuleId::Worktree).await?;
    let record = resolve_worktree_record(&state, &id_or_name, q.repo_root.as_deref()).await?;
    let into_branch = req.into_branch.unwrap_or(record.base_ref);
    if into_branch.trim().is_empty() {
        return Err(HubHttpError(FlockError::InvalidRequest(
            "merge target cannot be empty".to_string(),
        )));
    }
    let merged = sidecar_merge_worktree(&state, &record.path, &into_branch, req.ff_only).await?;
    state.store.touch_worktree(&record.id, now_unix_ms())?;
    Ok(Json(WorktreeMergeResult {
        id: record.id,
        merged: merged.merged,
        into_branch: merged.into_branch,
        head_oid: merged.head_oid,
        message: merged.message,
    }))
}

pub async fn delete_worktree_route(
    Path(id_or_name): Path<String>,
    Query(q): Query<DeleteWorktreeQuery>,
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
) -> std::result::Result<Json<Value>, Response> {
    if let Err(err) = require_local_worktree_role(role) {
        return Err(http_error_response(err));
    }
    if let Err(err) = state.modules.require_endpoint(ModuleId::Worktree).await {
        return Err(http_error_response(err));
    }
    let record = resolve_worktree_record(&state, &id_or_name, q.repo_root.as_deref())
        .await
        .map_err(http_error_response)?;
    let path = PathBuf::from(&record.path);
    let repo_root = PathBuf::from(&record.repo_root);
    let force = q.force;
    let keep_branch = q.keep_branch;

    let exists = tokio::task::spawn_blocking({
        let path = path.clone();
        move || path.try_exists()
    })
    .await
    .map_err(|err| {
        http_error_response(FlockError::Internal(format!(
            "delete worktree check failed: {err}"
        )))
    })?
    .map_err(|err| http_error_response(FlockError::Io(err)))?;

    let removal = if !exists {
        if force {
            let prune_root = repo_root.clone();
            let _ = tokio::task::spawn_blocking(move || prune_git_worktree(&prune_root)).await;
            SidecarWorktreeRemoveResult {
                removed: true,
                path: record.path.clone(),
                branch: Some(record.branch.clone()),
                branch_deleted: false,
            }
        } else {
            return Err(http_error_response(FlockError::NotFound(
                "worktree path does not exist; pass force=true to remove the stale record"
                    .to_string(),
            )));
        }
    } else {
        match sidecar_remove_worktree_raw(&state, &record.path, force, keep_branch).await {
            Ok(removal) => removal,
            Err(err @ (SidecarCallError::Dirty(_) | SidecarCallError::Unmerged(_))) => {
                let is_dirty_err = matches!(&err, SidecarCallError::Dirty(_));
                let is_unmerged_err = matches!(&err, SidecarCallError::Unmerged(_));
                let message = err.into_flock().to_string();
                let (dirty, is_merged) = match inspect_record_status(&state, record.clone()).await {
                    Ok(view) => (view.dirty, view.is_merged),
                    Err(_) => (is_dirty_err, !is_unmerged_err),
                };
                return Err((
                    StatusCode::CONFLICT,
                    Json(json!({
                        "error": message,
                        "dirty": dirty,
                        "is_merged": is_merged,
                    })),
                )
                    .into_response());
            }
            Err(err) if force && parent_repo_missing(&repo_root) => {
                let cleanup_path = path.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if cleanup_path.join(".git").is_file() {
                        let _ = std::fs::remove_dir_all(&cleanup_path);
                    }
                })
                .await;
                let _ = err;
                SidecarWorktreeRemoveResult {
                    removed: true,
                    path: record.path.clone(),
                    branch: Some(record.branch.clone()),
                    branch_deleted: false,
                }
            }
            Err(err) => return Err(http_error_response(err.into_flock())),
        }
    };

    state
        .store
        .delete_worktree(&record.id)
        .map_err(http_error_response)?;
    Ok(Json(json!({
        "removed": removal.removed,
        "id": record.id,
        "path": removal.path,
        "branch": removal.branch.or(Some(record.branch)),
        "branch_deleted": removal.branch_deleted,
    })))
}

pub async fn gc_worktrees_route(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Json(req): Json<WorktreeGcRequest>,
) -> ApiResult<WorktreeGcResult> {
    require_local_worktree_role(role)?;
    state.modules.require_endpoint(ModuleId::Worktree).await?;
    let repo_filter = normalize_repo_filter(req.repo_root.as_deref())?;
    let records = state
        .store
        .list_worktrees(repo_filter.as_deref(), None, None)?;
    let now = now_unix_secs();
    let mut result = WorktreeGcResult {
        dry_run: req.dry_run,
        removed: Vec::new(),
        skipped: Vec::new(),
        pruned_git_entries: false,
        freed_estimated_bytes: 0,
    };
    let mut repos_to_prune = BTreeSet::new();

    for record in records {
        let view = match inspect_record_status(&state, record.clone()).await {
            Ok(view) => view,
            Err(err) => {
                result.skipped.push(WorktreeGcSkipped {
                    id: record.id,
                    path: record.path,
                    reason: format!("inspection failed: {err}"),
                });
                continue;
            }
        };
        if !view.exists {
            result.skipped.push(WorktreeGcSkipped {
                id: record.id,
                path: record.path,
                reason: "missing".to_string(),
            });
            continue;
        }
        let ttl = req.ttl_secs.or(record.ttl_secs);
        let expired = ttl.is_some_and(|seconds| {
            now >= record.created_at && (now - record.created_at) as u64 >= seconds
        });
        if view.dirty {
            result.skipped.push(WorktreeGcSkipped {
                id: record.id,
                path: record.path,
                reason: "dirty".to_string(),
            });
            continue;
        }
        if req.merged_only {
            if !view.is_merged {
                result.skipped.push(WorktreeGcSkipped {
                    id: record.id,
                    path: record.path,
                    reason: "unmerged".to_string(),
                });
                continue;
            }
            if ttl.is_some() && !expired {
                result.skipped.push(WorktreeGcSkipped {
                    id: record.id,
                    path: record.path,
                    reason: "ttl not expired".to_string(),
                });
                continue;
            }
        } else if !view.is_merged && !expired {
            result.skipped.push(WorktreeGcSkipped {
                id: record.id,
                path: record.path,
                reason: "unmerged and not expired".to_string(),
            });
            continue;
        }

        if req.dry_run {
            result.removed.push(record.id);
            result.freed_estimated_bytes = result
                .freed_estimated_bytes
                .saturating_add(view.disk.physical_bytes);
            continue;
        }

        let keep_branch = !view.is_merged;
        match sidecar_remove_worktree(&state, &record.path, false, keep_branch).await {
            Ok(_) => {
                state.store.delete_worktree(&record.id)?;
                result.removed.push(record.id);
                result.freed_estimated_bytes = result
                    .freed_estimated_bytes
                    .saturating_add(view.disk.physical_bytes);
                repos_to_prune.insert(record.repo_root);
            }
            Err(err) => result.skipped.push(WorktreeGcSkipped {
                id: record.id,
                path: record.path,
                reason: format!("remove failed: {err}"),
            }),
        }
    }

    for repo_root in repos_to_prune {
        let path = PathBuf::from(repo_root);
        tokio::task::spawn_blocking(move || prune_git_worktree(&path))
            .await
            .map_err(|err| FlockError::Internal(format!("git worktree prune task failed: {err}")))?
            .map_err(FlockError::Io)?;
        result.pruned_git_entries = true;
    }
    Ok(Json(result))
}

fn parent_repo_missing(repo_root: &FsPath) -> bool {
    matches!(repo_root.join(".git").try_exists(), Ok(false))
}

fn stale_missing_status_view(record: WorktreeRecord) -> WorktreeStatusView {
    status_view(record, SidecarWorktreeInspect::default())
}

async fn inspect_record_status(
    state: &Arc<HubState>,
    record: WorktreeRecord,
) -> Result<WorktreeStatusView> {
    let repo_root = PathBuf::from(&record.repo_root);
    let repo_exists = tokio::task::spawn_blocking({
        let repo_root = repo_root.clone();
        move || repo_root.try_exists()
    })
    .await
    .map_err(|err| FlockError::Internal(format!("worktree check failed: {err}")))?
    .map_err(FlockError::Io)?;
    if !repo_exists {
        return Ok(stale_missing_status_view(record));
    }
    match sidecar_inspect_worktree(state, &record.path, Some(record.base_ref.as_str())).await {
        Ok(inspect) => Ok(status_view(record, inspect)),
        Err(_) if parent_repo_missing(&repo_root) => Ok(stale_missing_status_view(record)),
        Err(err) => Err(err),
    }
}

async fn inspect_records(
    state: &Arc<HubState>,
    records: Vec<WorktreeRecord>,
) -> Result<Vec<WorktreeStatusView>> {
    let mut views = Vec::with_capacity(records.len());
    for record in records {
        let view = match sidecar_inspect_worktree(
            state,
            &record.path,
            Some(record.base_ref.as_str()),
        )
        .await
        {
            Ok(inspect) => status_view(record, inspect),
            Err(err) => {
                tracing::warn!(
                    worktree_id = %record.id,
                    path = %record.path,
                    error = %err,
                    "failed to inspect worktree, treating it as missing"
                );
                stale_missing_status_view(record)
            }
        };
        views.push(view);
    }
    Ok(views)
}

fn prune_git_worktree(repo_root: &FsPath) -> std::result::Result<(), std::io::Error> {
    let output = Command::new("git")
        .current_dir(repo_root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_PREFIX")
        .args(["worktree", "prune"])
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "git worktree prune failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn http_error_response(err: FlockError) -> Response {
    HubHttpError(err).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_store::FlockStore;

    fn sandbox_state(home: &FsPath) -> Arc<HubState> {
        let store = FlockStore::open_in_memory().unwrap();
        let asset_paths = flock_assets::AssetPaths::for_sandbox(
            home.to_path_buf(),
            home.to_path_buf(),
            home.join(".dsh"),
            home.join(".gemini"),
            home.join("repo"),
        );
        let agy_layout = flock_adapter_antigravity::AntigravityLayout::from_installer_paths(
            &asset_paths.installer,
        );
        HubState::with_all_options_and_adapter(
            store,
            None,
            crate::new_sessiongraph_engine(flock_sessiongraph::SessionGraphConfig::isolated(
                home.join("sg.db"),
            )),
            home.join("sg.json"),
            Arc::new(crate::LiveHarnessManager),
            asset_paths,
            flock_adapter_antigravity::AntigravityRuntimeAdapter::with_layout(agy_layout)
                .without_system_agy_probe(),
        )
    }

    #[tokio::test]
    async fn worktree_routes_return_503_module_required_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let state = sandbox_state(dir.path());

        let err = list_worktrees_route(
            Query(ListWorktreesQuery::default()),
            State(Arc::clone(&state)),
            Extension(AuthRole::Admin),
        )
        .await
        .unwrap_err();
        let resp = err.into_response();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(payload["error"], "module_required");
        assert_eq!(payload["module"], "worktree");

        let err = create_worktree_route(
            State(Arc::clone(&state)),
            Extension(AuthRole::Admin),
            Json(CreateWorktreeRequest {
                repo_root: dir.path().to_string_lossy().into_owned(),
                name: "demo".into(),
                branch: None,
                base_ref: None,
                path: None,
                sparse_paths: vec![],
                artifact_mode: None,
                no_artifacts: false,
                ttl_secs: None,
                room_id: None,
                goal_id: None,
                session_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.into_response().status(), StatusCode::SERVICE_UNAVAILABLE);

        let del_resp = delete_worktree_route(
            Path("wt-missing".into()),
            Query(DeleteWorktreeQuery::default()),
            State(state),
            Extension(AuthRole::Admin),
        )
        .await
        .unwrap_err();
        assert_eq!(del_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_routes_proxy_create_inspect_merge_remove_and_409_dirty() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("flock");
        let bin_dir = home.join("bin");
        let wt_path = dir.path().join("wt-demo");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&wt_path).unwrap();

        let mock_bin = bin_dir.join(ModuleId::Worktree.binary_filename());
        let py = r#"#!/usr/bin/env python3
import http.server, json, sys, threading

if "--version" in sys.argv:
    print("flock-worktree 0.4.0-beta.7")
    sys.exit(0)

token = sys.argv[sys.argv.index("--token") + 1]
dirty_flag = {"dirty": False}

class H(http.server.BaseHTTPRequestHandler):
    def _auth(self):
        return self.headers.get("Authorization") == f"Bearer {token}"
    def _reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def do_GET(self):
        if not self._auth():
            return self._reply(401, {"error": "unauthorized", "kind": "unauthorized"})
        if self.path == "/health":
            return self._reply(200, {"ok": True, "module": "worktree", "version": "0.4.0-beta.7"})
        self._reply(404, {"error": "not found", "kind": "not_found"})
    def do_POST(self):
        if not self._auth():
            return self._reply(401, {"error": "unauthorized", "kind": "unauthorized"})
        length = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        if self.path == "/worktrees/create":
            return self._reply(200, {
                "repo_root": body["repo_root"],
                "name": body["name"],
                "path": body["path"],
                "branch": body.get("branch") or "feat/demo",
                "base_ref": body.get("base_ref") or "main",
                "cow_backend": "fallback_copy",
                "sparse_paths": [],
                "artifacts": [],
                "disk": {"logical_bytes": 100, "physical_bytes": 100, "estimated_saved_bytes": 0},
                "created_at": 1700000000,
                "ttl_secs": body.get("ttl_secs"),
                "room_id": body.get("room_id"),
                "goal_id": body.get("goal_id"),
                "session_id": body.get("session_id"),
            })
        if self.path == "/worktrees/inspect":
            return self._reply(200, {
                "exists": True,
                "dirty": dirty_flag["dirty"],
                "current_branch": "feat/demo",
                "head_oid": "abc123",
                "is_merged": True,
                "disk": {"logical_bytes": 100, "physical_bytes": 100, "estimated_saved_bytes": 0},
            })
        if self.path == "/worktrees/merge":
            assert body["target_branch"] == "main"
            assert body["strategy"] == "ff"
            dirty_flag["dirty"] = True
            return self._reply(200, {
                "merged": True,
                "into_branch": body["target_branch"],
                "head_oid": "def456",
                "message": "fast-forwarded",
            })
        if self.path == "/worktrees/remove":
            if dirty_flag["dirty"] and not body.get("force"):
                return self._reply(400, {"error": "worktree has uncommitted changes", "kind": "dirty"})
            return self._reply(200, {
                "removed": True,
                "path": body["path"],
                "branch": "feat/demo",
                "branch_deleted": not body.get("keep_branch"),
            })
        self._reply(404, {"error": "unknown", "kind": "not_found"})
    def log_message(self, *a): pass

srv = http.server.HTTPServer(("127.0.0.1", 0), H)
port = srv.server_address[1]
threading.Thread(target=srv.serve_forever, daemon=True).start()
print(json.dumps({"type": "ready", "port": port, "version": "0.4.0-beta.7"}), flush=True)
sys.stdin.read()
srv.shutdown()
"#;
        std::fs::write(&mock_bin, py).unwrap();
        std::fs::set_permissions(&mock_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        let state = sandbox_state(&home);
        state
            .modules
            .enable_module(&state, ModuleId::Worktree)
            .await
            .unwrap();

        // create
        let Json(created) = create_worktree_route(
            State(Arc::clone(&state)),
            Extension(AuthRole::Admin),
            Json(CreateWorktreeRequest {
                repo_root: dir.path().to_string_lossy().into_owned(),
                name: "demo".into(),
                branch: Some("feat/demo".into()),
                base_ref: Some("main".into()),
                path: Some(wt_path.to_string_lossy().into_owned()),
                sparse_paths: vec![],
                artifact_mode: None,
                no_artifacts: true,
                ttl_secs: None,
                room_id: None,
                goal_id: None,
                session_id: None,
            }),
        )
        .await
        .map_err(|e| e.0)
        .unwrap();
        let id = created.record.id.clone();
        assert_eq!(created.record.name, "demo");
        assert_eq!(created.head_oid.as_deref(), Some("abc123"));

        // inspect
        let Json(got) = get_worktree_route(
            Path(id.clone()),
            Query(WorktreeLookupQuery::default()),
            State(Arc::clone(&state)),
            Extension(AuthRole::Peer),
        )
        .await
        .map_err(|e| e.0)
        .unwrap();
        assert_eq!(got.record.id, id);

        // merge (also flips dirty=True in mock)
        let Json(merged) = merge_worktree_route(
            Path(id.clone()),
            Query(WorktreeLookupQuery::default()),
            State(Arc::clone(&state)),
            Extension(AuthRole::Admin),
            Json(WorktreeMergeRequest {
                into_branch: Some("main".into()),
                ff_only: true,
            }),
        )
        .await
        .map_err(|e| e.0)
        .unwrap();
        assert!(merged.merged);
        assert_eq!(merged.head_oid, "def456");

        // non-forced remove on dirty -> 409 CONFLICT
        let conflict = delete_worktree_route(
            Path(id.clone()),
            Query(DeleteWorktreeQuery {
                force: false,
                keep_branch: false,
                repo_root: None,
            }),
            State(Arc::clone(&state)),
            Extension(AuthRole::Admin),
        )
        .await
        .unwrap_err();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        let bytes = axum::body::to_bytes(conflict.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["dirty"], true);

        // forced remove -> 200 OK
        let Json(removed) = delete_worktree_route(
            Path(id.clone()),
            Query(DeleteWorktreeQuery {
                force: true,
                keep_branch: true,
                repo_root: None,
            }),
            State(Arc::clone(&state)),
            Extension(AuthRole::Admin),
        )
        .await
        .unwrap();
        assert_eq!(removed["removed"], true);
        assert_eq!(removed["branch_deleted"], false);

        state.modules.shutdown_all(&state).await;
    }
}
