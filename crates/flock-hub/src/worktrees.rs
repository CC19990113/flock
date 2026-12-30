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
use futures_util::{
    FutureExt, StreamExt,
    future::{BoxFuture, WeakShared},
    stream,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path as FsPath, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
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
    #[serde(default)]
    pub head_oid: Option<String>,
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
    Changed(String),
    Flock(FlockError),
}

impl SidecarCallError {
    pub(crate) fn into_flock(self) -> FlockError {
        match self {
            Self::Dirty(msg) | Self::Unmerged(msg) | Self::Changed(msg) => {
                FlockError::InvalidRequest(msg)
            }
            Self::Flock(err) => err,
        }
    }
}

fn map_sidecar_error(status: StatusCode, body: &[u8]) -> SidecarCallError {
    if let Ok(parsed) = serde_json::from_slice::<SidecarErrorBody>(body) {
        return match parsed.kind.as_str() {
            "changed" => SidecarCallError::Changed(parsed.error),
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

fn inspect_request(record: &WorktreeRecord, summary: bool) -> Value {
    json!({
        "path":record.path, "base_ref":record.base_ref,
        "summary":summary, "expected_managed_id":record.id,
        "expected_repo_root":record.repo_root, "expected_branch":record.branch,
    })
}

async fn inspect_checkout(
    state: &Arc<HubState>,
    record: &WorktreeRecord,
    summary: bool,
) -> std::result::Result<SidecarWorktreeInspect, SidecarCallError> {
    inspect_with_request(state, record, &inspect_request(record, summary)).await
}

async fn inspect_with_request(
    state: &Arc<HubState>,
    record: &WorktreeRecord,
    request: &Value,
) -> std::result::Result<SidecarWorktreeInspect, SidecarCallError> {
    let inspect: SidecarWorktreeInspect =
        sidecar_post_raw(state, "/worktrees/inspect", request).await?;
    if inspect.exists
        && (inspect.current_branch.as_ref() != Some(&record.branch)
            || inspect.head_oid.as_deref().is_none_or(str::is_empty))
    {
        return Err(SidecarCallError::Changed(
            "worktree branch or HEAD changed".into(),
        ));
    }
    Ok(inspect)
}

async fn remove_at_head(
    state: &Arc<HubState>,
    record: &WorktreeRecord,
    head: &str,
    force: bool,
    keep_branch: bool,
) -> std::result::Result<SidecarWorktreeRemoveResult, SidecarCallError> {
    let result: SidecarWorktreeRemoveResult = sidecar_post_raw(
        state,
        "/worktrees/remove",
        &json!({
            "path":record.path, "expected_repo_root":record.repo_root,
            "expected_branch":record.branch, "expected_head_oid":head,
            "expected_managed_id":record.id,
            "force":force, "keep_branch":keep_branch,
        }),
    )
    .await?;
    if !result.removed
        || result.path != record.path
        || result.branch.as_ref().is_some_and(|b| b != &record.branch)
    {
        return Err(SidecarCallError::Changed(
            "sidecar did not remove the registered checkout".into(),
        ));
    }
    Ok(result)
}

fn record_from_sidecar_info(id: String, info: SidecarWorktreeInfo) -> WorktreeRecord {
    let trim_opt = |s: Option<String>| s.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    WorktreeRecord {
        id,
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
    create_for_member(state, req, None).await
}

pub(crate) async fn create_for_member(
    state: &Arc<HubState>,
    req: CreateWorktreeRequest,
    peer_id: Option<String>,
) -> Result<WorktreeStatusView> {
    let _member_guard = if peer_id.is_some() {
        Some(state.worktree_gate.read().await)
    } else {
        None
    };
    if let Some(peer) = &peer_id {
        let room = req
            .room_id
            .as_deref()
            .ok_or_else(|| FlockError::InvalidRequest("room_id required with peer_id".into()))?;
        if !state
            .store
            .get_room(room)?
            .is_some_and(|r| r.members.contains(peer))
        {
            return Err(FlockError::InvalidRequest(
                "peer_id must identify a member of room_id".into(),
            ));
        }
    }
    let root = normalize_repo_filter(Some(&req.repo_root))?.expect("required repo_root");
    if state
        .store
        .get_worktree_by_repo_and_name(&root, &req.name)?
        .is_some()
    {
        return Err(FlockError::InvalidRequest(format!(
            "worktree '{}' already registered in this repository",
            req.name
        )));
    }
    let id = format!("wt-{}", uuid::Uuid::new_v4());
    let mut payload =
        serde_json::to_value(&req).map_err(|err| FlockError::Internal(err.to_string()))?;
    payload["managed_id"] = json!(id);
    let info: SidecarWorktreeInfo = sidecar_post_raw(state, "/worktrees/create", &payload)
        .await
        .map_err(SidecarCallError::into_flock)?;
    let mut head = info.head_oid.clone();
    let record = record_from_sidecar_info(id, info);
    let registered = async {
        let inspect = inspect_checkout(state, &record, true)
            .await
            .map_err(SidecarCallError::into_flock)?;
        let view = status_view(record.clone(), inspect);
        if !view.exists
            || view.current_branch.as_ref() != Some(&record.branch)
            || view.head_oid.is_none()
            || head
                .as_ref()
                .is_some_and(|oid| Some(oid) != view.head_oid.as_ref())
        {
            return Err(FlockError::InvalidRequest(
                "created worktree changed before registration".into(),
            ));
        }
        head = view.head_oid.clone();
        state
            .store
            .upsert_worktree_for_peer(&record, peer_id.as_deref())?;
        Ok(view)
    }
    .await;
    match registered {
        Ok(view) => Ok(view),
        Err(err) => {
            let Some(oid) = head else {
                return Err(FlockError::Internal(format!(
                    "{err}. Cannot safely roll back without the original HEAD"
                )));
            };
            match remove_at_head(state, &record, &oid, false, false).await {
                Ok(_) => Err(err),
                Err(cleanup) => Err(FlockError::Internal(format!(
                    "worktree registration failed: {err}. Cleanup failed: {}",
                    cleanup.into_flock()
                ))),
            }
        }
    }
}

pub(crate) async fn rollback_creation(
    state: &Arc<HubState>,
    record: &WorktreeRecord,
    original_head: &str,
) -> Result<()> {
    remove_at_head(state, record, original_head, false, false)
        .await
        .map_err(SidecarCallError::into_flock)?;
    state.store.delete_worktree(&record.id)?;
    Ok(())
}

pub(crate) async fn linked_record(state: &Arc<HubState>, id: &str) -> Result<WorktreeRecord> {
    let record = state
        .store
        .get_worktree(id)?
        .ok_or_else(|| FlockError::NotFound(format!("unknown worktree '{id}'")))?;
    let view = inspect_checkout(state, &record, true)
        .await
        .map_err(SidecarCallError::into_flock)?;
    if !view.exists {
        return Err(FlockError::NotFound(format!("missing worktree '{id}'")));
    }
    Ok(record)
}

pub(crate) fn normalize_repo_filter(raw: Option<&str>) -> Result<Option<String>> {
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

#[derive(Deserialize)]
pub struct CreateWorktreeBody {
    #[serde(flatten)]
    pub request: CreateWorktreeRequest,
    pub peer_id: Option<String>,
}

pub async fn create_worktree_route(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Json(CreateWorktreeBody {
        request: req,
        peer_id,
    }): Json<CreateWorktreeBody>,
) -> ApiResult<WorktreeStatusView> {
    require_local_worktree_role(role)?;
    if req.repo_root.trim().is_empty() {
        return Err(HubHttpError(FlockError::InvalidRequest(
            "repo_root cannot be empty".to_string(),
        )));
    }
    Ok(Json(create_for_member(&state, req, peer_id).await?))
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
    Ok(Json(merge_record(&state, record, req).await?))
}

pub(crate) async fn merge_record(
    state: &Arc<HubState>,
    record: WorktreeRecord,
    req: WorktreeMergeRequest,
) -> Result<WorktreeMergeResult> {
    let _guard = state.worktree_gate.write().await;
    if req
        .into_branch
        .as_deref()
        .is_some_and(|name| name.trim().is_empty())
    {
        return Err(FlockError::InvalidRequest(
            "merge target cannot be empty".into(),
        ));
    }
    let merged: SidecarWorktreeMergeResult = sidecar_post_raw(
        state,
        "/worktrees/merge",
        &json!({
            "path": record.path, "expected_repo_root": record.repo_root,
            "expected_branch": record.branch, "expected_managed_id": record.id,
            // Older sidecars require a target string. New ones can resolve the
            // recorded local merge target independently of the starting ref.
            "use_default_target": req.into_branch.is_none(),
            "target_branch": req.into_branch.as_deref().unwrap_or(&record.base_ref),
            "strategy": if req.ff_only { "ff" } else { "merge" },
        }),
    )
    .await
    .map_err(SidecarCallError::into_flock)?;
    state.store.touch_worktree(&record.id, now_unix_ms())?;
    Ok(WorktreeMergeResult {
        id: record.id,
        merged: merged.merged,
        into_branch: merged.into_branch,
        head_oid: merged.head_oid,
        message: merged.message,
    })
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
    match remove_registered(&state, &record, q.force, q.keep_branch).await {
        Ok(result) => Ok(Json(result)),
        Err(SidecarCallError::Flock(err)) => Err(http_error_response(err)),
        Err(err) => {
            let is_dirty = matches!(&err, SidecarCallError::Dirty(_));
            let is_unmerged = matches!(&err, SidecarCallError::Unmerged(_));
            let (dirty, is_merged) = match inspect_record_status(&state, record).await {
                Ok(view) => (view.dirty, view.is_merged),
                Err(_) => (is_dirty, !is_unmerged),
            };
            Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "error":err.into_flock().to_string(), "dirty":dirty, "is_merged":is_merged,
                })),
            )
                .into_response())
        }
    }
}

