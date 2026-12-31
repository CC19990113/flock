use super::{Expectation, FlockStore, Query, Reader, Snapshot, gh, observe, repository};
use crate::{routes::ApiResult, state::HubState};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query as Params, Request, State},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use flock_core::{FlockError, ModuleId, Result, now_unix_ms};
use flock_store::github::{Observation, ReadTicket};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};

pub(super) fn invalid() -> FlockError {
    FlockError::InvalidRequest("Invalid GitHub project or PR selection".into())
}

pub(super) fn roots(store: &FlockStore) -> Result<HashSet<String>> {
    Ok(store
        .list_worktrees(None, None, None)?
        .into_iter()
        .map(|r| r.repo_root)
        .collect())
}

fn parse<T: serde::de::DeserializeOwned>(data: Option<&str>) -> Result<Option<T>> {
    data.map(serde_json::from_str)
        .transpose()
        .map_err(|_| FlockError::Storage("Invalid PR observation".into()))
}

fn notice(row: &Observation, fact: Option<&Snapshot>) -> Option<String> {
    if row.pending {
        return Some("pending".into());
    }
    if let Some(fault) = &row.fault {
        return Some(fault.clone());
    }
    let fact = fact?;
    let reason = match fact.outcome.as_deref() {
        Some(outcome @ ("manual" | "created")) => outcome,
        _ if fact.blockers.iter().any(|r| r == "approval") => "approval",
        _ => fact
            .blockers
            .iter()
            .find(|reason| !matches!(reason.as_str(), "running" | "computing" | "no_checks"))?
            .as_str(),
    };
    // Only age existing reminders. A clean PR should not create a new task.
    if (now_unix_ms() as i64).saturating_sub(row.checked_at) > 300_000 {
        return Some("stale".into());
    }
    Some(reason.into())
}

pub(super) fn reminders(store: &FlockStore, registered: &HashSet<String>) -> Result<Vec<Value>> {
    let mut seen = HashSet::new();
    let mut result = vec![];
    let mut queues = std::collections::HashMap::new();
    for row in store.github_rows(None)? {
        if !registered.contains(&row.root) || !seen.insert((row.repo_id, row.number)) {
            continue;
        }
        let fact: Option<Snapshot> = parse(row.snapshot.as_deref())?;
        let queue = match queues.entry(row.repo_id) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(super::queue::Queue::load(store, row.repo_id)?)
            }
        };
        let repair = queue.repair_notice(row.number);
        let reason = if queue.pending_number() == Some(row.number) {
            Some("manual".into())
        } else if let Some((why, _)) = repair {
            why.map(String::from)
        } else {
            notice(&row, fact.as_ref())
        };
        if let Some(reason) = reason {
            let mut item = json!({"root":row.root,"repo":row.repo,"number":row.number,"reason":reason,"revision":row.revision});
            if let Some((_, attempts)) = repair {
                item["attempts"] = json!(attempts);
            }
            result.push(item);
        }
    }
    Ok(result)
}

pub(super) async fn refresh(
    store: &FlockStore,
    client: &mut impl Reader,
    root: &str,
    repo: &str,
    id: i64,
    number: u32,
    expected: Option<&Expectation>,
) -> Result<Option<&'static str>> {
    let comparison = expected
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| invalid())?;
    let ticket = store.github_begin_comparison(root, id, number, comparison.as_deref())?;
    let (saved, fault) = complete(store, client, repo, id, number, &ticket).await?;
    Ok(if saved { fault } else { Some("superseded") })
}

