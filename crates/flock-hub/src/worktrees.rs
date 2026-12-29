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
    CreateWorktreeRequest, FlockError, Result, WorktreeArtifactMode, WorktreeArtifactRecord,
    WorktreeCowBackend, WorktreeGcRequest, WorktreeGcResult, WorktreeGcSkipped,
    WorktreeMergeRequest, WorktreeMergeResult, WorktreeRecord, WorktreeStatusView, now_unix_ms,
    now_unix_secs, strip_windows_verbatim_prefix,
};
use flock_worktree::{
    CreateWorktreeRequest as EngineCreateWorktreeRequest,
    WorktreeArtifactMode as EngineArtifactMode, WorktreeCowBackend as EngineCowBackend,
    WorktreeError, WorktreeInspect, WorktreeRemoveResult, create_worktree, inspect_worktree,
    merge_worktree, remove_worktree,
};
use serde::Deserialize;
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

pub fn worktree_error_to_flock(err: WorktreeError) -> FlockError {
    match err {
        WorktreeError::InvalidName(_)
        | WorktreeError::Dirty(_)
        | WorktreeError::Unmerged(_)
        | WorktreeError::Config(_) => FlockError::InvalidRequest(err.to_string()),
        WorktreeError::InvalidPath(path) => {
            FlockError::InvalidRequest(format!("invalid worktree path {path:?}"))
        }
        WorktreeError::InvalidRef(reference) => {
            FlockError::InvalidRequest(format!("invalid worktree ref {reference:?}"))
        }
        WorktreeError::NotLinked(_) => FlockError::NotFound(err.to_string()),
        WorktreeError::Io(ref e) if e.kind() == std::io::ErrorKind::NotFound => {
            FlockError::NotFound(err.to_string())
        }
        WorktreeError::Io(err) => FlockError::Io(err),
        WorktreeError::Git { ref command, .. }
            if matches!(command.as_str(), "merge" | "check-ref-format" | "rev-parse") =>
        {
            FlockError::InvalidRequest(err.to_string())
        }
        WorktreeError::Git { .. } | WorktreeError::Metadata(_) | WorktreeError::Cleanup { .. } => {
            FlockError::Internal(err.to_string())
        }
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
    let engine_req = EngineCreateWorktreeRequest {
        repo_root: PathBuf::from(&req.repo_root),
        name: req.name.clone(),
        branch: req.branch.clone(),
        base_ref: req.base_ref.clone(),
        path: req.path.clone().map(PathBuf::from),
        sparse_paths: req.sparse_paths.clone(),
        artifact_mode: req.artifact_mode.map(engine_artifact_mode),
        no_artifacts: req.no_artifacts,
        ttl_secs: req.ttl_secs,
        room_id: req.room_id.clone(),
        goal_id: req.goal_id.clone(),
        session_id: req.session_id.clone(),
    };
    let info = run_engine(move || create_worktree(engine_req)).await?;
    let record = WorktreeRecord {
        id: format!("wt-{}", uuid::Uuid::new_v4()),
        repo_root: info.repo_root.to_string_lossy().into_owned(),
        name: info.name.clone(),
        path: info.path.to_string_lossy().into_owned(),
        branch: info.branch.clone(),
        base_ref: info.base_ref.clone(),
        cow_backend: core_cow_backend(info.cow_backend),
        sparse_paths: info.sparse_paths.clone(),
        artifacts: info.artifacts.iter().map(core_artifact_record).collect(),
        room_id: info.room_id.clone(),
        goal_id: info.goal_id.clone(),
        session_id: info.session_id.clone(),
        ttl_secs: info.ttl_secs,
        created_at: info.created_at.min(i64::MAX as u64) as i64,
        last_used_at: now_unix_ms(),
    };

    if let Err(err) = state.store.upsert_worktree(&record) {
        let cleanup_path = info.path.clone();
        let cleanup = run_engine(move || remove_worktree(cleanup_path, true, false)).await;
        return match cleanup {
            Ok(_) => Err(err),
            Err(cleanup_err) => Err(FlockError::Internal(format!(
                "failed to persist worktree record: {err}; cleanup failed: {cleanup_err}"
            ))),
        };
    }

    let inspect_record = record.clone();
    match inspect_record_status(inspect_record).await {
        Ok(view) => Ok(view),
        Err(err) => {
            let _ = state.store.delete_worktree(&record.id);
            let cleanup_path = PathBuf::from(&record.path);
            let cleanup = run_engine(move || remove_worktree(cleanup_path, true, false)).await;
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
    let repo_filter = normalize_repo_filter(q.repo_root.as_deref())?;
    let records = state.store.list_worktrees(
        repo_filter.as_deref(),
        q.room_id.as_deref(),
        q.goal_id.as_deref(),
    )?;
    let views = inspect_records(records).await?;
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
    let record = resolve_worktree_record(&state, &id_or_name, q.repo_root.as_deref()).await?;
    let mut view = inspect_record_status(record).await?;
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
    let record = resolve_worktree_record(&state, &id_or_name, q.repo_root.as_deref()).await?;
    let into_branch = req.into_branch.unwrap_or(record.base_ref);
    if into_branch.trim().is_empty() {
        return Err(HubHttpError(FlockError::InvalidRequest(
            "merge target cannot be empty".to_string(),
        )));
    }
    let merged = run_engine(move || merge_worktree(record.path, &into_branch, req.ff_only)).await?;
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
    let record = resolve_worktree_record(&state, &id_or_name, q.repo_root.as_deref())
        .await
        .map_err(http_error_response)?;
    let path = PathBuf::from(&record.path);
    let repo_root = PathBuf::from(&record.repo_root);
    let force = q.force;
    let keep_branch = q.keep_branch;
    let outcome = tokio::task::spawn_blocking(move || {
        if !path.try_exists()? {
            if force {
                let _ = prune_git_worktree(&repo_root);
                return Ok(RemoveOutcome::Missing);
            }
            return Ok(RemoveOutcome::MissingNotForced);
        }
        match remove_worktree(&path, force, keep_branch) {
            Ok(removal) => Ok(RemoveOutcome::Removed(removal)),
            Err(_) if force && parent_repo_missing(&repo_root) => {
                if path.join(".git").is_file() {
                    let _ = std::fs::remove_dir_all(&path);
                }
                Ok(RemoveOutcome::Missing)
            }
            Err(err) => Err(err),
        }
    })
    .await
    .map_err(|err| {
        http_error_response(FlockError::Internal(format!(
            "delete worktree task failed: {err}"
        )))
    })?;

    let removal = match outcome {
        Ok(RemoveOutcome::Removed(removal)) => removal,
        Ok(RemoveOutcome::Missing) => WorktreeRemoveResult {
            removed: true,
            path: PathBuf::from(&record.path),
            branch: Some(record.branch.clone()),
            branch_deleted: false,
        },
        Ok(RemoveOutcome::MissingNotForced) => {
            return Err(http_error_response(FlockError::NotFound(
                "worktree path does not exist; pass force=true to remove the stale record"
                    .to_string(),
            )));
        }
        Err(err @ (WorktreeError::Dirty(_) | WorktreeError::Unmerged(_))) => {
            let (dirty, is_merged) = match inspect_record_status(record.clone()).await {
                Ok(view) => (view.dirty, view.is_merged),
                Err(_) => (
                    matches!(&err, WorktreeError::Dirty(_)),
                    !matches!(&err, WorktreeError::Unmerged(_)),
                ),
            };
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "error": err.to_string(),
                    "dirty": dirty,
                    "is_merged": is_merged,
                })),
            )
                .into_response());
        }
        Err(err) => return Err(http_error_response(worktree_error_to_flock(err))),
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
        let view = match inspect_record_status(record.clone()).await {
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
        // Both values are Unix seconds. `record.created_at` comes from `now_unix_secs()`.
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

        let path = PathBuf::from(&record.path);
        let keep_branch = !view.is_merged;
        match run_engine(move || remove_worktree(path, false, keep_branch)).await {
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

#[derive(Debug)]
enum RemoveOutcome {
    Removed(WorktreeRemoveResult),
    Missing,
    MissingNotForced,
}

fn engine_artifact_mode(mode: WorktreeArtifactMode) -> EngineArtifactMode {
    match mode {
        WorktreeArtifactMode::Cow => EngineArtifactMode::Cow,
        WorktreeArtifactMode::Symlink => EngineArtifactMode::Symlink,
        WorktreeArtifactMode::Shared => EngineArtifactMode::Shared,
        WorktreeArtifactMode::Skip => EngineArtifactMode::Skip,
    }
}

fn core_cow_backend(backend: EngineCowBackend) -> WorktreeCowBackend {
    match backend {
        EngineCowBackend::ApfsClonefile => WorktreeCowBackend::ApfsClonefile,
        EngineCowBackend::LinuxReflink => WorktreeCowBackend::LinuxReflink,
        EngineCowBackend::FallbackCopy => WorktreeCowBackend::FallbackCopy,
    }
}

fn core_artifact_record(record: &flock_worktree::WorktreeArtifactRecord) -> WorktreeArtifactRecord {
    WorktreeArtifactRecord {
        rel_path: record.rel_path.clone(),
        mode: match record.mode {
            EngineArtifactMode::Cow => WorktreeArtifactMode::Cow,
            EngineArtifactMode::Symlink => WorktreeArtifactMode::Symlink,
            EngineArtifactMode::Shared => WorktreeArtifactMode::Shared,
            EngineArtifactMode::Skip => WorktreeArtifactMode::Skip,
        },
        logical_bytes: record.logical_bytes,
        physical_bytes: record.physical_bytes,
    }
}

async fn run_engine<T, F>(job: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> std::result::Result<T, WorktreeError> + Send + 'static,
{
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|err| FlockError::Internal(format!("worktree task failed: {err}")))?
        .map_err(worktree_error_to_flock)
}

fn parent_repo_missing(repo_root: &FsPath) -> bool {
    // A missing .git also covers a missing root. Permission errors don't prove either is gone.
    matches!(repo_root.join(".git").try_exists(), Ok(false))
}

fn stale_missing_status_view(record: WorktreeRecord) -> WorktreeStatusView {
    status_view(record, WorktreeInspect::default())
}

async fn inspect_record_status(record: WorktreeRecord) -> Result<WorktreeStatusView> {
    run_engine(move || {
        let repo_root = FsPath::new(&record.repo_root);
        if !repo_root.try_exists()? {
            return Ok(stale_missing_status_view(record));
        }
        match inspect_worktree(&record.path, Some(record.base_ref.as_str())) {
            Ok(inspect) => Ok(status_view(record, inspect)),
            Err(_) if parent_repo_missing(repo_root) => Ok(stale_missing_status_view(record)),
            Err(err) => Err(err),
        }
    })
    .await
}

async fn inspect_records(records: Vec<WorktreeRecord>) -> Result<Vec<WorktreeStatusView>> {
    run_engine(move || {
        let mut views = Vec::with_capacity(records.len());
        for record in records {
            let view = match inspect_worktree(&record.path, Some(record.base_ref.as_str())) {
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
    })
    .await
}

fn status_view(record: WorktreeRecord, inspect: WorktreeInspect) -> WorktreeStatusView {
    WorktreeStatusView {
        record,
        exists: inspect.exists,
        dirty: inspect.dirty,
        current_branch: inspect.current_branch,
        head_oid: inspect.head_oid,
        is_merged: inspect.is_merged,
        disk: flock_core::WorktreeDiskUsage {
            logical_bytes: inspect.disk.logical_bytes,
            physical_bytes: inspect.disk.physical_bytes,
            estimated_saved_bytes: inspect.disk.estimated_saved_bytes,
        },
    }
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