pub(crate) async fn remove_registered(
    state: &Arc<HubState>,
    record: &WorktreeRecord,
    force: bool,
    keep_branch: bool,
) -> std::result::Result<Value, SidecarCallError> {
    let _guard = state.worktree_gate.write().await;
    if !force
        && let Some(reason) = state
            .store
            .worktree_in_use(record)
            .map_err(SidecarCallError::Flock)?
    {
        return Err(SidecarCallError::Flock(FlockError::InvalidRequest(
            format!("worktree in use: {reason}"),
        )));
    }
    let root = PathBuf::from(&record.repo_root);
    if force && parent_repo_missing(&root) && FsPath::new(&record.path).symlink_metadata().is_ok() {
        // A gitfile alone cannot establish ownership after losing the parent.
        state
            .store
            .delete_worktree(&record.id)
            .map_err(SidecarCallError::Flock)?;
        return Ok(json!({
            "removed":false, "record_removed":true, "id":record.id, "path":record.path,
            "branch":record.branch, "branch_deleted":false,
        }));
    }
    let inspect = inspect_checkout(state, record, true).await?;
    let branch_deleted = if inspect.exists {
        remove_at_head(
            state,
            record,
            inspect.head_oid.as_deref().expect("checked HEAD"),
            force,
            keep_branch,
        )
        .await?
        .branch_deleted
    } else if force {
        if !parent_repo_missing(&root) {
            let _ = tokio::task::spawn_blocking(move || prune_git_worktree(&root)).await;
        }
        false
    } else {
        return Err(SidecarCallError::Flock(FlockError::NotFound(
            "worktree path does not exist; pass force=true to remove the stale record".into(),
        )));
    };
    state
        .store
        .delete_worktree(&record.id)
        .map_err(SidecarCallError::Flock)?;
    Ok(json!({
        "removed":true, "id":record.id, "path":record.path,
        "branch":record.branch, "branch_deleted":branch_deleted,
    }))
}