pub(super) async fn complete(
    store: &FlockStore,
    client: &mut impl Reader,
    repo: &str,
    id: i64,
    number: u32,
    ticket: &ReadTicket,
) -> Result<(bool, Option<&'static str>)> {
    let expectation: Option<Expectation> = parse(ticket.expectation.as_deref())?;
    let previous: Option<Snapshot> = parse(ticket.previous.as_deref())?;
    let result = observe(client, repo, id, number, expectation.as_ref())
        .await
        .and_then(|fact| {
            if let Some(old) = previous.as_ref().filter(|old| old.head == fact.head) {
                for check in &fact.checks {
                    if check.run.is_some()
                        && old
                            .checks
                            .iter()
                            .any(|prior| prior.run == check.run && prior.attempt > check.attempt)
                    {
                        return Err("changed");
                    }
                }
            }
            serde_json::to_string(&fact).map_err(|_| "incomplete")
        });
    let fault = result.as_ref().err().copied();
    let saved = store.github_finish(
        ticket,
        result.as_deref().map_err(|s| *s),
        now_unix_ms() as i64,
    )?;
    Ok((saved, fault))
}

// This pass only runs at startup, once per tracked PR across all projects.
// Interrupted reads come first. Never hold a database lock during a gh call.
pub(super) async fn recover(
    store: &FlockStore,
    client: &mut impl Reader,
    registered: &HashSet<String>,
) -> Result<()> {
    let mut seen = HashSet::new();
    let mut queue = Vec::new();
    // Reserve the pass before the first network wait. Even the last PR is
    // visibly pending, and a later foreground read always takes precedence.
    for row in store.github_rows(None)? {
        if registered.contains(&row.root) && seen.insert((row.repo_id, row.number)) {
            if let Some(ticket) = store.github_begin_recovery(&row)? {
                queue.push((row.root, row.repo, row.repo_id, row.number, ticket));
            }
        }
    }
    let mut halted = false;
    for (root, repo, id, number, ticket) in queue {
        if halted {
            store.github_finish(&ticket, Err("unverified"), now_unix_ms() as i64)?;
            continue;
        }
        if super::queue::Queue::load(store, id)?.pending_number() == Some(number) {
            // Recovery has no writer. Only matching parents can clear a durable claim.
            super::queue::recheck(store, client, &root, &repo, id).await?;
        }
        // A newer window can supersede the result, but a rate limit still applies.
        let (_, fault) = complete(store, client, &repo, id, number, &ticket).await?;
        halted = matches!(fault, Some("limited" | "offline" | "denied"));
    }
    Ok(())
}

pub(crate) async fn start(state: Arc<HubState>) {
    let weak = Arc::downgrade(&state);
    start_with_reader(state, &mut gh::Gh).await;
    loop {
        let Some(state) = weak.upgrade() else { return };
        if !state.is_sleeping()
            && !state.store.is_paused().unwrap_or(true)
            && state.modules.is_module_ready(ModuleId::Worktree).await
            && super::queue::tick(&state, &mut gh::Gh).await.is_err()
        {
            tracing::warn!("GitHub queue check incomplete");
        }
        drop(state);
        tokio::time::sleep(std::time::Duration::from_secs(90)).await;
    }
}

pub(super) async fn start_with_reader(state: Arc<HubState>, client: &mut impl Reader) {
    // Subscribe before probing so a sidecar published during the probe is never missed.
    let starts = state.modules.worktree_starts();
    start_with(
        state,
        starts,
        async |st| st.modules.is_module_ready(ModuleId::Worktree).await,
        client,
    )
    .await;
}

pub(super) async fn start_with(
    state: Arc<HubState>,
    mut starts: tokio::sync::watch::Receiver<()>,
    ready: impl AsyncFn(&HubState) -> bool,
    client: &mut impl Reader,
) {
    // An optional module may stay disabled for the lifetime of this Hub.
    let weak = Arc::downgrade(&state);
    drop(state);
    let state = loop {
        let Some(state) = weak.upgrade() else {
            return;
        };
        if ready(&state).await {
            break state;
        }
        drop(state);
        if starts.changed().await.is_err() {
            return;
        }
    };

    let result = match roots(&state.store) {
        Ok(registered) => recover(&state.store, client, &registered).await,
        Err(error) => Err(error),
    };
    if result.is_err() {
        tracing::warn!("GitHub observation recovery incomplete");
    }
}

