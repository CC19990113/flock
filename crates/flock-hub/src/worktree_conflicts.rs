//! Registry-only, local conflict previews. No sidecar inspection, last-use
//! updates or Git status calls on this read path.
use crate::{HubState, auth::AuthRole};
use axum::{
    Json,
    extract::{Extension, RawQuery, State, rejection::JsonRejection},
    http::StatusCode,
};
use flock_core::{ModuleId, WorktreeRecord};
use flock_store::FlockStore;
use flock_worktree::conflicts::{
    ConflictLimits, ConflictReport, ConflictWorktree, UnknownReason, analyze_conflicts,
};
use serde::Deserialize;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::Semaphore;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ids {
    left_id: String,
    right_id: String,
}

fn validate(
    role: AuthRole,
    query: Option<String>,
    body: Result<Json<Ids>, JsonRejection>,
) -> Result<Ids, StatusCode> {
    if !matches!(role, AuthRole::Admin | AuthRole::Peer) {
        return Err(StatusCode::FORBIDDEN);
    }
    // Suppress deserializer messages, including attacker-supplied field names.
    let Json(ids) = body.map_err(|_| StatusCode::BAD_REQUEST)?;
    if query.is_some()
        || ids.left_id == ids.right_id
        || [&ids.left_id, &ids.right_id].iter().any(|id| {
            id.is_empty()
                || id.trim() != id.as_str()
                || id.chars().any(char::is_control)
                || id.contains(['/', '\\', ':'])
                || matches!(id.as_str(), "." | "..")
        })
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(ids)
}

static SLOTS: Semaphore = Semaphore::const_new(2);
type Preview = Result<ConflictReport, StatusCode>;

pub(crate) async fn route(
    State(state): State<Arc<HubState>>,
    Extension(role): Extension<AuthRole>,
    RawQuery(query): RawQuery,
    body: Result<Json<Ids>, JsonRejection>,
) -> Result<Json<ConflictReport>, StatusCode> {
    let ids = validate(role, query, body)?;
    // The in-process scanner needs only the module policy. Endpoint health
    // checks can stop a sidecar and have no place on this read path.
    if !state.modules.is_module_enabled(ModuleId::Worktree).await {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    limited(move || {
        let _guard = state
            .worktree_gate
            .try_read()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        scan(&state.store, ids)
    })
    .await
    .map(Json)
}

async fn limited(task: impl FnOnce() -> Preview + Send + 'static) -> Preview {
    run_bounded(&SLOTS, Duration::from_secs(7), task).await
}

async fn run_bounded(
    slots: &'static Semaphore,
    timeout: Duration,
    task: impl FnOnce() -> Preview + Send + 'static,
) -> Preview {
    let permit = slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    // A timed-out or disconnected caller must not release a running job's slot.
    let mut worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        task()
    });
    match tokio::time::timeout(timeout, &mut worker).await {
        Ok(result) => result.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        Err(_) => {
            // Cancel a queued task. A running blocking task retains its permit.
            worker.abort();
            Err(StatusCode::GATEWAY_TIMEOUT)
        }
    }
}

fn scan(store: &FlockStore, ids: Ids) -> Preview {
    let lookup = |id: &str| {
        store
            .get_worktree(id)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .ok_or(StatusCode::NOT_FOUND)
    };
    let left = lookup(&ids.left_id)?;
    let right = lookup(&ids.right_id)?;
    if left.repo_root != right.repo_root || left.path == right.path {
        return Err(StatusCode::CONFLICT);
    }
    let checked = |row: &WorktreeRecord| checkout(row).ok_or(StatusCode::CONFLICT);
    let a = checked(&left)?;
    let b = checked(&right)?;
    let report = analyze_conflicts(&a, &b, ConflictLimits::default());
    if report.incomplete == Some(UnknownReason::Timeout) && report.merge_base.is_none() {
        return Err(StatusCode::GATEWAY_TIMEOUT);
    }
    if report.incomplete == Some(UnknownReason::InvalidCheckout)
        || report.left.head_oid.is_none()
        || report.right.head_oid.is_none()
        || checked(&lookup(&ids.left_id)?)? != a
        || checked(&lookup(&ids.right_id)?)? != b
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(report)
}

// Validate the registry's link to the actual Git administration directory.
// inspect_registered also checks dirtiness via Git status, which may run clean
// filters and refresh an index. This endpoint must avoid that code path.
fn checkout(row: &WorktreeRecord) -> Option<ConflictWorktree> {
    let root = local(&row.repo_root)?;
    let path = local(&row.path)?;
    let common = directory(&directory(root)?.join(".git"))?;
    let linked = directory(&common.join("worktrees"))?;
    let dir = directory(path)?;
    let pointer = dir.join(".git");
    let link = read_small(&pointer)?;
    let admin = directory(&resolve(&dir, link.strip_prefix("gitdir: ")?)?)?;
    if admin.parent()? != linked || admin.join("locked").try_exists().ok()? {
        return None;
    }
    let back = resolve(&admin, &read_small(&admin.join("gitdir"))?)?;
    let owner = resolve(&admin, &read_small(&admin.join("commondir"))?)?;
    if back.canonicalize().ok()? != pointer || owner.canonicalize().ok()? != common {
        return None;
    }
    let info: flock_worktree::WorktreeInfo =
        serde_json::from_str(&read_small(&admin.join("flock-worktree.json"))?).ok()?;
    if info.managed_id.as_deref() != Some(&row.id)
        || info.name != row.name
        || info.branch != row.branch
        || info.path != path
        || info.repo_root != root
    {
        return None;
    }
    Some(ConflictWorktree {
        worktree_id: row.id.clone(),
        room_id: row.room_id.clone(),
        branch: row.branch.clone(),
        path: dir,
    })
}

fn local(raw: &str) -> Option<&Path> {
    let path = Path::new(raw);
    (path.is_absolute() && !raw.starts_with("//") && !raw.starts_with(r"\")).then_some(path)
}

fn resolve(parent: &Path, raw: &str) -> Option<PathBuf> {
    let value = raw.strip_suffix('\n').unwrap_or(raw);
    let value = value.strip_suffix('\r').unwrap_or(value);
    let path = Path::new(value);
    if path.is_absolute() {
        Some(local(value)?.to_owned())
    } else if !path.has_root() && !value.is_empty() {
        Some(parent.join(path))
    } else {
        None
    }
}

fn directory(path: &Path) -> Option<PathBuf> {
    if !path.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    path.canonicalize().ok()
}

fn read_small(path: &Path) -> Option<String> {
    const MAX: u64 = 256 * 1024;
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX {
        return None;
    }
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(MAX + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= MAX as usize).then_some(text)
}

#[cfg(test)]
mod tests;