pub async fn gc_worktrees_route(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    Json(req): Json<WorktreeGcRequest>,
) -> ApiResult<WorktreeGcResult> {
    require_local_worktree_role(role)?;
    state.modules.require_endpoint(ModuleId::Worktree).await?;
    Ok(Json(gc_registered(&state, req).await?))
}

pub(crate) async fn gc_registered(
    state: &Arc<HubState>,
    req: WorktreeGcRequest,
) -> Result<WorktreeGcResult> {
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

    for candidate in records {
        let _guard = state.worktree_gate.write().await;
        let Some(record) = state.store.get_worktree(&candidate.id)? else {
            continue;
        };
        if let Some(reason) = state.store.worktree_in_use(&record)? {
            result.skipped.push(WorktreeGcSkipped {
                id: record.id,
                path: record.path,
                reason: reason.into(),
            });
            continue;
        }
        let view = match inspect_checkout(state, &record, true).await {
            Ok(view) => view,
            Err(err) => {
                result.skipped.push(WorktreeGcSkipped {
                    id: record.id,
                    path: record.path,
                    reason: format!("inspection failed: {}", err.into_flock()),
                });
                continue;
            }
        };
        let ttl = req.ttl_secs.or(record.ttl_secs);
        let expired = now >= record.created_at
            && now.saturating_sub(record.created_at) as u64 >= ttl.unwrap_or(24 * 3600);
        let reason = if !view.exists {
            None
        } else if view.dirty {
            Some("dirty")
        } else if !view.is_merged && (req.merged_only || ttl.is_none()) {
            Some("unmerged")
        } else if !view.is_merged && !expired {
            Some("unmerged and not expired")
        } else if !expired {
            Some("ttl not expired")
        } else {
            None
        };
        if let Some(reason) = reason {
            result.skipped.push(WorktreeGcSkipped {
                id: record.id,
                path: record.path,
                reason: reason.into(),
            });
            continue;
        }
        if !req.dry_run {
            if view.exists
                && let Err(err) = remove_at_head(
                    state,
                    &record,
                    view.head_oid.as_deref().expect("checked HEAD"),
                    false,
                    !view.is_merged,
                )
                .await
            {
                result.skipped.push(WorktreeGcSkipped {
                    id: record.id,
                    path: record.path,
                    reason: format!("remove failed: {}", err.into_flock()),
                });
                continue;
            }
            state.store.delete_worktree(&record.id)?;
            if !parent_repo_missing(FsPath::new(&record.repo_root)) {
                repos_to_prune.insert(record.repo_root);
            }
        }
        result.removed.push(record.id);
        if matches!(record.cow_backend, WorktreeCowBackend::FallbackCopy) {
            result.freed_estimated_bytes = result
                .freed_estimated_bytes
                .saturating_add(view.disk.physical_bytes);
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
    Ok(result)
}

fn parent_repo_missing(repo_root: &FsPath) -> bool {
    matches!(repo_root.join(".git").try_exists(), Ok(false))
}

fn stale_missing_status_view(record: WorktreeRecord) -> WorktreeStatusView {
    status_view(record, SidecarWorktreeInspect::default())
}

pub(crate) async fn inspect_record_status(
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
    match inspect_checkout(state, &record, false).await {
        Ok(inspect) => Ok(status_view(record, inspect)),
        Err(_) if parent_repo_missing(&repo_root) => Ok(stale_missing_status_view(record)),
        Err(err) => Err(err.into_flock()),
    }
}

// Only list readers may share a pending check. Key by the full sidecar
// request so a different checkout identity or merge base gets a fresh check.
type ListCheck = BoxFuture<'static, SidecarWorktreeInspect>;

#[derive(Default)]
pub(crate) struct ListInspections {
    pending: Mutex<HashMap<Value, WeakShared<ListCheck>>>,
}

struct PendingInspection<'a> {
    checks: &'a ListInspections,
    request: &'a Value,
}

impl Drop for PendingInspection<'_> {
    fn drop(&mut self) {
        let mut pending = self
            .checks
            .pending
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        // An older reader must not remove a newer check for the same key.
        if pending
            .get(self.request)
            .and_then(WeakShared::upgrade)
            .is_none()
        {
            pending.remove(self.request);
        }
    }
}