pub(crate) fn router(state: &Arc<HubState>) -> Router<Arc<HubState>> {
    routes::<gh::Gh>().route_layer(middleware::from_fn_with_state(
        state.clone(),
        require_worktree,
    ))
}

async fn require_worktree(
    State(state): State<Arc<HubState>>,
    req: Request,
    next: Next,
) -> std::result::Result<Response, crate::error::HubHttpError> {
    state.modules.require_endpoint(ModuleId::Worktree).await?;
    Ok(next.run(req).await)
}

pub(super) fn routes<C: Reader + Default + 'static>() -> Router<Arc<HubState>> {
    Router::new()
        .route(
            "/api/v1/github/inspect",
            post(super::inspect::route::<C>).layer(DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/v1/github/queue",
            post(super::queue::route).layer(DefaultBodyLimit::max(8192)),
        )
        .route("/api/v1/github/project", get(project_route))
        .route("/api/v1/github/reminders", get(reminders_route))
        .route(
            "/api/v1/github/read",
            post(read_route::<C>).layer(DefaultBodyLimit::max(8192)),
        )
}

#[derive(Deserialize)]
pub(crate) struct Project {
    root: String,
}

pub(super) fn board(store: &FlockStore, root: &str) -> Result<Value> {
    let mapping = store.github_mapping(root)?;
    let mut rows = vec![];
    for row in store.github_rows(Some(root))? {
        if mapping.as_ref().map(|(_, id)| *id) != Some(row.repo_id) {
            return Err(invalid());
        }
        let snapshot: Option<Snapshot> = parse(row.snapshot.as_deref())?;
        rows.push(
            json!({"number":row.number,"snapshot":snapshot,"pending":row.pending,"fault":row.fault,
                         "revision":row.revision,"checked_at":row.checked_at}),
        );
    }
    let mut board = json!({"repo":mapping.as_ref().map(|(repo,_)|repo),"rows":rows});
    if let Some((_, id)) = mapping {
        let queue = super::queue::Queue::load(store, id)?;
        if queue.version > 0 {
            board["queue"] = json!(queue);
        }
    }
    Ok(board)
}