impl ListInspections {
    async fn run(
        &self,
        request: &Value,
        check: impl Future<Output = SidecarWorktreeInspect> + Send + 'static,
    ) -> SidecarWorktreeInspect {
        // Each reader drives the same sidecar request. Dropping the first
        // reader leaves it alive until the last reader also leaves.
        let _guard = PendingInspection {
            checks: self,
            request,
        };
        let shared = {
            let mut pending = self.pending.lock().unwrap_or_else(|err| err.into_inner());
            match pending.get(request).and_then(WeakShared::upgrade) {
                // A completed result may still be waiting for a slow reader.
                Some(active) if active.peek().is_none() => active,
                _ => {
                    let shared = check.boxed().shared();
                    pending.insert(request.clone(), shared.downgrade().unwrap());
                    shared
                }
            }
        };
        shared.await
    }
}

pub(crate) async fn inspect_records(
    state: &Arc<HubState>,
    records: Vec<WorktreeRecord>,
) -> Result<Vec<WorktreeStatusView>> {
    let checks = records.into_iter().map(|record| {
        let state = Arc::clone(state);
        async move {
            let request = inspect_request(&record, true);
            let check = inspect_list_checkout(Arc::clone(&state), record.clone(), request.clone());
            let inspect = state.worktree_list_inspections.run(&request, check).await;
            status_view(record, inspect)
        }
    });
    Ok(collect_inspections(checks).await)
}

async fn inspect_list_checkout(
    state: Arc<HubState>,
    record: WorktreeRecord,
    request: Value,
) -> SidecarWorktreeInspect {
    match inspect_with_request(&state, &record, &request).await {
        Ok(inspect) => inspect,
        Err(err) => {
            tracing::warn!(
                worktree_id = %record.id,
                path = %record.path,
                error = %err.into_flock(),
                "failed to inspect worktree, treating it as missing"
            );
            SidecarWorktreeInspect::default()
        }
    }
}

async fn collect_inspections<T>(checks: impl Iterator<Item = impl Future<Output = T>>) -> Vec<T> {
    // Bound Git subprocesses per list. Refill a slot as soon as any check
    // finishes, even if an earlier checkout is slow, then restore store order.
    const MAX_IN_FLIGHT: usize = 4;
    let mut views = stream::iter(checks.enumerate())
        .map(|(index, check)| async move { (index, check.await) })
        .buffer_unordered(MAX_IN_FLIGHT)
        .collect::<Vec<_>>()
        .await;
    views.sort_unstable_by_key(|(index, _)| *index);
    views.into_iter().map(|(_, view)| view).collect()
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

    #[tokio::test]
    async fn list_shares_only_overlapping_checks_with_identical_guards() {
        let checks = ListInspections::default();
        let request = json!({"path":"checkout", "expected_branch":"topic"});
        let changed = json!({"path":"checkout", "expected_branch":"other"});
        let (release, wait) = tokio::sync::oneshot::channel();
        let mut first = std::pin::pin!(checks.run(&request, async {
            wait.await.unwrap();
            SidecarWorktreeInspect {
                exists: true,
                ..Default::default()
            }
        }));
        assert!(futures_util::poll!(&mut first).is_pending());
        let missing = || async { SidecarWorktreeInspect::default() };
        let mut same = std::pin::pin!(checks.run(&request, missing()));
        assert!(futures_util::poll!(&mut same).is_pending());
        let mut other = std::pin::pin!(checks.run(&changed, missing()));
        assert!(futures_util::poll!(&mut other).is_ready());

        release.send(()).unwrap();
        assert!(first.await.exists);
        // A later refresh must see fresh state even before the waiter wakes.
        let (release, wait) = tokio::sync::oneshot::channel();
        let mut fresh = std::pin::pin!(checks.run(&request, async {
            wait.await.unwrap();
            SidecarWorktreeInspect::default()
        }));
        assert!(futures_util::poll!(&mut fresh).is_pending());
        assert!(same.await.exists);
        // The slow reader finishing must leave the new check registered.
        let mut joined = std::pin::pin!(checks.run(&request, missing()));
        assert!(futures_util::poll!(&mut joined).is_pending());
        release.send(()).unwrap();
        assert!(!fresh.await.exists);
        assert!(!joined.await.exists);
    }

    #[tokio::test]
    async fn list_drops_an_abandoned_check_and_refreshes_after_all_readers_cancel() {
        let checks = ListInspections::default();
        let request = json!({"path":"checkout"});
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let mut first = Box::pin(checks.run(&request, async {
            wait.await.unwrap();
            SidecarWorktreeInspect::default()
        }));
        assert!(futures_util::poll!(&mut first).is_pending());
        let mut second = Box::pin(checks.run(&request, std::future::pending()));
        assert!(futures_util::poll!(&mut second).is_pending());
        drop(second);
        assert!(!release.is_closed());
        drop(first);
        assert!(release.is_closed());

        let mut fresh =
            std::pin::pin!(checks.run(&request, async { SidecarWorktreeInspect::default() }));
        assert!(futures_util::poll!(&mut fresh).is_ready());
    }

    #[tokio::test]
    async fn list_waiter_continues_the_in_flight_check_when_the_first_reader_is_cancelled() {
        let checks = ListInspections::default();
        let request = json!({"path":"checkout"});
        let (release, wait) = tokio::sync::oneshot::channel();
        let mut first = Box::pin(checks.run(&request, async {
            wait.await.unwrap();
            SidecarWorktreeInspect {
                exists: true,
                dirty: true,
                ..Default::default()
            }
        }));
        assert!(futures_util::poll!(&mut first).is_pending());
        let mut next = std::pin::pin!(checks.run(&request, async {
            panic!("a waiting reader started a duplicate inspection")
        }));
        assert!(futures_util::poll!(&mut next).is_pending());
        drop(first);
        assert!(futures_util::poll!(&mut next).is_pending());
        release.send(()).unwrap();
        let view = futures_util::poll!(&mut next);
        assert!(matches!(view, std::task::Poll::Ready(v) if v.exists && v.dirty));
    }

    #[tokio::test]
    async fn list_bounds_in_flight_checks_and_restores_input_order() {
        use std::cell::Cell;
        use tokio::sync::Semaphore;

        let started = &Cell::new(0);
        let first = &Semaphore::new(0);
        let others = &Semaphore::new(0);
        let checks = (0..9).map(|i| async move {
            started.set(started.get() + 1);
            let gate = if i == 0 { first } else { others };
            gate.acquire().await.unwrap().forget();
            i
        });
        let mut list = std::pin::pin!(collect_inspections(checks));
        assert!(futures_util::poll!(&mut list).is_pending());
        assert_eq!(started.get(), 4);

        // A stalled first checkout must not block later batches.
        others.add_permits(8);
        assert!(futures_util::poll!(&mut list).is_pending());
        assert_eq!(started.get(), 9);
        first.add_permits(1);
        assert_eq!(list.await, (0..9).collect::<Vec<_>>());
    }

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
            Json(CreateWorktreeBody {
                peer_id: None,
                request: CreateWorktreeRequest {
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
                },
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.into_response().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );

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
        std::fs::create_dir(dir.path().join(".git")).unwrap();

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
                "created_at": 1700000000, "head_oid": "abc123",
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
            Json(CreateWorktreeBody {
                peer_id: None,
                request: CreateWorktreeRequest {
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
                },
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