async fn project_route(
    State(state): State<Arc<HubState>>,
    Params(q): Params<Project>,
) -> ApiResult<Value> {
    if !roots(&state.store)?.contains(&q.root) {
        return Err(invalid().into());
    }
    Ok(Json(board(&state.store, &q.root)?))
}
async fn reminders_route(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    Ok(Json(
        json!({"items":reminders(&state.store,&roots(&state.store)?)?}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Read {
    root: String,
    repo: String,
    number: Option<u32>,
    state: Option<String>,
    after: Option<String>,
    expected: Option<Expectation>,
}

impl Expectation {
    fn valid(&self) -> bool {
        let sha = |s: &str| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit());
        let branch_name =
            |s: &str| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control);
        match self {
            Self::Branch {
                source,
                branch,
                commit,
                tree,
                parents,
            } => {
                gh::valid_repo(source).is_ok()
                    && branch_name(branch)
                    && sha(commit)
                    && sha(tree)
                    && (1..=2).contains(&parents.len())
                    && parents.iter().all(|s| sha(s))
            }
            Self::Merge { head, base, target } => sha(head) && sha(base) && branch_name(target),
        }
    }
}

pub(super) async fn read(store: &FlockStore, client: &mut impl Reader, q: Read) -> Result<Value> {
    let Read {
        root,
        repo,
        number,
        state,
        after,
        expected,
    } = q;
    gh::valid_repo(&repo).map_err(|_| invalid())?;
    if let Some(n) = number {
        let (mapped, id) = store.github_mapping(&root)?.ok_or_else(invalid)?;
        if state.is_some()
            || after.is_some()
            || !repo.eq_ignore_ascii_case(&mapped)
            || n == 0
            || n > i32::MAX as u32
            || expected.as_ref().is_some_and(|e| !e.valid())
        {
            return Err(invalid());
        }
        let error = refresh(store, client, &root, &mapped, id, n, expected.as_ref()).await?;
        let mut data = board(store, &root)?;
        data["error"] = json!(error);
        return Ok(data);
    }
    if expected.is_some() {
        return Err(invalid());
    }
    let prior = store.github_mapping(&root)?;
    // Pagination and filters must never silently rebind a project.
    let browsing = state.is_some() || after.is_some();
    let state = state.as_deref().unwrap_or("OPEN");
    if !matches!(state, "OPEN" | "CLOSED" | "MERGED")
        || after.as_ref().is_some_and(|c| {
            c.is_empty() || c.len() > 512 || !c.is_ascii() || c.chars().any(char::is_control)
        })
        || (browsing
            && !prior
                .as_ref()
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case(&repo)))
    {
        return Err(invalid());
    }
    let ticket = prior
        .as_ref()
        .filter(|(name, _)| name.eq_ignore_ascii_case(&repo))
        .map(|(_, id)| store.github_begin_list(*id))
        .transpose()?;
    let result = client
        .read(
            &repo,
            Query::List {
                state,
                after: after.as_deref(),
            },
        )
        .await;
    let remote = match result
        .as_ref()
        .map_err(|s| *s)
        .and_then(|v| repository(v, &repo))
    {
        Ok(r) => r,
        Err(fault) => {
            if let Some(ticket) = ticket {
                if store.github_mapping(&root)? != prior {
                    return Ok(json!({"error":"superseded"}));
                }
                store.github_stale(&ticket, fault)?;
                let mut data = board(store, &root)?;
                data["error"] = json!(fault);
                return Ok(data);
            }
            return Ok(json!({"error":fault}));
        }
    };
    let id = remote["databaseId"]
        .as_i64()
        .filter(|n| *n > 0)
        .ok_or_else(invalid)?;
    let pulls = &remote["pullRequests"];
    let items = pulls["nodes"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|pr| {
            let commit = &pr["commits"]["nodes"][0]["commit"];
            let ci = commit["oid"].as_str().filter(|oid| pr["headRefOid"] == *oid)
                .and_then(|_| commit["statusCheckRollup"]["state"].as_str());
            Ok(json!({"number":pr["number"].as_u64().ok_or_else(invalid)?,
                   "branch":pr["headRefName"].as_str().ok_or_else(invalid)?,"draft":pr["isDraft"],
                   "ci":ci,"mergeable":pr["mergeable"],"review":pr["reviewDecision"],"head":pr["headRefOid"],
                   "title":pr["title"],"author":pr["author"]["login"],"base":pr["baseRefName"],"updated":pr["updatedAt"]}))
        })
        .collect::<Result<Vec<_>>>()?;
    if browsing {
        if prior.as_ref().map(|(_, id)| *id) != Some(id) || store.github_mapping(&root)? != prior {
            return Ok(json!({"error":"remapped"}));
        }
    } else if !store.github_map_if_current(&root, &repo, id, prior.as_ref())? {
        return Ok(json!({"error":"superseded"}));
    }
    let mut data = board(store, &root)?;
    data["state"] = json!(state);
    data[if state == "OPEN" { "open" } else { "items" }] = Value::Array(items);
    data["total"] = pulls["totalCount"].clone();
    if pulls["pageInfo"]["hasNextPage"] == true {
        data["next"] = pulls["pageInfo"]["endCursor"].clone();
    }
    data["partial"] = json!(pulls["pageInfo"]["hasNextPage"] != false);
    Ok(data)
}

async fn read_route<C: Reader + Default>(
    State(state): State<Arc<HubState>>,
    Json(q): Json<Read>,
) -> ApiResult<Value> {
    if !roots(&state.store)?.contains(&q.root) {
        return Err(invalid().into());
    }
    Ok(Json(read(&state.store, &mut C::default(), q).await?))
}
